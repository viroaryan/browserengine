//! Tokenizer conformance runner for the html5lib `tokenizer/*.test` JSON suite.
//!
//! Skips silently if `tests/html5lib-tests/` is absent (fetch it with
//! `scripts/fetch_html5lib_tests.ps1`). When present, every case must pass unless
//! `NIRVANA_TOKENIZER_MIN` lowers the bar. Includes a tiny JSON parser written for this
//! runner so the test needs no extra crates.

use std::fs;
use std::path::Path;

use nirvana_html::token::Token;
use nirvana_html::tokenizer::{State, Tokenizer};

// ---------------------------------------------------------------------------------------
// Minimal JSON
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num,
    /// `None` when the string holds a lone surrogate (unrepresentable in Rust).
    Str(Option<String>),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            _ => &[],
        }
    }
    fn str(&self) -> Option<Option<&str>> {
        match self {
            Json::Str(s) => Some(s.as_deref()),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn value(&mut self) -> Json {
        self.ws();
        match self.b[self.i] {
            b'{' => {
                self.i += 1;
                let mut kv = Vec::new();
                loop {
                    self.ws();
                    if self.b[self.i] == b'}' {
                        self.i += 1;
                        break;
                    }
                    let Json::Str(k) = self.value() else { panic!("key") };
                    self.ws();
                    self.i += 1; // ':'
                    let v = self.value();
                    kv.push((k.unwrap_or_default(), v));
                    self.ws();
                    if self.b[self.i] == b',' {
                        self.i += 1;
                    }
                }
                Json::Obj(kv)
            }
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                loop {
                    self.ws();
                    if self.b[self.i] == b']' {
                        self.i += 1;
                        break;
                    }
                    a.push(self.value());
                    self.ws();
                    if self.b[self.i] == b',' {
                        self.i += 1;
                    }
                }
                Json::Arr(a)
            }
            b'"' => Json::Str(self.string()),
            b't' => {
                self.i += 4;
                Json::Bool(true)
            }
            b'f' => {
                self.i += 5;
                Json::Bool(false)
            }
            b'n' => {
                self.i += 4;
                Json::Null
            }
            _ => {
                while self.i < self.b.len() && b"-+.eE0123456789".contains(&self.b[self.i]) {
                    self.i += 1;
                }
                Json::Num
            }
        }
    }
    fn hex4(&mut self) -> u32 {
        let s = std::str::from_utf8(&self.b[self.i..self.i + 4]).unwrap();
        self.i += 4;
        u32::from_str_radix(s, 16).unwrap()
    }
    fn string(&mut self) -> Option<String> {
        self.i += 1;
        let mut out = String::new();
        let mut valid = true;
        loop {
            let c = self.b[self.i];
            match c {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\\' => {
                    self.i += 1;
                    let e = self.b[self.i];
                    self.i += 1;
                    match e {
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'f' => out.push('\u{0C}'),
                        b'b' => out.push('\u{08}'),
                        b'u' => {
                            let hi = self.hex4();
                            if (0xD800..0xDC00).contains(&hi)
                                && self.b.get(self.i..self.i + 2) == Some(b"\\u")
                            {
                                self.i += 2;
                                let lo = self.hex4();
                                if (0xDC00..0xE000).contains(&lo) {
                                    let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
                                    out.push(char::from_u32(cp).unwrap());
                                } else {
                                    valid = false;
                                }
                            } else if let Some(ch) = char::from_u32(hi) {
                                out.push(ch);
                            } else {
                                valid = false;
                            }
                        }
                        other => out.push(other as char),
                    }
                }
                _ => {
                    // Copy one UTF-8 sequence.
                    let len = match c {
                        0x00..=0x7F => 1,
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        _ => 4,
                    };
                    out.push_str(std::str::from_utf8(&self.b[self.i..self.i + len]).unwrap());
                    self.i += len;
                }
            }
        }
        valid.then_some(out)
    }
}

/// Decodes the extra `\uXXXX` layer used by `doubleEscaped` tests.
fn unescape_double(s: &str) -> Option<String> {
    let json = format!("\"{}\"", s.replace('"', "\\\""));
    Parser { b: json.as_bytes(), i: 0 }.string()
}

// ---------------------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------------------

fn render_tokens(tokens: &[Token]) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = String::new();
    let flush = |chars: &mut String, out: &mut Vec<String>| {
        if !chars.is_empty() {
            out.push(format!("Character {chars:?}"));
            chars.clear();
        }
    };
    for t in tokens {
        match t {
            Token::Character(c) => chars.push(*c),
            Token::Eof => {}
            other => {
                flush(&mut chars, &mut out);
                out.push(match other {
                    Token::StartTag(tag) => {
                        let mut attrs = tag.attributes.clone();
                        attrs.sort();
                        format!("StartTag {:?} {attrs:?} {}", tag.name, tag.self_closing)
                    }
                    Token::EndTag(tag) => format!("EndTag {:?}", tag.name),
                    Token::Comment(c) => format!("Comment {c:?}"),
                    Token::Doctype(d) => format!(
                        "DOCTYPE {:?} {:?} {:?} {}",
                        d.name, d.public_identifier, d.system_identifier, !d.force_quirks
                    ),
                    _ => unreachable!(),
                });
            }
        }
    }
    flush(&mut chars, &mut out);
    out
}

