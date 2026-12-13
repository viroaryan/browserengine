//! Extended EasyList / uBlock Origin Cosmetic & Network Rule Engine:
//! - Cosmetic hiding (`##`), exception (`#@#`), style injection (`##sel:style(...)`),
//!   and scriptlet injection (`##+js(...)` / `#@#+js(...)`) with built-in scriptlet registry
//! - Extended network rules (`$third-party`, `$~third-party`, `$script`, `$image`, `$xhr`,
//!   `$stylesheet`, `$subdocument`, `$media`, `$font`, `$websocket`, `$ping`, `$domain=a.com|~b.com`,
//!   `$removeparam=...`, `$important`, `$match-case`)
//! - CNAME-uncloaking tracker list & matcher
//! - Fast reversed-label `DomainTrie<T>` for O(labels) domain rule lookup
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.

use std::collections::{BTreeMap, HashMap, HashSet};

// ============================================================================
// Extended Resource Types & Domain Matching
// ============================================================================

/// Bitflags for network request resource types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtendedResourceType(pub u32);

impl ExtendedResourceType {
    pub const SCRIPT: u32 = 1 << 0;
    pub const IMAGE: u32 = 1 << 1;
    pub const STYLESHEET: u32 = 1 << 2;
    pub const SUBDOCUMENT: u32 = 1 << 3;
    pub const XHR: u32 = 1 << 4;
    pub const MEDIA: u32 = 1 << 5;
    pub const FONT: u32 = 1 << 6;
    pub const WEBSOCKET: u32 = 1 << 7;
    pub const PING: u32 = 1 << 8;
    pub const DOCUMENT: u32 = 1 << 9;
    pub const OTHER: u32 = 1 << 10;
    pub const ALL: u32 = 0xFFFF_FFFF;

    pub fn from_option_name(opt: &str) -> Option<u32> {
        match opt {
            "script" => Some(Self::SCRIPT),
            "image" => Some(Self::IMAGE),
            "stylesheet" | "css" => Some(Self::STYLESHEET),
            "subdocument" | "frame" => Some(Self::SUBDOCUMENT),
            "xmlhttprequest" | "xhr" | "fetch" => Some(Self::XHR),
            "media" => Some(Self::MEDIA),
            "font" => Some(Self::FONT),
            "websocket" => Some(Self::WEBSOCKET),
            "ping" | "beacon" => Some(Self::PING),
            "document" | "doc" => Some(Self::DOCUMENT),
            "other" => Some(Self::OTHER),
            _ => None,
        }
    }

    pub fn matches(self, include_mask: u32, exclude_mask: u32) -> bool {
        if (self.0 & exclude_mask) != 0 {
            return false;
        }
        if include_mask == 0 || include_mask == Self::ALL {
            true
        } else {
            (self.0 & include_mask) != 0
        }
    }
}

/// Normalize a hostname to lowercase without trailing dot.
pub fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Check whether `host` equals `domain` or is a subdomain of `domain`.
pub fn host_matches_domain(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    host.ends_with(domain)
        && host.len() > domain.len()
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

/// Lightweight eTLD+1 registrable domain extractor for `$third-party` evaluation.
pub fn registrable_domain(host: &str) -> String {
    const TWO_LABEL_TLDS: &[&str] = &[
        "co.uk", "org.uk", "gov.uk", "ac.uk", "com.au", "net.au", "org.au", "co.jp", "ne.jp",
        "co.nz", "com.br", "com.cn", "co.in", "com.sg", "co.kr",
    ];
    let h = normalize_host(host);
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() <= 2 {
        return h;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if TWO_LABEL_TLDS.contains(&last_two.as_str()) {
        format!("{}.{}", labels[labels.len() - 3], last_two)
    } else {
        last_two
    }
}

/// Domain inclusion/exclusion predicate (`$domain=a.com|~b.com` or `a.com,~b.com##...`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainCondition {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

impl DomainCondition {
    /// Parse a comma-separated (cosmetic) or pipe-separated (`$domain=...`) domain list.
    pub fn parse(spec: &str, sep: char) -> Self {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for raw in spec.split(sep) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(neg) = trimmed.strip_prefix('~') {
                let norm = normalize_host(neg);
                if !norm.is_empty() {
                    exclude.push(norm);
                }
            } else {
                let norm = normalize_host(trimmed);
                if !norm.is_empty() {
                    include.push(norm);
                }
            }
        }
        Self { include, exclude }
    }

    pub fn is_generic(&self) -> bool {
        self.include.is_empty()
    }

    /// Evaluate whether `host` satisfies this domain condition.
    pub fn matches(&self, host: &str) -> bool {
        let norm = normalize_host(host);
        if self.exclude.iter().any(|d| host_matches_domain(&norm, d)) {
            return false;
        }
        if self.include.is_empty() {
            return true;
        }
        self.include.iter().any(|d| host_matches_domain(&norm, d))
    }
}

// ============================================================================
// Fast Reversed-Label Domain Trie
// ============================================================================

/// Fast reversed-label domain trie (`com` -> `example` -> `sub`).
///
/// Inserting a rule for `example.com` places it at path `["com", "example"]`.
/// Querying `a.b.example.com` walks `["com", "example", "b", "a"]` and collects
/// all values attached to every ancestor prefix in O(number of labels) time!
#[derive(Debug, Clone)]
pub struct DomainTrie<T> {
    root: TrieNode<T>,
    entry_count: usize,
}

#[derive(Debug, Clone)]
struct TrieNode<T> {
    values: Vec<T>,
    children: HashMap<String, TrieNode<T>>,
}

impl<T> Default for TrieNode<T> {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            children: HashMap::new(),
        }
    }
}

