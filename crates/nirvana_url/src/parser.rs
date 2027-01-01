//! The WHATWG URL Standard's basic URL parser (§4.4), host parser (§3.5) and
//! serializer (§4.5), and the state overrides the `URL` setters use (§6.1).
//!
//! The parser is the standard's state machine over code points: it keeps credentials,
//! percent-encodes what each component's encode set says (so `a b` becomes `a%20b`
//! instead of failing), reads IPv4 hosts in every form browsers accept (`0x7f.1`,
//! `2130706433`, octal), compresses IPv6 hosts, turns internationalized domain labels
//! into their `xn--` form, keeps `//` empty path segments, and resolves relative
//! references against a base the same way for every scheme.

use crate::error::UrlError;

/// A parsed absolute URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    scheme: String,
    username: String,
    password: String,
    /// The serialized host (`example.com`, `127.0.0.1`, `[::1]`, an opaque host), or
    /// `None` when the URL has no host. A `file:` URL's empty host is `Some("")`.
    host: Option<String>,
    /// The port, or `None` for the scheme's default (or none).
    port: Option<u16>,
    /// The serialized path: `/a/b` for a list path, the text itself for an opaque path.
    path: String,
    opaque_path: bool,
    query: Option<String>,
    fragment: Option<String>,
}

/// Which component a setter changes (URL Standard §6.1 "state override").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlComponent {
    Protocol,
    Username,
    Password,
    Host,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    SchemeStart,
    Scheme,
    NoScheme,
    SpecialRelativeOrAuthority,
    PathOrAuthority,
    Relative,
    RelativeSlash,
    SpecialAuthoritySlashes,
    SpecialAuthorityIgnoreSlashes,
    Authority,
    Host,
    Hostname,
    Port,
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    OpaquePath,
    Query,
    Fragment,
}

/// The working URL record: the path as a list while parsing.
#[derive(Clone, Debug)]
struct Record {
    scheme: String,
    username: String,
    password: String,
    host: Option<String>,
    port: Option<u16>,
    path: Vec<String>,
    opaque: Option<String>,
    query: Option<String>,
    fragment: Option<String>,
}

impl Record {
    fn empty() -> Self {
        Self {
            scheme: String::new(),
            username: String::new(),
            password: String::new(),
            host: None,
            port: None,
            path: Vec::new(),
            opaque: None,
            query: None,
            fragment: None,
        }
    }

    fn from_url(u: &Url) -> Self {
        let (path, opaque) = if u.opaque_path {
            (Vec::new(), Some(u.path.clone()))
        } else if u.path.is_empty() {
            (Vec::new(), None)
        } else {
            (u.path[1..].split('/').map(str::to_string).collect(), None)
        };
        Self {
            scheme: u.scheme.clone(),
            username: u.username.clone(),
            password: u.password.clone(),
            host: u.host.clone(),
            port: u.port,
            path,
            opaque,
            query: u.query.clone(),
            fragment: u.fragment.clone(),
        }
    }

    fn into_url(self) -> Url {
        let (path, opaque_path) = match self.opaque {
            Some(p) => (p, true),
            None => {
                let mut s = String::new();
                for seg in &self.path {
                    s.push('/');
                    s.push_str(seg);
                }
                (s, false)
            }
        };
        Url {
            scheme: self.scheme,
            username: self.username,
            password: self.password,
            host: self.host,
            port: self.port,
            path,
            opaque_path,
            query: self.query,
            fragment: self.fragment,
        }
    }

    fn is_special(&self) -> bool {
        is_special_scheme(&self.scheme)
    }

    fn includes_credentials(&self) -> bool {
        !self.username.is_empty() || !self.password.is_empty()
    }

    /// URL Standard "shorten a URL's path".
    fn shorten_path(&mut self) {
        if self.scheme == "file" && self.path.len() == 1 && is_normalized_windows_drive_letter(&self.path[0]) {
            return;
        }
        self.path.pop();
    }
}

