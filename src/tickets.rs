//! A ticket's scan or PDF: what is accepted, and what is taken out of it.
//!
//! The bytes decide the type, never the name or the header. A photo of a
//! ticket carries where and when it was taken, so that goes before it is
//! stored; the picture itself is not touched.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Png,
    Webp,
    Pdf,
}

impl Kind {
    pub fn of(b: &[u8]) -> Option<Self> {
        if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Kind::Jpeg)
        } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Kind::Png)
        } else if b.len() > 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
            Some(Kind::Webp)
        } else if b.starts_with(b"%PDF-") {
            Some(Kind::Pdf)
        } else {
            None
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Kind::Jpeg => "jpg",
            Kind::Png => "png",
            Kind::Webp => "webp",
            Kind::Pdf => "pdf",
        }
    }

    pub fn mime(self) -> &'static str {
        match self {
            Kind::Jpeg => "image/jpeg",
            Kind::Png => "image/png",
            Kind::Webp => "image/webp",
            Kind::Pdf => "application/pdf",
        }
    }

    pub fn from_ext(ext: &str) -> Option<Self> {
        [Kind::Jpeg, Kind::Png, Kind::Webp, Kind::Pdf].into_iter().find(|k| k.ext() == ext)
    }
}

/// The file without what it says about its making. `None` when its parts don't
/// add up: a picture that can't be walked can't be said to be clean.
pub fn cleaned(kind: Kind, b: &[u8]) -> Option<Vec<u8>> {
    match kind {
        Kind::Pdf => Some(b.to_vec()),
        Kind::Jpeg => jpeg(b),
        Kind::Png => png(b),
        Kind::Webp => webp(b),
    }
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Whether the picture is stored on its side, which only Exif says: kept, or
/// a phone's photo would turn when its location goes.
fn orientation(exif: &[u8]) -> Option<u16> {
    let t = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let big = match t.get(..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |i: usize| -> Option<u16> {
        let v = t.get(i..i.checked_add(2)?)?.try_into().ok()?;
        Some(if big { u16::from_be_bytes(v) } else { u16::from_le_bytes(v) })
    };
    let raw = t.get(4..8)?.try_into().ok()?;
    let ifd = if big { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) } as usize;
    (0..u16_at(ifd)? as usize)
        .map(|n| ifd + 2 + n * 12)
        .find(|&e| u16_at(e) == Some(0x0112))
        .and_then(|e| u16_at(e + 8))
        .filter(|o| (2..=8).contains(o))
}

/// An Exif block with a rotation in it and nothing else.
fn rotation_only(o: u16) -> Vec<u8> {
    let mut e = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
    e.extend(o.to_be_bytes());
    e.extend([0; 6]);
    e
}

fn jpeg(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0xFF, 0xD8];
    let mut i = 2;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        let marker = *b.get(i + 1)?;
        if marker == 0xFF {
            i += 1; // padding
            continue;
        }
        // Anything after the end is not the picture.
        if marker == 0xD9 {
            out.extend([0xFF, 0xD9]);
            return Some(out);
        }
        let len = u16::from_be_bytes(b.get(i + 2..i + 4)?.try_into().ok()?) as usize;
        let end = i + 2 + len;
        let part = b.get(i..end)?;
        match marker {
            // A scan: its header, then the picture up to the next marker. A
            // progressive file has several.
            0xDA => {
                let data = b.get(end..)?;
                let stop = data
                    .windows(2)
                    .position(|w| w[0] == 0xFF && !matches!(w[1], 0 | 0xD0..=0xD7))?;
                out.extend_from_slice(part);
                out.extend_from_slice(&data[..stop]);
                i = end + stop;
                continue;
            }
            0xE1 => {
                if let Some(o) = part.get(4..).and_then(orientation) {
                    let e = rotation_only(o);
                    out.extend([0xFF, 0xE1]);
                    out.extend((e.len() as u16 + 2).to_be_bytes());
                    out.extend(e);
                }
            }
            // Colour: JFIF, an ICC profile, Adobe's transform.
            0xE0 | 0xE2 | 0xEE => out.extend_from_slice(part),
            0xE3..=0xEF | 0xFE => {}
            _ => out.extend_from_slice(part),
        }
        i = end;
    }
}

fn png(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..8)?.to_vec();
    let mut i = 8usize;
    loop {
        let end = i.checked_add(be32(b, i)?)?.checked_add(12)?;
        let chunk = b.get(i..end)?;
        let name = &chunk[4..8];
        if !matches!(name, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME") {
            out.extend_from_slice(chunk);
        }
        if name == b"IEND" {
            return Some(out);
        }
        i = end;
    }
}

