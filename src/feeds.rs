//! RSS 2.0, Atom 1.0 and JSON Feed 1.1 from one document.
//!
//! **Pure**: what may be published is decided before anything reaches here
//! (`server::feeds`). This writes it down three ways, and owns the two things
//! that go wrong in feeds: characters XML cannot carry, and ids that move.
//!
//! An id is the row's own UUID as a URN, never an address: an instance that
//! moves to another domain must not show every entry again as new.

use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Rss,
    Atom,
    Json,
}

impl Format {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "rss" => Some(Format::Rss),
            "atom" => Some(Format::Atom),
            "json" => Some(Format::Json),
            _ => None,
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Format::Rss => "application/rss+xml; charset=utf-8",
            Format::Atom => "application/atom+xml; charset=utf-8",
            Format::Json => "application/feed+json; charset=utf-8",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FeedDocument {
    pub id: String,
    pub title: String,
    pub description: String,
    pub author: String,
    /// The instance's own address.
    pub home: String,
    /// This feed's address.
    pub url: String,
    /// Newest first.
    pub entries: Vec<FeedEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct FeedEntry {
    pub id: String,
    pub title: String,
    /// Sanitised HTML.
    pub html: String,
    pub summary: String,
    pub link: Option<String>,
    pub image: Option<String>,
    pub tags: Vec<String>,
    pub published: i64,
    pub updated: i64,
    pub about: About,
}

/// What an entry is about, for a reader that knows Tapedeck. JSON Feed only.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct About {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    /// Out of five.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<i64>,
}

/// Text for XML 1.0. The control characters it has no way to write, escaped or
/// not, are dropped: one of them in a title makes the whole feed unreadable.
fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || matches!(c, '\u{FFFE}' | '\u{FFFF}') => {}
            c => out.push(c),
        }
    }
    out
}

fn at(ts: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(ts, 0).unwrap_or_default()
}

/// A moment as HTTP and RSS write it.
pub fn http_date(ts: i64) -> String {
    at(ts).format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn iso(ts: i64) -> String {
    at(ts).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl FeedDocument {
    /// The newest change in it; 0 for an empty one.
    pub fn updated(&self) -> i64 {
        self.entries.iter().map(|e| e.updated).max().unwrap_or(0)
    }

    pub fn write(&self, format: Format) -> String {
        match format {
            Format::Rss => self.rss(),
            Format::Atom => self.atom(),
            Format::Json => self.json(),
        }
    }

    fn rss(&self) -> String {
        let mut o = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\" \
             xmlns:atom=\"http://www.w3.org/2005/Atom\" \
             xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
             xmlns:content=\"http://purl.org/rss/1.0/modules/content/\">\n<channel>\n",
        );
        o += &format!(
            "<title>{}</title>\n<link>{}</link>\n<description>{}</description>\n\
             <atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\"/>\n\
             <generator>Tapedeck</generator>\n<lastBuildDate>{}</lastBuildDate>\n",
            xml(&self.title),
            xml(&self.home),
            xml(&self.description),
            xml(&self.url),
            http_date(self.updated()),
        );
        for e in &self.entries {
            o += &format!(
                "<item>\n<title>{}</title>\n<guid isPermaLink=\"false\">{}</guid>\n\
                 <pubDate>{}</pubDate>\n<dc:creator>{}</dc:creator>\n",
                xml(&e.title),
                xml(&e.id),
                http_date(e.published),
                xml(&self.author),
            );
            if let Some(l) = &e.link {
                o += &format!("<link>{}</link>\n", xml(l));
            }
            for t in &e.tags {
                o += &format!("<category>{}</category>\n", xml(t));
            }
            o += &format!(
                "<description>{}</description>\n<content:encoded>{}</content:encoded>\n</item>\n",
                xml(&e.summary),
                xml(&with_image(e)),
            );
        }
        o + "</channel>\n</rss>\n"
    }

    fn atom(&self) -> String {
        let mut o = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <feed xmlns=\"http://www.w3.org/2005/Atom\">\n<id>{}</id>\n<title>{}</title>\n\
             <subtitle>{}</subtitle>\n<updated>{}</updated>\n<author><name>{}</name></author>\n\
             <link rel=\"self\" type=\"application/atom+xml\" href=\"{}\"/>\n\
             <link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n\
             <generator>Tapedeck</generator>\n",
            xml(&self.id),
            xml(&self.title),
            xml(&self.description),
            iso(self.updated()),
            xml(&self.author),
            xml(&self.url),
            xml(&self.home),
        );
        for e in &self.entries {
            o += &format!(
                "<entry>\n<id>{}</id>\n<title>{}</title>\n<published>{}</published>\n\
                 <updated>{}</updated>\n",
                xml(&e.id),
                xml(&e.title),
                iso(e.published),
                iso(e.updated),
            );
            if let Some(l) = &e.link {
                o += &format!("<link rel=\"alternate\" type=\"text/html\" href=\"{}\"/>\n", xml(l));
            }
            for t in &e.tags {
                o += &format!("<category term=\"{}\"/>\n", xml(t));
            }
            o += &format!(
                "<summary>{}</summary>\n<content type=\"html\">{}</content>\n</entry>\n",
                xml(&e.summary),
                xml(&with_image(e)),
            );
        }
        o + "</feed>\n"
    }

    fn json(&self) -> String {
        #[derive(Serialize)]
        struct Author<'a> {
            name: &'a str,
        }
        #[derive(Serialize)]
        struct Item<'a> {
            id: &'a str,
            title: &'a str,
            content_html: &'a str,
            summary: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            url: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            image: Option<&'a str>,
            date_published: String,
            date_modified: String,
            tags: &'a [String],
            _tapedeck: &'a About,
        }
        #[derive(Serialize)]
        struct Feed<'a> {
            version: &'static str,
            title: &'a str,
            home_page_url: &'a str,
            feed_url: &'a str,
            description: &'a str,
            authors: [Author<'a>; 1],
            items: Vec<Item<'a>>,
        }
        let feed = Feed {
            version: "https://jsonfeed.org/version/1.1",
            title: &self.title,
            home_page_url: &self.home,
            feed_url: &self.url,
            description: &self.description,
            authors: [Author { name: &self.author }],
            items: self
                .entries
                .iter()
                .map(|e| Item {
                    id: &e.id,
                    title: &e.title,
                    content_html: &e.html,
                    summary: &e.summary,
                    url: e.link.as_deref(),
                    image: e.image.as_deref(),
                    date_published: iso(e.published),
                    date_modified: iso(e.updated),
                    tags: &e.tags,
                    _tapedeck: &e.about,
                })
                .collect(),
        };
        serde_json::to_string(&feed).unwrap_or_default()
    }
}

