use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

/// Pure-Rust EPUB -> KEPUB converter for Kobo devices.
/// Wraps XHTML body paragraphs with Kobo `koboSpan` markup without requiring Calibre.
pub fn epub_to_kepub_bytes(epub_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let reader = Cursor::new(epub_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("Invalid EPUB ZIP: {e}"))?;

    let mut out_buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut out_buf);
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
            let name = file.name().to_string();
            let options = SimpleFileOptions::default().compression_method(file.compression());

            let mut data = Vec::new();
            file.read_to_end(&mut data).map_err(|e| e.to_string())?;

            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".xhtml") || lower.ends_with(".html") || lower.ends_with(".htm") {
                if let Ok(html) = String::from_utf8(data.clone()) {
                    let wrapped = inject_kobo_spans(&html);
                    writer.start_file(&name, options).map_err(|e| e.to_string())?;
                    writer.write_all(wrapped.as_bytes()).map_err(|e| e.to_string())?;
                    continue;
                }
            }

            writer.start_file(&name, options).map_err(|e| e.to_string())?;
            writer.write_all(&data).map_err(|e| e.to_string())?;
        }
        writer.finish().map_err(|e| e.to_string())?;
    }

    Ok(out_buf.into_inner())
}

fn inject_kobo_spans(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    let mut idx = 1u32;

    while let Some(pos) = rest.find("<p>") {
        out.push_str(&rest[..pos]);
        out.push_str(&format!("<p><span class=\"koboSpan\" id=\"kobo.{idx}.1\">"));
        rest = &rest[pos + 3..];
        if let Some(end_pos) = rest.find("</p>") {
            out.push_str(&rest[..end_pos]);
            out.push_str("</span></p>");
            rest = &rest[end_pos + 4..];
        }
        idx += 1;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_inject_kobo_spans() {
        let input = "<html><body><p>Hello world</p><p>Second</p></body></html>";
        let out = inject_kobo_spans(input);
        assert!(out.contains("class=\"koboSpan\" id=\"kobo.1.1\""));
        assert!(out.contains("class=\"koboSpan\" id=\"kobo.2.1\""));
    }
}
