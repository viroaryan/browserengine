//! The linear-time RegExp matcher (Pike VM) must give exactly the backtracker's answer:
//! the same match, the same captures, for every pattern it accepts. A random pattern
//! generator drives both over many inputs; hand-picked cases cover the ECMAScript
//! details (empty iterations, capture reset, counted repeats, lookaround) and the
//! catastrophic patterns the linear matcher exists for.

use priti12::regexp::CompiledRegExp;

/// Small deterministic generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

/// A random pattern of nesting depth at most `depth`. `caps` allows capturing groups
/// (off inside lookarounds, which the linear matcher does not take).
fn gen_pat(r: &mut Rng, depth: u32, caps: bool) -> String {
    if depth == 0 {
        return r.pick(&["a", "b", "c", ".", "[ab]", "[^a]", "\\w", "\\W", "\\s", "A", "x", "\\b", "\\B", "^", "$", "[a-c]", "\\d"]).to_string();
    }
    match r.below(13) {
        0..=2 => {
            let n = 1 + r.below(3);
            (0..n).map(|_| gen_pat(r, depth - 1, caps)).collect()
        }
        3 | 4 => {
            let n = 2 + r.below(2);
            (0..n).map(|_| gen_pat(r, depth - 1, caps)).collect::<Vec<_>>().join("|")
        }
        5 | 6 => {
            let atom = gen_atom(r, depth - 1, caps);
            let q = r.pick(&["*", "+", "?", "{2}", "{0,2}", "{1,3}", "{2,}", "{0}", "{1}"]);
            let lazy = if r.below(3) == 0 { "?" } else { "" };
            format!("{atom}{q}{lazy}")
        }
        7 if caps => format!("({})", gen_pat(r, depth - 1, caps)),
        8 => format!("(?:{})", gen_pat(r, depth - 1, caps)),
        9 => {
            let kind = r.pick(&["?=", "?!", "?<=", "?<!"]);
            let inner_caps = caps && r.below(2) == 0;
            format!("({kind}{})", gen_pat(r, depth - 1, inner_caps))
        }
        10 => format!("(?i:{})", gen_pat(r, depth - 1, caps)),
        11 if caps => {
            let body = gen_pat(r, depth - 1, caps);
            let q = r.pick(&["*", "+", "?", "{1,2}"]);
            format!("({body}){q}")
        }
        _ => gen_pat(r, depth - 1, caps),
    }
}

fn gen_atom(r: &mut Rng, depth: u32, caps: bool) -> String {
    let body = gen_pat(r, depth, caps);
    if body.chars().count() == 1 || body.starts_with('\\') && body.chars().count() == 2 || body.starts_with('[') && body.ends_with(']') && !body[1..].contains('[') {
        if body == "^" || body == "$" || body == "\\b" || body == "\\B" {
            return format!("(?:{body})");
        }
        return body;
    }
    if caps && r.below(2) == 0 { format!("({body})") } else { format!("(?:{body})") }
}

fn gen_input(r: &mut Rng) -> String {
    let n = r.below(10) as usize;
    (0..n).map(|_| *[b'a', b'b', b'c', b'a', b'b', b'A', b' ', b'\n', b'x', b'1'].get(r.below(10) as usize).unwrap() as char).collect()
}

fn fmt(m: &Option<priti12::regexp::MatchResult>) -> String {
    match m {
        None => "null".into(),
        Some(m) => format!("{}..{} {:?}", m.start, m.end, m.captures),
    }
}

