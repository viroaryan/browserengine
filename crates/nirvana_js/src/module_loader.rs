//! ECMAScript Module loader (`<script type="module">`, `import`, dynamic `import()`)
//! with WHATWG Import Maps (`<script type="importmap">`) support.
//!
//! All network fetches go through `NetBridge::fetch_module_sync`, so every imported
//! module obeys the engine's CSP gate, ad blocker, same-origin cookie rules, byte caps,
//! and per-page module count cap.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use nirvana_url::Url;

use crate::net::NetBridge;

/// Maximum distinct ES modules fetched per document, only as a guard against a page that
/// imports endlessly many new URLs. Real sites are far below it but far above the old
/// cap of 96: GitHub's Issues page alone loads over 130 module chunks, and past 96 every
/// `import()` failed ("Loading chunk … failed after 3 retries") and the page stayed
/// empty. Each module is fetched once; the heap limit still bounds what they build.
pub const MAX_MODULES_PER_PAGE: usize = 4096;

/// Parsed `<script type="importmap">` specifier mappings.
#[derive(Debug, Default, Clone)]
pub struct ImportMap {
    /// Top-level `imports`: `(specifier_or_prefix, resolved_url)`, sorted longest-key-first.
    pub imports: Vec<(String, String)>,
    /// Per-URL-prefix `scopes`: `(scope_prefix, entries)`, sorted longest-scope-first.
    pub scopes: Vec<(String, Vec<(String, String)>)>,
}

impl ImportMap {
    /// Parses a WHATWG import-map JSON string against `base_url` and merges into `self`.
    pub fn merge_json(&mut self, json: &str, base_url: &str) {
        let Some(root) = parse_json_value(json) else {
            return;
        };
        let JsonVal::Obj(map) = root else { return };
        let base = Url::parse(base_url).ok();

        if let Some(JsonVal::Obj(imp)) = map.get("imports") {
            for (k, v) in imp {
                if let JsonVal::Str(target) = v
                    && let Some(resolved) = resolve_against(base.as_ref(), target)
                {
                    self.imports.push((k.clone(), resolved));
                }
            }
            self.imports.sort_by_key(|b| std::cmp::Reverse(b.0.len()));
        }

        if let Some(JsonVal::Obj(scopes)) = map.get("scopes") {
            for (scope_key, scope_val) in scopes {
                let Some(scope_url) = resolve_against(base.as_ref(), scope_key) else {
                    continue;
                };
                if let JsonVal::Obj(entries) = scope_val {
                    let mut list = Vec::new();
                    for (k, v) in entries {
                        if let JsonVal::Str(target) = v
                            && let Some(resolved) = resolve_against(base.as_ref(), target)
                        {
                            list.push((k.clone(), resolved));
                        }
                    }
                    list.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
                    self.scopes.push((scope_url, list));
                }
            }
            self.scopes.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        }
    }

    /// Resolves `specifier` for a module loaded from `referrer_url`.
    pub fn resolve(&self, specifier: &str, referrer_url: &str) -> Option<String> {
        for (scope_prefix, entries) in &self.scopes {
            if (referrer_url == scope_prefix
                || (scope_prefix.ends_with('/') && referrer_url.starts_with(scope_prefix)))
                && let Some(hit) = match_entries(entries, specifier) {
                    return Some(hit);
                }
        }
        match_entries(&self.imports, specifier)
    }
}

fn match_entries(entries: &[(String, String)], specifier: &str) -> Option<String> {
    for (key, target) in entries {
        if specifier == key {
            return Some(target.clone());
        }
        if key.ends_with('/') && target.ends_with('/') && specifier.starts_with(key) {
            let suffix = &specifier[key.len()..];
            return Some(format!("{target}{suffix}"));
        }
    }
    None
}

fn resolve_against(base: Option<&Url>, raw: &str) -> Option<String> {
    if raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with("data:") {
        return Some(raw.to_string());
    }
    base.and_then(|b| b.join(raw).ok()).map(|u| u.as_str().to_string())
}

/// priti12 [`priti12::ModuleHost`] backed by [`NetBridge`], an in-memory module cache, and [`ImportMap`].
pub struct NirvanaModuleLoader {
    current_url: Rc<RefCell<String>>,
    net: NetBridge,
    import_map: RefCell<ImportMap>,
    /// Canonical URL -> already-fetched UTF-8 module source (from `<link rel="modulepreload">`).
    prefetched_sources: RefCell<HashMap<String, String>>,
    /// Non-consuming store for in-memory `blob:` URLs registered by `URL.createObjectURL(blob)`.
    blob_sources: RefCell<HashMap<String, String>>,
    /// Counter of network module fetches performed in this realm.
    fetched_count: Cell<usize>,
}

impl NirvanaModuleLoader {
    pub fn new(current_url: Rc<RefCell<String>>, net: NetBridge) -> Self {
        Self {
            current_url,
            net,
            import_map: RefCell::new(ImportMap::default()),
            prefetched_sources: RefCell::new(HashMap::new()),
            blob_sources: RefCell::new(HashMap::new()),
            fetched_count: Cell::new(0),
        }
    }

    pub fn register_blob_source(&self, url: &str, code: Option<String>) {
        let mut map = self.blob_sources.borrow_mut();
        match code {
            Some(c) => {
                if map.len() < 256 {
                    map.insert(url.to_string(), c);
                }
            }
            None => {
                map.remove(url);
            }
        }
    }

    pub fn get_blob_source(&self, url: &str) -> Option<String> {
        self.blob_sources.borrow().get(url).cloned()
    }

    /// Registers a `<script type="importmap">` JSON payload for this document realm.
    pub fn register_import_map(&self, json: &str) {
        let base = self.current_url.borrow().clone();
        self.import_map.borrow_mut().merge_json(json, &base);
    }

