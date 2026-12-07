# Security policy

## Status, honestly

Nirvana is an **experimental** engine written by one person. It has not had an
external security audit. Do not use it for banking, passwords or anything where a
security bug would hurt you. Use a mainstream browser for that.

## How the engine limits damage

| Layer | Protection |
| :--- | :--- |
| Memory safety | 13 of 14 crates are compiled with `#![forbid(unsafe_code)]`. `nirvana_android` uses `unsafe` only for JNI and wraps every exported function in `catch_unwind`. |
| Parsing | Tree depth is capped at 512; image dimensions and response bodies are bounded; malformed input returns errors instead of panicking. |
| JavaScript | Runs in priti12, the engine's own interpreter, with a fresh realm per document, tick and wall-clock budgets, a call-depth limit, a heap cap and a RegExp step budget. |
| Web security | Same-origin checks, Content Security Policy, mixed-content blocking, HttpOnly/Secure cookies (RFC 6265), origin-partitioned storage with quotas. |
| Network | TLS through `rustls` (Android) or the operating system (Windows). Redirects are re-checked against the security rules. |

Known gaps: there is no multi-process site isolation yet (all tabs share one
process), and the JS sandbox has not been fuzzed.

## Supported versions

Only the latest commit on `main` receives fixes.

## Reporting a vulnerability

**Do not open a public issue for a security problem.** Report it privately:

1. Preferred: [GitHub private vulnerability reporting](https://github.com/viroaryan/browserengine/security/advisories/new).
2. Or message [@viro.coder.aryan on Instagram](https://www.instagram.com/viro.coder.aryan/)
   asking for a private channel. Do not send the details there.

Please include:

- the affected crate (`crates/nirvana_*`) or Android component;
- the smallest HTML/CSS/JS/URL that reproduces it;
- what happens, and what an attacker could gain.

You can expect an acknowledgement within 7 days. Please allow time for a fix before
disclosing publicly; you will be credited unless you prefer not to be.
