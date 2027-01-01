//! What the browser shows when an address serves something other than a web page.
//!
//! Opening a picture, a `.txt` or `.json` file, or a PDF gives the engine bytes that are
//! not HTML. Browsers build a small document around each kind: an image document that
//! centres the picture on a dark backdrop, a text document that shows the text as it is,
//! and a PDF viewer. This module classifies a response and builds that document, so the
//! engine lays it out and paints it like any other page.
//!
//! The PDF viewer rasterizes each page's graphics with `nirvana_pdf` and lays the page's
//! upright text over the bitmap as real, positioned text. The text is then painted with
//! the engine's own fonts, and it can be selected, copied and found with Find in page.
//! Link annotations become links.

use std::sync::Arc;

use nirvana_gfx::image::DecodedImage;
use nirvana_pdf::{ParsedPdfDocument, PdfPageRenderer, PdfRgba, RenderOptions};
use nirvana_url::Url;

/// The kinds of response the browser shows in a document of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerKind {
    Image,
    Text,
    Pdf,
    /// A video or audio file, shown with the page's media player.
    Media,
}

/// Pages whose graphics are rasterized. Later pages still show their text, on white.
pub const MAX_RASTER_PAGES: usize = 16;
/// Pages laid out at all. A longer document shows a line saying how many were left out.
pub const MAX_PAGES: usize = 200;
/// Device pixels per CSS pixel of the page bitmaps.
const PAGE_DEVICE_SCALE: f64 = 2.0;
/// Text larger than this is shown as it arrived, not pretty-printed.
const MAX_PRETTY_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Decides whether a response with header `content_type` and body `body` is shown in a
/// document of the browser's own, and which. `None` means the response is a web page.
///
/// A missing or generic (`application/octet-stream`) type is sniffed from the first
/// bytes for a PDF or a common picture format, as browsers do.
pub fn classify(content_type: Option<&str>, body: &[u8]) -> Option<ViewerKind> {
    let essence = content_type
        .and_then(|ct| ct.split(';').next())
        .map(|e| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match essence.as_str() {
        "" | "application/octet-stream" | "binary/octet-stream" | "application/unknown" | "unknown/unknown" => {
            sniff(body)
        }
        "text/html" | "application/xhtml+xml" => None,
        "application/pdf" | "application/x-pdf" | "application/acrobat" => Some(ViewerKind::Pdf),
        e if e.starts_with("image/") => Some(ViewerKind::Image),
        e if e.starts_with("video/") || e.starts_with("audio/") => Some(ViewerKind::Media),
        e if e.starts_with("text/") => Some(ViewerKind::Text),
        "application/json"
        | "application/javascript"
        | "application/x-javascript"
        | "application/ecmascript"
        | "application/xml"
        | "application/x-ndjson"
        | "application/yaml"
        | "application/x-yaml"
        | "application/toml" => Some(ViewerKind::Text),
        e if e.starts_with("application/") && (e.ends_with("+json") || e.ends_with("+xml")) => Some(ViewerKind::Text),
        _ => None,
    }
}

/// Recognises a PDF or a picture by its signature bytes.
fn sniff(body: &[u8]) -> Option<ViewerKind> {
    let head = &body[..body.len().min(1024)];
    if head.windows(5).any(|w| w == b"%PDF-") {
        return Some(ViewerKind::Pdf);
    }
    let image = body.starts_with(b"\x89PNG\r\n\x1a\n")
        || body.starts_with(b"\xFF\xD8\xFF")
        || body.starts_with(b"GIF87a")
        || body.starts_with(b"GIF89a")
        || (body.len() >= 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP")
        || body.starts_with(b"BM")
        || body.starts_with(b"\0\0\x01\0");
    image.then_some(ViewerKind::Image)
}

/// The last segment of the address's path, percent-decoded, or its host where the path
/// names no file. This is the title other browsers give a document they built.
pub fn file_name(url: &Url) -> String {
    let path = url.path();
    let last = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("");
    let decoded = percent_decode(last);
    if decoded.trim().is_empty() {
        url.host().map(str::to_string).unwrap_or_else(|| url.as_str().to_string())
    } else {
        decoded
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Escapes text for an HTML text node or a quoted attribute value.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The document for a picture at `url`: the picture centred on a dark backdrop and
/// scaled down to fit the width, titled with its file name and, where known, its size.
pub fn image_document(url: &Url, size: Option<(u32, u32)>) -> String {
    let name = file_name(url);
    let title = match size {
        Some((w, h)) => format!("{name} ({w}\u{00d7}{h})"),
        None => name,
    };
    let dims = size.map(|(w, h)| format!(" width=\"{w}\" height=\"{h}\"")).unwrap_or_default();
    format!(
        "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, minimum-scale=0.1\">\
<title>{}</title><style>body{{margin:0;height:100vh;background:#0e0e0e;\
display:flex;align-items:center;justify-content:center}}\
img{{display:block;max-width:100%;height:auto;background:#e6e6e6}}</style></head>\
<body><img src=\"{}\"{dims} alt=\"{}\"></body></html>",
        escape_html(&title),
        escape_html(&url.as_str()),
        escape_html(&title),
    )
}

/// The document for a video or audio file at `url`: its player on a dark page, as
/// browsers show one opened on its own. A tap on it plays it.
pub fn media_document(url: &Url, content_type: Option<&str>) -> String {
    let audio = content_type.is_some_and(|c| c.trim().to_ascii_lowercase().starts_with("audio/"));
    let src = escape_html(&url.as_str());
    let player = if audio {
        format!("<audio controls autoplay src=\"{src}\" style=\"width:90%\"></audio>")
    } else {
        format!("<video controls autoplay src=\"{src}\" style=\"max-width:100%;max-height:100vh\"></video>")
    };
    format!(
        "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{}</title></head><body style=\"margin:0;height:100vh;background:#000;display:flex;\
align-items:center;justify-content:center\">{player}</body></html>",
        escape_html(&file_name(url)),
    )
}

/// Whether a response is a file to save rather than a page to show: the server says
/// `Content-Disposition: attachment`, or its type is one no page view can show (an
/// archive, an app, an office document, a font, unrecognised binary data). Returns the
/// download's description as JSON, `{"url","filename","mime","size"}` (`size` is -1
/// when unknown), the file name from the header or the address.
pub fn download_offer(
    url: &Url,
    content_type: Option<&str>,
    content_disposition: Option<&str>,
    content_length: Option<u64>,
    body: &[u8],
) -> Option<String> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let attachment = content_disposition
        .is_some_and(|d| d.trim().get(..10).is_some_and(|p| p.eq_ignore_ascii_case("attachment")));
    let essence = content_type
        .and_then(|ct| ct.split(';').next())
        .map(|e| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let binary = match essence.as_str() {
        "application/octet-stream" | "binary/octet-stream" | "application/unknown" => classify(content_type, body).is_none(),
        "application/zip" | "application/x-zip-compressed" | "application/gzip" | "application/x-gzip"
        | "application/x-tar" | "application/x-7z-compressed" | "application/vnd.rar" | "application/x-rar-compressed"
        | "application/vnd.android.package-archive" | "application/x-msdownload" | "application/x-apple-diskimage"
        | "application/epub+zip" | "application/msword" | "application/rtf" | "application/x-bittorrent" => true,
        e => e.starts_with("application/vnd.") || e.starts_with("font/"),
    };
    if !attachment && !binary {
        return None;
    }
    let filename = content_disposition
        .and_then(disposition_filename)
        .map(|n| safe_file_name(&n))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| safe_file_name(&file_name(url)));
    let filename = if filename.is_empty() { "download".to_string() } else { filename };
    let size = content_length.map_or(-1, |n| i64::try_from(n).unwrap_or(-1));
    let esc = crate::sandbox::json_escape;
    let mime = if essence.is_empty() { "application/octet-stream".to_string() } else { essence };
    Some(format!(
        r#"{{"url":"{}","filename":"{}","mime":"{}","size":{size}}}"#,
        esc(&url.as_str()),
        esc(&filename),
        esc(&mime)
    ))
}

/// A file a `download` link asked to save: the offer as JSON,
/// `{"url","filename","mime","size","inline"}`. The name is the one the page gave, else
/// the address's (or "download" for a `blob:`/`data:` file), with an extension for its
/// type when it has none. `data` is a `blob:`/`data:` file's bytes and type
/// (`inline` true); other addresses must be http(s) and are fetched by the app.
pub fn link_download_offer(url: &Url, name: &str, data: Option<&(Vec<u8>, String)>) -> Option<String> {
    let inline = data.is_some();
    if !inline && !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut filename = safe_file_name(name);
    if filename.is_empty() && !inline {
        filename = safe_file_name(&file_name(url));
    }
    if filename.is_empty() {
        filename = "download".to_string();
    }
    let mut mime = data
        .map(|(_, m)| m.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .unwrap_or_default();
    if mime.is_empty() {
        mime = filename
            .rsplit_once('.')
            .and_then(|(_, ext)| nirvana_ipc::downloads::extension_to_mime(ext))
            .unwrap_or("application/octet-stream")
            .to_string();
    }
    if !filename.contains('.')
        && let Some(ext) = nirvana_ipc::downloads::mime_to_extension(&mime).filter(|e| *e != "bin")
    {
        filename = format!("{filename}.{ext}");
    }
    let size = data.map_or(-1, |(b, _)| i64::try_from(b.len()).unwrap_or(-1));
    let esc = crate::sandbox::json_escape;
    // A blob: or data: address means nothing outside the page; the app saves the bytes.
    let shown_url = if inline { String::new() } else { url.as_str().to_string() };
    Some(format!(
        r#"{{"url":"{}","filename":"{}","mime":"{}","size":{size},"inline":{inline}}}"#,
        esc(&shown_url),
        esc(&filename),
        esc(&mime)
    ))
}

/// The file name a `Content-Disposition` header gives: `filename*=` (RFC 8187,
/// percent-encoded UTF-8) before `filename=`.
pub fn disposition_filename(header: &str) -> Option<String> {
    let mut plain = None;
    for part in header.split(';').skip(1) {
        let Some((key, value)) = part.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if key == "filename*" {
            // charset'language'percent-encoded
            let mut pieces = value.splitn(3, '\'');
            let charset = pieces.next().unwrap_or("");
            let _lang = pieces.next();
            if let Some(encoded) = pieces.next()
                && (charset.eq_ignore_ascii_case("utf-8") || charset.is_empty())
            {
                return Some(percent_decode(encoded.trim_matches('"')));
            }
        } else if key == "filename" && plain.is_none() {
            plain = Some(value.trim_matches('"').replace("\\\"", "\""));
        }
    }
    plain
}

/// A file name that is safe to create: no folders, no control or reserved characters,
/// not hidden, at most 120 characters.
pub fn safe_file_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    trimmed.chars().take(120).collect()
}

/// The document for text served as `content_type`: the text as it arrived, wrapped to
/// the screen, in a monospace font. JSON is pretty-printed with two-space indents when
/// it is valid and not too long.
pub fn text_document(url: &Url, content_type: Option<&str>, text: &str) -> String {
    let essence = content_type
        .and_then(|ct| ct.split(';').next())
        .map(|e| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let is_json = essence == "application/json" || essence == "text/json" || essence.ends_with("+json");
    let shown = if is_json && text.len() <= MAX_PRETTY_JSON_BYTES {
        pretty_json(text).unwrap_or_else(|| text.to_string())
    } else {
        text.to_string()
    };
    format!(
        "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<meta name=\"color-scheme\" content=\"light dark\"><title>{}</title></head>\
<body style=\"margin:0\"><pre style=\"margin:8px;white-space:pre-wrap;word-wrap:break-word;\
overflow-wrap:anywhere;font-family:monospace;font-size:13px;line-height:1.45\">{}</pre></body></html>",
        escape_html(&file_name(url)),
        escape_html(&shown),
    )
}

/// Re-indents valid JSON with two spaces per level. `None` when `text` is not one valid
/// JSON value (so it is shown as it arrived).
pub fn pretty_json(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut p = JsonPrinter { b: bytes, i: 0, out: String::with_capacity(text.len() * 2) };
    p.ws();
    p.value(0)?;
    p.ws();
    (p.i == bytes.len()).then_some(p.out)
}

struct JsonPrinter<'a> {
    b: &'a [u8],
    i: usize,
    out: String,
}

impl JsonPrinter<'_> {
    const MAX_DEPTH: usize = 512;

    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn indent(&mut self, depth: usize) {
        self.out.push('\n');
        for _ in 0..depth {
            self.out.push_str("  ");
        }
    }

    fn value(&mut self, depth: usize) -> Option<()> {
        if depth > Self::MAX_DEPTH {
            return None;
        }
        match *self.b.get(self.i)? {
            b'{' => self.container(depth, b'}', true),
            b'[' => self.container(depth, b']', false),
            b'"' => self.string(),
            b't' => self.literal("true"),
            b'f' => self.literal("false"),
            b'n' => self.literal("null"),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn container(&mut self, depth: usize, close: u8, object: bool) -> Option<()> {
        self.out.push(self.b[self.i] as char);
        self.i += 1;
        self.ws();
        if self.b.get(self.i) == Some(&close) {
            self.i += 1;
            self.out.push(close as char);
            return Some(());
        }
        loop {
            self.indent(depth + 1);
            if object {
                if self.b.get(self.i) != Some(&b'"') {
                    return None;
                }
                self.string()?;
                self.ws();
                if self.b.get(self.i) != Some(&b':') {
                    return None;
                }
                self.i += 1;
                self.out.push_str(": ");
                self.ws();
            }
            self.value(depth + 1)?;
            self.ws();
            match *self.b.get(self.i)? {
                b',' => {
                    self.i += 1;
                    self.out.push(',');
                    self.ws();
                }
                c if c == close => {
                    self.i += 1;
                    self.indent(depth);
                    self.out.push(close as char);
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn string(&mut self) -> Option<()> {
        let start = self.i;
        self.i += 1;
        loop {
            match *self.b.get(self.i)? {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\\' => {
                    match *self.b.get(self.i + 1)? {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => self.i += 2,
                        b'u' => {
                            let hex = self.b.get(self.i + 2..self.i + 6)?;
                            if !hex.iter().all(u8::is_ascii_hexdigit) {
                                return None;
                            }
                            self.i += 6;
                        }
                        _ => return None,
                    }
                }
                c if c < 0x20 => return None,
                _ => self.i += 1,
            }
        }
        // The slice starts and ends on ASCII quotes, so it is valid UTF-8.
        self.out.push_str(std::str::from_utf8(&self.b[start..self.i]).ok()?);
        Some(())
    }

    fn literal(&mut self, word: &str) -> Option<()> {
        if self.b.get(self.i..self.i + word.len())? != word.as_bytes() {
            return None;
        }
        self.i += word.len();
        self.out.push_str(word);
        Some(())
    }

    fn number(&mut self) -> Option<()> {
        let start = self.i;
        let digits = |p: &mut Self| {
            let s = p.i;
            while p.i < p.b.len() && p.b[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i > s
        };
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        if self.b.get(self.i) == Some(&b'0') {
            self.i += 1;
        } else if !digits(self) {
            return None;
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            if !digits(self) {
                return None;
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !digits(self) {
                return None;
            }
        }
        self.out.push_str(std::str::from_utf8(&self.b[start..self.i]).ok()?);
        Some(())
    }
}

/// A PDF laid out for the engine: the viewer's HTML and the page bitmaps it names, ready
/// to be placed in the image cache under those names.
pub struct PdfView {
    pub html: String,
    pub page_images: Vec<(String, Arc<DecodedImage>)>,
    pub page_count: usize,
}

/// Builds the viewer for the PDF in `body`, fitting each page to a screen `viewport_w`
/// CSS pixels wide. A file that cannot be read gets a page that says so.
pub fn pdf_document(url: &Url, body: &[u8], viewport_w: f32) -> PdfView {
    let name = file_name(url);
    let doc = match ParsedPdfDocument::parse(body) {
        Ok(doc) if doc.page_count() > 0 => doc,
        Ok(_) => return pdf_error(&name, "The file has no pages."),
        Err(e) => return pdf_error(&name, &e.to_string()),
    };
    let title = doc
        .info()
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| name.clone());
    let page_count = doc.page_count();
    let shown = page_count.min(MAX_PAGES);
    let available_w = f64::from(viewport_w.max(200.0)) - 16.0;
    // Page bitmaps are named after the document, so a cleared image cache that
    // downloads them again fails cleanly instead of showing another page's picture.
    let href = url.as_str();
    let page_base = href.split('#').next().unwrap_or("");

    let mut pages_html = String::new();
    let mut page_images = Vec::new();
    for index in 0..shown {
        let Ok(page) = doc.page(index) else { continue };
        let vbox = page.visible_box();
        let rotate = ((page.rotate % 360) + 360) % 360;
        let (w_pt, h_pt) = if rotate == 90 || rotate == 270 {
            (vbox.height().max(1.0), vbox.width().max(1.0))
        } else {
            (vbox.width().max(1.0), vbox.height().max(1.0))
        };
        // A page is shown at its printed size (96 CSS px to 72 pt), or narrower to fit.
        let css_per_pt = (96.0 / 72.0f64).min(available_w / w_pt);
        let (css_w, css_h) = (w_pt * css_per_pt, h_pt * css_per_pt);
        pages_html.push_str(&format!(
            "<div class=\"page\" id=\"page-{}\" style=\"width:{:.1}px;height:{:.1}px\">",
            index + 1,
            css_w,
            css_h
        ));

        let mut spans = Vec::new();
        if index < MAX_RASTER_PAGES {
            let options = RenderOptions {
                dpi: css_per_pt * PAGE_DEVICE_SCALE * 72.0,
                max_dimension: 2048,
                text_layer: true,
                ..RenderOptions::default()
            };
            if let Ok(rendered) = PdfPageRenderer::render_page(&doc, index, &options)
                && rendered.pixels.len() == rendered.width as usize * rendered.height as usize * 4
            {
                let key = format!("{page_base}#nirvana-pdf-page-{}", index + 1);
                pages_html.push_str(&format!("<img src=\"{}\" alt=\"\">", escape_html(&key)));
                let device_per_css = f64::from(rendered.width) / css_w;
                spans = rendered
                    .text_spans
                    .into_iter()
                    .map(|s| (s, device_per_css))
                    .collect::<Vec<_>>();
                page_images.push((key, Arc::new(DecodedImage::new(rendered.width, rendered.height, rendered.pixels))));
            }
        }
        if spans.is_empty() && rotate == 0 {
            // Past the rasterized pages, or where rendering failed, the page's text is
            // still laid out, from the text extractor (in PDF user space, y up).
            if let Ok(extracted) = nirvana_pdf::PdfTextExtractor::extract_page_spans(&doc, index) {
                for mut s in extracted {
                    s.origin.x = (s.origin.x - vbox.x0) * css_per_pt;
                    s.origin.y = (vbox.y1 - s.origin.y) * css_per_pt;
                    s.bbox.x0 = (s.bbox.x0 - vbox.x0) * css_per_pt;
                    s.bbox.x1 = (s.bbox.x1 - vbox.x0) * css_per_pt;
                    s.font_size *= css_per_pt;
                    spans.push((s, 1.0));
                }
            }
        }
        for (span, device_per_css) in spans {
            if !span.upright || span.text.trim().is_empty() {
                continue;
            }
            let size = span.font_size / device_per_css;
            if !(size.is_finite() && size >= 1.0) {
                continue;
            }
            let left = span.origin.x / device_per_css;
            // A line box of `line-height:1` puts the baseline about 0.85em down.
            let top = span.origin.y / device_per_css - size * 0.85;
            let (family, bold, italic) = css_font(&span.font_name);
            let color = if span.invisible { "transparent".to_string() } else { css_color(span.color) };
            pages_html.push_str(&format!(
                "<span style=\"left:{left:.2}px;top:{top:.2}px;font-size:{size:.2}px;font-family:{family};color:{color}{}{}\">{}</span>",
                if bold { ";font-weight:bold" } else { "" },
                if italic { ";font-style:italic" } else { "" },
                escape_html(&span.text)
            ));
        }
        if rotate == 0
            && let Ok(links) = doc.page_links(index)
        {
            for link in links {
                let href = match (&link.uri, link.dest_page) {
                    (Some(uri), _) if is_safe_link(uri) => escape_html(uri),
                    (_, Some(dest)) if dest < shown => format!("#page-{}", dest + 1),
                    _ => continue,
                };
                let r = link.rect;
                let left = (r.x0.min(r.x1) - vbox.x0) * css_per_pt;
                let top = (vbox.y1 - r.y0.max(r.y1)) * css_per_pt;
                let w = (r.x1 - r.x0).abs() * css_per_pt;
                let h = (r.y1 - r.y0).abs() * css_per_pt;
                if w >= 1.0 && h >= 1.0 {
                    pages_html.push_str(&format!(
                        "<a href=\"{href}\" style=\"left:{left:.1}px;top:{top:.1}px;width:{w:.1}px;height:{h:.1}px\"></a>"
                    ));
                }
            }
        }
        pages_html.push_str("</div>");
    }
    if shown < page_count {
        pages_html.push_str(&format!(
            "<p class=\"more\">Showing the first {shown} of {page_count} pages.</p>"
        ));
    }
    if page_count > MAX_RASTER_PAGES {
        pages_html.push_str(&format!(
            "<p class=\"more\">Pictures and drawings are shown on the first {MAX_RASTER_PAGES} pages; later pages show their text.</p>"
        ));
    }
    let pages_label = if page_count == 1 { "1 page".to_string() } else { format!("{page_count} pages") };
    let html = format!(
        "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{title}</title><style>{PDF_CSS}</style></head><body>\
<div class=\"bar\"><span class=\"name\">{title}</span><span class=\"count\">{pages_label}</span></div>{pages_html}</body></html>",
        title = escape_html(&title),
    );
    PdfView { html, page_images, page_count }
}

const PDF_CSS: &str = "body{margin:0;background:#525659;font-family:sans-serif}\
.bar{background:#323639;color:#f1f1f1;padding:10px 12px;font-size:14px;display:flex;justify-content:space-between}\
.bar .name{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;margin-right:12px}\
.bar .count{white-space:nowrap;color:#c8c8c8}\
.page{position:relative;margin:8px auto;background:#fff;overflow:hidden;box-shadow:0 1px 4px rgba(0,0,0,0.5)}\
.page img{position:absolute;left:0;top:0;width:100%;height:100%}\
.page span{position:absolute;white-space:pre;line-height:1}\
.page a{position:absolute;display:block}\
.more{color:#e8e8e8;text-align:center;font-size:13px;margin:12px}";

fn pdf_error(name: &str, reason: &str) -> PdfView {
    let html = format!(
        "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{}</title></head><body style=\"margin:0;background:#525659;color:#f1f1f1;font-family:sans-serif\">\
<div style=\"padding:32px 20px;text-align:center\"><h2 style=\"font-weight:normal\">This PDF could not be opened</h2>\
<p style=\"color:#c8c8c8\">{}</p></div></body></html>",
        escape_html(name),
        escape_html(reason)
    );
    PdfView { html, page_images: Vec::new(), page_count: 0 }
}

/// A link annotation's address is followed only when it is a web or mail address.
fn is_safe_link(uri: &str) -> bool {
    let lower = uri.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

/// Maps a PDF font name (`ABCDEF+Times-BoldItalic`) to a CSS family, weight and style.
fn css_font(font_name: &str) -> (&'static str, bool, bool) {
    let base = font_name.split_once('+').map(|(_, b)| b).unwrap_or(font_name).to_ascii_lowercase();
    let family = if ["courier", "mono", "consol", "menlo", "typewriter"].iter().any(|k| base.contains(k)) {
        "monospace"
    } else if ["times", "georgia", "garamond", "cambria", "palatino", "book", "minion", "roman"]
        .iter()
        .any(|k| base.contains(k))
        || (base.contains("serif") && !base.contains("sans"))
    {
        "serif"
    } else {
        "sans-serif"
    };
    let bold = ["bold", "black", "heavy", "semibold", "demi"].iter().any(|k| base.contains(k));
    let italic = base.contains("italic") || base.contains("oblique");
    (family, bold, italic)
}

fn css_color(c: PdfRgba) -> String {
    let [r, g, b, a] = c.to_u8();
    if a == 255 {
        format!("rgb({r},{g},{b})")
    } else {
        format!("rgba({r},{g},{b},{:.3})", f32::from(a) / 255.0)
    }
}
