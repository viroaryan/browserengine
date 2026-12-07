# Layered sandboxing

Nirvana treats web content as hostile by default. Isolation is not one switch: it is four
independent layers, each enforced in code that the page cannot reach, each with tests.

| Layer | Enforced by | Tests |
| --- | --- | --- |
| L1 script isolation | `nirvana_js::runtime`, `nirvana_js::storage`, `nirvana_js::budget` | `crates/nirvana_js/tests/sandbox_test.rs` |
| L2 network/origin isolation | `nirvana_net::sandbox`, `nirvana_net::security`, `nirvana_net::cookie` | `crates/nirvana_net/tests/isolation_test.rs` |
| L3 resource budgets | `nirvana_android::sandbox`, `nirvana_android::engine` | `crates/nirvana_android/tests/sandbox_budget_test.rs` |
| L4 fault containment | `crates/nirvana_android/src/jni_api.rs`, `NirvanaEngine::render_guarded` | `crates/nirvana_android/tests/sandbox_budget_test.rs` |

## L1 — script isolation

* **One realm per document.** Every load builds a new `JsRuntime`, which owns a fresh
  priti12 `Vm` (its own realm and heap), console buffer, timer queue, DOM binding, and event registry. No global,
  shim, or pending timer crosses a navigation. Only origin-keyed state (storage, cookies)
  outlives a document, and only inside its partition.
* **Partitioned storage.** `localStorage`/`sessionStorage` are keyed by the document
  origin's `storage_key()`; an opaque (`data:`, `about:`) document maps to the stable
  `"null"` key so its own writes survive within the navigation. A different origin on the
  same tab reads `null`.
* **Quotas.** 5 MiB total, 64 KiB per value. Oversized values throw a
  `QuotaExceededError`-style exception and leave existing entries untouched; writes that
  would cross the total quota evict the oldest entries of the writing origin first, then
  globally, so a page degrades to a rolling window instead of failing outright. Only a
  quota too small for eviction to help is refused. Rejections are counted.
* **Frame script budget.** Each document load creates a `ScriptBudget` (wall-clock
  deadline, loop-iteration allowance, script allowance). Before every script the remaining
  allowance is armed in priti12 as a tick budget plus a wall-clock deadline (ticks are
  counted at calls and loop back-edges), so a `while (true)` aborts with
  `RangeError: script terminated` long before the deadline; once the budget is spent, later scripts and
  timers are skipped and counted. Aborted scripts leave the DOM as it was at the abort, so
  the page renders partially instead of vanishing. Work outside a frame budget is
  capped too: event listeners get 1 s, a microtask drain or network pump 500 ms, timers
  300 ms per callback, and a heap cap of 4 million live objects stops runaway allocation.

## L2 — network and origin isolation

* **One gate.** Every subresource (stylesheet, script, image) is evaluated by
  `SecurityGate::check` before a request and `SecurityGate::check_redirect` on the URL that
  actually answered. The gate checks, in order: scheme allow-list, mixed content, CSP.
* **Scheme list.** Subresources accept `http`, `https`, `blob`, `file` only from local
  documents, and `data:` only as image or stylesheet; `javascript:`, `about:`, `mailto:`,
  `tel:`, `ws:` are refused. Navigation accepts `http`, `https`, `file`, `data`, `about`,
  `blob` and rejects the rest before touching the network.
* **Mixed content.** An `https:` document never fetches `http:`/`ws:` subresources.
* **CSP.** `default-src`/`script-src`/`style-src`/`img-src`/`connect-src` are enforced for
  external resources, and inline `<script>`/`<style>` bodies require `'unsafe-inline'`, a
  matching `nonce`, or no governing directive.
* **Redirect re-check.** A redirect to `http:` is judged again as mixed content, a
  redirect into a CSP-denied host is refused, and `Set-Cookie` headers are attributed to
  the URL that answered each hop (an `A -> B` redirect cannot plant `A`'s cookies on `B`).
* **Cookies.** The jar is pinned to the top-level site of the tab: only cookies of that
  site can be stored or read (strict first-party). `SameSite=Lax`/`Strict` are withheld on
  cross-site requests, `SameSite=None` needs `Secure` on insecure connections, and
  `HttpOnly` stays invisible to scripts.

## L3 — resource budgets

`SandboxProfile::Standard` and `SandboxProfile::Strict` fix caps for DOM nodes,
stylesheets and their bytes, images and their bytes, layout boxes, script deadline, and
the render watchdog. Hitting a cap truncates: the parse stops at the node budget, stylesheets
beyond the cap are dropped, extra images are not requested, the layout tree is cut after
layout. A stable `budget_exhausted` reason (`dom_nodes`, `stylesheets`, `images`,
`layout_boxes`, `stylesheet_bytes`, `image_bytes`, `image_total_bytes`, `script_budget`) is
recorded and the partial page renders.

## L4 — fault containment

* Every JNI export keeps `catch_unwind`; engine calls additionally run through a guard
  that increments the tab's panic counter, marks the tab crashed, and (from the third
  panic) drops it to the strict profile.
* `render_guarded` wraps `render()`: a panic becomes an error page, and an overrun past
  the profile watchdog marks the tab crashed while keeping the partial frame.
* The tab exposes a crash surface (`nativeGetCrashState`, `nativeIsTabCrashed`,
  `nativeClearCrash`) so the UI shows an error page instead of freezing.

## Telemetry

Read-only counters for blocked scripts, CSP violations, mixed content, blocked schemes,
cross-origin redirects, quota rejections, script-budget aborts, truncated budgets, watchdog
trips, panics, and rejected third-party cookies are exposed as JSON through
`nativeGetSandboxTelemetry`, `nativeGetBudgetReasons`, and `nativeGetCrashState`; the
settings screen reads them.

## Known gaps (deliberate)

* `blob:` subresources are allowed but not resolved to their backing store.
* `data:` scripts are refused; `data:` images and stylesheets are allowed.
* CSP hashes and `report-uri` are not evaluated.
* The Public Suffix List is approximated by a small label heuristic (`site_key_of_host`).
* The wall-clock budget cannot preempt a single non-looping script (e.g. one huge string
  operation); the iteration limit bounds loops only.
* Third-party `fetch()` has no CORS implementation; the shim reports failures.
* Panic counts are per tab for the process lifetime and are not reset by navigation.
