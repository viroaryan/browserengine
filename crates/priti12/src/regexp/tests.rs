use super::*;

fn m(p: &str, f: &str, s: &str) -> Option<String> {
    let re = CompiledRegExp::compile(p, f).unwrap_or_else(|e| panic!("{e}"));
    let r = re.exec(s, 0).expect("limit")?;
    let u: Vec<u16> = s.encode_utf16().collect();
    let mut out = String::from_utf16_lossy(&u[r.start..r.end]);
    for c in &r.captures {
        out.push('|');
        match c {
            Some((a, b)) => out.push_str(&String::from_utf16_lossy(&u[*a..*b])),
            None => out.push_str("undefined"),
        }
    }
    Some(out)
}

fn bad(p: &str, f: &str) -> bool {
    CompiledRegExp::compile(p, f).is_err()
}

#[test]
fn basics() {
    assert_eq!(m("a+b", "", "xaaab").as_deref(), Some("aaab"));
    assert_eq!(m("(a)|(b)", "", "b").as_deref(), Some("b|undefined|b"));
    assert_eq!(m("(z)((a+)?(b+)?(c))*", "", "zaacbbbcac").as_deref(), Some("zaacbbbcac|z|ac|a|undefined|c"));
    assert_eq!(m("(a*)*", "", "b").as_deref(), Some("|undefined"));
    assert_eq!(m("(a*)b\\1+", "", "baaaac").as_deref(), Some("b|"));
    assert_eq!(m("(?=(a+))a*b\\1", "", "baaabac").as_deref(), Some("aba|a"));
    assert_eq!(m("(?<=\\$)\\d+(\\.\\d*)?", "", "cost $10.53").as_deref(), Some("10.53|.53"));
    assert_eq!(m("(?<=(\\d+)(\\d+))$", "", "1053").as_deref(), Some("|1|053"));
    assert_eq!(m("^.$", "u", "😀").as_deref(), Some("😀"));
    assert_eq!(m("^.$", "", "😀"), None);
    assert_eq!(m("\\bfoo\\b", "", "a foo b").as_deref(), Some("foo"));
    assert_eq!(m("a{2,3}?", "", "aaaa").as_deref(), Some("aa"));
    assert_eq!(m("x*", "y", "ax"), Some(String::new()));
}

#[test]
fn case_folding() {
    assert_eq!(m("\\u212A", "i", "k"), None);
    assert_eq!(m("\\u212A", "iu", "k").as_deref(), Some("k"));
    assert_eq!(m("ſ", "iu", "S").as_deref(), Some("S"));
    assert_eq!(m("[a-z]+", "i", "ABC").as_deref(), Some("ABC"));
    assert_eq!(m("(?i:a)b", "", "Ab").as_deref(), Some("Ab"));
    assert_eq!(m("(?i:a)b", "", "AB"), None);
    assert_eq!(m("(?-i:a)b", "i", "aB").as_deref(), Some("aB"));
}

#[test]
fn properties_and_sets() {
    assert_eq!(m("\\p{Script=Greek}+", "u", "abcαβγ").as_deref(), Some("αβγ"));
    assert_eq!(m("\\p{P}", "u", "a¿").as_deref(), Some("¿"));
    assert_eq!(m("[\\p{L}--[a-z]]+", "v", "abcDEF").as_deref(), Some("DEF"));
    assert_eq!(m("[\\w&&\\d]+", "v", "ab12").as_deref(), Some("12"));
    assert_eq!(m("[\\q{abc|a}]", "v", "abc").as_deref(), Some("abc"));
    assert_eq!(m("^\\p{RGI_Emoji}$", "v", "👨‍👩‍👧").as_deref(), Some("👨‍👩‍👧"));
}

#[test]
fn named_groups() {
    let re = CompiledRegExp::compile("(?<y>\\d{4})-(?<m>\\d\\d)|(?<y>x)", "").unwrap();
    assert_eq!(re.named_groups.len(), 3);
    assert_eq!(m("(?:(?<a>x)|(?<a>y))\\k<a>", "", "yy").as_deref(), Some("yy|undefined|y"));
    assert_eq!(m("\\k<a>(?<a>b)", "", "b").as_deref(), Some("b|b"));
}

#[test]
fn early_errors() {
    for (p, f) in [
        ("(?<a>.)(?<a>.)", ""),
        ("a{2", "u"),
        ("(?<=a)?", ""),
        ("\\c", "u"),
        ("[\\d-a]", "u"),
        ("\\1", "u"),
        ("(?<1a>.)", ""),
        ("(?i-i:a)", ""),
        ("(?ii:a)", ""),
        ("{1}", "u"),
        ("(?=a)*", "u"),
        ("\\00", "u"),
        ("\\-", "u"),
        ("a**", ""),
        ("[b-a]", ""),
        ("(", ""),
        ("[^\\q{ab}]", "v"),
        ("[a&&&b]", "v"),
        ("\\p{Foo}", "u"),
        ("a", "gg"),
        ("a", "uv"),
    ] {
        assert!(bad(p, f), "/{p}/{f} should be a SyntaxError");
    }
    for (p, f) in [("{", ""), ("a{", ""), ("]", ""), ("\\c", ""), ("\\8", ""), ("(?=a)*", ""), ("[\\d-a]", ""), ("\\1", "")] {
        assert!(!bad(p, f), "/{p}/{f} is valid under Annex B");
    }
}

#[test]
fn catastrophic_patterns_terminate() {
    let s = "a".repeat(40) + "!";
    let re = CompiledRegExp::compile("^(a+)+$", "").unwrap();
    // Either no match or a reported limit: never a hang or a crash.
    if let Ok(r) = re.exec(&s, 0) {
        assert!(r.is_none());
    }
    let long = "ab".repeat(500_000);
    assert!(CompiledRegExp::compile("(?:ab)*$", "").unwrap().exec(&long, 0).unwrap().is_some());
    assert!(CompiledRegExp::compile("(a|b)*c", "").unwrap().exec(&long, 0).is_ok());
}
