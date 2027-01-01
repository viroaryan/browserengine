//! The Public Suffix List (<https://publicsuffix.org>), and the one answer the engine
//! gives to "which part of this host is the site?".
//!
//! Cookies (RFC 6265 §5.3 step 5), SameSite and partitioned-cookie keys, process
//! isolation, adblock `$third-party` rules and history grouping all ask that question.
//! Each used to carry its own short list of suffixes, so they could disagree: one list
//! lacked `github.io`, so `alice.github.io` and `bob.github.io` counted as one site.
//! They all ask here now.
//!
//! The list is the whole PSL (ICANN and private sections), compiled in from
//! `data/public_suffix_list.dat` and indexed on first use. Matching follows the PSL
//! algorithm: the longest matching rule wins, `*.x` matches one label under `x`, an
//! exception rule `!a.x` wins over both and makes `x` the suffix, and an unknown TLD
//! is a suffix by the implicit `*` rule.
//!
//! Host names are compared in lowercase as given. The list's internationalized rules
//! are in Unicode, so they match Unicode host names; a host in its `xn--` form falls
//! back to the rules for its ASCII labels (for most such names, the TLD).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::OnceLock;

static LIST: &str = include_str!("../data/public_suffix_list.dat");

/// Which section of the list a rule is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// Registry-run suffixes (`com`, `co.uk`, `*.ck`).
    Icann,
    /// Suffixes that companies hand out to their users (`github.io`, `vercel.app`).
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Exact,
    Wildcard,
    Exception,
}

struct Rules {
    /// Rule text without `*.` or `!` → (kind, section). A name can carry both an exact
    /// and a wildcard rule (`ck` is not listed, `*.ck` is; `kawasaki.jp` and
    /// `*.kawasaki.jp` both are), so each kind has its own map.
    exact: HashMap<&'static str, Section>,
    wildcard: HashMap<&'static str, Section>,
    exception: HashMap<&'static str, Section>,
    all: Vec<(&'static str, Kind, Section)>,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let mut r = Rules {
            exact: HashMap::with_capacity(10_000),
            wildcard: HashMap::new(),
            exception: HashMap::new(),
            all: Vec::with_capacity(10_700),
        };
        let mut section = Section::Icann;
        for line in LIST.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("//") {
                if line.contains("BEGIN PRIVATE DOMAINS") {
                    section = Section::Private;
                } else if line.contains("BEGIN ICANN DOMAINS") {
                    section = Section::Icann;
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix('!') {
                r.exception.insert(rest, section);
                r.all.push((rest, Kind::Exception, section));
            } else if let Some(rest) = line.strip_prefix("*.") {
                r.wildcard.insert(rest, section);
                r.all.push((rest, Kind::Wildcard, section));
            } else {
                r.exact.insert(line, section);
                r.all.push((line, Kind::Exact, section));
            }
        }
        r
    })
}

/// Every rule of one section as the list writes it (`co.uk`, `*.ck`, `!www.ck`).
pub fn rules_in(section: Section) -> impl Iterator<Item = String> {
    rules().all.iter().filter(move |(_, _, s)| *s == section).map(|(name, kind, _)| match kind {
        Kind::Exact => (*name).to_string(),
        Kind::Wildcard => format!("*.{name}"),
        Kind::Exception => format!("!{name}"),
    })
}

/// `host` in lowercase without a trailing dot, or `None` for an IP address, an empty
/// name or one with an empty label.
fn normalize(host: &str) -> Option<String> {
    let h = host.trim().trim_end_matches('.').to_lowercase();
    let bare = h.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(&h);
    if h.is_empty() || bare.parse::<IpAddr>().is_ok() || h.split('.').any(str::is_empty) {
        return None;
    }
    Some(h)
}

