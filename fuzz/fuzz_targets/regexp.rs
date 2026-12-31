#![no_main]
use libfuzzer_sys::fuzz_target;

// First line: pattern, second: flags, rest: subject string.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let mut parts = text.splitn(3, '\n');
    let pattern = parts.next().unwrap_or("");
    let flags = parts.next().unwrap_or("");
    let subject = parts.next().unwrap_or("");
    if flags.len() > 8 {
        return;
    }
    if let Ok(re) = priti12::regexp::CompiledRegExp::compile(pattern, flags) {
        let _ = re.exec(subject, 0);
    }
});
