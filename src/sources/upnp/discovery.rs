//! Finding renderers on the network (SSDP).
//!
//! Two halves: a scan somebody asked for, and one shared listener for the
//! announcements devices make when they start, move or go. Both need to be on
//! the renderers' own network; in a bridged container they hear nothing, and
//! a renderer is added by the address of its description instead.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::Url;
use tokio::net::UdpSocket;
use tokio::sync::broadcast;
use tracing::{debug, info};

use super::description::Renderer;
use crate::sources::egress::Egress;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PORT: u16 = 1900;
const TARGETS: [&str; 2] =
    ["urn:schemas-upnp-org:device:MediaRenderer:1", "urn:schemas-upnp-org:device:MediaRenderer:2"];
const SCAN: Duration = Duration::from_secs(3);
/// More than a home has; a bound on what one scan may fetch.
const MAX_FOUND: usize = 64;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// `upnp.discovery`, once from startup.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// A device saying it is here, or going.
#[derive(Debug, Clone)]
pub struct Announcement {
    pub udn: String,
    pub location: String,
    pub alive: bool,
    pub from: IpAddr,
}

/// An SSDP message: its first line and what it says. `None` for one that
/// can't be a renderer Tapedeck may talk to: the address it gives must be its
/// own, or any device could send Tapedeck anywhere.
fn message(bytes: &[u8], from: IpAddr) -> Option<Announcement> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    let headers: HashMap<String, &str> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim()))
        .collect();
    let answer = first.starts_with("HTTP/1.1 200");
    if !answer && !first.starts_with("NOTIFY ") {
        return None;
    }
    let udn = headers.get("usn")?.split("::").next()?.trim().to_string();
    let alive = answer || headers.get("nts").is_some_and(|n| *n == "ssdp:alive");
    if !alive {
        let bye = headers.get("nts").is_some_and(|n| *n == "ssdp:byebye");
        return bye.then(|| Announcement { udn, location: String::new(), alive, from });
    }
    let location = headers.get("location")?;
    let url = Url::parse(location).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']');
    if url.scheme() != "http" || host.parse::<IpAddr>().ok()? != from {
        return None;
    }
    Some(Announcement { udn, location: url.to_string(), alive, from })
}

/// Everything announced from now on. Without discovery it is silent.
pub struct Heard(Option<broadcast::Receiver<Announcement>>);

impl Heard {
    pub async fn next(&mut self) -> Announcement {
        while let Some(rx) = &mut self.0 {
            match rx.recv().await {
                Ok(a) => return a,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => self.0 = None,
            }
        }
        std::future::pending().await
    }
}

/// Listen for announcements. The socket is opened once, by the first source
/// that needs it.
pub fn listen() -> Heard {
    static BUS: OnceLock<Option<broadcast::Sender<Announcement>>> = OnceLock::new();
    if !enabled() {
        return Heard(None);
    }
    let bus = BUS.get_or_init(|| {
        let socket = match shared_socket() {
            Ok(s) => s,
            Err(e) => {
                info!("📡 Not listening for UPnP announcements: {e}");
                return None;
            }
        };
        let (tx, _) = broadcast::channel(64);
        let out = tx.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                match socket.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        if let Some(a) = message(&buf[..n], from.ip()) {
                            let _ = out.send(a);
                        }
                    }
                    Err(e) => {
                        debug!("UPnP announcements: {e}");
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                }
            }
        });
        Some(tx)
    });
    Heard(bus.as_ref().map(broadcast::Sender::subscribe))
}

/// Port 1900 is every UPnP program's at once, so it has to be shared.
fn shared_socket() -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    s.set_reuse_port(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, PORT)).into())?;
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    UdpSocket::from_std(s.into())
}

/// Ask the network for renderers and read what each says it is. Only those
/// this owner's traffic may reach are asked or shown.
pub async fn scan(egress: Egress) -> Result<Vec<Renderer>, String> {
    let failed = |e: std::io::Error| format!("This server can't search the network: {e}");
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.map_err(failed)?;
    let _ = socket.set_multicast_ttl_v4(2);
    // Twice: these are single packets and some get lost.
    for _ in 0..2 {
        for target in TARGETS {
            let ask = format!(
                "M-SEARCH * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nMAN: \"ssdp:discover\"\r\n\
                 MX: 2\r\nST: {target}\r\n\r\n"
            );
            socket.send_to(ask.as_bytes(), SocketAddrV4::new(GROUP, PORT)).await.map_err(failed)?;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut found: HashMap<String, Announcement> = HashMap::new();
    let until = tokio::time::Instant::now() + SCAN;
    let mut buf = [0u8; 2048];
    while let Ok(Ok((n, from))) = tokio::time::timeout_at(until, socket.recv_from(&mut buf)).await {
        let Some(a) = message(&buf[..n], from.ip()) else { continue };
        if found.len() < MAX_FOUND && a.alive && egress.check_ip(a.from).is_ok() {
            found.insert(a.udn.clone(), a);
        }
    }
    let reads =
        found.into_values().map(|a| async move { super::describe(&a.location, egress).await });
    let mut all: Vec<Renderer> =
        futures_util::future::join_all(reads).await.into_iter().flatten().collect();
    all.sort_by_key(|r| r.name.to_lowercase());
    all.dedup_by(|a, b| a.udn == b.udn);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));

    fn alive(location: &str) -> String {
        format!(
            "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nLocation: {location}\r\n\
             NTS: ssdp:alive\r\nUSN: uuid:r::urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n"
        )
    }

    #[test]
    fn an_announcement_names_its_own_address_or_is_ignored() {
        let a = message(alive("http://192.0.2.7:49152/d.xml").as_bytes(), FROM).unwrap();
        assert_eq!((a.udn.as_str(), a.alive), ("uuid:r", true));
        assert_eq!(a.location, "http://192.0.2.7:49152/d.xml");
        for bad in [
            "http://192.0.2.8/d.xml",
            "http://169.254.169.254/",
            "file:///etc/passwd",
            "http://evil.example/",
        ] {
            assert!(message(alive(bad).as_bytes(), FROM).is_none(), "{bad}");
        }
        let bye = "NOTIFY * HTTP/1.1\r\nNTS: ssdp:byebye\r\nUSN: uuid:r\r\n\r\n";
        assert!(!message(bye.as_bytes(), FROM).unwrap().alive);
        let answer = "HTTP/1.1 200 OK\r\nLOCATION: http://192.0.2.7/d\r\nUSN: uuid:r\r\n\r\n";
        assert!(message(answer.as_bytes(), FROM).unwrap().alive);
        for junk in [&b"M-SEARCH * HTTP/1.1\r\n\r\n"[..], b"", b"\xff\xfe"] {
            assert!(message(junk, FROM).is_none());
        }
    }
}