impl<T> Default for DomainTrie<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> DomainTrie<T> {
    pub fn new() -> Self {
        Self {
            root: TrieNode::default(),
            entry_count: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entry_count
    }

    pub fn is_empty(&self) -> bool {
        self.entry_count == 0
    }

    /// Insert `value` associated with `domain` (e.g. `"example.com"`).
    pub fn insert(&mut self, domain: &str, value: T) {
        let norm = normalize_host(domain);
        if norm.is_empty() {
            return;
        }
        let mut node = &mut self.root;
        for label in norm.rsplit('.') {
            node = node.children.entry(label.to_string()).or_default();
        }
        node.values.push(value);
        self.entry_count += 1;
    }

    /// Collect references to all values registered on `host` or any of its parent domains.
    pub fn lookup_ancestors<'a>(&'a self, host: &str) -> Vec<&'a T> {
        let norm = normalize_host(host);
        let mut out = Vec::new();
        let mut node = &self.root;
        out.extend(node.values.iter());
        for label in norm.rsplit('.') {
            match node.children.get(label) {
                Some(child) => {
                    node = child;
                    out.extend(node.values.iter());
                }
                None => break,
            }
        }
        out
    }

    /// Check whether `host` or any of its parent domains has at least one entry in the trie.
    pub fn matches_any(&self, host: &str) -> bool {
        let norm = normalize_host(host);
        let mut node = &self.root;
        if !node.values.is_empty() {
            return true;
        }
        for label in norm.rsplit('.') {
            match node.children.get(label) {
                Some(child) => {
                    node = child;
                    if !node.values.is_empty() {
                        return true;
                    }
                }
                None => break,
            }
        }
        false
    }
}

// ============================================================================
// Scriptlet Registry (`##+js(...)` uBlock Origin Defusers)
// ============================================================================

/// A parsed `##+js(name, arg1, arg2)` or `#@#+js(...)` scriptlet call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScriptletCall {
    pub name: String,
    pub args: Vec<String>,
}

impl ScriptletCall {
    /// Parse the inner content of `+js(...)`.
    pub fn parse(inner: &str) -> Option<Self> {
        let trimmed = inner.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut parts = Vec::new();
        let mut cur = String::new();
        let mut escaped = false;
        for ch in trimmed.chars() {
            if escaped {
                cur.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == ',' {
                parts.push(cur.trim().to_string());
                cur.clear();
            } else {
                cur.push(ch);
            }
        }
        parts.push(cur.trim().to_string());

        let name = parts.remove(0);
        if name.is_empty() {
            return None;
        }
        Some(Self { name, args: parts })
    }
}

/// Registry of uBlock Origin-compatible scriptlet defusers.
#[derive(Debug, Clone)]
pub struct ScriptletRegistry {
    /// Map of canonical name or alias -> JS template generator tag.
    aliases: HashMap<String, String>,
    /// Custom user-registered scriptlets `(name -> raw JS template with {{1}}, {{2}} placeholders)`.
    custom_templates: HashMap<String, String>,
}

impl Default for ScriptletRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl ScriptletRegistry {
    /// Construct a registry pre-populated with standard uBlock Origin scriptlets and aliases.
    pub fn with_builtins() -> Self {
        let mut aliases = HashMap::new();
        let builtin_pairs = [
            ("abort-on-property-read", "abort-on-property-read"),
            ("aopr", "abort-on-property-read"),
            ("abort-on-property-write", "abort-on-property-write"),
            ("aopw", "abort-on-property-write"),
            ("abort-current-script", "abort-current-script"),
            ("acs", "abort-current-script"),
            ("set-constant", "set-constant"),
            ("set", "set-constant"),
            ("no-setTimeout-if", "no-setTimeout-if"),
            ("nostif", "no-setTimeout-if"),
            ("no-setInterval-if", "no-setInterval-if"),
            ("nosiif", "no-setInterval-if"),
            ("json-prune", "json-prune"),
            ("remove-attr", "remove-attr"),
            ("ra", "remove-attr"),
            ("remove-class", "remove-class"),
            ("rc", "remove-class"),
            ("no-fetch-if", "no-fetch-if"),
            ("no-xhr-if", "no-xhr-if"),
            ("window-close-if", "window-close-if"),
        ];
        for (alias, canon) in builtin_pairs {
            aliases.insert(alias.to_string(), canon.to_string());
        }
        Self {
            aliases,
            custom_templates: HashMap::new(),
        }
    }

    pub fn register_custom(&mut self, name: impl Into<String>, template: impl Into<String>) {
        let n = name.into();
        self.aliases.insert(n.clone(), n.clone());
        self.custom_templates.insert(n, template.into());
    }