/// The number of labels in `host`'s public suffix (1 or more), under the ICANN rules
/// and, when `private` is set, the private ones too. `host` must be normalized.
fn suffix_labels(h: &str, private: bool) -> usize {
    let r = rules();
    let counts = |s: Option<&Section>| s.is_some_and(|s| private || *s == Section::Icann);
    let labels = h.split('.').count();
    let mut best = 1; // the implicit `*` rule
    // Each suffix of `h`, longest first: "a.b.c", "b.c", "c".
    let mut start = 0;
    for n in (1..=labels).rev() {
        let cand = &h[start..];
        if counts(r.exception.get(cand)) {
            return n - 1;
        }
        if counts(r.exact.get(cand)) {
            best = best.max(n);
        }
        // `*.cand` covers one more label, when there is one.
        if n < labels && counts(r.wildcard.get(cand)) {
            best = best.max(n + 1);
        }
        start += cand.find('.').map_or(cand.len(), |i| i + 1);
    }
    best
}

/// The last `n` labels of `h`.
fn last_labels(h: &str, n: usize) -> &str {
    let mut cut = h.len();
    for _ in 0..n {
        match h[..cut].rfind('.') {
            Some(i) => cut = i,
            None => return h,
        }
    }
    &h[cut + 1..]
}

/// `host`'s public suffix (ICANN and private rules): `co.uk` for `www.bbc.co.uk`,
/// `github.io` for `alice.github.io`. `None` for an IP address or an empty name.
pub fn public_suffix(host: &str) -> Option<String> {
    let h = normalize(host)?;
    let n = suffix_labels(&h, true);
    Some(last_labels(&h, n).to_string())
}

/// The registrable domain (eTLD+1): the public suffix and one label before it.
/// `None` for an IP address, an empty name, or a host that is itself a public suffix.
pub fn registrable_domain(host: &str) -> Option<String> {
    registrable_domain_in(host, true)
}

/// [`registrable_domain`] with the private section switched on or off. Cookie and
/// site checks use it on; a caller that wants registry domains only can turn it off.
pub fn registrable_domain_in(host: &str, private: bool) -> Option<String> {
    let h = normalize(host)?;
    let n = suffix_labels(&h, private);
    if h.split('.').count() <= n {
        return None;
    }
    Some(last_labels(&h, n + 1).to_string())
}

/// The site of `host` as a string key: its registrable domain, or the host itself
/// (lowercased, trailing dot removed) when it has none (an IP address, `localhost`,
/// or a public suffix such as `github.io`).
pub fn site(host: &str) -> String {
    registrable_domain(host).unwrap_or_else(|| {
        let h = host.trim().trim_end_matches('.').to_lowercase();
        h.strip_prefix('[').and_then(|s| s.strip_suffix(']')).map(str::to_string).unwrap_or(h)
    })
}

/// Whether `host` is itself a public suffix (`com`, `co.uk`, `github.io`, an unknown
/// TLD). An IP address is not.
pub fn is_public_suffix(host: &str) -> bool {
    match normalize(host) {
        Some(h) => suffix_labels(&h, true) >= h.split('.').count(),
        None => false,
    }
}

/// [`is_public_suffix`] with the private section switched on or off.
pub fn is_public_suffix_in(host: &str, private: bool) -> bool {
    match normalize(host) {
        Some(h) => suffix_labels(&h, private) >= h.split('.').count(),
        None => false,
    }
}

/// Whether two hosts are the same site (the same [`site`] key).
pub fn same_site(a: &str, b: &str) -> bool {
    site(a) == site(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_is_complete() {
        // The real list has about 10,600 rules across both sections.
        assert!(rules().all.len() > 9_000);
        assert!(rules_in(Section::Private).any(|r| r == "github.io"));
        assert!(rules_in(Section::Icann).any(|r| r == "*.ck"));
        assert!(rules_in(Section::Icann).any(|r| r == "!www.ck"));
    }

    #[test]
    fn last_labels_counts_from_the_end() {
        assert_eq!(last_labels("a.b.c", 1), "c");
        assert_eq!(last_labels("a.b.c", 2), "b.c");
        assert_eq!(last_labels("a.b.c", 3), "a.b.c");
        assert_eq!(last_labels("a.b.c", 9), "a.b.c");
    }
}
