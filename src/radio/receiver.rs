//! Radio off the air: receivers Tapedeck asks, and lines a bridge sends.
//!
//! `welle-cli` (welle.io) decodes a whole DAB multiplex and answers at
//! `/mux.json` with every service in it and the text each is showing. A preset
//! with a `receiver_url` reads its station's text from there instead of from
//! the station's internet stream, so what is logged is what was received.
//!
//! Everything else (redsea for FM's RDS, Qt-DAB, SDR++) has no interface to
//! ask, so a bridge posts what it decodes to `POST /api/v1/radio/push`.

use serde::Serialize;
use serde_json::Value;

use super::station::{Broadcast, Said};

/// One service in a receiver's multiplex.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct ReceivedService {
    /// The DAB service id in hex, e.g. `d3c3`.
    pub sid: String,
    pub name: String,
    /// What it is showing now.
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mux {
    pub ensemble: Option<String>,
    pub services: Vec<ReceivedService>,
    root: Value,
}

fn text(v: &Value) -> Option<String> {
    // Labels are padded, and some are still being received.
    let s = v.as_str()?.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!s.is_empty()).then(|| s.chars().take(300).collect())
}

/// `0xD3C3`, `D3C3` and `d3c3` are one id.
pub fn hex_id(s: &str) -> String {
    let s = s.trim().to_ascii_lowercase();
    s.strip_prefix("0x").unwrap_or(&s).to_string()
}

fn label(v: &Value) -> Option<String> {
    let l = &v["label"];
    text(&l["fig2label"]).or_else(|| text(&l["label"])).or_else(|| text(l))
}

pub fn read_mux(body: &str) -> Result<Mux, String> {
    let root: Value = serde_json::from_str(body).map_err(|_| "that is not welle-cli's answer")?;
    let list = root["services"].as_array().ok_or("that is not welle-cli's answer")?;
    let services = list
        .iter()
        .filter_map(|s| {
            let sid = match &s["sid"] {
                Value::Number(n) => format!("{:x}", n.as_u64()?),
                v => hex_id(&text(v)?),
            };
            Some(ReceivedService { name: label(s)?, text: text(&s["dls"]["label"]), sid })
        })
        .collect();
    Ok(Mux { ensemble: label(&root["ensemble"]), services, root })
}

impl Mux {
    /// What the service with this id is showing, and how it is received.
    pub fn service(&self, sid: &str) -> Option<(Option<Said>, Broadcast)> {
        let sid = hex_id(sid);
        let at = self.services.iter().position(|s| s.sid == sid)?;
        let found = &self.services[at];
        let raw = self.root["services"].as_array()?.iter().find(|s| {
            text(&s["sid"]).is_some_and(|x| hex_id(&x) == sid)
                || s["sid"].as_u64().is_some_and(|n| format!("{n:x}") == sid)
        })?;
        let audio = raw["components"]
            .as_array()
            .and_then(|c| c.iter().find(|c| c["transportmode"] == "audio"));
        let mode = text(&raw["mode"]).filter(|m| m != "invalid");
        // `ascty` tells the two systems apart even while nothing is decoded.
        let plus = audio.and_then(|c| text(&c["ascty"])).map(|a| a.contains('+'));
        let int = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok()).filter(|n| *n > 0);
        let broadcast = Broadcast {
            delivery: plus.map(|p| if p { "dab_plus" } else { "dab" }.to_string()),
            ensemble: self.ensemble.clone(),
            service_id: Some(sid),
            codec: mode,
            bitrate: audio.and_then(|c| int(&c["subchannel"]["bitrate"])),
            sample_rate: int(&raw["samplerate"]),
            snr: self.root["demodulator"]["snr"].as_f64().map(|x| (x * 10.0).round() / 10.0),
            receiver: text(&self.root["receiver"]["hardware"]["name"]),
            ..Broadcast::default()
        };
        Some((found.text.clone().map(|t| Said::text(t, "DL")), broadcast))
    }
}

/// `http://pi:7979`, with or without the path to its answer.
pub fn mux_url(raw: &str) -> Result<String, String> {
    let url = super::listing::clean_stream_url(raw)
        .map_err(|_| "A receiver's address looks like http://192.168.1.20:7979")?;
    let mut url = reqwest::Url::parse(&url).map_err(|e| e.to_string())?;
    url.set_query(None);
    let path = url.path().trim_end_matches("/mux.json").trim_end_matches('/').to_string();
    url.set_path(&format!("{path}/mux.json"));
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys are welle-cli's own (`jsonconvert.cpp`, December 2026).
    const MUX: &str = r#"{
        "receiver": {"hardware": {"name": "RTL-SDR", "gain": 32.8}, "software": {"name": "welle.io"}},
        "ensemble": {"label": {"label": "MDR SACHSEN", "shortlabel": "MDR", "fig2label": ""}, "id": "0x10D1", "ecc": "0xE0"},
        "services": [
            {"sid": "0xD3C3", "label": {"label": "MDR KULTUR      ", "fig2label": ""},
             "components": [{"transportmode": "audio", "ascty": "DAB+", "subchannel": {"subchid": 3, "bitrate": 112}}],
             "samplerate": 48000, "mode": "HE-AAC, SBR",
             "dls": {"label": "Nina Simone - Sinnerman", "time": 1797918000, "lastchange": 1797918000}},
            {"sid": "0xD3C4", "label": {"label": "MDR JUMP"}, "components": [], "samplerate": 0, "mode": "invalid", "dls": {"label": ""}}
        ],
        "demodulator": {"synced": true, "snr": 14.234}
    }"#;

    #[test]
    fn a_multiplex_names_its_services_and_what_each_is_showing() {
        let m = read_mux(MUX).unwrap();
        assert_eq!(m.services.len(), 2);
        let (said, b) = m.service("d3c3").unwrap();
        let said = said.unwrap();
        assert_eq!((said.raw.as_str(), said.source), ("Nina Simone - Sinnerman", "DL"));
        assert_eq!(b.delivery.as_deref(), Some("dab_plus"));
        assert_eq!((b.bitrate, b.sample_rate, b.snr), (Some(112), Some(48_000), Some(14.2)));
        assert_eq!(b.ensemble.as_deref(), Some("MDR SACHSEN"));
        let (none, b) = m.service("0xD3C4").unwrap();
        assert!(none.is_none() && b.codec.is_none());
        assert!(m.service("beef").is_none());
        assert!(read_mux("{}").is_err() && read_mux("<html>").is_err());
    }

    #[test]
    fn a_receivers_address_ends_at_its_answer() {
        for a in ["http://pi:7979", "http://pi:7979/", "http://pi:7979/mux.json"] {
            assert_eq!(mux_url(a).unwrap(), "http://pi:7979/mux.json");
        }
        assert!(mux_url("pi:7979").is_err());
    }
}