    /// Resolve a scriptlet name (or alias) to its canonical name.
    pub fn canonical_name<'a>(&'a self, name: &str) -> Option<&'a str> {
        let stripped = name.strip_suffix(".js").unwrap_or(name);
        self.aliases.get(stripped).map(|s| s.as_str())
    }

    /// Compile a `ScriptletCall` into an executable, IIFE-wrapped JavaScript snippet.
    pub fn compile(&self, call: &ScriptletCall) -> Option<String> {
        let canon = self.canonical_name(&call.name)?;
        if let Some(tpl) = self.custom_templates.get(canon) {
            let mut rendered = tpl.clone();
            for (idx, arg) in call.args.iter().enumerate() {
                let placeholder = format!("{{{{{}}}}}", idx + 1);
                rendered = rendered.replace(&placeholder, &js_escape_string(arg));
            }
            return Some(format!("(function(){{{rendered}}})();"));
        }

        let arg0 = call.args.first().map(|s| js_escape_string(s)).unwrap_or_default();
        let arg1 = call.args.get(1).map(|s| js_escape_string(s)).unwrap_or_default();

        let body = match canon {
            "abort-on-property-read" => format!(
                "const p='{arg0}'.split('.');let o=window;for(let i=0;i<p.length-1;i++){{o=o[p[i]]=o[p[i]]||{{}};}}Object.defineProperty(o,p[p.length-1],{{get(){{throw new ReferenceError('nirvana-aopr');}},set(){{}}}});"
            ),
            "abort-on-property-write" => format!(
                "const p='{arg0}'.split('.');let o=window;for(let i=0;i<p.length-1;i++){{o=o[p[i]]=o[p[i]]||{{}};}}Object.defineProperty(o,p[p.length-1],{{set(){{throw new ReferenceError('nirvana-aopw');}},get(){{return undefined;}}}});"
            ),
            "abort-current-script" => format!(
                "const target='{arg0}',needle='{arg1}';if(target){{const desc=Object.getOwnPropertyDescriptor(window,target);Object.defineProperty(window,target,{{get(){{const s=document.currentScript;if(s&&(!needle||s.textContent.includes(needle)))throw new ReferenceError('nirvana-acs');return desc&&desc.get?desc.get.call(window):undefined;}}}});}}"
            ),
            "set-constant" => {
                let val_expr = match call.args.get(1).map(|s| s.as_str()).unwrap_or("undefined") {
                    "true" => "true".to_string(),
                    "false" => "false".to_string(),
                    "null" => "null".to_string(),
                    "undefined" => "undefined".to_string(),
                    "noopFunc" => "function(){}".to_string(),
                    "trueFunc" => "function(){return true;}".to_string(),
                    "falseFunc" => "function(){return false;}".to_string(),
                    "emptyArr" => "[]".to_string(),
                    "emptyObj" => "{}".to_string(),
                    "emptyStr" => "''".to_string(),
                    n if n.parse::<f64>().is_ok() => n.to_string(),
                    other => format!("'{}'", js_escape_string(other)),
                };
                format!(
                    "const p='{arg0}'.split('.');let o=window;for(let i=0;i<p.length-1;i++){{o=o[p[i]]=o[p[i]]||{{}};}}Object.defineProperty(o,p[p.length-1],{{value:{val_expr},writable:false,configurable:false}});"
                )
            }
            "no-setTimeout-if" => format!(
                "const orig=window.setTimeout,needle='{arg0}',delay='{arg1}';window.setTimeout=function(fn,d,...a){{if((!needle||String(fn).includes(needle))&&(!delay||String(d)===delay))return 0;return orig.call(this,fn,d,...a);}};"
            ),
            "no-setInterval-if" => format!(
                "const orig=window.setInterval,needle='{arg0}',delay='{arg1}';window.setInterval=function(fn,d,...a){{if((!needle||String(fn).includes(needle))&&(!delay||String(d)===delay))return 0;return orig.call(this,fn,d,...a);}};"
            ),
            "json-prune" => format!(
                "const orig=JSON.parse,paths='{arg0}'.split(' ').filter(Boolean);JSON.parse=function(...a){{const r=orig.apply(this,a);if(r&&typeof r==='object'){{for(const p of paths){{const parts=p.split('.');let cur=r;for(let i=0;i<parts.length-1&&cur;i++)cur=cur[parts[i]];if(cur&&typeof cur==='object')delete cur[parts[parts.length-1]];}}}}return r;}};"
            ),
            "remove-attr" => format!(
                "const attrs='{arg0}'.split('|'),sel='{arg1}'||'*';document.querySelectorAll(sel).forEach(el=>attrs.forEach(a=>el.removeAttribute(a)));"
            ),
            "remove-class" => format!(
                "const cls='{arg0}'.split('|'),sel='{arg1}'||'*';document.querySelectorAll(sel).forEach(el=>cls.forEach(c=>el.classList.remove(c)));"
            ),
            "no-fetch-if" => format!(
                "const orig=window.fetch,needle='{arg0}';window.fetch=function(u,init){{if(String(u).includes(needle))return Promise.resolve(new Response('',{{status:200}}));return orig.call(this,u,init);}};"
            ),
            "no-xhr-if" => format!(
                "const origOpen=XMLHttpRequest.prototype.open,needle='{arg0}';XMLHttpRequest.prototype.open=function(m,u,...a){{if(String(u).includes(needle))this.__nirvanaBlocked=true;return origOpen.call(this,m,u,...a);}};"
            ),
            "window-close-if" => format!(
                "if(!'{arg0}'||location.href.includes('{arg0}'))window.close();"
            ),
            _ => return None,
        };

        Some(format!("(function(){{{body}}})();"))
    }
}

fn js_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

// ============================================================================
// Extended Cosmetic Rules (`##`, `#@#`, `##+js(...)`, `##sel:style(...)`)
// ============================================================================

