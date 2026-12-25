//! The client for the fixed public services Tapedeck asks: MusicBrainz, Cover
//! Art Archive, Deezer, Discogs, Last.fm, ListenBrainz, LRCLIB and the rest
//! (#183).
//!
//! Every one is built from [`builder`], so `network.proxy` reaches all of them
//! and a new service can't be the one that was missed. The proxy is looked up
//! per connection rather than when the client is built: a change saved in
//! Settings is used from the next new connection, and a proxy that went away
//! and came back needs no restart.
//!
//! Addresses people type in (media servers, players, radio stations, other
//! Tapedeck instances) don't come through here. They belong to
//! `sources::egress`, which has to see the real address to judge it, and
//! behind a proxy that resolves names itself there is none to see.

use std::net::IpAddr;
use std::sync::RwLock;

use ipnet::IpNet;
use reqwest::Url;

/// What `network.proxy` may start with. `socks5h` and `socks4a` leave the name
/// lookup to the proxy; `socks5` and `socks4` look it up here first.
pub const SCHEMES: &[&str] = &["socks5h", "socks5", "socks4a", "socks4", "http", "https"];

#[derive(Default)]
struct Settings {
    proxy: Option<Url>,
    bypass: Vec<Skip>,
}

static SETTINGS: RwLock<Settings> = RwLock::new(Settings { proxy: None, bypass: Vec::new() });

/// One entry of a list of places to reach directly.
#[derive(Debug, PartialEq, Eq)]
enum Skip {
    All,
    Net(IpNet),
    /// The name and everything under it.
    Name(String),
}

impl Skip {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        if s == "*" {
            return Some(Skip::All);
        }
        let bare = s.trim_start_matches('[').trim_end_matches(']');
        if let Ok(net) = bare.parse::<IpNet>() {
            return Some(Skip::Net(net));
        }
        if let Ok(ip) = bare.parse::<IpAddr>() {
            return Some(Skip::Net(ip.into()));
        }
        let name = s.trim_start_matches("*.").trim_matches('.');
        (!name.is_empty()).then(|| Skip::Name(name.to_string()))
    }

    fn covers(&self, host: &str) -> bool {
        match self {
            Skip::All => true,
            Skip::Net(net) => host.parse::<IpAddr>().is_ok_and(|ip| net.contains(&ip)),
            Skip::Name(n) => {
                host == n || host.strip_suffix(n.as_str()).is_some_and(|h| h.ends_with('.'))
            }
        }
    }
}

/// The proxy's address, or why it isn't one, in words an admin can act on.
pub fn parse_proxy(s: &str) -> Result<Url, String> {
    let wrong = || {
        "The proxy needs an address such as socks5h://127.0.0.1:1080, starting with socks5h, \
         socks5, socks4a, socks4, http or https"
            .to_string()
    };
    let url = Url::parse(s.trim()).map_err(|_| wrong())?;
    if !SCHEMES.contains(&url.scheme()) || url.host_str().is_none_or(str::is_empty) {
        return Err(wrong());
    }
    Ok(url)
}

/// Where an unusable setting sends requests. `.invalid` never resolves (RFC
/// 6761), so they fail: whoever set a proxy did not want the direct route, and
/// a typo must not quietly give it to them.
const NOWHERE: &str = "http://network-proxy-is-not-valid.invalid";

/// Use these from the next connection on. `Err` says why the proxy can't be
/// used; until it's fixed the services are not asked at all.
pub fn configure(proxy: Option<&str>, bypass: &[String]) -> Result<(), String> {
    let (proxy, answer) = match proxy.map(str::trim).filter(|p| !p.is_empty()) {
        None => (None, Ok(())),
        Some(p) => match parse_proxy(p) {
            Ok(u) => (Some(u), Ok(())),
            Err(e) => (Url::parse(NOWHERE).ok(), Err(e)),
        },
    };
    let bypass = bypass.iter().filter_map(|s| Skip::parse(s)).collect();
    *SETTINGS.write().unwrap_or_else(|e| e.into_inner()) = Settings { proxy, bypass };
    answer
}

/// The proxy without its password, for a log line. `None` when there is none.
pub fn described() -> Option<String> {
    let s = SETTINGS.read().unwrap_or_else(|e| e.into_inner());
    s.proxy.as_ref().map(|u| crate::config::file::scrub_url(u.as_str()))
}

