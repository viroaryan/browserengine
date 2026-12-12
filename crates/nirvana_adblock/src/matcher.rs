//! Network request matching: patterns compiled once, requests prepared once, and rules found
//! through indexes instead of a scan over every rule.
//!
//! - `||domain^…` rules are indexed by their domain and found by walking the request host's
//!   label suffixes (`a.b.example.com` → `b.example.com` → `example.com` → `com`).
//! - Other rules are indexed by one "token" of their pattern: a run of letters and digits
//!   that the pattern pins between non-wildcard characters, so any URL the rule matches holds
//!   it as a whole token. A request looks up each token of its URL.
//! - The few rules with no such token are checked on every request.
//!
//! Matching works on bytes with no allocation, and the glob keeps a single backtrack point
//! (the last `*`), so no URL or rule can make it blow up.

use crate::filter::{ContentType, NetworkRule};
use nirvana_url::Url;
use std::collections::HashMap;

/// Checks if character is a separator according to ABP/uBlock spec.
#[inline]
pub fn is_separator(c: char) -> bool {
    !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '.' && c != '%'
}

#[inline]
fn is_separator_byte(b: u8) -> bool {
    !b.is_ascii_alphanumeric() && b != b'_' && b != b'-' && b != b'.' && b != b'%'
}

/// Matches a whole string against a wildcard pattern: `*` is any run of characters and `^` a
/// separator character or the end of the text.
pub fn match_wildcard(pattern: &str, text: &str) -> bool {
    glob(pattern.as_bytes(), text.as_bytes())
}