/// Kind of cosmetic filter rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtendedCosmeticKind {
    ElementHide(String),
    ElementHideException(String),
    StyleInject { selector: String, style: String },
    ScriptletInject(ScriptletCall),
    ScriptletException(ScriptletCall),
}

/// A parsed cosmetic rule with domain scoping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedCosmeticRule {
    pub raw: String,
    pub domains: DomainCondition,
    pub kind: ExtendedCosmeticKind,
}

impl ExtendedCosmeticRule {
    /// Parse a cosmetic rule line (`##`, `#@#`, `##+js(...)`, `#@#+js(...)`, `##sel:style(...)`).
    pub fn parse(line: &str) -> Option<Self> {
        let (domain_part, is_exception, body) = if let Some((d, b)) = line.split_once("#@#") {
            (d, true, b)
        } else if let Some((d, b)) = line.split_once("##") {
            (d, false, b)
        } else {
            return None;
        };

        let body = body.trim();
        if body.is_empty() {
            return None;
        }

        let domains = DomainCondition::parse(domain_part, ',');
        let kind = if let Some(inner) = body
            .strip_prefix("+js(")
            .and_then(|s| s.strip_suffix(')'))
        {
            let call = ScriptletCall::parse(inner)?;
            if is_exception {
                ExtendedCosmeticKind::ScriptletException(call)
            } else {
                ExtendedCosmeticKind::ScriptletInject(call)
            }
        } else if !is_exception {
            if let Some((sel, style_rest)) = body.split_once(":style(") {
                if let Some(style) = style_rest.strip_suffix(')') {
                    ExtendedCosmeticKind::StyleInject {
                        selector: sel.trim().to_string(),
                        style: style.trim().to_string(),
                    }
                } else {
                    ExtendedCosmeticKind::ElementHide(body.to_string())
                }
            } else {
                ExtendedCosmeticKind::ElementHide(body.to_string())
            }
        } else {
            ExtendedCosmeticKind::ElementHideException(body.to_string())
        };

        Some(Self {
            raw: line.to_string(),
            domains,
            kind,
        })
    }
}

// ============================================================================
// `$removeparam` Matcher & URL Query Parameter Stripper
// ============================================================================

/// Matcher for `$removeparam=...` query parameter stripping rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveParamMatcher {
    /// Remove all query parameters (`$removeparam` with no value).
    All,
    /// Remove a specific parameter name (case-sensitive or exact match, e.g. `utm_source`).
    ExactKey(String),
    /// Remove parameters whose key starts with prefix (e.g. `utm_*` or `/^utm_/`).
    KeyPrefix(String),
    /// Inverted: keep only this key and remove others (`~keep`).
    InvertExactKey(String),
}

impl RemoveParamMatcher {
    pub fn parse(value: Option<&str>) -> Self {
        let Some(v) = value.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::All;
        };
        if let Some(inv) = v.strip_prefix('~') {
            return Self::InvertExactKey(inv.to_string());
        }
        if let Some(prefix) = v.strip_suffix('*') {
            return Self::KeyPrefix(prefix.to_string());
        }
        if let Some(regex_inner) = v.strip_prefix("/^").and_then(|s| s.strip_suffix('/')) {
            return Self::KeyPrefix(regex_inner.to_string());
        }
        Self::ExactKey(v.to_string())
    }

    /// True if query parameter `key` should be stripped.
    pub fn should_remove(&self, key: &str) -> bool {
        match self {
            Self::All => true,
            Self::ExactKey(k) => key == k,
            Self::KeyPrefix(p) => key.starts_with(p.as_str()),
            Self::InvertExactKey(keep) => key != keep,
        }
    }
}

/// Strip matching query parameters from `url`, preserving fragment (`#...`).
/// Returns `Some(cleaned_url)` if at least one parameter was removed, or `None` if unchanged.
pub fn strip_url_params(url: &str, matchers: &[&RemoveParamMatcher]) -> Option<String> {
    if matchers.is_empty() {
        return None;
    }
    let (before_frag, frag) = match url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url, None),
    };
    let (base, query) = before_frag.split_once('?')?;
    if query.is_empty() {
        return None;
    }

    let mut kept = Vec::new();
    let mut removed_any = false;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split_once('=').map_or(pair, |(k, _)| k);
        if matchers.iter().any(|m| m.should_remove(key)) {
            removed_any = true;
        } else {
            kept.push(pair);
        }
    }

    if !removed_any {
        return None;
    }

    let mut out = base.to_string();
    if !kept.is_empty() {
        out.push('?');
        out.push_str(&kept.join("&"));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}

// ============================================================================
// Extended Network Filter Rules
// ============================================================================

/// Action of a network filter rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkRuleAction {
    Block,
    Allow,
}

/// Extended EasyList / uBlock Origin network rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtendedNetworkRule {
    pub raw: String,
    pub action: NetworkRuleAction,
    pub pattern: String,
    pub domain_anchor: Option<String>,
    pub left_anchor: bool,
    pub right_anchor: bool,
    pub include_types: u32,
    pub exclude_types: u32,
    pub third_party: Option<bool>,
    pub domains: DomainCondition,
    pub remove_param: Option<RemoveParamMatcher>,
    pub important: bool,
    pub match_case: bool,
}