    /// Pre-registers a prefetched module source (`<link rel="modulepreload">`) so `import`
    /// resolves instantly from memory without blocking on sequential HTTP fetches.
    pub fn insert_prefetched_source(&self, url: &str, code: String) {
        self.prefetched_sources.borrow_mut().insert(url.to_string(), code);
    }

    /// Resolves `specifier` against `referrer_url` (or the document URL) + import map.
    pub fn resolve_specifier(&self, specifier: &str, referrer_url: Option<&str>) -> Option<String> {
        let doc_url = self.current_url.borrow().clone();
        let ref_url = referrer_url.unwrap_or(doc_url.as_str());

        // 1. Check import map (bare specifiers, or URL-remapped specifiers).
        if let Some(mapped) = self.import_map.borrow().resolve(specifier, ref_url) {
            return Some(mapped);
        }

        // 2. Full URL.
        if specifier.starts_with("http://")
            || specifier.starts_with("https://")
            || specifier.starts_with("data:")
            || specifier.starts_with("blob:")
        {
            return Some(specifier.to_string());
        }

        // 3. Relative or root-relative URL (`./`, `../`, `/`).
        if specifier.starts_with("./")
            || specifier.starts_with("../")
            || specifier.starts_with('/')
        {
            if let Ok(base) = Url::parse(ref_url)
                && let Ok(joined) = base.join(specifier)
            {
                return Some(joined.as_str().to_string());
            }
            if let Ok(base) = Url::parse(&doc_url)
                && let Ok(joined) = base.join(specifier)
            {
                return Some(joined.as_str().to_string());
            }
        }

        // 4. Fallback: try joining against referrer when non-empty.
        if let Ok(base) = Url::parse(ref_url)
            && let Ok(joined) = base.join(specifier)
        {
            return Some(joined.as_str().to_string());
        }

        None
    }

    /// Returns the source text for the module at `resolved`: a preloaded copy, a `data:`
    /// URL, or a network fetch. JSON and CSS modules are wrapped as ES modules.
    fn load_source(&self, resolved: &str) -> Result<String, String> {
        let prefetched = self.prefetched_sources.borrow_mut().remove(resolved);
        let code = if let Some(pre) = prefetched {
            pre
        } else if resolved.starts_with("blob:") {
            self.blob_sources
                .borrow()
                .get(resolved)
                .cloned()
                .ok_or_else(|| format!("blob URL not found: {resolved}"))?
        } else if resolved.starts_with("data:") {
            decode_data_url_text(resolved).ok_or("Invalid data: module URL")?
        } else {
            if self.fetched_count.get() >= MAX_MODULES_PER_PAGE {
                return Err("Module load limit reached for this document".into());
            }
            let url = Url::parse(resolved).map_err(|_| format!("Invalid module URL '{resolved}'"))?;
            self.fetched_count.set(self.fetched_count.get() + 1);
            self.net.fetch_module_sync(&url)?
        };
        let path = resolved.split(['?', '#']).next().unwrap_or(resolved).to_ascii_lowercase();
        Ok(if path.ends_with(".json") || resolved.starts_with("data:application/json") {
            format!("export default {};", code.trim())
        } else if path.ends_with(".css") || resolved.starts_with("data:text/css") {
            // CSS module scripts export a CSSStyleSheet default export.
            let escaped = serde_escape_js_string(&code);
            format!("const s = new CSSStyleSheet(); s.replaceSync({escaped}); export default s;")
        } else {
            code
        })
    }
}

/// Shares one loader between the runtime (import maps, preloads) and the VM.
pub struct ModuleHostBridge(pub Rc<NirvanaModuleLoader>);

impl priti12::ModuleHost for ModuleHostBridge {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Option<String> {
        self.0.resolve_specifier(specifier, referrer)
    }

    fn fetch(&self, url: &str) -> Result<String, String> {
        self.0.load_source(url)
    }
}

fn serde_escape_js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn decode_data_url_text(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    if meta.ends_with(";base64") {
        let bytes = base64_decode(body.trim())?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(percent_decode(body))
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser for `<script type="importmap">`.
// ---------------------------------------------------------------------------

enum JsonVal {
    Str(String),
    Obj(HashMap<String, JsonVal>),
    Other,
}

fn parse_json_value(src: &str) -> Option<JsonVal> {
    let mut p = JsonParser { bytes: src.as_bytes(), pos: 0 };
    p.skip_ws();
    p.parse_val()
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Option<JsonVal> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_str().map(JsonVal::Str),
            b'{' => self.parse_obj(),
            b'[' => {
                self.pos += 1;
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        break;
                    }
                    self.parse_val()?;
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    }
                }
                Some(JsonVal::Other)
            }
            _ => {
                while self.pos < self.bytes.len()
                    && !matches!(self.bytes[self.pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    self.pos += 1;
                }
                Some(JsonVal::Other)
            }
        }
    }

    fn parse_obj(&mut self) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut map = HashMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Some(JsonVal::Obj(map));
            }
            let k = self.parse_str()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            let v = self.parse_val()?;
            map.insert(k, v);
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
            }
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Some(out);
            }
            if b == b'\\' && self.pos < self.bytes.len() {
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' if self.pos + 4 <= self.bytes.len() => {
                        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).ok()?;
                        if let Ok(code) = u32::from_str_radix(hex, 16)
                            && let Some(ch) = char::from_u32(code)
                        {
                            out.push(ch);
                        }
                        self.pos += 4;
                    }
                    other => out.push(other as char),
                }
            } else {
                out.push(b as char);
            }
        }
        None
    }
}
