//! Text of a .docx (résumés and vacancies often come as Word files): `word/document.xml` out of the
//! zip, paragraphs as lines, table cells split by tabs. No styles, images, headers or footnotes.

use std::io::Read as _;

use anyhow::{Context as _, Result, bail};

pub fn text(bytes: &[u8]) -> Result<String> {
    xml_text(&zip_entry(bytes, "word/document.xml")?)
}

fn u16_at(b: &[u8], i: usize) -> Result<usize> {
    Ok(u16::from_le_bytes(b.get(i..i + 2).context("truncated zip")?.try_into()?) as usize)
}

fn u32_at(b: &[u8], i: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(b.get(i..i + 4).context("truncated zip")?.try_into()?) as usize)
}

/// One file of a zip, found through the central directory (sizes in local headers may be zero).
fn zip_entry(b: &[u8], name: &str) -> Result<String> {
    const END: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    let end = b.windows(4).rposition(|w| w == END).context("not a .docx (no zip directory)")?;
    let (count, mut at) = (u16_at(b, end + 10)?, u32_at(b, end + 16)?);
    for _ in 0..count {
        if b.get(at..at + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            bail!("broken zip directory");
        }
        let (method, size) = (u16_at(b, at + 10)?, u32_at(b, at + 20)?);
        let (name_len, extra_len, comment_len) = (u16_at(b, at + 28)?, u16_at(b, at + 30)?, u16_at(b, at + 32)?);
        let local = u32_at(b, at + 42)?;
        let entry = b.get(at + 46..at + 46 + name_len).context("truncated zip")?;
        at += 46 + name_len + extra_len + comment_len;
        if entry != name.as_bytes() {
            continue;
        }
        let start = local + 30 + u16_at(b, local + 26)? + u16_at(b, local + 28)?;
        let data = b.get(start..start + size).context("truncated zip entry")?;
        let mut out = String::new();
        match method {
            0 => out = String::from_utf8(data.to_vec())?,
            8 => _ = flate2::read::DeflateDecoder::new(data).read_to_string(&mut out)?,
            m => bail!("unsupported zip compression {m}"),
        }
        return Ok(out);
    }
    bail!("not a .docx (no {name})")
}

/// Text runs (`<w:t>`) of WordprocessingML: a paragraph ends a line; a table row is one line with
/// its cells split by tabs.
fn xml_text(xml: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = xml;
    let mut cell = false;
    let trim = |out: &mut String| out.truncate(out.trim_end_matches([' ', '\t']).len());
    while let Some(open) = rest.find('<') {
        let close = rest[open..].find('>').context("broken document.xml")? + open;
        let tag = &rest[open + 1..close];
        let name = tag.split([' ', '/']).next().unwrap_or("");
        rest = &rest[close + 1..];
        match name {
            "w:t" if !tag.ends_with('/') => {
                let end = rest.find("</w:t>").context("broken document.xml")?;
                out.push_str(&unescape(&rest[..end]));
                rest = &rest[end..];
            }
            "w:tab" => out.push('\t'),
            "w:br" | "w:cr" => out.push('\n'),
            "w:tc" => cell = true,
            _ if tag == "/w:p" => out.push(if cell { ' ' } else { '\n' }),
            _ if tag == "/w:tc" => {
                cell = false;
                trim(&mut out);
                out.push('\t');
            }
            _ if tag == "/w:tr" => {
                trim(&mut out);
                out.push('\n');
            }
            _ => {}
        }
    }
    Ok(out.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string())
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find(';') else { break };
        let ent = &rest[i + 1..i + j];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .map_or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()), |h| u32::from_str_radix(h, 16).ok())
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[i..=i + j]),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    const DOC: &str = r#"<?xml version="1.0"?><w:document><w:body>
<w:p><w:r><w:t>Иван Петров</w:t></w:r></w:p>
<w:p><w:r><w:t xml:space="preserve">Go &amp; Rust, </w:t></w:r><w:r><w:t>5 лет</w:t></w:r><w:r><w:br/><w:t>&#1055;роекты</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>2020</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Acme</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
<w:p><w:r><w:t/></w:r></w:p></w:body></w:document>"#;

    /// A zip with `word/document.xml` (stored or deflated) after another entry; CRCs are left zero.
    fn docx(deflate: bool) -> Vec<u8> {
        let data = if deflate {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(DOC.as_bytes()).unwrap();
            e.finish().unwrap()
        } else {
            DOC.as_bytes().to_vec()
        };
        let mut zip = Vec::new();
        let mut dir = Vec::new();
        for (name, body, method) in [("[Content_Types].xml", b"<Types/>".to_vec(), 0u16), ("word/document.xml", data, if deflate { 8 } else { 0 })] {
            let offset = zip.len() as u32;
            let n = name.len() as u16;
            let size = body.len() as u32;
            zip.extend([0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0]);
            zip.extend(method.to_le_bytes());
            zip.extend([0; 8]); // time, date, crc
            zip.extend(size.to_le_bytes());
            zip.extend((DOC.len() as u32).to_le_bytes());
            zip.extend(n.to_le_bytes());
            zip.extend([0, 0]);
            zip.extend(name.as_bytes());
            zip.extend(&body);
            dir.extend([0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0]);
            dir.extend(method.to_le_bytes());
            dir.extend([0; 8]);
            dir.extend(size.to_le_bytes());
            dir.extend((DOC.len() as u32).to_le_bytes());
            dir.extend(n.to_le_bytes());
            dir.extend([0; 12]); // extra, comment, disk, attributes
            dir.extend(offset.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let at = zip.len() as u32;
        zip.extend(&dir);
        zip.extend([0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 2, 0, 2, 0]);
        zip.extend((dir.len() as u32).to_le_bytes());
        zip.extend(at.to_le_bytes());
        zip.extend([0, 0]);
        zip
    }

    #[test]
    fn paragraphs_runs_tables_and_entities() {
        for deflate in [false, true] {
            assert_eq!(text(&docx(deflate)).unwrap(), "Иван Петров\nGo & Rust, 5 лет\nПроекты\n2020\tAcme", "deflate {deflate}");
        }
    }

    #[test]
    fn not_a_docx_is_an_error() {
        assert!(text(b"%PDF-1.7 nothing here").is_err());
        assert!(text(&docx(false)[..40]).is_err());
    }
}