impl ExtendedNetworkRule {
    /// Parse an EasyList / uBlock Origin network rule line.
    pub fn parse(line: &str) -> Option<Self> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') {
            return None;
        }
        if trimmed.contains("##") || trimmed.contains("#@#") {
            return None;
        }

        let (action, rest) = if let Some(r) = trimmed.strip_prefix("@@") {
            (NetworkRuleAction::Allow, r)
        } else {
            (NetworkRuleAction::Block, trimmed)
        };

        let (pattern_raw, options_raw) = match rest.rfind('$') {
            Some(idx) if idx > 0 || rest.starts_with('$') => (&rest[..idx], Some(&rest[idx + 1..])),
            _ => (rest, None),
        };

        let mut include_types = 0u32;
        let mut exclude_types = 0u32;
        let mut third_party = None;
        let mut domains = DomainCondition::default();
        let mut remove_param = None;
        let mut important = false;
        let mut match_case = false;

        if let Some(opts) = options_raw {
            for raw_opt in opts.split(',') {
                let opt = raw_opt.trim();
                if opt.is_empty() {
                    continue;
                }
                if let Some(dom_spec) = opt.strip_prefix("domain=") {
                    domains = DomainCondition::parse(dom_spec, '|');
                    continue;
                }
                if let Some(rp_val) = opt.strip_prefix("removeparam=") {
                    remove_param = Some(RemoveParamMatcher::parse(Some(rp_val)));
                    continue;
                }
                if opt == "removeparam" {
                    remove_param = Some(RemoveParamMatcher::All);
                    continue;
                }
                match opt {
                    "third-party" | "3p" => third_party = Some(true),
                    "~third-party" | "first-party" | "1p" => third_party = Some(false),
                    "important" => important = true,
                    "match-case" => match_case = true,
                    _ => {
                        if let Some(neg) = opt.strip_prefix('~') {
                            if let Some(bit) = ExtendedResourceType::from_option_name(neg) {
                                exclude_types |= bit;
                            }
                        } else if let Some(bit) = ExtendedResourceType::from_option_name(opt) {
                            include_types |= bit;
                        }
                    }
                }
            }
        }

        let mut pat = pattern_raw;
        let mut domain_anchor = None;
        let mut left_anchor = false;
        let mut right_anchor = false;

        if let Some(after_da) = pat.strip_prefix("||") {
            pat = after_da;
            // Extract domain prefix up to first separator `/`, `^`, `*`, `?`, `:`.
            let end = pat
                .find(['/', '^', '*', '?', ':'])
                .unwrap_or(pat.len());
            if end > 0 {
                domain_anchor = Some(pat[..end].to_ascii_lowercase());
            }
        } else if let Some(after_la) = pat.strip_prefix('|') {
            pat = after_la;
            left_anchor = true;
        }

        if let Some(before_ra) = pat.strip_suffix('|') {
            pat = before_ra;
            right_anchor = true;
        }

        let pattern = if match_case {
            pat.to_string()
        } else {
            pat.to_ascii_lowercase()
        };

        Some(Self {
            raw: trimmed.to_string(),
            action,
            pattern,
            domain_anchor,
            left_anchor,
            right_anchor,
            include_types,
            exclude_types,
            third_party,
            domains,
            remove_param,
            important,
            match_case,
        })
    }

    /// Check whether this rule matches a network request.
    pub fn matches(&self, req: &NetworkRequest<'_>) -> bool {
        if !req
            .resource_type
            .matches(self.include_types, self.exclude_types)
        {
            return false;
        }
        if let Some(want_3p) = self.third_party {
            let is_3p = registrable_domain(req.request_host)
                != registrable_domain(req.source_host);
            if is_3p != want_3p {
                return false;
            }
        }
        if !self.domains.matches(req.source_host) {
            return false;
        }

        if let Some(da) = &self.domain_anchor {
            if !host_matches_domain(&normalize_host(req.request_host), da) {
                return false;
            }
        }

        if self.pattern.is_empty() {
            return true;
        }

        let hay = if self.match_case {
            req.url.to_string()
        } else {
            req.url.to_ascii_lowercase()
        };

        if self.domain_anchor.is_some() {
            // Strip scheme:// so `||ads.example.com/pixel.js` matches at host boundary.
            let no_scheme = hay
                .split_once("://")
                .map_or(hay.as_str(), |(_, rest)| rest);
            if let Some(da) = &self.domain_anchor {
                if let Some(pos) = no_scheme.find(da.as_str()) {
                    let sub = &no_scheme[pos..];
                    return wildcard_match(&self.pattern, sub, true, self.right_anchor);
                }
            }
            return false;
        }

        wildcard_match(&self.pattern, &hay, self.left_anchor, self.right_anchor)
    }
}

/// Match an ABP/EasyList pattern containing `*` wildcards and `^` separator anchors.
fn wildcard_match(pattern: &str, text: &str, left_anchor: bool, right_anchor: bool) -> bool {
    let segments: Vec<&str> = pattern.split('*').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return true;
    }

    let mut pos = 0usize;
    for (idx, seg) in segments.iter().enumerate() {
        if idx == 0 && left_anchor {
            if let Some(end) = match_segment_at(seg, text, 0) {
                pos = end;
            } else {
                return false;
            }
        } else {
            let mut found = None;
            for start in pos..=text.len() {
                if let Some(end) = match_segment_at(seg, text, start) {
                    found = Some(end);
                    break;
                }
            }
            match found {
                Some(end) => pos = end,
                None => return false,
            }
        }
    }

    if right_anchor {
        if let Some(last) = segments.last() {
            // Ensure the last segment can match ending at text.len().
            let last_len = last.len();
            if text.len() < last_len {
                return false;
            }
            if match_segment_at(last, text, text.len() - last_len) == Some(text.len()) {
                return true;
            }
            // Handle trailing `^` matching end-of-string.
            if last.ends_with('^') && text.len() + 1 >= last_len {
                let start = text.len() + 1 - last_len;
                return match_segment_at(last, text, start) == Some(text.len());
            }
            return false;
        }
    }

    true
}

