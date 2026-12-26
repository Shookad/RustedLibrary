//! EPUB to KEPUB: wraps every sentence in the `koboSpan` markers Kobo readers
//! use for page turns, statistics and highlights.

use anyhow::Result;
use std::io::{Read, Seek, Write};
use std::path::Path;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

pub fn convert<W: Write + Seek>(epub: &Path, out: W) -> Result<()> {
    let mut a = ZipArchive::new(std::fs::File::open(epub)?)?;
    let mut w = ZipWriter::new(out);
    // The EPUB container requires an uncompressed `mimetype` entry first.
    w.start_file("mimetype", SimpleFileOptions::default().compression_method(CompressionMethod::Stored))?;
    w.write_all(b"application/epub+zip")?;
    for i in 0..a.len() {
        let mut f = a.by_index(i)?;
        let name = f.name().to_string();
        if name == "mimetype" || f.is_dir() {
            continue;
        }
        let l = name.to_lowercase();
        if [".xhtml", ".html", ".htm"].iter().any(|e| l.ends_with(e)) && f.size() < 32 * 1024 * 1024 {
            let mut d = Vec::new();
            (&mut f).take(32 * 1024 * 1024).read_to_end(&mut d)?;
            w.start_file(&name, SimpleFileOptions::default())?;
            match String::from_utf8(d) {
                Ok(s) => w.write_all(add_spans(&s).as_bytes())?,
                Err(e) => w.write_all(e.as_bytes())?,
            }
        } else {
            w.raw_copy_file(f)?;
        }
    }
    w.finish()?;
    Ok(())
}

const SKIP: &[&str] = &["script", "style", "pre", "svg", "math", "title", "audio", "video"];
const BLOCK: &[&str] = &["p", "div", "li", "ul", "ol", "h1", "h2", "h3", "h4", "h5", "h6", "table", "tr", "td", "th", "blockquote", "section", "body"];

pub fn add_spans(html: &str) -> String {
    if html.contains("koboSpan") {
        return html.to_string();
    }
    let Some(body) = html.find("<body").and_then(|b| html[b..].find('>').map(|e| b + e + 1)) else { return html.to_string() };
    let end = html.rfind("</body>").filter(|e| *e >= body).unwrap_or(html.len());
    let mut out = String::with_capacity(html.len() * 2);
    out.push_str(&html[..body]);
    out.push_str("<div id=\"book-columns\"><div id=\"book-inner\">");
    let (mut para, mut seg) = (1u32, 0u32);
    let mut skip: Option<String> = None;
    let mut rest = &html[body..end];
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("<!--") {
            let n = r.find("-->").map(|x| x + 7).unwrap_or(rest.len());
            out.push_str(&rest[..n]);
            rest = &rest[n..];
        } else if rest.starts_with('<') {
            let n = rest.find('>').map(|x| x + 1).unwrap_or(rest.len());
            let tag = &rest[..n];
            let closing = tag.starts_with("</");
            let name: String =
                tag.trim_start_matches(['<', '/']).chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
            match &skip {
                Some(s) if closing && *s == name => skip = None,
                None if !closing && !tag.ends_with("/>") && SKIP.contains(&name.as_str()) => skip = Some(name.clone()),
                None if !closing && BLOCK.contains(&name.as_str()) && seg > 0 => {
                    para += 1;
                    seg = 0;
                }
                _ => {}
            }
            out.push_str(tag);
            rest = &rest[n..];
        } else {
            let n = rest.find('<').unwrap_or(rest.len());
            let text = &rest[..n];
            if skip.is_some() || text.trim().is_empty() {
                out.push_str(text);
            } else {
                for s in sentences(text) {
                    seg += 1;
                    out.push_str(&format!("<span class=\"koboSpan\" id=\"kobo.{para}.{seg}\">{s}</span>"));
                }
            }
            rest = &rest[n..];
        }
    }
    out.push_str("</div></div>");
    out.push_str(&html[end..]);
    out
}

fn sentences(t: &str) -> Vec<&str> {
    let (mut v, mut start, mut ended) = (vec![], 0, false);
    for (i, c) in t.char_indices() {
        if ended && !c.is_whitespace() && !matches!(c, '"' | '\'' | '”' | '’' | '»' | ')') {
            v.push(&t[start..i]);
            start = i;
            ended = false;
        } else if matches!(c, '.' | '!' | '?' | '؟' | '…') {
            // Only a boundary when followed by whitespace: "3.14" stays whole.
            ended = t[i + c.len_utf8()..].chars().find(|n| !matches!(n, '"' | '\'' | '”' | '’' | '»' | ')' | '.' | '!' | '?')).is_some_and(char::is_whitespace);
        }
    }
    v.push(&t[start..]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans() {
        let i = "<html><head><title>T.</title></head><body class=\"x\"><p class=\"a\">One. Two 3.14 &amp; <b>bold</b>!</p><pre>raw</pre><p>كيف؟ نعم.</p></body></html>";
        let o = add_spans(i);
        assert!(o.contains("<p class=\"a\"><span class=\"koboSpan\" id=\"kobo.1.1\">One. </span><span class=\"koboSpan\" id=\"kobo.1.2\">Two 3.14 &amp; </span>"));
        assert!(o.contains("<pre>raw</pre>") && o.contains("<title>T.</title>"));
        assert!(o.contains("id=\"kobo.2.1\">كيف؟ </span>"));
        assert_eq!(o.matches("<span").count(), o.matches("</span>").count());
        assert_eq!(add_spans(&o), o, "already converted files are left alone");
        // Removing the markers must give back exactly the original.
        let mut back = o.replace("<div id=\"book-columns\"><div id=\"book-inner\">", "").replace("</div></div></body>", "</body>").replace("</span>", "");
        while let Some(s) = back.find("<span class=\"koboSpan\"") {
            let e = s + back[s..].find('>').unwrap() + 1;
            back.replace_range(s..e, "");
        }
        assert_eq!(back, i);
    }
}
