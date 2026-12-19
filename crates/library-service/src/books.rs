use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use std::{io::{Cursor, Read}, path::{Path, PathBuf}};
use zip::ZipArchive;

pub const MAX_BOOK: u64 = 32 * 1024 * 1024;
pub const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
pub const MAX_TEXT: usize = 4_000_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Metadata {
    pub title: String,
    pub author: String,
    pub series: String,
    pub tags: Vec<String>,
    pub comments: String,
    pub rating: u8,
    pub description: String,
    pub genre: String,
    pub year: String,
}

pub struct Parsed { pub meta: Metadata, pub text: String, pub cover: Option<(String, Vec<u8>)> }
fn tag<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.is_element() && n.tag_name().name() == name)
}
fn all_text(node: Node<'_, '_>) -> String {
    node.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()).collect::<Vec<_>>().join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}
fn value(node: Node<'_, '_>, name: &str) -> String { tag(node, name).map(all_text).unwrap_or_default() }
fn xml_string(bytes: &[u8]) -> String {
    if let Some((enc, offset)) = encoding_rs::Encoding::for_bom(bytes) {
        return enc.decode(&bytes[offset..]).0.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) { return s.to_owned(); }
    encoding_rs::WINDOWS_1251.decode(bytes).0.into_owned()
}
fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) { Some("image/jpeg") }
    else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") { Some("image/png") }
    else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") { Some("image/gif") }
    else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") { Some("image/webp") }
    else { None }
}
fn cover(bytes: Vec<u8>) -> Option<(String, Vec<u8>)> {
    if bytes.len() > 8 * 1024 * 1024 { return None; }
    Some((image_type(&bytes)?.into(), bytes))
}
fn paragraphs(root: Node<'_, '_>) -> String {
    let mut out = String::new();
    for p in root.descendants().filter(|n| n.is_element() && matches!(n.tag_name().name(), "p" | "subtitle" | "h1" | "h2" | "h3" | "li")) {
        let text = all_text(p);
        if out.len() + text.len() + 2 > MAX_TEXT { break; }
        if !text.is_empty() { out.push_str(&text); out.push_str("\n\n"); }
    }
    out
}
fn fb2(bytes: &[u8]) -> Result<Parsed> {
    let xml = xml_string(bytes);
    let doc = Document::parse(&xml)?;
    let root = doc.root_element();
    ensure!(root.tag_name().name() == "FictionBook", "Not FB2");
    let info = tag(root, "description").and_then(|n| tag(n, "title-info")).context("FB2 has no title-info")?;
    let authors = info.children().filter(|n| n.is_element() && n.tag_name().name()=="author").map(|a| {
        ["first-name", "middle-name", "last-name", "nickname"].iter().map(|k| value(a,k)).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
    }).collect::<Vec<_>>().join(", ");
    let genre = info.children().filter(|n| n.is_element() && n.tag_name().name() == "genre").map(all_text).collect::<Vec<_>>().join(", ");
    let meta = Metadata { title: value(info,"book-title"), author: authors, genre,
        series: tag(info,"sequence").and_then(|n| n.attribute("name")).unwrap_or_default().into(),
        description: value(info,"annotation"), year: tag(root,"description").and_then(|n| tag(n,"publish-info")).map(|n| value(n,"year")).filter(|v| !v.is_empty()).unwrap_or_else(|| value(info,"date")),
        tags: value(info,"keywords").split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
        ..Default::default() };
    let cover_id = tag(info,"coverpage").and_then(|n| tag(n,"image")).and_then(|n| n.attributes().find(|a| a.name()=="href")).map(|a| a.value().trim_start_matches('#'));
    let image = cover_id.and_then(|id| root.children().find(|n| n.is_element() && n.tag_name().name()=="binary" && n.attribute("id")==Some(id)))
        .and_then(|n| STANDARD.decode(all_text(n).split_whitespace().collect::<String>()).ok()).and_then(cover);
    let mut text = String::new();
    for body in root.children().filter(|n| n.is_element() && n.tag_name().name()=="body") {
        let part = paragraphs(body); if text.len()+part.len() > MAX_TEXT { break; } text.push_str(&part);
    }
    Ok(Parsed { meta, text, cover: image })
}
fn read_zip(zip: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    let mut entry = zip.by_name(name)?;
    ensure!(entry.size() <= MAX_BOOK, "EPUB entry too large");
    let mut buffer = Vec::new(); entry.by_ref().take(MAX_BOOK+1).read_to_end(&mut buffer)?;
    ensure!(buffer.len() as u64 <= MAX_BOOK, "EPUB entry too large"); Ok(buffer)
}
fn resolve(opf: &str, href: &str) -> Option<String> {
    let href = href.split('#').next()?;
    if href.contains(':') || href.starts_with('/') || href.contains('\\') { return None; }
    let mut parts: Vec<&str> = opf.split('/').collect();
    parts.pop();
    for part in href.split('/') {
        match part { "" | "." => {}, ".." => { parts.pop()?; }, p => parts.push(p) }
    }
    Some(parts.join("/"))
}
fn epub(bytes: &[u8]) -> Result<Parsed> {
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    ensure!(zip.len() <= 10000, "Too many EPUB entries");
    let container = xml_string(&read_zip(&mut zip,"META-INF/container.xml")?);
    let doc = Document::parse(&container)?;
    let opf = doc.descendants().find(|n| n.is_element() && n.tag_name().name()=="rootfile").and_then(|n| n.attribute("full-path")).context("Missing OPF")?;
    let xml = xml_string(&read_zip(&mut zip,opf)?);
    let package = Document::parse(&xml)?;
    let root = package.root_element();
    let md = tag(root,"metadata").context("Missing EPUB metadata")?;
    let subjects = md.children().filter(|n| n.is_element() && n.tag_name().name()=="subject").map(all_text).collect::<Vec<_>>();
    let authors = md.children().filter(|n| n.is_element() && n.tag_name().name()=="creator").map(all_text).collect::<Vec<_>>().join(", ");
    let series = md.children().find(|n| n.attribute("name")==Some("calibre:series")).and_then(|n| n.attribute("content"))
      .map(str::to_owned).or_else(|| md.children().find(|n| n.attribute("property")==Some("belongs-to-collection")).map(all_text)).unwrap_or_default();
    let meta = Metadata { title: value(md,"title"), author: authors, series, description:value(md,"description"),
        genre: subjects.join(", "), tags: subjects, year: value(md,"date"), ..Default::default() };
    let manifest = tag(root,"manifest").context("Missing manifest")?;
    let cover_id = md.children().find(|n| n.attribute("name")==Some("cover")).and_then(|n| n.attribute("content"));
    let image = manifest.children().find(|n| n.is_element() && (n.attribute("properties").is_some_and(|v| v.split_whitespace().any(|p| p=="cover-image")) || (cover_id.is_some() && n.attribute("id")==cover_id)))
        .and_then(|n| n.attribute("href")).and_then(|h| resolve(opf,h)).and_then(|p| read_zip(&mut zip,&p).ok()).and_then(cover);
    let spine = tag(root,"spine").context("Missing spine")?;
    let mut text = String::new();
    let mut expanded = 0usize;
    for item in spine.children().filter(|n| n.is_element() && n.attribute("idref").is_some()).take(2000) {
        let id = item.attribute("idref");
        if let Some(path) = manifest.children().find(|n| n.is_element() && n.attribute("id")==id).and_then(|n| n.attribute("href")).and_then(|h| resolve(opf,h)) {
            let data = read_zip(&mut zip,&path)?;
            expanded += data.len(); if expanded > MAX_ARCHIVE as usize { break; }
            let chapter = xml_string(&data);
            if let Ok(doc) = Document::parse(&chapter) {
                let part = paragraphs(doc.root_element()); if text.len()+part.len() > MAX_TEXT { break; } text.push_str(&part);
            }
        }
    }
    Ok(Parsed { meta, text, cover: image })
}
pub fn parse(ext: &str, bytes: &[u8]) -> Result<Parsed> {
    ensure!(bytes.len() as u64 <= MAX_BOOK, "Book exceeds size limit");
    match ext { "fb2" => fb2(bytes), "epub" => epub(bytes), _ => bail!("Unsupported format") }
}
pub fn extension(path: &Path) -> String { path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase() }
pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new(); std::fs::File::open(path)?.take(limit+1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "File too large"); Ok(data)
}
pub fn archive_files(path: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let data = read_bounded(path,MAX_ARCHIVE)?;
    let mut zip = ZipArchive::new(Cursor::new(data.as_slice()))?;
    ensure!(zip.len() <= 10000,"Too many ZIP entries");
    let mut result = Vec::new(); let mut total = 0u64;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i)?;
        let Some(name) = file.enclosed_name() else { continue; };
        if !file.is_file() || !matches!(extension(&name).as_str(),"fb2"|"epub") { continue; }
        ensure!(file.size() <= MAX_BOOK && total.saturating_add(file.size()) <= MAX_ARCHIVE,"ZIP extraction limit");
        let mut bytes = Vec::new(); file.by_ref().take(MAX_BOOK+1).read_to_end(&mut bytes)?;
        total += bytes.len() as u64;
        ensure!(bytes.len() as u64 <= MAX_BOOK && total <= MAX_ARCHIVE,"ZIP extraction limit");
        result.push((name,bytes));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn fb2_metadata() -> Result<()> {
        let p = parse("fb2", br#"<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0"><description><title-info><author><first-name>Jane</first-name><last-name>Doe</last-name></author><book-title>Test</book-title><genre>sf</genre></title-info></description><body><section><p>Hello world</p></section></body></FictionBook>"#)?;
        assert_eq!(p.meta.title,"Test"); assert_eq!(p.meta.author,"Jane Doe"); assert!(p.text.contains("Hello world")); Ok(())
    }
}