/// Match `seg` (which may contain `^` separator placeholders) at exact byte offset `start` in `text`.
/// Returns the end byte offset in `text` on match.
fn match_segment_at(seg: &str, text: &str, start: usize) -> Option<usize> {
    let mut ti = start;
    let tbytes = text.as_bytes();
    for sb in seg.bytes() {
        if sb == b'^' {
            if ti == tbytes.len() {
                // `^` matches end of URL.
                continue;
            }
            let c = tbytes[ti];
            let is_sep = !(c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'%'));
            if !is_sep {
                return None;
            }
            ti += 1;
        } else {
            if ti >= tbytes.len() || tbytes[ti] != sb {
                return None;
            }
            ti += 1;
        }
    }
    Some(ti)
}

// ============================================================================
// CNAME-Uncloaking Tracker List
// ============================================================================

/// Built-in list of known CNAME-cloaking third-party tracker domains (NextDNS / uBlock / AdGuard).
pub const KNOWN_CNAME_TRACKERS: &[(&str, &str)] = &[
    ("eulerian.net", "Eulerian"),
    ("dnsdelegation.io", "Criteo"),
    ("storetail.io", "Criteo"),
    ("2o7.net", "Adobe Analytics"),
    ("omtrdc.net", "Adobe Analytics"),
    ("adobedc.net", "Adobe Experience Cloud"),
    ("pardot.com", "Salesforce Pardot"),
    ("actonservice.com", "Act-On"),
    ("actonsoftware.com", "Act-On"),
    ("ati-host.net", "AT Internet"),
    ("xiti.com", "AT Internet"),
    ("keyade.com", "Keyade"),
    ("webtrekk.net", "Webtrekk / Mapp"),
    ("wt-eu02.net", "Webtrekk / Mapp"),
    ("tagcommander.com", "Commanders Act"),
    ("eloqua.com", "Oracle Eloqua"),
    ("bnc.lt", "Branch"),
    ("app.link", "Branch"),
    ("braze.com", "Braze"),
    ("braze.eu", "Braze"),
    ("segment.io", "Segment"),
    ("plausible.io", "Plausible"),
    ("ingenious.cloud", "Ingenious Technologies"),
    ("trbo.com", "trbo"),
    ("data.adobedc.net", "Adobe"),
    ("wizaly.com", "Wizaly"),
    ("affex.org", "Affilae"),
    ("npttech.com", "Piano / Tinypass"),
];

/// Result of a CNAME-uncloaking detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CnameUncloakMatch {
    pub cloaked_host: String,
    pub canonical_tracker_host: String,
    pub tracker_vendor: String,
}

/// Fast DomainTrie-backed CNAME-uncloaking detector.
#[derive(Debug, Clone)]
pub struct CnameUncloaker {
    trie: DomainTrie<String>,
}

impl Default for CnameUncloaker {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl CnameUncloaker {
    pub fn with_builtins() -> Self {
        let mut trie = DomainTrie::new();
        for &(domain, vendor) in KNOWN_CNAME_TRACKERS {
            trie.insert(domain, vendor.to_string());
        }
        Self { trie }
    }

    pub fn add_tracker(&mut self, tracker_domain: &str, vendor: impl Into<String>) {
        self.trie.insert(tracker_domain, vendor.into());
    }

    /// Inspect a DNS CNAME chain for `request_host` and detect if a first-party subdomain
    /// is CNAME-cloaking a known third-party tracker.
    pub fn uncloak(&self, request_host: &str, cname_chain: &[String]) -> Option<CnameUncloakMatch> {
        let req_reg = registrable_domain(request_host);
        for target in cname_chain {
            let norm_target = normalize_host(target);
            // Only flag if CNAME crosses to a different registrable domain (third-party cloaking).
            if registrable_domain(&norm_target) == req_reg {
                continue;
            }
            if let Some(vendor) = self.trie.lookup_ancestors(&norm_target).into_iter().next() {
                return Some(CnameUncloakMatch {
                    cloaked_host: normalize_host(request_host),
                    canonical_tracker_host: norm_target,
                    tracker_vendor: vendor.clone(),
                });
            }
        }
        None
    }
}

// ============================================================================
// Unified Extended AdBlock Engine
// ============================================================================

/// Incoming network request metadata for evaluation.
#[derive(Debug, Clone, Copy)]
pub struct NetworkRequest<'a> {
    pub url: &'a str,
    pub request_host: &'a str,
    pub source_host: &'a str,
    pub resource_type: ExtendedResourceType,
}

/// Decision returned by `ExtendedAdBlockEngine::evaluate_network`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkDecision {
    Allow,
    AllowByException(String),
    Block(String),
    BlockCnameCloak(CnameUncloakMatch),
}

/// Statistics for a compiled `ExtendedAdBlockEngine`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineStats {
    pub network_block_rules: usize,
    pub network_allow_rules: usize,
    pub removeparam_rules: usize,
    pub cosmetic_hide_rules: usize,
    pub cosmetic_exception_rules: usize,
    pub style_inject_rules: usize,
    pub scriptlet_rules: usize,
}

