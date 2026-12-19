use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use std::{io::{Cursor, Read}, path::Path};
use zip::ZipArchive;
#[path="fb2_repair.rs"] mod repair;

pub const MAX_BOOK: u64 = 64 * 1024 * 1024;
pub const MAX_ARCHIVE: u64 = 256 * 1024 * 1024;
pub const MAX_TEXT: usize = 64 * 1024 * 1024;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter { pub title: String, pub offset: usize }
pub struct Illustration { pub offset: usize, pub alt: String, pub mime: String, pub bytes: Vec<u8> }
pub struct Parsed { pub meta: Metadata, pub text: String, pub cover: Option<(String, Vec<u8>)>, pub chapters: Vec<Chapter>, pub illustrations: Vec<Illustration>, pub recovered:bool }
const MAX_ILLUSTRATION:usize=4*1024*1024;
const MAX_ILLUSTRATIONS:usize=24*1024*1024;
fn push_illustration(images:&mut Vec<Illustration>,offset:usize,alt:&str,bytes:Vec<u8>){
    if images.len()>=100 || bytes.len()>MAX_ILLUSTRATION || images.iter().map(|i|i.bytes.len()).sum::<usize>()+bytes.len()>MAX_ILLUSTRATIONS{return;}
    if let Some(mime)=image_type(&bytes){images.push(Illustration{offset,alt:alt.chars().take(200).collect(),mime:mime.into(),bytes});}
}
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
    // XML encodings declared in the ASCII-compatible prolog take precedence.
    let start=bytes.iter().position(|b|!b.is_ascii_whitespace()).unwrap_or(0);
    if bytes[start..].starts_with(b"<?xml") {
        if let Some(end) = bytes[start..].windows(2).take(512).position(|w| w == b"?>") {
            let declaration = String::from_utf8_lossy(&bytes[start..start+end]);
            if let Some((_, rest)) = declaration.split_once("encoding") {
                if let Some((_, value)) = rest.split_once('=') {
                    let value = value.trim_start();
                    if let Some(quote) = value.chars().next().filter(|c| matches!(*c, '\'' | '"')) {
                        if let Some((label, _)) = value[1..].split_once(quote) {
                            if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) { return enc.decode(bytes).0.into_owned(); }
                        }
                    }
                }
            }
        }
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
pub fn thumbnail(bytes:&[u8])->Result<Vec<u8>>{
    let mut reader=image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits=image::Limits::default();limits.max_image_width=Some(4096);limits.max_image_height=Some(4096);limits.max_alloc=Some(64*1024*1024);reader.limits(limits);
    let img=reader.decode()?.thumbnail(192,288).to_rgb8();
    let mut out=Vec::new();image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out,78).encode_image(&img)?;Ok(out)
}
fn is_paragraph(n: Node<'_, '_>) -> bool {
    n.is_element() && matches!(n.tag_name().name(), "p" | "subtitle" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "v" | "blockquote" | "pre")
}
fn paragraphs<'a,'i>(root: Node<'a,'i>, out: &mut String, chapters: &mut Vec<Chapter>, mut image:impl FnMut(Node<'a,'i>,usize)) -> Result<()> {
    for p in root.descendants().filter(|n| is_paragraph(*n) || n.is_element() && matches!(n.tag_name().name(),"img"|"image")) {
        if matches!(p.tag_name().name(),"img"|"image"){image(p,out.len());continue;}
        // A list item or quotation can itself contain paragraphs; do not duplicate nested text.
        if p.descendants().skip(1).any(is_paragraph) { continue; }
        let raw: String = p.descendants().filter(|n| n.is_text()).filter_map(|n| n.text()).collect();
        let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        ensure!(out.len() + text.len() + 2 <= MAX_TEXT,"Extracted book text exceeds size limit");
        if text.is_empty() { continue; }
        let heading = matches!(p.tag_name().name(), "h1"|"h2"|"h3"|"h4"|"h5"|"h6"|"subtitle") || p.parent().is_some_and(|n|n.is_element()&&n.tag_name().name()=="title");
        if heading && chapters.len()<2000 { chapters.push(Chapter{title:text.chars().take(180).collect(),offset:out.len()}); }
        out.push_str(&text); out.push_str("\n\n");
    }
    Ok(())
}
fn fb2(bytes: &[u8]) -> Result<Parsed> {
    let xml = xml_string(bytes);
    let repaired;let recovered;
    let doc=match Document::parse(&xml){Ok(doc)=>{recovered=false;doc},Err(original)=>{repaired=repair::recover(&xml).with_context(||format!("Invalid FB2: {original}"))?;recovered=true;Document::parse(&repaired).with_context(||format!("FB2 recovery failed; original error: {original}"))?}};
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
    let mut text = String::new(); let mut chapters = Vec::new();let mut illustrations=Vec::new();let mut image_attempts=0;
    for body in root.children().filter(|n| n.is_element() && n.tag_name().name()=="body") {
        paragraphs(body,&mut text,&mut chapters,|node,offset|{
            if image_attempts>=100{return;}image_attempts+=1;
            let Some(id)=node.attributes().find(|a|a.name()=="href").map(|a|a.value().trim_start_matches('#')) else{return;};
            if let Some(binary)=root.children().find(|n|n.is_element()&&n.tag_name().name()=="binary"&&n.attribute("id")==Some(id)){
                let limit=MAX_ILLUSTRATION.div_ceil(3)*4;
                let encoded:String=binary.descendants().filter(|n|n.is_text()).filter_map(|n|n.text()).flat_map(str::chars).filter(|c|!c.is_whitespace()).take(limit+1).collect();
                if encoded.len()<=limit {if let Ok(bytes)=STANDARD.decode(encoded){push_illustration(&mut illustrations,offset,node.attribute("alt").unwrap_or(""),bytes);}}
            }
        })?;
    }
    ensure!(!text.trim().is_empty()||!illustrations.is_empty(),"FB2 has no readable content");
    Ok(Parsed { meta, text, cover: image, chapters, illustrations, recovered })
}
fn read_zip(zip: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    read_zip_limit(zip,name,MAX_BOOK)
}
fn read_zip_limit(zip: &mut ZipArchive<Cursor<&[u8]>>, name: &str, limit:u64) -> Result<Vec<u8>> {
    let mut entry = zip.by_name(name)?;
    ensure!(entry.size() <= limit, "EPUB entry too large");
    let mut buffer = Vec::new(); entry.by_ref().take(limit+1).read_to_end(&mut buffer)?;
    ensure!(buffer.len() as u64 <= limit, "EPUB entry too large"); Ok(buffer)
}
fn resolve(opf: &str, href: &str) -> Option<String> {
    let href = href.split('#').next()?.split('?').next()?;
    let mut decoded=Vec::with_capacity(href.len());let mut bytes=href.as_bytes().iter().copied();
    while let Some(b)=bytes.next(){if b==b'%' {let high=char::from(bytes.next()?).to_digit(16)?;let low=char::from(bytes.next()?).to_digit(16)?;decoded.push((high*16+low) as u8);}else{decoded.push(b);}}
    let href=std::str::from_utf8(&decoded).ok()?;
    if href.contains(':') || href.starts_with('/') || href.contains('\\') { return None; }
    let mut parts: Vec<&str> = opf.split('/').collect();
    parts.pop();
    for part in href.split('/') {
        match part { "" | "." => {}, ".." => { parts.pop()?; }, p => parts.push(p) }
    }
    Some(parts.join("/"))
}
fn xhtml_string(bytes:&[u8])->String {
    let mut chapter=xml_string(bytes);
    // EPUB XHTML often has a simple DOCTYPE. Never enable DTD or external entity resolution.
    if let Some(start)=chapter.find("<!DOCTYPE") {
        if let Some(end)=chapter[start..].find('>') {
            let end=start+end;
            if !chapter[start..end].contains('['){chapter.replace_range(start..=end,"");}
        }
    }
    for (name,value) in [("&nbsp;","&#160;"),("&mdash;","&#8212;"),("&ndash;","&#8211;"),("&hellip;","&#8230;"),("&laquo;","&#171;"),("&raquo;","&#187;")] {
        if chapter.contains(name){chapter=chapter.replace(name,value);}
    }
    chapter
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
    let mut text = String::new(); let mut chapters = Vec::new();let mut illustrations=Vec::new();let mut image_attempts=0;
    let mut expanded = 0usize;
    for item in spine.children().filter(|n| n.is_element() && n.attribute("idref").is_some()).take(2000) {
        let id = item.attribute("idref");
        if let Some(path) = manifest.children().find(|n| n.is_element() && n.attribute("id")==id).and_then(|n| n.attribute("href")).and_then(|h| resolve(opf,h)) {
            let data = read_zip(&mut zip,&path)?;
            expanded += data.len(); ensure!(expanded <= MAX_ARCHIVE as usize,"EPUB expanded text exceeds size limit");
            let chapter = xhtml_string(&data);
            let doc = Document::parse(&chapter).with_context(||format!("Invalid EPUB chapter: {path}"))?;
            let body = doc.descendants().find(|n|n.is_element() && n.tag_name().name()=="body").unwrap_or_else(||doc.root_element());
            let start=text.len(); let before=chapters.len();
            paragraphs(body,&mut text,&mut chapters,|node,offset|{
                if image_attempts>=100{return;}image_attempts+=1;
                if let Some(image_path)=node.attribute("src").and_then(|src|resolve(&path,src)){
                    if let Ok(bytes)=read_zip_limit(&mut zip,&image_path,MAX_ILLUSTRATION as u64){push_illustration(&mut illustrations,offset,node.attribute("alt").unwrap_or(""),bytes);}
                }
            })?;
            if text.len()>start && chapters.len()==before && chapters.len()<2000 { chapters.push(Chapter{title:format!("Раздел {}",before+1),offset:start}); }
        }
    }
    ensure!(!text.trim().is_empty()||!illustrations.is_empty(), "EPUB has no readable content");
    Ok(Parsed { meta, text, cover: image, chapters, illustrations, recovered:false })
}
pub fn parse(ext: &str, bytes: &[u8]) -> Result<Parsed> {
    ensure!(bytes.len() as u64 <= MAX_BOOK, "Book exceeds size limit");
    match ext { "fb2" => fb2(bytes), "epub" => epub(bytes), _ => bail!("Unsupported format") }
}
pub fn extension(path: &Path) -> String { path.extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase() }
pub fn detect_format(path:&Path)->Result<String>{
    let ext=extension(path);if ext!="fb2"{return Ok(ext);}
    let mut file=std::fs::File::open(path)?;let mut magic=[0u8;4];let n=file.read(&mut magic)?;
    if n==4&&matches!(&magic,b"PK\x03\x04"|b"PK\x05\x06"|b"PK\x07\x08") {
        use std::io::Seek;file.rewind()?;let mut zip=ZipArchive::new(file)?;
        let is_epub=zip.by_name("META-INF/container.xml").is_ok();return Ok(if is_epub{"epub".into()}else{"zip".into()});
    }
    Ok(ext)
}
pub fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new(); std::fs::File::open(path)?.take(limit+1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "File too large"); Ok(data)
}
pub fn archive_files(path: &Path, mut should_continue:impl FnMut()->bool, mut visit:impl FnMut(&Path,Result<Vec<u8>>)) -> Result<()> {
    let data = std::fs::File::open(path)?;
    ensure!(data.metadata()?.len() <= MAX_ARCHIVE,"ZIP file too large");
    let mut zip = ZipArchive::new(data)?;
    ensure!(zip.len() <= 10000,"Too many ZIP entries");
    let mut total = 0u64;
    for i in 0..zip.len() {
        if !should_continue(){break;}
        let mut file = match zip.by_index(i){Ok(f)=>f,Err(e)=>{let name=std::path::PathBuf::from(format!("entry-{i}"));let error=if e.to_string().to_lowercase().contains("password"){anyhow::anyhow!("ZIP encrypted: extract with the archive password, then import the books")}else{e.into()};visit(&name,Err(error));continue;}};
        let Some(name) = file.enclosed_name() else { continue; };
        if !file.is_file() || !matches!(extension(&name).as_str(),"fb2"|"epub") { continue; }
        if file.size()>MAX_BOOK{visit(&name,Err(anyhow::anyhow!("Book exceeds 64 MiB limit")));continue;}
        ensure!(total.saturating_add(file.size()) <= MAX_ARCHIVE,"ZIP extraction limit");
        let mut bytes = Vec::new();
        if let Err(e)=file.by_ref().take(MAX_BOOK+1).read_to_end(&mut bytes){total=total.saturating_add(bytes.len() as u64);visit(&name,Err(e.into()));continue;}
        total += bytes.len() as u64;
        ensure!(bytes.len() as u64 <= MAX_BOOK && total <= MAX_ARCHIVE,"ZIP extraction limit");
        visit(&name,Ok(bytes));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn miniature_jpeg() -> Result<()> {
        let img=image::RgbImage::from_pixel(400,600,image::Rgb([80,100,120]));
        let mut jpg=Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpg).encode_image(&img)?;
        let thumb=thumbnail(&jpg)?;
        let decoded=image::load_from_memory(&thumb)?;
        assert_eq!((decoded.width(),decoded.height()),(192,288));Ok(())
    }
    #[test] fn fb2_metadata() -> Result<()> {
        let p = parse("fb2", br#"<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0"><description><title-info><author><first-name>Jane</first-name><last-name>Doe</last-name></author><book-title>Test</book-title><genre>sf</genre></title-info></description><body><section><p>Hello world</p></section></body></FictionBook>"#)?;
        assert_eq!(p.meta.title,"Test"); assert_eq!(p.meta.author,"Jane Doe"); assert!(p.text.contains("Hello world")); Ok(())
    }
    #[test] fn chapters_and_images() -> Result<()> {
        let p=parse("fb2",br##"<FictionBook xmlns:l="http://www.w3.org/1999/xlink"><description><title-info><book-title>Test</book-title></title-info></description><body><section><title><p>Chapter one</p></title><p>Hello <emphasis>world</emphasis>!</p><image l:href="#pic"/><title><p>Chapter two</p></title><p>Next</p></section></body><binary id="pic">iVBORw0KGgo=</binary></FictionBook>"##)?;
        assert_eq!(p.chapters.len(),2);assert_eq!(p.chapters[0].offset,0);assert!(p.text.contains("Hello world!"));assert!(p.text[p.chapters[1].offset..].starts_with("Chapter two"));assert_eq!(p.illustrations.len(),1);assert_eq!(p.illustrations[0].mime,"image/png"); Ok(())
    }
    #[test] fn encoded_paths() {assert_eq!(resolve("OPS/content.opf","text/Chapter%201.xhtml").as_deref(),Some("OPS/text/Chapter 1.xhtml"));assert!(resolve("content.opf","../outside.xhtml").is_none());assert!(resolve("OPS/content.opf","https%3A%2F%2Fexample.org/a").is_none());}
    #[test] fn simple_xhtml_doctype() -> Result<()> {let text=xhtml_string(b"<!DOCTYPE html><html><body><p>Hello&nbsp;world</p></body></html>");let doc=Document::parse(&text)?;assert!(doc.descendants().any(|n|n.is_text()&&n.text()==Some("Hello\u{a0}world")));Ok(())}
}