/// Compares both matchers on `pattern`/`flags` over `input` from every start offset.
/// Returns false when the pattern is not accepted by the linear matcher.
fn compare(pattern: &str, flags: &str, input: &str) -> bool {
    let Ok(re) = CompiledRegExp::compile(pattern, flags) else { return false };
    let len16 = input.encode_utf16().count();
    let mut ran = false;
    for start in 0..=len16 {
        let Ok(bt) = re.exec_backtrack(input, start) else { continue };
        let Some(lin) = re.exec_linear(input, start) else { return false };
        let lin = lin.unwrap_or_else(|_| panic!("work limit on /{pattern}/{flags} {input:?}"));
        assert_eq!(fmt(&bt), fmt(&lin), "/{pattern}/{flags} on {input:?} from {start}");
        ran = true;
    }
    ran
}

#[test]
fn random_patterns_agree_with_backtracker() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let flag_sets = ["", "i", "m", "s", "u", "y", "im", "iu", "ms", "su"];
    let mut checked = 0;
    for _ in 0..6000 {
        let depth = 1 + r.below(4) as u32;
        let p = gen_pat(&mut r, depth, true);
        let f = r.pick(&flag_sets);
        for _ in 0..6 {
            let input = gen_input(&mut r);
            if compare(&p, f, &input) {
                checked += 1;
            }
        }
    }
    assert!(checked > 20_000, "only {checked} pattern/input pairs ran on both matchers");
}

#[test]
fn unicode_inputs_agree() {
    let mut r = Rng(42);
    let inputs = ["😀a😀", "a\u{17F}s", "ǅx", "Kk\u{212A}", "é😀b", "\u{2028}a", "ab😀😀c"];
    for _ in 0..1500 {
        let p = gen_pat(&mut r, 3, true);
        for f in ["u", "iu", "", "i"] {
            for input in inputs {
                compare(&p, f, input);
            }
        }
    }
}

fn lin(pattern: &str, flags: &str, input: &str) -> String {
    let re = CompiledRegExp::compile(pattern, flags).unwrap();
    fmt(&re.exec_linear(input, 0).expect("eligible").expect("no limit"))
}

fn both(pattern: &str, flags: &str, input: &str) -> String {
    let re = CompiledRegExp::compile(pattern, flags).unwrap();
    let a = fmt(&re.exec_backtrack(input, 0).expect("no limit"));
    let b = fmt(&re.exec_linear(input, 0).expect("eligible").expect("no limit"));
    assert_eq!(a, b, "/{pattern}/{flags} on {input:?}");
    a
}

#[test]
fn ecmascript_details() {
    // Optional empty iterations fail; mandatory ones may be empty.
    assert_eq!(both("(a*)*", "", "b"), "0..0 [None]");
    assert_eq!(both("(a*)+", "", "b"), "0..0 [Some((0, 0))]");
    assert_eq!(both("(a*){2,}", "", "b"), "0..0 [Some((0, 0))]");
    assert_eq!(both("(?:a|())*", "", "aab"), "0..2 [None]");
    assert_eq!(both("(a|b*)*", "", "ab"), "0..2 [Some((1, 2))]");
    // Captures are reset at each iteration.
    assert_eq!(both("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac"), "0..10 [Some((0, 1)), Some((8, 10)), Some((8, 9)), None, Some((9, 10))]");
    assert_eq!(both("(?:(a)|b)+", "", "ab"), "0..2 [None]");
    // Counted repeats, greedy and lazy.
    assert_eq!(both("a{2,3}?", "", "aaaa"), "0..2 []");
    assert_eq!(both("(a{2,3})*", "", "aaaaaaa"), "0..6 [Some((3, 6))]");
    assert_eq!(both("(?:ab){2}", "", "abababx"), "0..4 []");
    // Lookaround.
    assert_eq!(both("(?<=\\$)\\d+(\\.\\d*)?", "", "cost $10.53"), "6..11 [Some((8, 11))]");
    assert_eq!(both("\\d+(?=px)", "", "12em 34px"), "5..7 []");
    assert_eq!(both("(?<!a)b", "", "abcb"), "3..4 []");
    assert_eq!(both("(?=a(?!b))a.", "", "abac"), "2..4 []");
    // Assertions and flags.
    assert_eq!(both("^b$", "m", "a\nb\nc"), "2..3 []");
    assert_eq!(both("\\bfoo\\b", "", "a foo b"), "2..5 []");
    assert_eq!(both("\\w", "iu", "\u{17F}"), "0..1 []");
    assert_eq!(both("^.$", "u", "😀"), "0..2 []");
    assert_eq!(both("(?i:a)b", "", "Ab"), "0..2 []");
    assert_eq!(both("[\\q{abc|d}x]+", "v", "abcxd"), "0..5 []");
}