pub(crate) fn is_special_scheme(s: &str) -> bool {
    matches!(s, "ftp" | "file" | "http" | "https" | "ws" | "wss")
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "ftp" => Some(21),
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

// ---- Percent-encode sets (§1.3) ----------------------------------------------------

fn in_c0_control_set(c: char) -> bool {
    (c as u32) < 0x20 || (c as u32) > 0x7E
}
fn in_fragment_set(c: char) -> bool {
    in_c0_control_set(c) || matches!(c, ' ' | '"' | '<' | '>' | '`')
}
fn in_query_set(c: char) -> bool {
    in_c0_control_set(c) || matches!(c, ' ' | '"' | '#' | '<' | '>')
}
fn in_special_query_set(c: char) -> bool {
    in_query_set(c) || c == '\''
}
fn in_path_set(c: char) -> bool {
    in_query_set(c) || matches!(c, '?' | '^' | '`' | '{' | '}')
}
fn in_userinfo_set(c: char) -> bool {
    in_path_set(c) || matches!(c, '/' | ':' | ';' | '=' | '@' | '[' | '\\' | ']' | '|')
}

fn push_encoded(out: &mut String, c: char, set: fn(char) -> bool) {
    if set(c) {
        let mut buf = [0u8; 4];
        for b in c.encode_utf8(&mut buf).bytes() {
            out.push_str(&format!("%{b:02X}"));
        }
    } else {
        out.push(c);
    }
}

fn encode_all(s: &str, set: fn(char) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        push_encoded(&mut out, c, set);
    }
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---- Hosts (§3) ----------------------------------------------------------------------

fn is_forbidden_host_cp(c: char) -> bool {
    matches!(
        c,
        '\0' | '\t' | '\n' | '\r' | ' ' | '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|'
    )
}
fn is_forbidden_domain_cp(c: char) -> bool {
    is_forbidden_host_cp(c) || (c as u32) <= 0x1F || c == '%' || c == '\u{7F}'
}

/// The host parser: the serialized host, or an error.
fn parse_host(input: &str, not_special: bool) -> Result<String, UrlError> {
    if let Some(rest) = input.strip_prefix('[') {
        let inner = rest.strip_suffix(']').ok_or(UrlError::InvalidHost)?;
        let pieces = parse_ipv6(inner).ok_or(UrlError::InvalidHost)?;
        return Ok(format!("[{}]", serialize_ipv6(&pieces)));
    }
    if not_special {
        // An opaque host.
        if input.chars().any(|c| is_forbidden_host_cp(c) && c != '%') {
            return Err(UrlError::InvalidHost);
        }
        return Ok(encode_all(input, in_c0_control_set));
    }
    let domain = String::from_utf8_lossy(&percent_decode(input)).into_owned();
    let ascii = domain_to_ascii(&domain).ok_or(UrlError::InvalidHost)?;
    if ascii.is_empty() || ascii.chars().any(is_forbidden_domain_cp) {
        return Err(UrlError::InvalidHost);
    }
    if ends_in_a_number(&ascii) {
        let v4 = parse_ipv4(&ascii).ok_or(UrlError::InvalidHost)?;
        return Ok(format!("{}.{}.{}.{}", v4 >> 24, (v4 >> 16) & 255, (v4 >> 8) & 255, v4 & 255));
    }
    Ok(ascii)
}

/// UTS #46 ToASCII, as far as the engine needs it: full-stop variants become `.`,
/// code points are lowercased, soft hyphens and zero-width joiners are dropped, and
/// each label with non-ASCII code points becomes Punycode (`bücher.de` →
/// `xn--bcher-kva.de`). `None` when a label can't be encoded.
fn domain_to_ascii(domain: &str) -> Option<String> {
    let mapped: String = domain
        .chars()
        .map(|c| match c {
            '\u{3002}' | '\u{FF0E}' | '\u{FF61}' => '.',
            _ => c,
        })
        .flat_map(char::to_lowercase)
        .filter(|&c| !matches!(c, '\u{AD}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'))
        .collect();
    if mapped.is_ascii() {
        return Some(mapped);
    }
    let mut out = Vec::new();
    for label in mapped.split('.') {
        if label.is_ascii() {
            out.push(label.to_string());
        } else {
            out.push(format!("xn--{}", punycode_encode(label)?));
        }
    }
    Some(out.join("."))
}

/// RFC 3492 Punycode encoding of one label.
fn punycode_encode(input: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    fn adapt(mut delta: u32, num_points: u32, first: bool) -> u32 {
        delta = if first { delta / DAMP } else { delta / 2 };
        delta += delta / num_points;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (((BASE - TMIN + 1) * delta) / (delta + SKEW))
    }
    fn digit(d: u32) -> char {
        (if d < 26 { b'a' + d as u8 } else { b'0' + (d - 26) as u8 }) as char
    }
    let cps: Vec<u32> = input.chars().map(|c| c as u32).collect();
    let mut out: String = input.chars().filter(char::is_ascii).collect();
    let b = out.len() as u32;
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    while (h as usize) < cps.len() {
        let m = *cps.iter().filter(|&&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in &cps {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

fn ends_in_a_number(s: &str) -> bool {
    let mut parts: Vec<&str> = s.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let last = parts.last().copied().unwrap_or("");
    if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    parse_ipv4_number(last).is_some()
}

fn parse_ipv4_number(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let (digits, radix) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (h, 16)
    } else if s.len() > 1 && s.starts_with('0') {
        (&s[1..], 8)
    } else {
        (s, 10)
    };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    // A part too big for u64 is far above any valid part, so it fails the range check.
    Some(u64::from_str_radix(digits, radix).unwrap_or(u64::MAX))
}

fn parse_ipv4(s: &str) -> Option<u32> {
    let mut parts: Vec<&str> = s.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let nums: Vec<u64> = parts.iter().map(|p| parse_ipv4_number(p)).collect::<Option<_>>()?;
    let (last, rest) = nums.split_last()?;
    if rest.iter().any(|&n| n > 255) {
        return None;
    }
    if *last >= 256u64.pow(5 - nums.len() as u32) {
        return None;
    }
    let mut v = *last;
    for (i, &n) in rest.iter().enumerate() {
        v += n * 256u64.pow(3 - i as u32);
    }
    u32::try_from(v).ok()
}

fn parse_ipv6(input: &str) -> Option<[u16; 8]> {
    let c: Vec<char> = input.chars().collect();
    let mut a = [0u16; 8];
    let mut piece = 0usize;
    let mut compress: Option<usize> = None;
    let mut p = 0usize;
    if c.first() == Some(&':') {
        if c.get(1) != Some(&':') {
            return None;
        }
        p += 2;
        piece += 1;
        compress = Some(piece);
    }
    while p < c.len() {
        if piece == 8 {
            return None;
        }
        if c[p] == ':' {
            if compress.is_some() {
                return None;
            }
            p += 1;
            piece += 1;
            compress = Some(piece);
            continue;
        }
        let (mut value, mut len) = (0u32, 0usize);
        while len < 4 && p < c.len() && c[p].is_ascii_hexdigit() {
            value = value * 16 + c[p].to_digit(16)?;
            p += 1;
            len += 1;
        }
        if p < c.len() && c[p] == '.' {
            if len == 0 {
                return None;
            }
            p -= len;
            if piece > 6 {
                return None;
            }
            let mut seen = 0;
            while p < c.len() {
                let mut v4: Option<u32> = None;
                if seen > 0 {
                    if c[p] == '.' && seen < 4 {
                        p += 1;
                    } else {
                        return None;
                    }
                }
                if p >= c.len() || !c[p].is_ascii_digit() {
                    return None;
                }
                while p < c.len() && c[p].is_ascii_digit() {
                    let n = c[p].to_digit(10)?;
                    v4 = match v4 {
                        None => Some(n),
                        Some(0) => return None,
                        Some(x) => Some(x * 10 + n),
                    };
                    if v4? > 255 {
                        return None;
                    }
                    p += 1;
                }
                a[piece] = (u32::from(a[piece]) * 256 + v4?) as u16;
                seen += 1;
                if seen == 2 || seen == 4 {
                    piece += 1;
                }
            }
            if seen != 4 {
                return None;
            }
            break;
        } else if p < c.len() && c[p] == ':' {
            p += 1;
            if p >= c.len() {
                return None;
            }
        } else if p < c.len() {
            return None;
        }
        a[piece] = value as u16;
        piece += 1;
    }
    if let Some(cp) = compress {
        let mut swaps = piece - cp;
        piece = 7;
        while piece != 0 && swaps > 0 {
            a.swap(piece, cp + swaps - 1);
            piece -= 1;
            swaps -= 1;
        }
    } else if piece != 8 {
        return None;
    }
    Some(a)
}

fn serialize_ipv6(a: &[u16; 8]) -> String {
    // The first longest run of two or more zero pieces is compressed.
    let (mut best, mut best_len, mut i) = (None, 1usize, 0usize);
    while i < 8 {
        if a[i] == 0 {
            let start = i;
            while i < 8 && a[i] == 0 {
                i += 1;
            }
            if i - start > best_len {
                best = Some(start);
                best_len = i - start;
            }
        } else {
            i += 1;
        }
    }
    let mut out = String::new();
    let mut ignore0 = false;
    for (idx, &p) in a.iter().enumerate() {
        if ignore0 && p == 0 {
            continue;
        }
        ignore0 = false;
        if best == Some(idx) {
            out.push_str(if idx == 0 { "::" } else { ":" });
            ignore0 = true;
            continue;
        }
        out.push_str(&format!("{p:x}"));
        if idx != 7 {
            out.push(':');
        }
    }
    out
}

// ---- Windows drive letters and dot segments (§4.2) -----------------------------------

fn is_windows_drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && (b[1] == b':' || b[1] == b'|')
}
fn is_normalized_windows_drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}
fn starts_with_windows_drive_letter(c: &[char]) -> bool {
    c.len() >= 2
        && c[0].is_ascii_alphabetic()
        && (c[1] == ':' || c[1] == '|')
        && (c.len() == 2 || matches!(c[2], '/' | '\\' | '?' | '#'))
}

/// A single-dot segment is `.` or `%2e`, any case.
fn is_single_dot(seg: &str) -> bool {
    seg == "." || seg.eq_ignore_ascii_case("%2e")
}

/// A double-dot segment is `..`, `.%2e`, `%2e.` or `%2e%2e`, any case. Servers decode
/// `%2e`, so `/app/%2e%2e/` left alone would name `/` to them while reading as inside
/// `/app/` here.
fn is_double_dot(seg: &str) -> bool {
    matches!(seg.len(), 2 | 4 | 6) && {
        let s = seg.to_ascii_lowercase();
        matches!(s.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e")
    }
}

// ---- The basic URL parser (§4.4) -----------------------------------------------------

/// How a parse ended. A setter ignores a failure; a state override can also stop early
/// without changing anything, which is `Done` too.
enum Outcome {
    Done,
    Failed(UrlError),
}

fn basic_parse(input: &str, base: Option<&Record>, url: &mut Record, state_override: Option<State>) -> Outcome {
    let input = if state_override.is_none() {
        input.trim_matches(|c: char| (c as u32) <= 0x20)
    } else {
        input
    };
    let chars: Vec<char> = input.chars().filter(|&c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let mut state = state_override.unwrap_or(State::SchemeStart);
    let mut buffer = String::new();
    let (mut at_sign_seen, mut inside_brackets, mut password_token_seen) = (false, false, false);
    let mut p: isize = 0;
    let len = chars.len() as isize;
    let rest = |from: isize| -> &[char] {
        let f = (from.max(0) as usize).min(chars.len());
        &chars[f..]
    };
    loop {
        let c: Option<char> = if (0..len).contains(&p) { Some(chars[p as usize]) } else { None };
        let at = p;
        match state {
            State::SchemeStart => match c {
                Some(ch) if ch.is_ascii_alphabetic() => {
                    buffer.push(ch.to_ascii_lowercase());
                    state = State::Scheme;
                }
                _ if state_override.is_none() => {
                    state = State::NoScheme;
                    p -= 1;
                }
                _ => return Outcome::Failed(UrlError::InvalidScheme),
            },
            State::Scheme => match c {
                Some(ch) if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') => {
                    buffer.push(ch.to_ascii_lowercase());
                }
                Some(':') => {
                    if state_override.is_some()
                        && (url.is_special() != is_special_scheme(&buffer)
                            || ((url.includes_credentials() || url.port.is_some()) && buffer == "file")
                            || (url.scheme == "file" && url.host.as_deref() == Some("")))
                    {
                        return Outcome::Done;
                    }
                    url.scheme = std::mem::take(&mut buffer);
                    if state_override.is_some() {
                        if url.port.is_some() && url.port == default_port(&url.scheme) {
                            url.port = None;
                        }
                        return Outcome::Done;
                    }
                    if url.scheme == "file" {
                        state = State::File;
                    } else if url.is_special() && base.is_some_and(|b| b.scheme == url.scheme) {
                        state = State::SpecialRelativeOrAuthority;
                    } else if url.is_special() {
                        state = State::SpecialAuthoritySlashes;
                    } else if rest(p + 1).first() == Some(&'/') {
                        state = State::PathOrAuthority;
                        p += 1;
                    } else {
                        url.opaque = Some(String::new());
                        state = State::OpaquePath;
                    }
                }
                _ if state_override.is_none() => {
                    buffer.clear();
                    state = State::NoScheme;
                    p = -1;
                }
                _ => return Outcome::Failed(UrlError::InvalidScheme),
            },
            State::NoScheme => {
                let Some(b) = base else {
                    return Outcome::Failed(if chars.first() == Some(&':') {
                        UrlError::InvalidScheme
                    } else {
                        UrlError::MissingScheme
                    });
                };
                if b.opaque.is_some() && c != Some('#') {
                    return Outcome::Failed(UrlError::MissingScheme);
                } else if b.opaque.is_some() {
                    url.scheme = b.scheme.clone();
                    url.opaque = b.opaque.clone();
                    url.query = b.query.clone();
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else if b.scheme != "file" {
                    state = State::Relative;
                    p -= 1;
                } else {
                    state = State::File;
                    p -= 1;
                }
            }
            State::SpecialRelativeOrAuthority => {
                if c == Some('/') && rest(p + 1).first() == Some(&'/') {
                    state = State::SpecialAuthorityIgnoreSlashes;
                    p += 1;
                } else {
                    state = State::Relative;
                    p -= 1;
                }
            }
            State::PathOrAuthority => {
                if c == Some('/') {
                    state = State::Authority;
                } else {
                    state = State::Path;
                    p -= 1;
                }
            }
            State::Relative => {
                let Some(b) = base else { return Outcome::Failed(UrlError::MissingScheme) };
                url.scheme = b.scheme.clone();
                if c == Some('/') || (url.is_special() && c == Some('\\')) {
                    state = State::RelativeSlash;
                } else {
                    url.username = b.username.clone();
                    url.password = b.password.clone();
                    url.host = b.host.clone();
                    url.port = b.port;
                    url.path = b.path.clone();
                    url.query = b.query.clone();
                    match c {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = State::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = State::Fragment;
                        }
                        Some(_) => {
                            url.query = None;
                            url.shorten_path();
                            state = State::Path;
                            p -= 1;
                        }
                        None => {}
                    }
                }
            }
            State::RelativeSlash => {
                if url.is_special() && (c == Some('/') || c == Some('\\')) {
                    state = State::SpecialAuthorityIgnoreSlashes;
                } else if c == Some('/') {
                    state = State::Authority;
                } else {
                    let Some(b) = base else { return Outcome::Failed(UrlError::MissingScheme) };
                    url.username = b.username.clone();
                    url.password = b.password.clone();
                    url.host = b.host.clone();
                    url.port = b.port;
                    state = State::Path;
                    p -= 1;
                }
            }
            State::SpecialAuthoritySlashes => {
                if c == Some('/') && rest(p + 1).first() == Some(&'/') {
                    p += 1;
                } else {
                    p -= 1;
                }
                state = State::SpecialAuthorityIgnoreSlashes;
            }
            State::SpecialAuthorityIgnoreSlashes => {
                if c != Some('/') && c != Some('\\') {
                    state = State::Authority;
                    p -= 1;
                }
            }
            State::Authority => {
                let ends = matches!(c, None | Some('/' | '?' | '#')) || (url.is_special() && c == Some('\\'));
                if c == Some('@') {
                    if at_sign_seen {
                        buffer.insert_str(0, "%40");
                    }
                    at_sign_seen = true;
                    for ch in buffer.chars() {
                        if ch == ':' && !password_token_seen {
                            password_token_seen = true;
                            continue;
                        }
                        if password_token_seen {
                            push_encoded(&mut url.password, ch, in_userinfo_set);
                        } else {
                            push_encoded(&mut url.username, ch, in_userinfo_set);
                        }
                    }
                    buffer.clear();
                } else if ends {
                    if at_sign_seen && buffer.is_empty() {
                        return Outcome::Failed(UrlError::InvalidHost);
                    }
                    p -= buffer.chars().count() as isize + 1;
                    buffer.clear();
                    state = State::Host;
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::Host | State::Hostname => {
                if state_override.is_some() && url.scheme == "file" {
                    p -= 1;
                    state = State::FileHost;
                } else if c == Some(':') && !inside_brackets {
                    if buffer.is_empty() {
                        return Outcome::Failed(UrlError::InvalidHost);
                    }
                    if state_override == Some(State::Hostname) {
                        return Outcome::Failed(UrlError::InvalidHost);
                    }
                    match parse_host(&buffer, !url.is_special()) {
                        Ok(h) => url.host = Some(h),
                        Err(e) => return Outcome::Failed(e),
                    }
                    buffer.clear();
                    state = State::Port;
                } else if matches!(c, None | Some('/' | '?' | '#')) || (url.is_special() && c == Some('\\')) {
                    p -= 1;
                    if url.is_special() && buffer.is_empty() {
                        return Outcome::Failed(UrlError::InvalidHost);
                    } else if state_override.is_some()
                        && buffer.is_empty()
                        && (url.includes_credentials() || url.port.is_some())
                    {
                        return Outcome::Done;
                    }
                    match parse_host(&buffer, !url.is_special()) {
                        Ok(h) => url.host = Some(h),
                        Err(e) => return Outcome::Failed(e),
                    }
                    buffer.clear();
                    state = State::PathStart;
                    if state_override.is_some() {
                        return Outcome::Done;
                    }
                } else if let Some(ch) = c {
                    if ch == '[' {
                        inside_brackets = true;
                    } else if ch == ']' {
                        inside_brackets = false;
                    }
                    buffer.push(ch);
                }
            }
            State::Port => {
                if let Some(d) = c.filter(char::is_ascii_digit) {
                    buffer.push(d);
                } else if matches!(c, None | Some('/' | '?' | '#'))
                    || (url.is_special() && c == Some('\\'))
                    || state_override.is_some()
                {
                    if !buffer.is_empty() {
                        let digits = buffer.trim_start_matches('0');
                        let port: u32 = if digits.len() > 5 { u32::MAX } else { digits.parse().unwrap_or(0) };
                        if port > 65535 {
                            return Outcome::Failed(UrlError::InvalidPort);
                        }
                        let port = port as u16;
                        url.port = if default_port(&url.scheme) == Some(port) { None } else { Some(port) };
                        buffer.clear();
                        if state_override.is_some() {
                            return Outcome::Done;
                        }
                    }
                    if state_override.is_some() {
                        return Outcome::Failed(UrlError::InvalidPort);
                    }
                    state = State::PathStart;
                    p -= 1;
                } else {
                    return Outcome::Failed(UrlError::InvalidPort);
                }
            }
            State::File => {
                url.scheme = "file".to_string();
                url.host = Some(String::new());
                if c == Some('/') || c == Some('\\') {
                    state = State::FileSlash;
                } else if let Some(b) = base.filter(|b| b.scheme == "file") {
                    url.host = b.host.clone();
                    url.path = b.path.clone();
                    url.query = b.query.clone();
                    match c {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = State::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = State::Fragment;
                        }
                        Some(_) => {
                            url.query = None;
                            if starts_with_windows_drive_letter(rest(p)) {
                                url.path.clear();
                            } else {
                                url.shorten_path();
                            }
                            state = State::Path;
                            p -= 1;
                        }
                        None => {}
                    }
                } else {
                    state = State::Path;
                    p -= 1;
                }
            }
            State::FileSlash => {
                if c == Some('/') || c == Some('\\') {
                    state = State::FileHost;
                } else {
                    if let Some(b) = base.filter(|b| b.scheme == "file") {
                        url.host = b.host.clone();
                        if !starts_with_windows_drive_letter(rest(p))
                            && b.path.first().is_some_and(|s| is_normalized_windows_drive_letter(s))
                        {
                            url.path.push(b.path[0].clone());
                        }
                    }
                    state = State::Path;
                    p -= 1;
                }
            }
            State::FileHost => {
                if matches!(c, None | Some('/' | '\\' | '?' | '#')) {
                    p -= 1;
                    if state_override.is_none() && is_windows_drive_letter(&buffer) {
                        state = State::Path;
                    } else if buffer.is_empty() {
                        url.host = Some(String::new());
                        if state_override.is_some() {
                            return Outcome::Done;
                        }
                        state = State::PathStart;
                    } else {
                        let mut h = match parse_host(&buffer, false) {
                            Ok(h) => h,
                            Err(e) => return Outcome::Failed(e),
                        };
                        if h == "localhost" {
                            h.clear();
                        }
                        url.host = Some(h);
                        if state_override.is_some() {
                            return Outcome::Done;
                        }
                        buffer.clear();
                        state = State::PathStart;
                    }
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::PathStart => {
                if url.is_special() {
                    state = State::Path;
                    if c != Some('/') && c != Some('\\') {
                        p -= 1;
                    }
                } else if state_override.is_none() && c == Some('?') {
                    url.query = Some(String::new());
                    state = State::Query;
                } else if state_override.is_none() && c == Some('#') {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                } else if c.is_some() {
                    state = State::Path;
                    if c != Some('/') {
                        p -= 1;
                    }
                } else if state_override.is_some() && url.host.is_none() {
                    url.path.push(String::new());
                }
            }
            State::Path => {
                let sep = c == Some('/') || (url.is_special() && c == Some('\\'));
                if c.is_none() || sep || (state_override.is_none() && matches!(c, Some('?' | '#'))) {
                    if is_double_dot(&buffer) {
                        url.shorten_path();
                        if !sep {
                            url.path.push(String::new());
                        }
                    } else if is_single_dot(&buffer) && !sep {
                        url.path.push(String::new());
                    } else if !is_single_dot(&buffer) {
                        if url.scheme == "file" && url.path.is_empty() && is_windows_drive_letter(&buffer) {
                            buffer.replace_range(1..2, ":");
                        }
                        url.path.push(std::mem::take(&mut buffer));
                    }
                    buffer.clear();
                    if c == Some('?') {
                        url.query = Some(String::new());
                        state = State::Query;
                    } else if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                } else if let Some(ch) = c {
                    push_encoded(&mut buffer, ch, in_path_set);
                }
            }
            State::OpaquePath => match c {
                Some('?') => {
                    url.query = Some(String::new());
                    state = State::Query;
                }
                Some('#') => {
                    url.fragment = Some(String::new());
                    state = State::Fragment;
                }
                // A space just before a query or fragment is kept, encoded.
                Some(' ') if matches!(rest(p + 1).first(), Some('?' | '#')) => {
                    url.opaque.get_or_insert_with(String::new).push_str("%20");
                }
                Some(ch) => push_encoded(url.opaque.get_or_insert_with(String::new), ch, in_c0_control_set),
                None => {}
            },
            State::Query => {
                if (state_override.is_none() && c == Some('#')) || c.is_none() {
                    let set: fn(char) -> bool = if url.is_special() { in_special_query_set } else { in_query_set };
                    let q = url.query.get_or_insert_with(String::new);
                    for ch in buffer.chars() {
                        push_encoded(q, ch, set);
                    }
                    buffer.clear();
                    if c == Some('#') {
                        url.fragment = Some(String::new());
                        state = State::Fragment;
                    }
                } else if let Some(ch) = c {
                    buffer.push(ch);
                }
            }
            State::Fragment => {
                if let Some(ch) = c {
                    push_encoded(url.fragment.get_or_insert_with(String::new), ch, in_fragment_set);
                }
            }
        }
        // At the end of input the loop stops, unless the state stepped back to read the
        // end again in another state.
        if c.is_none() && p >= at {
            break;
        }
        p += 1;
    }
    Outcome::Done
}

impl Url {
    /// Parses an absolute URL.
    pub fn parse(input: &str) -> Result<Self, UrlError> {
        Self::parse_with_base(input, None)
    }

    /// Parses `input` against an optional base URL (the `new URL(input, base)` steps).
    pub fn parse_with_base(input: &str, base: Option<&Url>) -> Result<Self, UrlError> {
        if base.is_none() && input.trim_matches(|c: char| (c as u32) <= 0x20).is_empty() {
            return Err(UrlError::EmptyInput);
        }
        let base_rec = base.map(Record::from_url);
        let mut rec = Record::empty();
        match basic_parse(input, base_rec.as_ref(), &mut rec, None) {
            Outcome::Done => Ok(rec.into_url()),
            Outcome::Failed(e) => Err(e),
        }
    }

    /// Resolves a relative or absolute URL string against this URL.
    pub fn join(&self, input: &str) -> Result<Self, UrlError> {
        Self::parse_with_base(input, Some(self))
    }

    /// Changes one component the way the `URL` object's setter does (URL Standard §6.1).
    /// A value that doesn't fit leaves the URL as it was; `Err` says so.
    pub fn set(&mut self, component: UrlComponent, value: &str) -> Result<(), UrlError> {
        let mut rec = Record::from_url(self);
        let no_credentials = |r: &Record| r.host.as_deref().is_none_or(str::is_empty) || r.scheme == "file";
        let outcome = match component {
            UrlComponent::Protocol => basic_parse(&format!("{value}:"), None, &mut rec, Some(State::SchemeStart)),
            UrlComponent::Username | UrlComponent::Password => {
                if no_credentials(&rec) {
                    return Err(UrlError::InvalidHost);
                }
                let enc = encode_all(value, in_userinfo_set);
                if component == UrlComponent::Username {
                    rec.username = enc;
                } else {
                    rec.password = enc;
                }
                Outcome::Done
            }
            UrlComponent::Host | UrlComponent::Hostname => {
                if rec.opaque.is_some() {
                    return Err(UrlError::InvalidHost);
                }
                let st = if component == UrlComponent::Host { State::Host } else { State::Hostname };
                basic_parse(value, None, &mut rec, Some(st))
            }
            UrlComponent::Port => {
                if no_credentials(&rec) {
                    return Err(UrlError::InvalidPort);
                }
                if value.is_empty() {
                    rec.port = None;
                    Outcome::Done
                } else {
                    basic_parse(value, None, &mut rec, Some(State::Port))
                }
            }
            UrlComponent::Pathname => {
                if rec.opaque.is_some() {
                    return Err(UrlError::InvalidHost);
                }
                rec.path.clear();
                basic_parse(value, None, &mut rec, Some(State::PathStart))
            }
            UrlComponent::Search => {
                if value.is_empty() {
                    rec.query = None;
                    Outcome::Done
                } else {
                    rec.query = Some(String::new());
                    basic_parse(value.strip_prefix('?').unwrap_or(value), None, &mut rec, Some(State::Query))
                }
            }
            UrlComponent::Hash => {
                if value.is_empty() {
                    rec.fragment = None;
                    Outcome::Done
                } else {
                    rec.fragment = Some(String::new());
                    basic_parse(value.strip_prefix('#').unwrap_or(value), None, &mut rec, Some(State::Fragment))
                }
            }
        };
        match outcome {
            Outcome::Done => {
                *self = rec.into_url();
                Ok(())
            }
            Outcome::Failed(e) => Err(e),
        }
    }

    #[inline]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    #[inline]
    pub fn username(&self) -> &str {
        &self.username
    }

    #[inline]
    pub fn password(&self) -> &str {
        &self.password
    }

    /// The serialized host, or `None` when there is none or it is empty (a `file:` URL).
    #[inline]
    pub fn host(&self) -> Option<&str> {
        self.host.as_deref().filter(|h| !h.is_empty())
    }

    /// The port, or the scheme's default port (0 when the scheme has none).
    #[inline]
    pub fn port(&self) -> u16 {
        self.port.or_else(|| default_port(&self.scheme)).unwrap_or(0)
    }

    /// The port written in the URL: `None` for the scheme's default, or none.
    #[inline]
    pub fn explicit_port(&self) -> Option<u16> {
        self.port
    }

    #[inline]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether the path is opaque (`mailto:a@b`, `data:...`): no `/` segments.
    #[inline]
    pub fn has_opaque_path(&self) -> bool {
        self.opaque_path
    }

    #[inline]
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    #[inline]
    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    /// Whether the scheme is a special scheme (`http`, `https`, `ws`, `wss`, `ftp`, `file`).
    #[inline]
    pub fn is_special(&self) -> bool {
        is_special_scheme(&self.scheme)
    }

    /// `host[:port]`, as `URL.host` shows it.
    pub fn host_port(&self) -> String {
        let mut s = self.host.clone().unwrap_or_default();
        if let Some(p) = self.port {
            s.push_str(&format!(":{p}"));
        }
        s
    }

    /// The origin's serialization (URL Standard §4.7): `scheme://host[:port]` for http,
    /// https, ws, wss and ftp, the inner URL's for `blob:`, else `null`.
    pub fn origin(&self) -> String {
        match self.scheme.as_str() {
            "http" | "https" | "ws" | "wss" | "ftp" => format!("{}://{}", self.scheme, self.host_port()),
            "blob" => match Url::parse(&self.path) {
                Ok(inner) if matches!(inner.scheme.as_str(), "http" | "https") => inner.origin(),
                _ => "null".to_string(),
            },
            _ => "null".to_string(),
        }
    }

    /// Serializes this URL (URL Standard §4.5, `href`).
    pub fn as_str(&self) -> String {
        let mut s = String::with_capacity(self.scheme.len() + self.path.len() + 16);
        s.push_str(&self.scheme);
        s.push(':');
        if let Some(h) = &self.host {
            s.push_str("//");
            if !self.username.is_empty() || !self.password.is_empty() {
                s.push_str(&self.username);
                if !self.password.is_empty() {
                    s.push(':');
                    s.push_str(&self.password);
                }
                s.push('@');
            }
            s.push_str(h);
            if let Some(p) = self.port {
                s.push_str(&format!(":{p}"));
            }
        } else if !self.opaque_path && self.path.starts_with("//") {
            // A path whose first segment is empty would read back as an authority.
            s.push_str("/.");
        }
        s.push_str(&self.path);
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        if let Some(f) = &self.fragment {
            s.push('#');
            s.push_str(f);
        }
        s
    }
}

impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.as_str())
    }
}
