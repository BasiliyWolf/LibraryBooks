//! Bounded, offline recovery for malformed FB2. Never resolves external entities.
use anyhow::{ensure, Context, Result};

const MAX_DEPTH: usize = 128;
const MAX_REPAIRED: usize = 128 * 1024 * 1024;

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{fffe}' && c != '\u{ffff}')
}

fn escape(input: &str, out: &mut String, entities: bool) {
    let mut chars=input.char_indices().peekable();
    while let Some((i,c))=chars.next(){
        if !xml_char(c){continue;}
        match c {
            '<'=>out.push_str("&lt;"), '>'=>out.push_str("&gt;"), '"'=>out.push_str("&quot;"),
            '&' if entities=>{
                let tail=&input[i+1..];
                if let Some(n)=tail.bytes().take(32).position(|b|b==b';'){
                    let entity=&tail[..n];
                    let replacement=match entity{
                        "amp"=>Some("&amp;"),"lt"=>Some("&lt;"),"gt"=>Some("&gt;"),"quot"=>Some("&quot;"),"apos"=>Some("&apos;"),
                        "nbsp"=>Some("&#160;"),"shy"=>Some("&#173;"),"mdash"=>Some("&#8212;"),"ndash"=>Some("&#8211;"),"hellip"=>Some("&#8230;"),"laquo"=>Some("&#171;"),"raquo"=>Some("&#187;"),_=>None};
                    let numeric=entity.strip_prefix("#x").and_then(|s|u32::from_str_radix(s,16).ok()).or_else(||entity.strip_prefix('#').and_then(|s|s.parse().ok())).and_then(char::from_u32).is_some_and(xml_char);
                    if replacement.is_some()||numeric {if let Some(value)=replacement{out.push_str(value);}else{out.push_str(&input[i..i+n+2]);}while chars.peek().is_some_and(|(pos,_)|*pos<i+n+2){chars.next();}continue;}
                }
                out.push_str("&amp;");
            },
            '&'=>out.push_str("&amp;"), _=>out.push(c),
        }
    }
}

fn name_end(s:&str)->usize {s.bytes().take_while(|b|b.is_ascii_alphanumeric()||matches!(*b,b'_'|b'-'|b':'|b'.')).count()}
fn tag_end(s:&str)->Option<usize>{
    let mut quoted=None;
    for (i,ch) in s.char_indices().take(65536){
        if let Some(q)=quoted{if ch==q{quoted=None;}continue;}
        match ch{'\''|'"'=>quoted=Some(ch),'>'=>return Some(i),'<'=>return None,_=>{}}
    }None
}
fn attributes(mut raw:&str,out:&mut String){
    let mut seen=std::collections::HashSet::new();
    loop {
        raw=raw.trim_start();let n=name_end(raw);if n==0{break;}
        let name=&raw[..n];raw=raw[n..].trim_start();
        let Some(rest)=raw.strip_prefix('=')else{continue;};raw=rest.trim_start();
        let Some(q)=raw.chars().next().filter(|c|matches!(*c,'\''|'"'))else{let end=raw.find(char::is_whitespace).unwrap_or(raw.len());raw=&raw[end..];continue;};
        let Some(end)=raw[1..].find(q)else{break;};let value=&raw[1..1+end];raw=&raw[end+2..];
        let local=name.rsplit(':').next().unwrap_or(name);
        if matches!(local,"id"|"href"|"name"|"number"|"content-type"|"alt"|"value"|"type")&&seen.insert(local){out.push(' ');out.push_str(local);out.push_str("=\"");escape(value,out,true);out.push('"');}
    }
}

pub fn recover(xml:&str)->Result<String>{
    let start=xml.find("<FictionBook").context("FB2 root not found")?;
    let mut rest=&xml[start..];let mut out=String::with_capacity(rest.len().min(MAX_REPAIRED));let mut stack:Vec<&str>=Vec::new();
    while !rest.is_empty(){
        ensure!(out.len()<=MAX_REPAIRED,"Recovered FB2 exceeds limit");
        let Some(pos)=rest.find('<')else{escape(rest,&mut out,true);break;};
        escape(&rest[..pos],&mut out,true);rest=&rest[pos..];
        if rest.starts_with("<!--"){if let Some(end)=rest.find("-->"){rest=&rest[end+3..];continue;}}
        if let Some(cdata)=rest.strip_prefix("<![CDATA["){if let Some(end)=cdata.find("]]>"){escape(&cdata[..end],&mut out,false);rest=&cdata[end+3..];continue;}}
        if rest.starts_with("<?"){if let Some(end)=rest.find("?>"){rest=&rest[end+2..];continue;}}
        let closing=rest.starts_with("</");let offset=if closing{2}else{1};let after=&rest[offset..];
        let n=name_end(after);
        if n==0||!after.as_bytes()[0].is_ascii_alphabetic(){out.push_str("&lt;");rest=&rest[1..];continue;}
        let Some(end)=tag_end(after)else{out.push_str("&lt;");rest=&rest[1..];continue;};
        let raw=&after[..end];if n>raw.len(){out.push_str("&lt;");rest=&rest[1..];continue;}
        let name=raw[..n].rsplit(':').next().unwrap_or(&raw[..n]);
        if name.is_empty()||!name.as_bytes()[0].is_ascii_alphabetic(){out.push_str("&lt;");rest=&rest[1..];continue;}
        rest=&after[end+1..];
        if closing {
            if let Some(index)=stack.iter().rposition(|tag|*tag==name){while stack.len()>index{if let Some(tag)=stack.pop(){out.push_str("</");out.push_str(tag);out.push('>');}}if stack.is_empty(){break;}}
        }else{
            // FB2 paragraphs cannot nest. Recover a missing paragraph terminator.
            if matches!(name,"p"|"subtitle"|"section"|"title") {if let Some(index)=stack.iter().rposition(|tag|*tag=="p"){while stack.len()>index{if let Some(tag)=stack.pop(){out.push_str("</");out.push_str(tag);out.push('>');}}}}
            ensure!(stack.len()<MAX_DEPTH,"FB2 nesting exceeds recovery limit");
            out.push('<');out.push_str(name);attributes(&raw[n..],&mut out);
            if raw.trim_end().ends_with('/') {out.push_str("/>");}else{out.push('>');stack.push(name);}
        }
    }
    while let Some(tag)=stack.pop(){out.push_str("</");out.push_str(tag);out.push('>');}
    ensure!(out.len()<=MAX_REPAIRED,"Recovered FB2 exceeds limit");Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn restores_entities_and_mismatched_tags()->Result<()>{
        let broken="  <?xml version='1.0'?><FictionBook><body><section><p>Text &shy; & raw < 3<emphasis> yes</p><p>next\u{1}<image xlink:href='#pic'/></section>";
        let clean=recover(broken)?;let doc=roxmltree::Document::parse(&clean)?;
        assert!(doc.descendants().any(|n|n.is_element()&&n.tag_name().name()=="image"&&n.attribute("href")==Some("#pic")));
        assert!(clean.contains("&amp; raw &lt; 3"));assert!(!clean.contains('\u{1}'));Ok(())
    }
}