/// High-performance EasyList / uBlock Origin cosmetic + network + CNAME-uncloaking engine.
#[derive(Debug, Clone)]
pub struct ExtendedAdBlockEngine {
    // Domain-anchored network rules indexed in a fast reversed-label trie
    block_domain_trie: DomainTrie<ExtendedNetworkRule>,
    allow_domain_trie: DomainTrie<ExtendedNetworkRule>,
    // Generic (non-domain-anchored) network rules
    block_generic: Vec<ExtendedNetworkRule>,
    allow_generic: Vec<ExtendedNetworkRule>,
    // `$removeparam` rules
    removeparam_rules: Vec<ExtendedNetworkRule>,
    // Cosmetic hiding & style & scriptlet rules indexed by domain + generic lists
    cosmetic_domain_trie: DomainTrie<ExtendedCosmeticRule>,
    cosmetic_generic: Vec<ExtendedCosmeticRule>,
    cosmetic_exceptions_trie: DomainTrie<ExtendedCosmeticRule>,
    cosmetic_exceptions_generic: Vec<ExtendedCosmeticRule>,
    // Scriptlet registry & CNAME uncloaker
    pub scriptlets: ScriptletRegistry,
    pub cname_uncloaker: CnameUncloaker,
    stats: EngineStats,
}

impl Default for ExtendedAdBlockEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtendedAdBlockEngine {
    pub fn new() -> Self {
        Self {
            block_domain_trie: DomainTrie::new(),
            allow_domain_trie: DomainTrie::new(),
            block_generic: Vec::new(),
            allow_generic: Vec::new(),
            removeparam_rules: Vec::new(),
            cosmetic_domain_trie: DomainTrie::new(),
            cosmetic_generic: Vec::new(),
            cosmetic_exceptions_trie: DomainTrie::new(),
            cosmetic_exceptions_generic: Vec::new(),
            scriptlets: ScriptletRegistry::with_builtins(),
            cname_uncloaker: CnameUncloaker::with_builtins(),
            stats: EngineStats::default(),
        }
    }

    pub fn stats(&self) -> &EngineStats {
        &self.stats
    }

    /// Parse and load a full EasyList / uBlock Origin filter list (newline-delimited).
    pub fn load_filter_list(&mut self, text: &str) {
        for line in text.lines() {
            self.add_rule_line(line);
        }
    }

    /// Parse and insert a single filter line (cosmetic or network).
    pub fn add_rule_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('[') {
            return false;
        }

        if let Some(cos) = ExtendedCosmeticRule::parse(trimmed) {
            let is_exc = matches!(
                cos.kind,
                ExtendedCosmeticKind::ElementHideException(_)
                    | ExtendedCosmeticKind::ScriptletException(_)
            );
            match &cos.kind {
                ExtendedCosmeticKind::ElementHide(_) => self.stats.cosmetic_hide_rules += 1,
                ExtendedCosmeticKind::ElementHideException(_) => {
                    self.stats.cosmetic_exception_rules += 1
                }
                ExtendedCosmeticKind::StyleInject { .. } => self.stats.style_inject_rules += 1,
                ExtendedCosmeticKind::ScriptletInject(_) => self.stats.scriptlet_rules += 1,
                ExtendedCosmeticKind::ScriptletException(_) => {
                    self.stats.cosmetic_exception_rules += 1
                }
            }

            if is_exc {
                if cos.domains.is_generic() {
                    self.cosmetic_exceptions_generic.push(cos);
                } else {
                    for d in &cos.domains.include {
                        self.cosmetic_exceptions_trie.insert(d, cos.clone());
                    }
                }
            } else if cos.domains.is_generic() {
                self.cosmetic_generic.push(cos);
            } else {
                for d in &cos.domains.include {
                    self.cosmetic_domain_trie.insert(d, cos.clone());
                }
            }
            return true;
        }

        if let Some(net) = ExtendedNetworkRule::parse(trimmed) {
            if net.remove_param.is_some() {
                self.stats.removeparam_rules += 1;
                self.removeparam_rules.push(net);
                return true;
            }
            match net.action {
                NetworkRuleAction::Block => {
                    self.stats.network_block_rules += 1;
                    if let Some(da) = net.domain_anchor.clone() {
                        self.block_domain_trie.insert(&da, net);
                    } else {
                        self.block_generic.push(net);
                    }
                }
                NetworkRuleAction::Allow => {
                    self.stats.network_allow_rules += 1;
                    if let Some(da) = net.domain_anchor.clone() {
                        self.allow_domain_trie.insert(&da, net);
                    } else {
                        self.allow_generic.push(net);
                    }
                }
            }
            return true;
        }