fn webp(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = b.get(..12)?.to_vec();
    let mut i = 12usize;
    while i < b.len() {
        let size = u32::from_le_bytes(b.get(i + 4..i + 8)?.try_into().ok()?) as usize;
        let end = i.checked_add(8)?.checked_add(size)?.checked_add(size & 1)?;
        let chunk = b.get(i..end)?;
        match &chunk[..4] {
            b"EXIF" | b"XMP " => {}
            b"VP8X" => {
                let from = out.len();
                out.extend_from_slice(chunk);
                // The header says which of the two follow; now neither does.
                *out.get_mut(from + 8)? &= !0x0C;
            }
            _ => out.extend_from_slice(chunk),
        }
        i = end;
    }
    let size = u32::try_from(out.len() - 8).ok()?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exif(o: u8) -> Vec<u8> {
        let mut e = b"Exif\0\0II\x2a\0\x08\0\0\0\x02\0".to_vec();
        e.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, o, 0, 0, 0]);
        e.extend([0x25, 0x88, 4, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        e.extend(b"GPS 49.48 8.46");
        e
    }

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, marker];
        s.extend((body.len() as u16 + 2).to_be_bytes());
        s.extend(body);
        s
    }

    fn has(b: &[u8], what: &[u8]) -> bool {
        b.windows(what.len()).any(|w| w == what)
    }

    #[test]
    fn a_photo_loses_its_place_and_keeps_its_rotation() {
        let mut j = vec![0xFF, 0xD8];
        j.extend(segment(0xE0, b"JFIF\0"));
        j.extend(segment(0xE1, &exif(6)));
        j.extend(segment(0xFE, b"a comment"));
        j.extend(segment(0xDB, b"table"));
        j.extend(segment(0xDA, b"scan"));
        j.extend(b"first\xFF\0\xFF\xD0");
        j.extend(segment(0xC4, b"between \xFF\xD9 scans"));
        j.extend(segment(0xDA, b"scan"));
        j.extend(b"picture\xFF\xD9trailing GPS");
        assert_eq!(Kind::of(&j), Some(Kind::Jpeg));
        let c = cleaned(Kind::Jpeg, &j).unwrap();
        assert!(!has(&c, b"GPS") && !has(&c, b"comment"));
        assert!(has(&c, b"JFIF") && has(&c, b"picture") && c.ends_with(&[0xFF, 0xD9]));
        let at = c.windows(4).position(|w| w == b"Exif").unwrap();
        assert_eq!(orientation(&c[at..]), Some(6));
        // Cut short anywhere, it is refused rather than half read.
        let whole = j.len() - b"trailing GPS".len();
        assert!((0..whole - 1).all(|n| cleaned(Kind::Jpeg, &j[..n]).is_none()));
    }

    #[test]
    fn a_png_and_a_webp_lose_theirs() {
        let chunk = |n: &[u8], d: &[u8]| {
            let mut c = (d.len() as u32).to_be_bytes().to_vec();
            c.extend(n);
            c.extend(d);
            c.extend([0; 4]);
            c
        };
        let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
        for (n, d) in [
            (b"IHDR", &b"h"[..]),
            (b"eXIf", b"GPS"),
            (b"tEXt", b"GPS"),
            (b"IDAT", b"px"),
            (b"IEND", b""),
        ] {
            p.extend(chunk(n, d));
        }
        let c = cleaned(Kind::of(&p).unwrap(), &p).unwrap();
        assert!(!has(&c, b"GPS") && has(&c, b"IDATpx") && has(&c, b"IEND"));

        let part = |n: &[u8], d: &[u8]| {
            let mut c = n.to_vec();
            c.extend((d.len() as u32).to_le_bytes());
            c.extend(d);
            c.extend(vec![0; d.len() & 1]);
            c
        };
        let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
        w.extend(part(b"VP8X", &[0x0C, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        w.extend(part(b"VP8 ", b"px"));
        w.extend(part(b"EXIF", b"GPS"));
        let c = cleaned(Kind::of(&w).unwrap(), &w).unwrap();
        assert!(!has(&c, b"GPS") && has(&c, b"px"));
        assert_eq!(c[20], 0, "the header no longer promises Exif");
        assert_eq!(u32::from_le_bytes(c[4..8].try_into().unwrap()) as usize, c.len() - 8);
    }

    #[test]
    fn only_a_picture_or_a_pdf_is_a_ticket() {
        assert_eq!(Kind::of(b"%PDF-1.7"), Some(Kind::Pdf));
        for bad in [&b"<svg onload=x>"[..], b"<html>", b"GIF89a", b"", b"RIFF"] {
            assert_eq!(Kind::of(bad), None);
        }
    }
}
