//! An EPUB's cover image, for its thumbnail. An EPUB is a zip: its
//! `META-INF/container.xml` names the package (OPF) file, whose manifest marks
//! the cover (EPUB 3 `properties="cover-image"`, or EPUB 2's
//! `<meta name="cover" content="id">`). Only what that needs is read: the zip's
//! central directory and three entries.

use std::io::{Read, Seek, SeekFrom};

/// Entries bigger than this (inflated) aren't read.
const MAX_ENTRY: usize = 32 << 20;

/// The cover image's bytes and media type ("image/jpeg"), if the book (a
/// file, or its bytes in a `Cursor`) names one.
pub fn cover(book: impl Read + Seek) -> Option<(Vec<u8>, String)> {
    let mut zip = Zip::open(book)?;
    let container = String::from_utf8(zip.read("META-INF/container.xml")?).ok()?;
    let opf_path = tags(&container, "rootfile").into_iter().find_map(|t| attr(t, "full-path"))?;
    let opf = String::from_utf8(zip.read(&opf_path)?).ok()?;
    let items: Vec<&str> = tags(&opf, "item");
    let image = |t: &str| attr(t, "media-type").is_some_and(|m| m.starts_with("image/"));
    let by_property =
        items.iter().copied().find(|t| attr(t, "properties").is_some_and(|p| p.split_whitespace().any(|p| p == "cover-image")));
    let by_meta = || {
        let id = tags(&opf, "meta").into_iter().find(|t| attr(t, "name").as_deref() == Some("cover")).and_then(|t| attr(t, "content"))?;
        items.iter().copied().find(|t| attr(t, "id").as_deref() == Some(id.as_str()))
    };
    // Last resort: an image whose id or file name says cover.
    let by_name = || {
        items.iter().copied().filter(|t| image(t)).find(|t| {
            let named = |a: &str| attr(t, a).is_some_and(|v| v.to_ascii_lowercase().contains("cover"));
            named("id") || named("href")
        })
    };
    let item = by_property.or_else(by_meta).filter(|t| image(t)).or_else(by_name)?;
    let href = percent_decode(&attr(item, "href")?);
    let dir = opf_path.rsplit_once('/').map_or("", |(d, _)| d);
    let full = if dir.is_empty() { href } else { format!("{dir}/{href}") };
    Some((zip.read(&normalize(&full))?, attr(item, "media-type")?))
}

/// The start tags named `name` (with or without a namespace prefix), each as
/// the text between `<` and `>`.
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        let tag_name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        if tag_name.rsplit(':').next() == Some(name) {
            out.push(tag);
        }
        rest = &rest[end + 1..];
    }
    out
}

/// An attribute's value (quoted either way; the name may have a prefix).
fn attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].trim_end().rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
        let after = rest[eq + 1..].trim_start();
        let quote = after.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let close = after[1..].find(quote)?;
        if key.rsplit(':').next() == Some(name) {
            return Some(unescape(&after[1..1 + close]));
        }
        rest = &after[close + 2..];
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolve `.` and `..` in a `/`-separated path.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

/// Just enough of a zip reader: the central directory, then stored or
/// deflated entries by name.
struct Zip<R> {
    file: R,
    /// (name, method, compressed size, size, local header offset).
    entries: Vec<(String, u16, u32, u32, u32)>,
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl<R: Read + Seek> Zip<R> {
    fn open(mut file: R) -> Option<Self> {
        let len = file.seek(SeekFrom::End(0)).ok()?;
        // The end record is 22 bytes plus a comment of up to 64 KiB.
        let tail_len = len.min(22 + 0xffff);
        file.seek(SeekFrom::Start(len - tail_len)).ok()?;
        let mut tail = vec![0; tail_len as usize];
        file.read_exact(&mut tail).ok()?;
        let end = (0..tail.len().checked_sub(21)?).rev().find(|&i| u32_at(&tail, i) == 0x0605_4b50)?;
        let (count, dir_size, dir_offset) = (u16_at(&tail, end + 10), u32_at(&tail, end + 12), u32_at(&tail, end + 16));
        file.seek(SeekFrom::Start(dir_offset as u64)).ok()?;
        let mut dir = vec![0; dir_size as usize];
        file.read_exact(&mut dir).ok()?;
        let mut entries = Vec::with_capacity(count as usize);
        let mut i = 0;
        while i + 46 <= dir.len() && u32_at(&dir, i) == 0x0201_4b50 {
            let (name_len, extra, comment) = (u16_at(&dir, i + 28) as usize, u16_at(&dir, i + 30) as usize, u16_at(&dir, i + 32) as usize);
            let name = String::from_utf8_lossy(dir.get(i + 46..i + 46 + name_len)?).into_owned();
            entries.push((name, u16_at(&dir, i + 10), u32_at(&dir, i + 20), u32_at(&dir, i + 24), u32_at(&dir, i + 42)));
            i += 46 + name_len + extra + comment;
        }
        Some(Zip { file, entries })
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        let &(_, method, packed, size, offset) = self.entries.iter().find(|e| e.0 == name)?;
        if size as usize > MAX_ENTRY {
            return None;
        }
        let mut header = [0; 30];
        self.file.seek(SeekFrom::Start(offset as u64)).ok()?;
        self.file.read_exact(&mut header).ok()?;
        if u32_at(&header, 0) != 0x0403_4b50 {
            return None;
        }
        let skip = u16_at(&header, 26) as i64 + u16_at(&header, 28) as i64;
        self.file.seek(SeekFrom::Current(skip)).ok()?;
        let mut data = vec![0; packed as usize];
        self.file.read_exact(&mut data).ok()?;
        match method {
            0 => Some(data),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(&data, MAX_ENTRY).ok(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::path::Path;

    #[test]
    fn finds_the_cover_through_the_meta_tag() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/sample.epub");
        let (bytes, media) = cover(File::open(&path).unwrap()).expect("a cover");
        assert_eq!(media, "image/png");
        assert_eq!(&bytes[1..4], b"PNG", "inflated, from the %20-encoded path");
    }

    #[test]
    fn parses_tags_and_attributes() {
        let opf = r#"<opf:item id='a' href="x/y.jpg" media-type="image/jpeg" properties="nav cover-image"/><item id="b"/>"#;
        let items = tags(opf, "item");
        assert_eq!(items.len(), 2);
        assert_eq!(attr(items[0], "href").as_deref(), Some("x/y.jpg"));
        assert_eq!(attr(items[0], "id").as_deref(), Some("a"));
        assert_eq!(attr(items[1], "href"), None);
        assert_eq!(normalize("OEBPS/text/../images/./c.jpg"), "OEBPS/images/c.jpg");
        assert_eq!(percent_decode("a%20b%zz"), "a b%zz");
    }

    #[test]
    fn not_a_zip_has_no_cover() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/sample.pdf");
        assert!(cover(File::open(&path).unwrap()).is_none());
        assert!(cover(std::io::Cursor::new(b"nothing")).is_none());
    }
}