/// Addresses that are this machine or its own network whatever the bypass list
/// says: a MusicBrainz mirror or a ListenBrainz-compatible server at home is
/// not reachable through somebody else's proxy.
pub(crate) fn is_local(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 // unique-local
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    const LOCAL: &[&str] = &["local", "lan", "internal", "home.arpa", "localdomain", "localhost"];
    !host.contains('.') || LOCAL.iter().any(|n| Skip::Name((*n).into()).covers(host))
}

fn host_of(url: &Url) -> Option<String> {
    let h = url.host_str()?.trim_start_matches('[').trim_end_matches(']');
    Some(h.trim_end_matches('.').to_ascii_lowercase())
}

/// Which proxy `url` goes through, if any.
fn route(settings: &Settings, env: &dyn Fn(&str) -> Option<String>, url: &Url) -> Option<Url> {
    let host = host_of(url)?;
    match &settings.proxy {
        Some(p) => (!is_local(&host) && !settings.bypass.iter().any(|s| s.covers(&host)))
            .then(|| p.clone()),
        None => env_route(env, url.scheme(), &host),
    }
}

/// `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY`, which Tapedeck
/// honoured before it had a setting. A client with a proxy of its own no
/// longer reads them, so they are read here.
fn env_route(env: &dyn Fn(&str) -> Option<String>, scheme: &str, host: &str) -> Option<Url> {
    let var = |upper: &str| {
        env(upper).or_else(|| env(&upper.to_ascii_lowercase())).filter(|v| !v.trim().is_empty())
    };
    let named = if scheme == "https" { "HTTPS_PROXY" } else { "HTTP_PROXY" };
    let proxy = var(named).or_else(|| var("ALL_PROXY"))?;
    if var("NO_PROXY").is_some_and(|l| l.split(',').filter_map(Skip::parse).any(|s| s.covers(host)))
    {
        return None;
    }
    // curl's rule: no scheme means http.
    parse_proxy(&proxy).or_else(|_| parse_proxy(&format!("http://{}", proxy.trim()))).ok()
}

/// The variables' proxy for a client whose own resolver judges addresses
/// (`sources::egress`). A SOCKS proxy that would look the name up itself is
/// asked by address instead, so the address judged is still the one reached.
pub fn guarded_env_proxy() -> reqwest::Proxy {
    reqwest::Proxy::custom(|url| {
        let p = env_route(&|k| std::env::var(k).ok(), url.scheme(), &host_of(url)?)?;
        Some(resolved_here(p))
    })
}

fn resolved_here(mut proxy: Url) -> Url {
    let local = match proxy.scheme() {
        "socks5h" => "socks5",
        "socks4a" => "socks4",
        _ => return proxy,
    };
    // Can't fail: neither side is one of the schemes the URL standard treats
    // specially.
    let _ = proxy.set_scheme(local);
    proxy
}