/// Iterative glob with one backtrack point: O(pattern × text) at worst, no recursion and no
/// allocation.
fn glob(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    loop {
        if pi < p.len() {
            match p[pi] {
                b'*' => {
                    pi += 1;
                    star = Some((pi, ti));
                    continue;
                }
                b'^' => {
                    if ti < t.len() && is_separator_byte(t[ti]) {
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                    if ti == t.len() {
                        pi += 1;
                        continue;
                    }
                }
                c => {
                    if ti < t.len() && t[ti] == c {
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                }
            }
        } else if ti == t.len() {
            return true;
        }
        match star {
            Some((sp, st)) if st < t.len() => {
                star = Some((sp, st + 1));
                pi = sp;
                ti = st + 1;
            }
            _ => return false,
        }
    }
}

/// Extracts the base domain (eTLD+1 approximation) from a hostname.
pub fn get_base_domain(host: &str) -> &str {
    let host = host.trim().trim_end_matches('.');
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        host
    } else {
        // Simple 2-part suffix heuristic (e.g. domain.com or subdomain.domain.com -> domain.com)
        // If second to last is "co" or "com" (e.g. google.co.uk), take last 3
        let n = parts.len();
        if parts[n - 2].len() <= 3 && n >= 3 {
            let start = host.find(parts[n - 3]).unwrap_or(0);
            &host[start..]
        } else {
            let start = host.find(parts[n - 2]).unwrap_or(0);
            &host[start..]
        }
    }
}

/// `host` equals `domain` or is a subdomain of it.
#[inline]
fn host_within(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

/// A request, prepared once for every rule that looks at it.
#[derive(Debug)]
pub struct Request {
    /// The URL, lowercased.
    url: String,
    host: String,
    /// Byte offset in `url` where the host starts.
    host_start: usize,
    doc_host: Option<String>,
    content_type: ContentType,
}

impl Request {
    /// `None` for addresses ad blockers don't filter (`data:`, `blob:`, `about:` ...).
    pub fn new(url: &Url, doc_origin: Option<&str>, content_type: ContentType) -> Option<Self> {
        if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
            return None;
        }
        let lower = url.as_str().to_ascii_lowercase();
        let host = url.host().unwrap_or("").trim_matches(['[', ']']).to_ascii_lowercase();
        let after_scheme = lower.find("://").map_or(0, |i| i + 3);
        let authority_end = lower[after_scheme..]
            .find(['/', '?', '#'])
            .map_or(lower.len(), |i| after_scheme + i);
        let host_start = lower[after_scheme..authority_end]
            .rfind(host.as_str())
            .map_or(after_scheme, |i| after_scheme + i);
        let doc_host = doc_origin
            .and_then(|d| Url::parse(d).ok())
            .and_then(|u| u.host().map(str::to_ascii_lowercase));
        Some(Self { url: lower, host, host_start, doc_host, content_type })
    }

    #[inline]
    fn after_host(&self) -> usize {
        self.host_start + self.host.len()
    }

    fn is_third_party(&self) -> Option<bool> {
        let doc = self.doc_host.as_deref()?;
        Some(get_base_domain(&self.host) != get_base_domain(doc))
    }
}

/// How a rule's pattern is matched.
#[derive(Debug, Clone)]
enum Matcher {
    /// `||domain` + the glob that must match from where the host ends.
    Domain { domain: String, rest: Vec<u8> },
    /// `||` with wildcards in the domain part: tried from each label start of the host.
    DomainGlob { glob: Vec<u8> },
    /// A glob over the whole lowercased URL.
    Url { glob: Vec<u8> },
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledRule {
    pub(crate) rule: NetworkRule,
    matcher: Matcher,
}

impl CompiledRule {
    pub(crate) fn new(rule: NetworkRule) -> Self {
        let pat = rule.pattern.as_str();
        let right_anchor = rule.is_right_anchor;
        let tail_star = |mut v: Vec<u8>| {
            if !right_anchor && v.last() != Some(&b'*') {
                v.push(b'*');
            }
            v
        };
        let matcher = if rule.is_domain_anchor {
            let split = pat.find(['^', '/', ':', '?']).unwrap_or(pat.len());
            let (domain, rest) = pat.split_at(split);
            if domain.is_empty() || domain.contains('*') || domain.ends_with('.') {
                Matcher::DomainGlob { glob: tail_star(pat.as_bytes().to_vec()) }
            } else {
                Matcher::Domain { domain: domain.to_string(), rest: tail_star(rest.as_bytes().to_vec()) }
            }
        } else {
            let mut g = Vec::with_capacity(pat.len() + 2);
            if !rule.is_left_anchor && !pat.starts_with('*') {
                g.push(b'*');
            }
            g.extend_from_slice(pat.as_bytes());
            Matcher::Url { glob: tail_star(g) }
        };
        Self { rule, matcher }
    }

    /// The longest token every URL this rule matches holds as a whole run of letters and
    /// digits, if the pattern pins one.
    fn token(&self) -> Option<&str> {
        let Matcher::Url { .. } = self.matcher else { return None };
        let p = self.rule.pattern.as_bytes();
        let mut best: Option<(usize, usize)> = None;
        let mut i = 0;
        while i < p.len() {
            if !p[i].is_ascii_alphanumeric() {
                i += 1;
                continue;
            }
            let start = i;
            while i < p.len() && p[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let bounded_left = if start == 0 { self.rule.is_left_anchor } else { p[start - 1] != b'*' };
            let bounded_right = if i == p.len() { self.rule.is_right_anchor } else { p[i] != b'*' };
            if bounded_left && bounded_right && i - start >= 2 && best.is_none_or(|(s, e)| i - start > e - s) {
                best = Some((start, i));
            }
        }
        best.map(|(s, e)| &self.rule.pattern[s..e])
    }

    fn options_match(&self, req: &Request) -> bool {
        let rule = &self.rule;
        if !req.content_type.matches(rule.content_types) {
            return false;
        }
        if let Some(want) = rule.third_party
            && let Some(is) = req.is_third_party()
            && is != want
        {
            return false;
        }
        if !rule.domains.is_empty() || !rule.excluded_domains.is_empty() {
            let Some(doc) = req.doc_host.as_deref() else { return false };
            if rule.excluded_domains.iter().any(|ex| host_within(doc, ex)) {
                return false;
            }
            if !rule.domains.is_empty() && !rule.domains.iter().any(|d| host_within(doc, d)) {
                return false;
            }
        }
        true
    }

    fn pattern_matches(&self, req: &Request) -> bool {
        let b = req.url.as_bytes();
        match &self.matcher {
            Matcher::Domain { domain, rest } => {
                host_within(&req.host, domain) && glob(rest, &b[req.after_host()..])
            }
            Matcher::DomainGlob { glob: g } => (req.host_start..req.after_host())
                .filter(|&i| i == req.host_start || b[i - 1] == b'.')
                .any(|i| glob(g, &b[i..])),
            Matcher::Url { glob: g } => glob(g, b),
        }
    }

    pub(crate) fn matches(&self, req: &Request) -> bool {
        self.options_match(req) && self.pattern_matches(req)
    }
}

/// Tokens of one URL looked up at most, so a huge query string costs a bounded amount.
const MAX_URL_TOKENS: usize = 4096;

/// Rules of one kind (block or allow), indexed for lookup.
#[derive(Debug, Default)]
pub(crate) struct RuleIndex {
    rules: Vec<CompiledRule>,
    by_domain: HashMap<String, Vec<u32>>,
    by_token: HashMap<String, Vec<u32>>,
    generic: Vec<u32>,
}

impl RuleIndex {
    pub(crate) fn push(&mut self, rule: NetworkRule) {
        let idx = self.rules.len() as u32;
        let compiled = CompiledRule::new(rule);
        if let Matcher::Domain { domain, .. } = &compiled.matcher {
            self.by_domain.entry(domain.clone()).or_default().push(idx);
        } else if let Some(tok) = compiled.token() {
            self.by_token.entry(tok.to_string()).or_default().push(idx);
        } else {
            self.generic.push(idx);
        }
        self.rules.push(compiled);
    }

    pub(crate) fn len(&self) -> usize {
        self.rules.len()
    }

    /// The first indexed rule matching the request, if any.
    pub(crate) fn find(&self, req: &Request) -> Option<&NetworkRule> {
        let hit = |i: &u32| {
            let r = &self.rules[*i as usize];
            r.matches(req).then_some(&r.rule)
        };
        let host = req.host.as_str();
        let mut at = 0;
        loop {
            if let Some(ids) = self.by_domain.get(&host[at..])
                && let Some(r) = ids.iter().find_map(hit)
            {
                return Some(r);
            }
            match host[at..].find('.') {
                Some(dot) => at += dot + 1,
                None => break,
            }
        }
        if !self.by_token.is_empty() {
            let b = req.url.as_bytes();
            let (mut i, mut looked) = (0, 0);
            while i < b.len() && looked < MAX_URL_TOKENS {
                if !b[i].is_ascii_alphanumeric() {
                    i += 1;
                    continue;
                }
                let s = i;
                while i < b.len() && b[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                looked += 1;
                if let Some(ids) = self.by_token.get(&req.url[s..i])
                    && let Some(r) = ids.iter().find_map(hit)
                {
                    return Some(r);
                }
            }
        }
        self.generic.iter().find_map(hit)
    }
}

/// Tests whether a single `NetworkRule` matches a target request.
pub fn rule_matches(
    rule: &NetworkRule,
    request_url: &Url,
    doc_origin: Option<&str>,
    content_type: ContentType,
) -> bool {
    let Some(req) = Request::new(request_url, doc_origin, content_type) else { return false };
    CompiledRule::new(rule.clone()).matches(&req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::FilterRule;
    use crate::parser::{parse_filter_list, parse_line};

    fn net(line: &str) -> NetworkRule {
        match parse_line(line) {
            Some(FilterRule::Network(r)) => r,
            other => panic!("{line}: {other:?}"),
        }
    }

    fn hit(line: &str, url: &str) -> bool {
        rule_matches(&net(line), &Url::parse(url).unwrap(), Some("https://site.example"), ContentType(ContentType::SCRIPT))
    }

    #[test]
    fn glob_basics() {
        assert!(match_wildcard("a*c", "abbbc"));
        assert!(match_wildcard("a^", "a"));
        assert!(match_wildcard("a^b", "a/b"));
        assert!(!match_wildcard("a^b", "a.b"));
        assert!(match_wildcard("*", ""));
        assert!(!match_wildcard("a*c", "abbb"));
        assert!(match_wildcard("**a**", "xxaxx"));
        assert!(match_wildcard("a*b*c", "aXbYbZc"));
    }

    #[test]
    fn glob_never_blows_up() {
        let text = "a".repeat(20_000);
        let pat = format!("{}b", "a*".repeat(50));
        let t = std::time::Instant::now();
        assert!(!match_wildcard(&pat, &text));
        assert!(t.elapsed().as_millis() < 500, "{:?}", t.elapsed());
    }

    #[test]
    fn domain_anchors() {
        assert!(hit("||ads.com^", "https://ads.com/x.js"));
        assert!(hit("||ads.com^", "https://cdn.ads.com/x.js"));
        assert!(hit("||ads.com^", "https://ads.com:8443/x.js"));
        assert!(hit("||ads.com^", "https://ads.com"));
        assert!(!hit("||ads.com^", "https://badads.com/x.js"));
        assert!(!hit("||ads.com^", "https://ads.com.evil.net/x.js"));
        assert!(!hit("||ads.com^", "https://news.example/?ref=ads.com"));
        assert!(hit("||ads.com/banner", "https://ads.com/banner/1.png"));
        assert!(!hit("||ads.com/banner", "https://ads.com/other/banner"));
        assert!(hit("||ads.com/b*.js", "https://ads.com/big/thing.js"));
        assert!(hit("||ads.com/x.js|", "https://ads.com/x.js"));
        assert!(!hit("||ads.com/x.js|", "https://ads.com/x.js?v=1"));
        // Wildcard and prefix domains.
        assert!(hit("||ads.*.com^", "https://ads.cdn.com/a"));
        assert!(hit("||track.", "https://track.example.org/p"));
        assert!(hit("||track.", "https://www.track.example.org/p"));
        assert!(!hit("||track.", "https://mytrack.example.org/p"));
    }

    #[test]
    fn plain_and_anchored_patterns() {
        assert!(hit("/ads/", "https://n.example/ads/1.png"));
        assert!(!hit("/ads/", "https://n.example/loads/1.png"));
        assert!(hit("ads", "https://n.example/loads/1.png"));
        assert!(hit("|https://n.example/a", "https://n.example/a/b"));
        assert!(!hit("|https://n.example/a", "https://x.n.example/a/b"));
        assert!(hit(".js|", "https://n.example/a.js"));
        assert!(!hit(".js|", "https://n.example/a.json"));
        assert!(hit("/pixel^", "https://n.example/pixel?u=1"));
        assert!(!hit("/pixel^", "https://n.example/pixels"));
        assert!(hit("banner*.gif", "https://n.example/banner/top.gif"));
        assert!(hit("ADS", "https://n.example/ADS/x"));
    }

    #[test]
    fn options_are_respected() {
        let url = Url::parse("https://cdn.tracker.net/t.js").unwrap();
        let r = net("||tracker.net^$domain=news.example|~sports.news.example");
        let ct = ContentType(ContentType::SCRIPT);
        assert!(rule_matches(&r, &url, Some("https://www.news.example/"), ct));
        assert!(!rule_matches(&r, &url, Some("https://sports.news.example/"), ct));
        assert!(!rule_matches(&r, &url, Some("https://other.example/"), ct));
        assert!(!rule_matches(&r, &url, None, ct));
        let fp = net("||tracker.net^$~third-party");
        assert!(rule_matches(&fp, &url, Some("https://tracker.net/"), ct));
        assert!(!rule_matches(&fp, &url, Some("https://news.example/"), ct));
    }

    #[test]
    fn non_network_urls_are_never_matched() {
        assert!(!hit("*", "data:text/plain,hello"));
        assert!(!hit("ads", "blob:https://n.example/ads"));
    }

    /// The index must find exactly what a scan over every rule finds.
    #[test]
    fn index_agrees_with_a_full_scan() {
        let rules: Vec<NetworkRule> = parse_filter_list(crate::rulesets::BUILTIN_RULESET)
            .into_iter()
            .chain(parse_filter_list(
                "||ads.com^\n/ads/\n/pixel^\n|https://n.example/a\n.js|\nbanner*.gif\n||track.\n||ads.*.com^\n\
                 /beacon?\n&utm_\n_ad_\n-ads-\n*/adserver/*\n||cdn.example/*/ad.js\n",
            ))
            .filter_map(|r| match r {
                FilterRule::Network(n) => Some(n),
                FilterRule::Cosmetic(_) => None,
            })
            .collect();
        assert!(rules.len() > 20);
        let mut index = RuleIndex::default();
        for r in &rules {
            index.push(r.clone());
        }
        let compiled: Vec<CompiledRule> = rules.iter().cloned().map(CompiledRule::new).collect();
        let hosts = [
            "ads.com", "x.ads.com", "n.example", "track.foo.org", "ads.cdn.com", "www.google-analytics.com",
            "static.criteo.net", "cdn.taboola.com", "doubleclick.net", "a.b.c.d.example", "cdn.example",
            "news.example", "127.0.0.1",
        ];
        let paths = [
            "/", "/ads/1.png", "/loads/x", "/a/b", "/x.js", "/x.json", "/pixel?u=1", "/pixels", "/banner/top.gif",
            "/beacon?x=1", "/p?a=1&utm_source=z", "/i_ad_1.png", "/top-ads-box", "/q/adserver/r", "/v/1/ad.js",
            "/analytics.js", "/js/ld/ld.js", "/libtrc/ad.js", "/gampad/ads?x", "/pagead/js/adsbygoogle.js",
        ];
        let docs = [None, Some("https://news.example/"), Some("https://ads.com/")];
        let types = [ContentType::SCRIPT, ContentType::IMAGE, ContentType::XMLHTTPREQUEST, ContentType::SUBDOCUMENT];
        let mut checked = 0;
        let mut matched = 0;
        for h in hosts {
            for p in paths {
                let url = Url::parse(&format!("https://{h}{p}")).unwrap();
                for d in docs {
                    for t in types {
                        let req = Request::new(&url, d, ContentType(t)).unwrap();
                        let scan = compiled.iter().any(|c| c.matches(&req));
                        assert_eq!(index.find(&req).is_some(), scan, "{url:?} doc={d:?} type={t}");
                        checked += 1;
                        matched += scan as usize;
                    }
                }
            }
        }
        assert!(matched > 50 && matched < checked, "{matched}/{checked}");
    }
}
