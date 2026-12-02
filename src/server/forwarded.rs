//! What the `X-Forwarded-*` headers may be believed to say (#72).
//!
//! Every reader of a forwarded header goes through [`ProxyTrust`]: the login
//! and pairing throttles (who is asking), the session cookie's `Secure` flag
//! (which scheme the browser used), and the public origin the MCP surface,
//! OAuth and pairing publish (which host and scheme).
//!
//! A proxy *appends* the address it saw to whatever `X-Forwarded-For` the
//! client sent, so the left-most entry is the client's own invention and only
//! the entries the trusted proxies added are facts. With `hops` proxies in
//! front of Tapedeck, the client is the `hops`-th entry from the right. Each of
//! these readers used to take the left-most entry, so one invented header gave
//! every request a fresh rate-limit key and password guessing went unthrottled.
//!
//! `trust_proxy` off means no forwarded header is believed at all.

// `X-Forwarded-Proto` and `-Host` follow the same rule as `-For`: the value
// `hops` from the right. A proxy that overwrites the header (nginx's
// `proxy_set_header`, Cloudflare Tunnel) leaves one entry, which is then the
// one used whatever `hops` is; a chain of appending proxies needs `hops` set
// to their number, which is what the operator is asked to declare anyway.

use axum::http::HeaderMap;
use std::net::IpAddr;

/// How many proxies in front of Tapedeck the operator vouches for; `None`
/// when `trust_proxy` is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProxyTrust(Option<usize>);

impl ProxyTrust {
    /// Nothing forwarded is believed.
    #[cfg(test)]
    pub const NONE: Self = Self(None);

    /// From the config: `trust_proxy`, and `TAPEDECK_TRUSTED_PROXY_HOPS`
    /// (at least 1 when trusting at all).
    pub fn new(trust_proxy: bool, hops: usize) -> Self {
        Self(trust_proxy.then_some(hops.max(1)))
    }

    /// The value of a comma-separated forwarded header that the nearest
    /// trusted proxy vouches for: the `hops`-th entry from the right, or the
    /// left-most when the chain is shorter than that.
    pub fn header(self, headers: &HeaderMap, name: &str) -> Option<String> {
        let hops = self.0?;
        let raw = headers.get(name)?.to_str().ok()?;
        let entries: Vec<&str> = raw.split(',').map(str::trim).collect();
        let at = entries.len().saturating_sub(hops);
        Some(entries[at].to_string()).filter(|v| !v.is_empty())
    }

    /// The client's address: the forwarded one when a trusted proxy supplied
    /// it, otherwise the socket's peer.
    pub fn client_ip(self, headers: &HeaderMap, peer: IpAddr) -> String {
        self.header(headers, "x-forwarded-for")
            .and_then(|v| v.parse::<IpAddr>().ok())
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| peer.to_string())
    }

    /// The scheme the browser used, when a trusted proxy said: `http` or
    /// `https`, nothing else.
    pub fn scheme(self, headers: &HeaderMap) -> Option<String> {
        self.header(headers, "x-forwarded-proto")
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| s == "http" || s == "https")
    }

    /// The host the client asked for, when a trusted proxy said.
    pub fn host(self, headers: &HeaderMap) -> Option<String> {
        self.header(headers, "x-forwarded-host")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        m
    }

    const PEER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 9));

    /// The attack: an invented left-most entry per request. Behind one proxy
    /// the key is what that proxy appended, however many entries come first.
    #[test]
    fn an_invented_forwarded_for_never_becomes_the_client() {
        let one = ProxyTrust::new(true, 1);
        for invented in ["1.2.3.4", "1.2.3.4, 5.6.7.8", "garbage, 9.9.9.9"] {
            let hdr = h(&[("x-forwarded-for", &format!("{invented}, 203.0.113.7"))]);
            assert_eq!(one.client_ip(&hdr, PEER), "203.0.113.7", "{invented}");
        }
        // The proxy's own single entry.
        assert_eq!(one.client_ip(&h(&[("x-forwarded-for", "203.0.113.7")]), PEER), "203.0.113.7");
    }

    #[test]
    fn two_trusted_proxies_read_the_second_entry_from_the_right() {
        let two = ProxyTrust::new(true, 2);
        let hdr = h(&[("x-forwarded-for", "6.6.6.6, 203.0.113.7, 10.0.0.2")]);
        assert_eq!(two.client_ip(&hdr, PEER), "203.0.113.7");
        // A chain shorter than the hops declared: the left-most is all there is.
        assert_eq!(two.client_ip(&h(&[("x-forwarded-for", "203.0.113.7")]), PEER), "203.0.113.7");
    }

    #[test]
    fn untrusted_or_unusable_headers_fall_back_to_the_socket() {
        let hdr = h(&[("x-forwarded-for", "203.0.113.7")]);
        assert_eq!(ProxyTrust::NONE.client_ip(&hdr, PEER), "10.0.0.9");
        assert_eq!(ProxyTrust::new(false, 3).client_ip(&hdr, PEER), "10.0.0.9");
        let one = ProxyTrust::new(true, 1);
        assert_eq!(one.client_ip(&h(&[("x-forwarded-for", "1.2.3.4, ")]), PEER), "10.0.0.9");
        assert_eq!(one.client_ip(&h(&[("x-forwarded-for", "not-an-ip")]), PEER), "10.0.0.9");
        assert_eq!(one.client_ip(&HeaderMap::new(), PEER), "10.0.0.9");
    }

    #[test]
    fn hops_of_zero_still_means_the_one_proxy() {
        assert_eq!(ProxyTrust::new(true, 0), ProxyTrust::new(true, 1));
    }

    #[test]
    fn scheme_and_host_follow_the_same_rule() {
        let one = ProxyTrust::new(true, 1);
        let hdr = h(&[("x-forwarded-proto", "https"), ("x-forwarded-host", "music.example.com")]);
        assert_eq!(one.scheme(&hdr).as_deref(), Some("https"));
        assert_eq!(one.host(&hdr).as_deref(), Some("music.example.com"));
        // Appended by the proxy after the client's own claim.
        let hdr = h(&[
            ("x-forwarded-proto", "https, http"),
            ("x-forwarded-host", "evil.example, music.example.com"),
        ]);
        assert_eq!(one.scheme(&hdr).as_deref(), Some("http"));
        assert_eq!(one.host(&hdr).as_deref(), Some("music.example.com"));
        assert_eq!(ProxyTrust::new(true, 2).scheme(&hdr).as_deref(), Some("https"));
        // Only the two schemes; nothing when untrusted.
        assert_eq!(one.scheme(&h(&[("x-forwarded-proto", "javascript")])), None);
        assert_eq!(one.scheme(&h(&[("x-forwarded-proto", "HTTPS")])).as_deref(), Some("https"));
        assert_eq!(ProxyTrust::NONE.scheme(&h(&[("x-forwarded-proto", "https")])), None);
    }
}
