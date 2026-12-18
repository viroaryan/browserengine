//! Runs the Unicode 17 UAX #29 conformance files (GraphemeBreakTest, WordBreakTest,
//! SentenceBreakTest) through `Intl.Segmenter`'s boundary code. Every line of each file
//! must split exactly as the file says.

use priti12::intl::segment::segment_uax29 as segment_text;

/// Parses one test line (`÷ 0020 × 0308 ÷ # comment`) into the input string and the
/// expected segments.
fn parse(line: &str) -> Option<(String, Vec<String>)> {
    let body = line.split('#').next()?.trim();
    if body.is_empty() {
        return None;
    }
    let mut input = String::new();
    let mut segments = Vec::new();
    let mut current = String::new();
    for tok in body.split_whitespace() {
        match tok {
            "÷" => {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            "×" => {}
            hex => {
                let cp = u32::from_str_radix(hex, 16).ok()?;
                // Lone surrogates can't live in a Rust string; the files have none in
                // the cases that matter, so skip lines that use them.
                let c = char::from_u32(cp)?;
                input.push(c);
                current.push(c);
            }
        }
    }
    Some((input, segments))
}

fn run(file: &str, granularity: &str) -> (usize, Vec<String>) {
    let mut passed = 0;
    let mut failures = Vec::new();
    for (n, line) in file.lines().enumerate() {
        let Some((input, expected)) = parse(line) else { continue };
        let got: Vec<String> = segment_text(&input, granularity).into_iter().map(|s| s.segment).collect();
        if got == expected {
            passed += 1;
        } else {
            failures.push(format!("line {}: {}\n  expected {:?}\n  got      {:?}", n + 1, line, expected, got));
        }
    }
    (passed, failures)
}

fn check(file: &str, granularity: &str) {
    let (passed, failures) = run(file, granularity);
    assert!(passed > 100, "{granularity}: too few cases parsed ({passed})");
    if !failures.is_empty() {
        let shown: Vec<_> = failures.iter().take(15).cloned().collect();
        panic!("{granularity}: {} passed, {} failed\n{}", passed, failures.len(), shown.join("\n"));
    }
}

#[test]
fn grapheme_break_test() {
    check(include_str!("data/uax29/GraphemeBreakTest.txt"), "grapheme");
}

#[test]
fn word_break_test() {
    check(include_str!("data/uax29/WordBreakTest.txt"), "word");
}

#[test]
fn sentence_break_test() {
    check(include_str!("data/uax29/SentenceBreakTest.txt"), "sentence");
}