/// RSS and Atom have no agreed place for a cover, so it opens the content.
fn with_image(e: &FeedEntry) -> String {
    match &e.image {
        Some(i) => format!("<p><img src=\"{}\" alt=\"\"/></p>{}", xml(i), e.html),
        None => e.html.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::upnp::xml as reader;

    fn doc() -> FeedDocument {
        FeedDocument {
            id: "urn:x".into(),
            title: "Björk & <Friends>".into(),
            description: "d".into(),
            author: "Zoë \"Z\"".into(),
            home: "https://t.example/".into(),
            url: "https://t.example/u/zoe/feeds/journal.atom?limit=5&x=1".into(),
            entries: vec![FeedEntry {
                id: "urn:uuid:1".into(),
                title: "音楽 ]]> \u{1}\u{b}<b>".into(),
                html: "<p>a &amp; b ]]></p>".into(),
                summary: "a & b".into(),
                image: Some("https://c.example/x?a=1&b=\"2".into()),
                tags: vec!["album".into()],
                published: 1_797_900_000,
                updated: 1_797_900_060,
                about: About { kind: "album".into(), rating: Some(4.5), ..About::default() },
                ..FeedEntry::default()
            }],
        }
    }

    fn strict(s: &str) {
        let mut r = quick_xml::Reader::from_str(s);
        loop {
            match r.read_event().unwrap_or_else(|e| panic!("{e}: {s}")) {
                quick_xml::events::Event::Eof => break,
                quick_xml::events::Event::Text(t) => {
                    t.unescape().unwrap_or_else(|e| panic!("{e}: {s}"));
                }
                _ => {}
            }
        }
        assert!(!s.chars().any(|c| c < ' ' && !"\n\r\t".contains(c)), "{s}");
    }

    #[test]
    fn both_xml_feeds_survive_what_people_write() {
        for f in [Format::Rss, Format::Atom] {
            let s = doc().write(f);
            strict(&s);
            let root = reader::parse(&s);
            let text = format!("{root:?}");
            assert!(text.contains("音楽 ]]> <b>"), "{text}");
            // The markup comes back out as the HTML that went in.
            assert!(text.contains("<p>a &amp; b ]]></p>"), "{text}");
        }
        assert!(doc().rss().contains("<guid isPermaLink=\"false\">urn:uuid:1</guid>"));
        assert!(doc().rss().contains("<pubDate>Tue, 22 Dec 2026 00:40:00 GMT"), "{}", doc().rss());
        assert!(doc().atom().contains("<updated>2026-12-2"));
    }

    #[test]
    fn a_json_feed_names_its_version_and_leaves_out_what_it_does_not_know() {
        let v: serde_json::Value = serde_json::from_str(&doc().json()).unwrap();
        assert_eq!(v["version"], "https://jsonfeed.org/version/1.1");
        let i = &v["items"][0];
        assert_eq!(i["content_html"], "<p>a &amp; b ]]></p>");
        assert_eq!(i["_tapedeck"], serde_json::json!({ "kind": "album", "rating": 4.5 }));
        assert!(i.get("url").is_none());
    }

    #[test]
    fn an_empty_feed_is_still_a_feed() {
        let empty = FeedDocument { entries: Vec::new(), ..doc() };
        strict(&empty.rss());
        strict(&empty.atom());
        assert!(empty.atom().contains("<updated>1970-01-01T00:00:00Z</updated>"));
    }
}