        false
    }

    /// Evaluate a network request against domain-trie rules, generic rules, exceptions, `$important`,
    /// and optional DNS CNAME chain for CNAME-uncloaking.
    pub fn evaluate_network(
        &self,
        req: &NetworkRequest<'_>,
        cname_chain: &[String],
    ) -> NetworkDecision {
        // 1. Check `$important` block rules first (they override normal `@@` exceptions).
        for rule in self.block_domain_trie.lookup_ancestors(req.request_host) {
            if rule.important && rule.matches(req) {
                return NetworkDecision::Block(rule.raw.clone());
            }
        }
        for rule in &self.block_generic {
            if rule.important && rule.matches(req) {
                return NetworkDecision::Block(rule.raw.clone());
            }
        }

        // 2. Check `@@` exception rules.
        for rule in self.allow_domain_trie.lookup_ancestors(req.request_host) {
            if rule.matches(req) {
                return NetworkDecision::AllowByException(rule.raw.clone());
            }
        }
        for rule in &self.allow_generic {
            if rule.matches(req) {
                return NetworkDecision::AllowByException(rule.raw.clone());
            }
        }

        // 3. Check normal block rules.
        for rule in self.block_domain_trie.lookup_ancestors(req.request_host) {
            if !rule.important && rule.matches(req) {
                return NetworkDecision::Block(rule.raw.clone());
            }
        }
        for rule in &self.block_generic {
            if !rule.important && rule.matches(req) {
                return NetworkDecision::Block(rule.raw.clone());
            }
        }

        // 4. CNAME-uncloaking check against known trackers and block trie.
        if !cname_chain.is_empty() {
            if let Some(m) = self.cname_uncloaker.uncloak(req.request_host, cname_chain) {
                return NetworkDecision::BlockCnameCloak(m);
            }
            for target in cname_chain {
                let uncloaked_req = NetworkRequest {
                    url: req.url,
                    request_host: target,
                    source_host: req.source_host,
                    resource_type: req.resource_type,
                };
                for rule in self.block_domain_trie.lookup_ancestors(target) {
                    if rule.matches(&uncloaked_req) {
                        return NetworkDecision::Block(rule.raw.clone());
                    }
                }
            }
        }

        NetworkDecision::Allow
    }

    /// Apply all matching `$removeparam` rules to `req.url`, returning `Some(cleaned_url)` if modified.
    pub fn apply_removeparam(&self, req: &NetworkRequest<'_>) -> Option<String> {
        let mut matchers = Vec::new();
        for rule in &self.removeparam_rules {
            if rule.action == NetworkRuleAction::Block && rule.matches(req) {
                if let Some(m) = &rule.remove_param {
                    matchers.push(m);
                }
            }
        }
        strip_url_params(req.url, &matchers)
    }

    /// Return active element-hiding CSS selectors for `host` (with `#@#` exceptions removed).
    pub fn cosmetic_selectors_for(&self, host: &str) -> Vec<String> {
        let mut excepted = HashSet::new();
        for r in self
            .cosmetic_exceptions_trie
            .lookup_ancestors(host)
            .into_iter()
            .chain(self.cosmetic_exceptions_generic.iter())
        {
            if r.domains.matches(host) {
                if let ExtendedCosmeticKind::ElementHideException(sel) = &r.kind {
                    excepted.insert(sel.as_str());
                }
            }
        }

        let mut selectors = Vec::new();
        let mut seen = HashSet::new();
        for r in self
            .cosmetic_domain_trie
            .lookup_ancestors(host)
            .into_iter()
            .chain(self.cosmetic_generic.iter())
        {
            if !r.domains.matches(host) {
                continue;
            }
            if let ExtendedCosmeticKind::ElementHide(sel) = &r.kind {
                if !excepted.contains(sel.as_str()) && seen.insert(sel.as_str()) {
                    selectors.push(sel.clone());
                }
            }
        }
        selectors
    }

    /// Build an injectable CSS stylesheet for `host` combining `##selector` and `##selector:style(...)`.
    pub fn cosmetic_stylesheet_for(&self, host: &str) -> String {
        let mut css = String::new();
        let hide_selectors = self.cosmetic_selectors_for(host);
        if !hide_selectors.is_empty() {
            css.push_str(&hide_selectors.join(", "));
            css.push_str(" { display: none !important; }\n");
        }

        let mut styles: BTreeMap<String, String> = BTreeMap::new();
        for r in self
            .cosmetic_domain_trie
            .lookup_ancestors(host)
            .into_iter()
            .chain(self.cosmetic_generic.iter())
        {
            if !r.domains.matches(host) {
                continue;
            }
            if let ExtendedCosmeticKind::StyleInject { selector, style } = &r.kind {
                styles.insert(selector.clone(), style.clone());
            }
        }
        for (sel, style) in styles {
            css.push_str(&format!("{sel} {{ {style} }}\n"));
        }
        css
    }

    /// Return compiled JavaScript snippets for all active `##+js(...)` rules on `host`
    /// (excluding `#@#+js(...)` exceptions).
    pub fn compiled_scriptlets_for(&self, host: &str) -> Vec<String> {
        let mut excepted = HashSet::new();
        for r in self
            .cosmetic_exceptions_trie
            .lookup_ancestors(host)
            .into_iter()
            .chain(self.cosmetic_exceptions_generic.iter())
        {
            if r.domains.matches(host) {
                if let ExtendedCosmeticKind::ScriptletException(call) = &r.kind {
                    excepted.insert(call.clone());
                }
            }
        }

        let mut scripts = Vec::new();
        for r in self
            .cosmetic_domain_trie
            .lookup_ancestors(host)
            .into_iter()
            .chain(self.cosmetic_generic.iter())
        {
            if !r.domains.matches(host) {
                continue;
            }
            if let ExtendedCosmeticKind::ScriptletInject(call) = &r.kind {
                if excepted.contains(call) {
                    continue;
                }
                if let Some(js) = self.scriptlets.compile(call) {
                    scripts.push(js);
                }
            }
        }
        scripts
    }
}
