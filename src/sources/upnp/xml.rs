//! A reader for the XML players send, which is often not quite XML.
//!
//! Undeclared prefixes, bare ampersands and unclosed elements are all things
//! a renderer has been seen to send, and none of them hides what is playing.
//! So this keeps local names only, never fails, and makes a tree out of
//! whatever is there. DTDs are skipped and no entity but the five of XML and
//! the numeric ones is expanded, so there is nothing to blow up.

use quick_xml::events::Event;
use quick_xml::Reader;

const MAX_NODES: usize = 20_000;
const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    /// Without its prefix.
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// The text of a direct child, when it has any.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim()).filter(|t| !t.is_empty())
    }

    /// The first element of this name, at any depth, this one included.
    pub fn find(&self, name: &str) -> Option<&Node> {
        if self.name.eq_ignore_ascii_case(name) {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(name))
    }
}

fn local(name: &[u8]) -> String {
    let s = String::from_utf8_lossy(name);
    s.rsplit(':').next().unwrap_or_default().to_string()
}

/// The five entities and numeric ones; anything else stays as it was written.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let known = rest.find(';').filter(|e| *e <= 10).and_then(|e| {
            let c = match &rest[1..e] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                n => {
                    let n = n.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, e + 1))
        });
        match known {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The document as a tree under a nameless root.
pub fn parse(text: &str) -> Node {
    let mut r = Reader::from_str(text);
    r.check_end_names(false).check_comments(false);
    let mut stack = vec![Node::default()];
    let mut nodes = 0;
    // Past the depth limit elements are counted, not kept, so that their
    // closing tags don't close something else.
    let mut buried = 0usize;
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                nodes += 1;
                if stack.len() >= MAX_DEPTH {
                    buried += 1;
                } else {
                    stack.push(element(&e));
                }
            }
            Ok(Event::Empty(e)) => {
                nodes += 1;
                let n = element(&e);
                if let Some(top) = stack.last_mut() {
                    top.children.push(n);
                }
            }
            Ok(Event::Text(t)) => add(&mut stack, &unescape(&String::from_utf8_lossy(&t))),
            Ok(Event::CData(t)) => add(&mut stack, &String::from_utf8_lossy(&t)),
            Ok(Event::End(e)) => {
                if buried > 0 {
                    buried -= 1;
                    continue;
                }
                // Close up to the element named; ignore a tag nobody opened.
                let name = local(e.name().as_ref());
                if let Some(at) = stack.iter().rposition(|n| n.name == name).filter(|at| *at > 0) {
                    while stack.len() > at {
                        close(&mut stack);
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        if nodes > MAX_NODES {
            break;
        }
    }
    while stack.len() > 1 {
        close(&mut stack);
    }
    stack.pop().unwrap_or_default()
}

fn add(stack: &mut [Node], text: &str) {
    if let Some(top) = stack.last_mut() {
        top.text.push_str(text);
    }
}

fn close(stack: &mut Vec<Node>) {
    if let Some(done) = stack.pop() {
        if let Some(top) = stack.last_mut() {
            top.children.push(done);
        }
    }
}

fn element(e: &quick_xml::events::BytesStart<'_>) -> Node {
    let attrs = e
        .attributes()
        .with_checks(false)
        .flatten()
        .map(|a| (local(a.key.as_ref()), unescape(&String::from_utf8_lossy(&a.value))))
        .collect();
    Node { name: local(e.name().as_ref()), attrs, ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_renderers_really_send() {
        // An undeclared prefix, a bare ampersand, an unclosed element.
        let n =
            parse("<a><song:id>7</song:id><t>Simon & Garfunkel &amp; more</t><b><c x='1'>z</a>");
        let a = n.child("a").unwrap();
        assert_eq!(a.value("id"), Some("7"));
        assert_eq!(a.value("t"), Some("Simon & Garfunkel & more"));
        assert_eq!(a.find("c").unwrap().attr("x"), Some("1"));
    }

    #[test]
    fn nothing_is_expanded_from_a_dtd() {
        let n = parse("<!DOCTYPE a [<!ENTITY x SYSTEM 'file:///etc/passwd'>]><a>&x;</a>");
        assert_eq!(n.value("a"), Some("&x;"));
    }

    #[test]
    fn depth_and_size_are_bounded() {
        let deep = "<a>".repeat(5000);
        let mut n = &parse(&deep);
        let mut d = 0;
        while let Some(c) = n.children.first() {
            n = c;
            d += 1;
        }
        assert!(d < MAX_DEPTH);
        assert!(parse(&"<a/>".repeat(100_000)).children.len() <= MAX_NODES + 1);
    }

    #[test]
    fn entities() {
        assert_eq!(unescape("&lt;a&gt; &#x41;&#66; &nbsp; & &"), "<a> AB &nbsp; & &");
    }
}
