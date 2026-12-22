//! A device description: who a renderer is and where its `AVTransport` is.

use reqwest::Url;

use super::xml::{self, Node};

#[derive(Debug, Clone)]
pub struct Renderer {
    /// `uuid:…`, the same for as long as the device lives.
    pub udn: String,
    pub name: String,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    /// Where this description was read.
    pub location: Url,
    /// The version it speaks, as its full service type.
    pub service: String,
    pub control: Url,
    pub events: Option<Url>,
}

impl Renderer {
    #[cfg(any(test, fuzzing))]
    pub fn for_tests(url: &str) -> Self {
        let url = Url::parse(url).expect("a test URL");
        Renderer {
            udn: "uuid:r".into(),
            name: "Renderer".into(),
            manufacturer: None,
            model: None,
            location: url.clone(),
            service: "urn:schemas-upnp-org:service:AVTransport:1".into(),
            control: url,
            events: None,
        }
    }
}

const SERVICE: &str = "urn:schemas-upnp-org:service:AVTransport:";

/// The first device in the tree that has an `AVTransport`, which is not
/// always the outermost one.
fn transport(device: &Node, depth: usize) -> Option<(&Node, &Node)> {
    let service = device
        .child("serviceList")
        .into_iter()
        .flat_map(|l| &l.children)
        .find(|s| s.value("serviceType").is_some_and(|t| t.starts_with(SERVICE)));
    if let Some(s) = service {
        return Some((device, s));
    }
    if depth == 0 {
        return None;
    }
    device
        .child("deviceList")?
        .children
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case("device"))
        .find_map(|d| transport(d, depth - 1))
}

/// An address in the description, made absolute. **On the description's own
/// host only**: anything else would let one device send Tapedeck to another.
fn beside(base: &Url, path: &str) -> Option<Url> {
    let url = base.join(path).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host() == base.host()).then_some(url)
}

pub fn parse(text: &str, location: &Url) -> Option<Renderer> {
    let tree = xml::parse(text);
    let root = tree.find("root")?;
    let top = root.child("device")?;
    let (device, service) = transport(top, 4)?;
    let base =
        root.value("URLBase").and_then(|b| beside(location, b)).unwrap_or_else(|| location.clone());
    let own = |name: &str| device.value(name).or_else(|| top.value(name)).map(str::to_string);
    let udn = own("UDN")?;
    Some(Renderer {
        name: own("friendlyName").unwrap_or_else(|| udn.clone()),
        manufacturer: own("manufacturer"),
        model: own("modelName"),
        location: location.clone(),
        service: service.value("serviceType")?.to_string(),
        control: beside(&base, service.value("controlURL")?)?,
        events: service.value("eventSubURL").and_then(|e| beside(&base, e)),
        udn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_description() {
        let at = Url::parse("http://192.0.2.7:49152/description.xml").unwrap();
        let r = parse(include_str!("../../fixtures/upnp/description.xml"), &at).unwrap();
        assert_eq!(r.udn, "uuid:00000000-0000-4000-8000-000000000001");
        assert_eq!(r.name, "Living Room");
        assert_eq!(r.service, "urn:schemas-upnp-org:service:AVTransport:1");
        assert_eq!(r.control.as_str(), "http://192.0.2.7:49152/upnp/control/rendertransport1");
        assert!(r.events.is_some());
    }

    #[test]
    fn a_device_cannot_point_at_another_host() {
        let at = Url::parse("http://192.0.2.7/d.xml").unwrap();
        let doc = |base: &str, control: &str| {
            format!(
                "<root>{base}<device><UDN>u</UDN><deviceList><device><serviceList><service>\
                 <serviceType>{SERVICE}2</serviceType><controlURL>{control}</controlURL>\
                 </service></serviceList></device></deviceList></device></root>"
            )
        };
        assert!(parse(&doc("", "http://192.0.2.8/c"), &at).is_none());
        assert!(parse(&doc("", "//192.0.2.8/c"), &at).is_none());
        assert!(parse(&doc("", "file:///etc/passwd"), &at).is_none());
        // An embedded device, and a base address elsewhere that is ignored.
        let r = parse(&doc("<URLBase>http://192.0.2.8/</URLBase>", "c"), &at).unwrap();
        assert_eq!(r.control.as_str(), "http://192.0.2.7/c");
        assert!(parse("<html/>", &at).is_none());
        assert!(parse("<root><device><UDN>u</UDN></device></root>", &at).is_none());
    }
}