#[test]
fn catastrophic_patterns_run_in_linear_time() {
    let s = format!("{}b", "a".repeat(5000));
    assert_eq!(lin("(a+)+$", "", &s), "null");
    assert_eq!(lin("^(a|a)*$", "", &s), "null");
    assert_eq!(lin("(a|aa)+c", "", &s), "null");
    assert_eq!(lin("((a*)*)*c", "", &s), "null");
    assert_eq!(lin("(\\w+\\s?)*$", "", &format!("{}!", "a".repeat(3000))), "3001..3001 [None]");
    let x = "x".repeat(20000);
    assert_eq!(lin("(x+x+)+y", "", &x), "null");
    // The ordinary entry point falls back to the linear matcher and answers.
    let re = CompiledRegExp::compile("(a+)+$", "").unwrap();
    assert!(re.exec(&s, 0).expect("no backtracking limit with the fallback").is_none());
    let re = CompiledRegExp::compile("((a+)+)b", "").unwrap();
    let m = re.exec(&s, 0).unwrap().unwrap();
    assert_eq!((m.start, m.end), (0, 5001));
    assert_eq!(m.captures[0], Some((0, 5000)));
}

#[test]
fn backreferences_stay_on_the_backtracker() {
    let re = CompiledRegExp::compile("(a)\\1", "").unwrap();
    assert!(!re.linear_eligible());
    assert!(re.exec_linear("aa", 0).is_none());
    assert_eq!(re.exec("xaa", 0).unwrap().unwrap().start, 1);
}

#[test]
fn captures_inside_lookarounds() {
    assert_eq!(both("(?=(a+))a*b", "", "baaabac"), "1..5 [Some((1, 4))]");
    assert_eq!(both("(?=(\\d+))\\w+", "", "ab 123x"), "3..7 [Some((3, 6))]");
    assert_eq!(both("(?<=(\\d+)(\\d+))$", "", "1053"), "4..4 [Some((0, 1)), Some((1, 4))]");
    assert_eq!(both("(?<=\\$(\\d+)\\.)\\d+", "", "$10.53"), "4..6 [Some((1, 3))]");
    assert_eq!(both("(?!(a))b", "", "ab"), "1..2 [None]");
    assert_eq!(both("(?:(?=(a|b))\\w)+", "", "abc"), "0..2 [Some((1, 2))]");
    assert_eq!(both("(?=((a)|b))+\\w", "", "bx"), "0..1 [Some((0, 1)), None]");
}

#[test]
fn sticky_and_start_offsets() {
    assert_eq!(both("b", "y", "ab"), "null");
    let re = CompiledRegExp::compile("b+", "y").unwrap();
    let m = re.exec_linear("abb", 1).unwrap().unwrap().unwrap();
    assert_eq!((m.start, m.end), (1, 3));
    let re = CompiledRegExp::compile("^a", "").unwrap();
    assert!(re.exec_linear("aa", 1).unwrap().unwrap().is_none());
    let re = CompiledRegExp::compile("^a", "m").unwrap();
    let m = re.exec_linear("b\na", 1).unwrap().unwrap().unwrap();
    assert_eq!(m.start, 2);
}

