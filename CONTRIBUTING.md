# Contributing

Thanks for looking. Please read this whole page before you spend time on a pull request.

## Read the license first

This project is **source-available, not open source** ([LICENSE](LICENSE)). In particular,
section 5: **by submitting a contribution you assign its copyright to the project owner.**
If that does not work for you, please don't submit code. Bug reports and site
compatibility reports are still very welcome and involve no assignment.

## The most useful thing you can do: report a site that renders wrong

1. Open a [site compatibility issue](.github/ISSUE_TEMPLATE/site_compat.yml).
2. Include the URL, a screenshot from Nirvana and one from Chrome at the same width.
3. If you can, cut the page down to the smallest HTML/CSS that still shows the problem.
   A 20-line test case is worth more than a long description.

## Before opening a pull request

Open an issue first for anything larger than a small fix, so we can agree on the
approach before you write it.

Every pull request must:

| Rule | Why |
| :--- | :--- |
| Pass `cargo test --workspace --no-fail-fast` and `cargo fmt --check` | Nothing lands red |
| Add a test that fails without the change | Proves the fix and stops regressions |
| Keep `#![forbid(unsafe_code)]` in every crate that has it | Only `nirvana_android` (the JNI bridge) may use `unsafe` |
| Not add a browser engine (Blink, WebKit, Gecko, WebView) or a C/C++ library to the engine crates | The point of the project is an independent engine |
| Never panic on bad input | Real pages contain broken HTML, CSS, images and scripts; return a safe default instead |
| Follow the spec | Cite the spec section (WHATWG HTML, CSS specs) for behaviour changes |

For rendering changes, also run the comparison harness and include the before/after
score in the pull request:

```bash
cargo build --release -p nirvana_harness
./target/release/nirvana-harness run --label "before"            # on main
./target/release/nirvana-harness run --label "after" --reuse-reference   # with your change
```

A change that lowers the overall score needs a good reason.

## Style

- Small, focused pull requests with a clear description of *what* and *why*.
- Doc comments on public items. Comments explain why, not what.
- Commit messages in the form `fix(layout): collapse margins through empty blocks`.