/// A client builder for a fixed public service. Set a timeout on it: reqwest's
/// default is none.
pub fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().proxy(reqwest::Proxy::custom(|url| {
        let s = SETTINGS.read().unwrap_or_else(|e| e.into_inner());
        route(&s, &|k| std::env::var(k).ok(), url)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn settings(proxy: &str, bypass: &[&str]) -> Settings {
        Settings {
            proxy: Some(parse_proxy(proxy).unwrap()),
            bypass: bypass.iter().filter_map(|s| Skip::parse(s)).collect(),
        }
    }

    fn goes(s: &Settings, url: &str) -> bool {
        route(s, &|_| None, &Url::parse(url).unwrap()).is_some()
    }

    #[test]
    fn a_service_goes_through_the_proxy_and_home_does_not() {
        let s = settings("socks5h://10.0.0.1:1080", &[]);
        for u in ["https://musicbrainz.org/ws/2", "https://api.deezer.com", "http://9.9.9.9/"] {
            assert!(goes(&s, u), "{u}");
        }
        for u in [
            "http://127.0.0.1:5000",
            "http://localhost:5000",
            "http://192.168.178.20:5000/ws/2",
            "http://[::1]:5000",
            "http://[fd00::5]/",
            "http://maloja:42010",
            "http://mirror.lan",
            "http://mirror.home.arpa",
        ] {
            assert!(!goes(&s, u), "{u}");
        }
    }

    #[test]
    fn the_bypass_list_takes_names_networks_and_everything() {
        let s = settings("socks5://p:1080", &["Example.org", "*.other.net", "203.0.113.0/24"]);
        for u in ["https://example.org", "https://a.example.org", "https://x.other.net"] {
            assert!(!goes(&s, u), "{u}");
        }
        assert!(!goes(&s, "http://203.0.113.9"));
        assert!(goes(&s, "https://notexample.org"));
        assert!(!goes(&settings("socks5://p:1080", &["*"]), "https://musicbrainz.org"));
    }

    #[test]
    fn a_proxy_is_an_address_with_a_known_scheme() {
        for ok in ["socks5h://127.0.0.1:1080", "socks4a://h", "http://u:p@proxy.example:3128"] {
            assert!(parse_proxy(ok).is_ok(), "{ok}");
        }
        for bad in ["127.0.0.1:1080", "ftp://h", "socks5h://", "", "proxy"] {
            assert!(parse_proxy(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn without_the_setting_the_usual_variables_still_count() {
        let none = Settings::default();
        let env = |k: &str| match k {
            "https_proxy" => Some("proxy.example:3128".to_string()),
            "ALL_PROXY" => Some("socks5h://s.example:1080".to_string()),
            "NO_PROXY" => Some("lrclib.net, 192.168.0.0/16".to_string()),
            _ => None,
        };
        let at = |u: &str| route(&none, &env, &Url::parse(u).unwrap()).map(|u| u.to_string());
        assert_eq!(at("https://musicbrainz.org").as_deref(), Some("http://proxy.example:3128/"));
        assert_eq!(at("http://musicbrainz.org").as_deref(), Some("socks5h://s.example:1080"));
        assert_eq!(at("https://lrclib.net/api"), None);
        assert_eq!(at("http://192.168.1.5"), None);
    }

    /// A guarded client judges the address it resolved, so no proxy may do the
    /// resolving for it.
    #[test]
    fn a_guarded_client_never_leaves_the_lookup_to_the_proxy() {
        for (from, to) in [("socks5h", "socks5"), ("socks4a", "socks4"), ("socks5", "socks5")] {
            let p = resolved_here(parse_proxy(&format!("{from}://u:p@h:1080")).unwrap());
            assert_eq!(p.as_str(), format!("{to}://u:p@h:1080"));
        }
    }

    /// A SOCKS5 proxy that answers every CONNECT with one canned page, and
    /// reports the name it was asked for.
    async fn socks_stub(listener: tokio::net::TcpListener) -> String {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut head = [0u8; 2];
        s.read_exact(&mut head).await.unwrap();
        let mut methods = vec![0u8; head[1] as usize];
        s.read_exact(&mut methods).await.unwrap();
        s.write_all(&[5, 0]).await.unwrap();
        let mut req = [0u8; 5];
        s.read_exact(&mut req).await.unwrap();
        assert_eq!(req[3], 3, "asked by name, so the proxy looks it up");
        let mut rest = vec![0u8; req[4] as usize + 2];
        s.read_exact(&mut rest).await.unwrap();
        s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = s.read(&mut buf).await.unwrap();
        s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi")
            .await
            .unwrap();
        String::from_utf8_lossy(&rest[..req[4] as usize]).into_owned()
    }

    /// One client over the whole life of a proxy: down, up, switched off. The
    /// only test that touches the process-wide setting.
    #[tokio::test]
    async fn a_client_built_earlier_follows_the_setting_and_a_proxy_that_comes_back() {
        let client = builder().timeout(Duration::from_secs(5)).build().unwrap();
        let page = "http://service.invalid/";

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        configure(Some(&format!("socks5h://{addr}")), &[]).unwrap();
        assert!(client.get(page).send().await.is_err(), "nothing listens there yet");

        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let asked = tokio::spawn(socks_stub(listener));
        let body = client.get(page).send().await.unwrap().text().await.unwrap();
        assert_eq!((body.as_str(), asked.await.unwrap().as_str()), ("hi", "service.invalid"));

        assert!(configure(Some("nonsense"), &[]).is_err());
        assert!(described().unwrap().contains(".invalid"), "closed, not direct");
        configure(None, &[]).unwrap();
        assert_eq!(described(), None);
    }
}