/// Converts an expected-output array into the same textual form. Returns None if the case
/// contains strings that cannot be represented (lone surrogates).
fn render_expected(output: &[Json], double: bool) -> Option<Vec<String>> {
    let s = |j: &Json| -> Option<String> {
        let v = j.str()??.to_string();
        if double { unescape_double(&v) } else { Some(v) }
    };
    let opt = |j: &Json| -> Option<Option<String>> {
        match j {
            Json::Null => Some(None),
            other => Some(Some(s(other)?)),
        }
    };
    let mut out: Vec<String> = Vec::new();
    for tok in output {
        let a = tok.arr();
        let kind = a[0].str()??;
        let line = match kind {
            "Character" => {
                let text = s(&a[1])?;
                // Merge adjacent character tokens.
                if let Some(last) = out.last_mut()
                    && last.starts_with("Character ")
                {
                    let prev: String = last["Character ".len()..].to_string();
                    let prev_text = prev.trim_matches('"').to_string();
                    let _ = prev_text;
                    out.pop();
                    // Re-render from scratch to keep Debug escaping consistent.
                    let merged = format!("{}{}", PENDING.with(|p| p.borrow().clone()), text);
                    PENDING.with(|p| *p.borrow_mut() = merged.clone());
                    format!("Character {merged:?}")
                } else {
                    PENDING.with(|p| *p.borrow_mut() = text.clone());
                    format!("Character {text:?}")
                }
            }
            "StartTag" => {
                let mut attrs: Vec<(String, String)> = Vec::new();
                if let Json::Obj(kv) = &a[2] {
                    for (k, v) in kv {
                        let k = if double { unescape_double(k)? } else { k.clone() };
                        attrs.push((k, s(v)?));
                    }
                }
                attrs.sort();
                let sc = matches!(a.get(3), Some(Json::Bool(true)));
                format!("StartTag {:?} {attrs:?} {sc}", s(&a[1])?)
            }
            "EndTag" => format!("EndTag {:?}", s(&a[1])?),
            "Comment" => format!("Comment {:?}", s(&a[1])?),
            "DOCTYPE" => {
                let name = opt(&a[1])?.unwrap_or_default();
                let correct = matches!(a.get(4), Some(Json::Bool(true)));
                format!("DOCTYPE {name:?} {:?} {:?} {correct}", opt(&a[2])?, opt(&a[3])?)
            }
            _ => return None,
        };
        if !line.starts_with("Character ") {
            PENDING.with(|p| p.borrow_mut().clear());
        }
        out.push(line);
    }
    Some(out)
}

thread_local! {
    static PENDING: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn state_named(name: &str) -> Option<State> {
    Some(match name {
        "Data state" => State::Data,
        "PLAINTEXT state" => State::Plaintext,
        "RCDATA state" => State::Rcdata,
        "RAWTEXT state" => State::Rawtext,
        "Script data state" => State::ScriptData,
        "CDATA section state" => State::CdataSection,
        _ => return None,
    })
}

#[test]
fn upstream_html5lib_tokenizer_suite() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib-tests/tokenizer");
    if !dir.exists() {
        eprintln!("html5lib-tests not present at {}; skipping", dir.display());
        return;
    }
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "test"))
        // xmlViolation.test covers XML-coercing tools, not browser tokenization.
        .filter(|p| !p.ends_with("xmlViolation.test"))
        .collect();
    files.sort();

    let (mut pass, mut total, mut skipped) = (0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let root = Parser { b: text.as_bytes(), i: 0 }.value();
        let key = if root.get("tests").is_some() { "tests" } else { "xmlViolationTests" };
        let Some(tests) = root.get(key) else { continue };
        for case in tests.arr() {
            let double = matches!(case.get("doubleEscaped"), Some(Json::Bool(true)));
            let input = case.get("input").and_then(|j| j.str()).flatten().map(str::to_string);
            let input = match (input, double) {
                (Some(i), true) => unescape_double(&i),
                (i, _) => i,
            };
            let expected = case
                .get("output")
                .and_then(|o| render_expected(o.arr(), double));
            let (Some(input), Some(expected)) = (input, expected) else {
                skipped += 1;
                continue;
            };
            let states: Vec<String> = case
                .get("initialStates")
                .map(|s| {
                    s.arr()
                        .iter()
                        .filter_map(|j| j.str().flatten().map(str::to_string))
                        .collect()
                })
                .unwrap_or_else(|| vec!["Data state".to_string()]);
            let last_start = case.get("lastStartTag").and_then(|j| j.str()).flatten();
            for st in states {
                let Some(state) = state_named(&st) else {
                    skipped += 1;
                    continue;
                };
                total += 1;
                let mut tok = Tokenizer::new(&input);
                tok.set_state(state);
                if let Some(l) = last_start {
                    tok.set_last_start_tag(l);
                }
                let mut tokens = Vec::new();
                loop {
                    let t = tok.next_token();
                    let eof = t == Token::Eof;
                    tokens.push(t);
                    if eof || tokens.len() > 100_000 {
                        break;
                    }
                }
                let got = render_tokens(&tokens);
                if got == expected {
                    pass += 1;
                } else {
                    let desc = case.get("description").and_then(|j| j.str()).flatten().unwrap_or("");
                    failures.push(format!(
                        "{} [{st}] {desc}\n  input: {input:?}\n  want: {expected:?}\n  got:  {got:?}",
                        file.file_name().unwrap().to_string_lossy()
                    ));
                }
            }
        }
    }
    let pct = pass as f64 * 100.0 / total.max(1) as f64;
    eprintln!("html5lib tokenizer: {pass}/{total} ({pct:.1}%), {skipped} skipped");
    if let Ok(path) = std::env::var("NIRVANA_TOKENIZER_FAILURES") {
        let _ = fs::write(path, failures.join("\n\n"));
    }
    let min = std::env::var("NIRVANA_TOKENIZER_MIN")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(100.0);
    assert!(
        pct >= min,
        "tokenizer pass rate {pct:.1}% below {min}%\n{}",
        failures.iter().take(8).cloned().collect::<Vec<_>>().join("\n\n")
    );
}