/// Compares the DFA pair (forward end, reverse start) with the backtracker.
fn compare_dfa(pattern: &str, flags: &str, input: &str) -> bool {
    let Ok(re) = CompiledRegExp::compile(pattern, flags) else { return false };
    let len16 = input.encode_utf16().count();
    let mut ran = false;
    for start in 0..=len16 {
        let Ok(bt) = re.exec_backtrack(input, start) else { continue };
        let Some(d) = re.dfa_find(input, start) else { return false };
        assert_eq!(bt.as_ref().map(|m| (m.start, m.end)), d, "DFA on /{pattern}/{flags} {input:?} from {start}");
        ran = true;
    }
    ran
}

#[test]
fn dfa_agrees_with_backtracker() {
    let mut r = Rng(0xD1B5_4A32_D192_ED03);
    let flag_sets = ["", "i", "m", "s", "u", "y", "im", "iu", "ms", "su"];
    let mut checked = 0;
    for _ in 0..6000 {
        let depth = 1 + r.below(4) as u32;
        let p = gen_pat(&mut r, depth, true);
        let f = r.pick(&flag_sets);
        for _ in 0..6 {
            let input = gen_input(&mut r);
            if compare_dfa(&p, f, &input) {
                checked += 1;
            }
        }
    }
    assert!(checked > 15_000, "only {checked} pattern/input pairs ran on the DFA");
}

#[test]
fn dfa_unicode_inputs_agree() {
    let mut r = Rng(7);
    let inputs = ["😀a😀", "a\u{17F}s", "ǅx", "Kk\u{212A}", "é😀b", "\u{2028}a", "ab😀😀c"];
    for _ in 0..1500 {
        let p = gen_pat(&mut r, 3, true);
        for f in ["u", "iu", "", "i", "mu"] {
            for input in inputs {
                compare_dfa(&p, f, input);
            }
        }
    }
}

#[test]
fn long_inputs_take_the_dfa_path_and_agree() {
    let mut r = Rng(99);
    let mut dfa_used = 0;
    for _ in 0..600 {
        let p = gen_pat(&mut r, 3, true);
        let f = r.pick(&["", "i", "m", "g", "u"]);
        let Ok(re) = CompiledRegExp::compile(&p, f) else { continue };
        let mut input = String::new();
        while input.len() < 1500 {
            input.push_str(&gen_input(&mut r));
        }
        for start in [0usize, 1, 7, 300] {
            let Ok(bt) = re.exec_backtrack(&input, start) else { continue };
            let got = re.exec(&input, start).expect("no limit");
            assert_eq!(fmt(&bt), fmt(&got), "/{p}/{f} long input from {start}");
        }
        if re.dfa_searches().0 > 0 {
            dfa_used += 1;
        }
    }
    assert!(dfa_used > 200, "the DFA ran for only {dfa_used} patterns");
}

#[test]
fn dfa_rejects_long_non_matching_input() {
    let hay = "lorem ipsum dolor sit amet ".repeat(4000);
    // A required literal that never occurs answers without any search.
    let re = CompiledRegExp::compile("\\d{3}-\\d{4}", "").unwrap();
    assert!(re.exec(&hay, 0).unwrap().is_none());
    assert_eq!(re.dfa_searches().0, 0);
    let with = format!("{hay}call 555-1234 now");
    let m = re.exec(&with, 0).unwrap().unwrap();
    assert_eq!(&with[m.start..m.end], "555-1234");
    // No single required literal: the DFA scans once and rejects.
    let re = CompiledRegExp::compile("\\d{3}[-.]\\d{4}", "").unwrap();
    assert!(re.exec(&hay, 0).unwrap().is_none());
    assert_eq!(re.dfa_searches().0, 1);
    let with = format!("{hay}call 555.1234 now");
    let m = re.exec(&with, 0).unwrap().unwrap();
    assert_eq!(&with[m.start..m.end], "555.1234");
    let re = CompiledRegExp::compile("\\bsit\\b", "g").unwrap();
    let m = re.exec(&hay, 100).unwrap().unwrap();
    assert_eq!(m.start, 108 + 18);
}
