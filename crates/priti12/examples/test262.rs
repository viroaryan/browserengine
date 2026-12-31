//! Lightweight Test262 runner for `priti12`.
//!
//! Usage:
//!   cargo run --release -p priti12 --example test262 -- <file-or-dir> [options]
//!
//! Options:
//!   --harness <dir>    Directory containing `sta.js` and `assert.js` (auto-detected if omitted)
//!   --limit <N>        Stop after running at most N test files
//!   --timeout-ms <MS>  Per-test execution deadline in milliseconds (default: 2000)
//!   --both             Run non-strict tests twice (non-strict + strict) when allowed by metadata
//!   --verbose          Print each test outcome (FAIL / PANIC / PASS)

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use priti12::SharedMemory;
use std::time::{Duration, Instant};

use priti12::compiler::{compile_module, compile_script_with_source};
use priti12::vm::resolve_module_specifier;
use priti12::{ModuleHost, Value, Vm, parse_module, parse_script};

const FALLBACK_STA_JS: &str = r#"
function Test262Error(message) {
  this.message = message || "";
}
Test262Error.prototype.toString = function () {
  return "Test262Error: " + this.message;
};
Test262Error.thrower = function (message) {
  throw new Test262Error(message);
};
function $ERROR(message) {
  throw new Test262Error(message);
}
function $DONOTEVALUATE() {
  throw "Test262: This statement should not be evaluated.";
}
"#;

const FALLBACK_ASSERT_JS: &str = r#"
function assert(mustBeTrue, message) {
  if (mustBeTrue === true) return;
  throw new Test262Error(message || ("Expected true but got " + String(mustBeTrue)));
}
assert._isSameValue = function (a, b) {
  if (a === b) return a !== 0 || 1 / a === 1 / b;
  return a !== a && b !== b;
};
assert.sameValue = function (actual, expected, message) {
  if (assert._isSameValue(actual, expected)) return;
  throw new Test262Error((message ? message + ": " : "") + "Expected SameValue(" + String(actual) + ", " + String(expected) + ")");
};
assert.notSameValue = function (actual, unexpected, message) {
  if (!assert._isSameValue(actual, unexpected)) return;
  throw new Test262Error((message ? message + ": " : "") + "Expected NotSameValue(" + String(actual) + ", " + String(unexpected) + ")");
};
assert.throws = function (expectedErrorConstructor, func, message) {
  if (typeof func !== "function") {
    throw new Test262Error("assert.throws requires a function");
  }
  var threw = false;
  var caught;
  try {
    func();
  } catch (err) {
    threw = true;
    caught = err;
  }
  if (!threw) {
    throw new Test262Error((message ? message + ": " : "") + "Expected error to be thrown");
  }
  if (expectedErrorConstructor && !(caught instanceof expectedErrorConstructor)) {
    var name = caught && caught.constructor ? caught.constructor.name : typeof caught;
    throw new Test262Error((message ? message + ": " : "") + "Expected " + expectedErrorConstructor.name + " but caught " + name);
  }
};
assert.compareArray = function (actual, expected, message) {
  assert(actual != null && expected != null, message);
  assert.sameValue(actual.length, expected.length, (message || "") + " (length)");
  for (var i = 0; i < expected.length; i++) {
    assert.sameValue(actual[i], expected[i], (message || "") + " (index " + i + ")");
  }
};
"#;

#[derive(Debug, Default)]
struct Frontmatter {
    only_strict: bool,
    no_strict: bool,
    module: bool,
    raw: bool,
    is_async: bool,
    can_block: Option<bool>,
    negative_phase: Option<String>,
    negative_type: Option<String>,
    includes: Vec<String>,
    features: Vec<String>,
}

struct FsModuleHost {
    root: PathBuf,
}

impl ModuleHost for FsModuleHost {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Option<String> {
        Some(resolve_module_specifier(referrer, specifier).to_string())
    }

    fn fetch(&self, url: &str) -> Result<String, String> {
        let rel = url.trim_start_matches("./").trim_start_matches('/');
        let candidate = self.root.join(rel);
        fs::read_to_string(&candidate).map_err(|e| format!("{}: {e}", candidate.display()))
    }

    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        let rel = url.trim_start_matches("./").trim_start_matches('/');
        let candidate = self.root.join(rel);
        fs::read(&candidate).map_err(|e| format!("{}: {e}", candidate.display()))
    }
}

#[derive(Clone, Debug)]
enum AsyncState {
    Pending,
    Ok,
    Err(String),
}

#[derive(Debug, Default)]
struct CliOpts {
    target: Option<PathBuf>,
    harness: Option<PathBuf>,
    limit: Option<usize>,
    timeout_ms: u64,
    both_modes: bool,
    verbose: bool,
}

fn parse_args() -> CliOpts {
    let mut opts = CliOpts { timeout_ms: 2000, ..Default::default() };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--harness" => opts.harness = args.next().map(PathBuf::from),
            "--limit" => opts.limit = args.next().and_then(|s| s.parse().ok()),
            "--timeout-ms" => {
                if let Some(ms) = args.next().and_then(|s| s.parse().ok()) {
                    opts.timeout_ms = ms;
                }
            }
            "--both" => opts.both_modes = true,
            "--verbose" | "-v" => opts.verbose = true,
            _ if arg.starts_with('-') => {
                eprintln!("Unknown option: {arg}");
                std::process::exit(2);
            }
            _ if opts.target.is_none() => opts.target = Some(PathBuf::from(arg)),
            _ => {
                eprintln!("Unexpected extra argument: {arg}");
                std::process::exit(2);
            }
        }
    }
    opts
}

fn find_harness_dir(start: &Path) -> Option<PathBuf> {
    let mut cur = if start.is_file() { start.parent()? } else { start };
    loop {
        let candidate = cur.join("harness");
        if candidate.join("sta.js").is_file() && candidate.join("assert.js").is_file() {
            return Some(candidate);
        }
        cur = cur.parent()?;
    }
}

fn strip_quotes(s: &str) -> &str {
    s.trim().trim_matches(|c| c == '"' || c == '\'')
}

fn parse_inline_list(raw: &str) -> Vec<String> {
    let inner = raw.trim().trim_start_matches('[').trim_end_matches(']');
    inner
        .split(',')
        .map(strip_quotes)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn parse_frontmatter(src: &str) -> Frontmatter {
    let mut fm = Frontmatter::default();
    let Some(start) = src.find("/*---") else {
        return fm;
    };
    let rest = &src[start + 5..];
    let Some(end) = rest.find("---*/") else {
        return fm;
    };
    let yaml = &rest[..end];

    #[derive(Copy, Clone, PartialEq)]
    enum Section {
        None,
        Negative,
        Flags,
        Includes,
        Features,
    }
    let mut section = Section::None;

    for raw_line in yaml.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            section = Section::None;
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "negative" => section = Section::Negative,
                    "flags" => {
                        if val.starts_with('[') {
                            apply_flags(&mut fm, &parse_inline_list(val));
                        } else {
                            section = Section::Flags;
                        }
                    }
                    "includes" => {
                        if val.starts_with('[') {
                            fm.includes.extend(parse_inline_list(val));
                        } else {
                            section = Section::Includes;
                        }
                    }
                    "features" => {
                        if val.starts_with('[') {
                            fm.features.extend(parse_inline_list(val));
                        } else {
                            section = Section::Features;
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }
        match section {
            Section::Negative => {
                if let Some((k, v)) = trimmed.split_once(':') {
                    match k.trim() {
                        "phase" => fm.negative_phase = Some(strip_quotes(v).to_string()),
                        "type" => fm.negative_type = Some(strip_quotes(v).to_string()),
                        _ => {}
                    }
                }
            }
            Section::Flags => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    apply_flags(&mut fm, &[strip_quotes(item).to_string()]);
                }
            }
            Section::Includes => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    let s = strip_quotes(item);
                    if !s.is_empty() {
                        fm.includes.push(s.to_string());
                    }
                }
            }
            Section::Features => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    let s = strip_quotes(item);
                    if !s.is_empty() {
                        fm.features.push(s.to_string());
                    }
                }
            }
            Section::None => {}
        }
    }
    fm
}

fn apply_flags(fm: &mut Frontmatter, items: &[String]) {
    for item in items {
        match item.as_str() {
            "onlyStrict" => fm.only_strict = true,
            "noStrict" => fm.no_strict = true,
            "module" => fm.module = true,
            "raw" => fm.raw = true,
            "async" => fm.is_async = true,
            "CanBlockIsTrue" => fm.can_block = Some(true),
            "CanBlockIsFalse" => fm.can_block = Some(false),
            _ => {}
        }
    }
}

fn load_harness_file(harness_dir: Option<&Path>, name: &str) -> Result<String, String> {
    if let Some(dir) = harness_dir {
        let p = dir.join(name);
        if p.is_file() {
            return fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()));
        }
    }
    match name {
        "sta.js" => Ok(FALLBACK_STA_JS.to_string()),
        "assert.js" => Ok(FALLBACK_ASSERT_JS.to_string()),
        _ => Err(format!("missing harness include: {name}")),
    }
}

enum PhaseOutcome {
    EarlyError(String),
    RuntimeError(String),
    Ok,
}

fn check_negative(fm: &Frontmatter, outcome: &PhaseOutcome) -> Result<(), String> {
    let Some(expected_type) = fm.negative_type.as_deref() else {
        return match outcome {
            PhaseOutcome::Ok => Ok(()),
            PhaseOutcome::EarlyError(e) | PhaseOutcome::RuntimeError(e) => Err(e.clone()),
        };
    };
    let phase = fm.negative_phase.as_deref().unwrap_or("runtime");
    match (phase, outcome) {
        (_, PhaseOutcome::Ok) => Err(format!("expected negative {phase}:{expected_type}, got Ok")),
        ("parse" | "early", PhaseOutcome::EarlyError(msg)) => {
            if msg.contains(expected_type) || expected_type == "SyntaxError" {
                Ok(())
            } else {
                Err(format!("negative type mismatch: expected {expected_type}, got {msg}"))
            }
        }
        ("parse" | "early", PhaseOutcome::RuntimeError(msg)) => Err(format!(
            "negative phase mismatch: expected {phase}:{expected_type}, got runtime {msg}"
        )),
        ("resolution" | "runtime", PhaseOutcome::EarlyError(msg)) => {
            if phase == "resolution" && msg.contains(expected_type) {
                Ok(())
            } else {
                Err(format!("negative phase mismatch: expected {phase}:{expected_type}, got early {msg}"))
            }
        }
        ("resolution" | "runtime", PhaseOutcome::RuntimeError(msg)) => {
            if msg.contains(expected_type) {
                Ok(())
            } else {
                Err(format!("negative type mismatch: expected {expected_type}, got {msg}"))
            }
        }
        (_, PhaseOutcome::EarlyError(msg) | PhaseOutcome::RuntimeError(msg)) => {
            if msg.contains(expected_type) {
                Ok(())
            } else {
                Err(format!("negative mismatch: expected {expected_type}, got {msg}"))
            }
        }
    }
}

fn run_single_variant(
    path: &Path,
    src: &str,
    fm: &Frontmatter,
    harness_dir: Option<&Path>,
    use_strict: bool,
    timeout_ms: u64,
) -> Result<(), String> {
    let mut vm = Vm::new();
    vm.budget = 2_000_000;
    vm.deadline = Some(Instant::now() + Duration::from_millis(timeout_ms));
    // Tests with several agents poll each other; only the deadline bounds those.
    if fm.includes.iter().any(|i| i == "atomicsHelper.js") {
        vm.budget = i64::MAX as _;
    }
    // A shell's main agent may block; CanBlockIsFalse tests model a browser main thread.
    vm.set_can_block(fm.can_block.unwrap_or(true));

    // The Test262 `$262` host object (`detachArrayBuffer`, `gc`, `evalScript`, `global`,
    // `createRealm`, `agent`). Harness files extend `$262.agent`, so it comes first.
    let host_obj_val = install_262(&mut vm);
    let g = vm.global;
    vm.define(g, Rc::from("$262"), host_obj_val.clone());
    install_agent_parent(&mut vm, &host_obj_val, timeout_ms);
    // atomicsHelper.js polls with `setTimeout`, which a browser has; without a real one
    // its promise-based stand-in starves the `waitAsync` timeouts.
    let timers: Timers = Rc::default();
    if fm.includes.iter().any(|i| i == "atomicsHelper.js") {
        install_set_timeout(&mut vm, &timers);
    }

    if !fm.raw {
        for base in ["sta.js", "assert.js"] {
            let text = load_harness_file(harness_dir, base)?;
            vm.eval_script(&text).map_err(|e| vm.describe_error(&e))?;
        }
        for inc in &fm.includes {
            if inc == "sta.js" || inc == "assert.js" {
                continue;
            }
            let text = load_harness_file(harness_dir, inc)?;
            vm.eval_script(&text).map_err(|e| vm.describe_error(&e))?;
        }
    }

    let async_state = if fm.is_async {
        let st = Rc::new(RefCell::new(AsyncState::Pending));
        let st2 = Rc::clone(&st);
        let g = vm.global;
        vm.define_host_fn(g, "$DONE", 1, move |vm, _this, args, _nt| {
            let mut slot = st2.borrow_mut();
            match args.first() {
                None | Some(Value::Undefined) | Some(Value::Null) | Some(Value::Bool(false)) => {
                    *slot = AsyncState::Ok;
                }
                Some(err) => {
                    *slot = AsyncState::Err(vm.describe_error(err));
                }
            }
            Ok(Value::Undefined)
        });
        Some(st)
    } else {
        None
    };

    let code_text = if !fm.module && !fm.raw && use_strict {
        format!("\"use strict\";\n{src}")
    } else {
        src.to_string()
    };

    let dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    vm.module_host = Some(Rc::new(FsModuleHost { root: dir }));
    let outcome = if fm.module {
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("test.js");
        let spec = format!("./{file_name}");
        match parse_module(&code_text) {
            Err(e) => PhaseOutcome::EarlyError(format!("SyntaxError: {e}")),
            Ok(prog) => match compile_module(&prog, &spec) {
                Err(e) => PhaseOutcome::EarlyError(format!("SyntaxError: {}", e.message)),
                Ok(_) => match vm.eval_module(&spec, &code_text) {
                    Ok(_) => PhaseOutcome::Ok,
                    Err(e) => PhaseOutcome::RuntimeError(e),
                },
            },
        }
    } else {
        match parse_script(&code_text) {
            Err(e) => PhaseOutcome::EarlyError(format!("SyntaxError: {e}")),
            // Like the browser host (Vm::precompile_script): functions keep their source text.
            Ok(prog) => match compile_script_with_source(&prog, None, std::rc::Rc::from(code_text.as_str())) {
                Err(e) => PhaseOutcome::EarlyError(format!("SyntaxError: {}", e.message)),
                Ok(code) => match vm.eval_code(code) {
                    Ok(_) => {
                        if let Err(e) = run_event_loop(&mut vm, &timers, Duration::from_millis(timeout_ms)) {
                            let msg = vm.describe_error(&e);
                            PhaseOutcome::RuntimeError(msg)
                        } else {
                            PhaseOutcome::Ok
                        }
                    }
                    Err(e) => PhaseOutcome::RuntimeError(e),
                },
            },
        }
    };

    check_negative(fm, &outcome)?;

    if let Some(st) = async_state
        && fm.negative_type.is_none()
    {
        match &*st.borrow() {
            AsyncState::Ok => Ok(()),
            AsyncState::Pending => Err("$DONE was not called".to_string()),
            AsyncState::Err(e) => Err(format!("$DONE rejected: {e}")),
        }
    } else {
        Ok(())
    }
}

fn collect_js_files(root: &Path, out: &mut Vec<PathBuf>) {
    if root.is_file() {
        out.push(root.to_path_buf());
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_js_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("js") {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with("_FIXTURE.js") {
                out.push(p);
            }
        }
    }
}

fn main() {
    let opts = parse_args();
    let Some(target) = opts.target.as_ref() else {
        eprintln!("Usage: cargo run --release -p priti12 --example test262 -- <file-or-dir> [--harness <dir>] [--limit N] [--timeout-ms MS] [--both] [--verbose]");
        std::process::exit(2);
    };
    if !target.exists() {
        eprintln!("Path not found: {}", target.display());
        std::process::exit(2);
    }
    let harness_dir = opts.harness.clone().or_else(|| find_harness_dir(target));

    let mut files = Vec::new();
    collect_js_files(target, &mut files);
    if let Some(limit) = opts.limit {
        files.truncate(limit);
    }

    let start = Instant::now();
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut panicked = 0usize;
    let mut skipped = 0usize;
    let mut failure_buckets: BTreeMap<String, usize> = BTreeMap::new();

    for path in &files {
        let Ok(src) = fs::read_to_string(path) else {
            skipped += 1;
            continue;
        };
        let fm = parse_frontmatter(&src);
        let modes: &[bool] = if fm.module || fm.raw {
            &[false]
        } else if fm.only_strict {
            &[true]
        } else if fm.no_strict || !opts.both_modes {
            &[false]
        } else {
            &[false, true]
        };

        let mut test_err: Option<String> = None;
        let mut did_panic = false;
        for &strict in modes {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_single_variant(path, &src, &fm, harness_dir.as_deref(), strict, opts.timeout_ms)
            }));
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    test_err = Some(e);
                    break;
                }
                Err(_) => {
                    did_panic = true;
                    break;
                }
            }
        }

        if did_panic {
            panicked += 1;
            if opts.verbose {
                println!("PANIC {}", path.display());
            }
        } else if let Some(err) = test_err {
            failed += 1;
            let key = err.lines().next().unwrap_or(&err).chars().take(72).collect::<String>();
            *failure_buckets.entry(key).or_insert(0) += 1;
            if opts.verbose {
                println!("FAIL  {} :: {}", path.display(), err);
            }
        } else {
            passed += 1;
            if opts.verbose {
                println!("PASS  {}", path.display());
            }
        }
    }

    let ran = passed + failed + panicked;
    let pct = if ran > 0 { (passed as f64 * 100.0) / (ran as f64) } else { 0.0 };
    println!(
        "test262: total={} ran={} passed={} ({pct:.1}%) failed={} panicked={} skipped={} elapsed={:.2}s",
        files.len(),
        ran,
        passed,
        failed,
        panicked,
        skipped,
        start.elapsed().as_secs_f64()
    );
    if !failure_buckets.is_empty() && !opts.verbose {
        let mut top: Vec<_> = failure_buckets.into_iter().collect();
        top.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (reason, count) in top.into_iter().take(10) {
            println!("  {count:4}x {reason}");
        }
    }
    if failed > 0 || panicked > 0 {
        std::process::exit(1);
    }
}

/// Builds a `$262` object for the current realm.
/// What the agents of one test share with the agent that started them.
#[derive(Default)]
struct AgentHub {
    reports: Mutex<VecDeque<String>>,
}

struct Broadcast {
    memory: SharedMemory,
    max_byte_length: Option<usize>,
    received: mpsc::Sender<()>,
}

fn monotonic_ms() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

/// The members of `$262.agent` that every agent has.
fn define_agent_common(vm: &mut Vm, agent: priti12::ObjRef) {
    vm.define_host_fn(agent, "sleep", 1, |vm, _this, args, _nt| {
        let ms = match args.first() {
            Some(v) => vm.to_number(v)?,
            None => 0.0,
        };
        std::thread::sleep(Duration::from_millis(ms.clamp(0.0, 60_000.0) as u64));
        Ok(Value::Undefined)
    });
    vm.define_host_fn(agent, "monotonicNow", 0, |_vm, _this, _args, _nt| Ok(Value::Number(monotonic_ms())));
}

/// `$262.agent` for the agent that runs the test: start, broadcast and getReport.
fn install_agent_parent(vm: &mut Vm, host: &Value, timeout_ms: u64) {
    let Value::Object(host) = *host else { return };
    let agent_val = vm.new_object();
    let Value::Object(agent) = agent_val else { return };
    vm.define(host, Rc::from("agent"), agent_val);
    define_agent_common(vm, agent);

    let hub = Arc::new(AgentHub::default());
    let agents: Rc<RefCell<Vec<mpsc::Sender<Broadcast>>>> = Rc::default();

    let (start_hub, start_agents) = (Arc::clone(&hub), Rc::clone(&agents));
    vm.define_host_fn(agent, "start", 1, move |vm, _this, args, _nt| {
        let source = args.first().cloned().unwrap_or(Value::Undefined);
        let source = vm.to_string(&source)?.to_string();
        let (tx, rx) = mpsc::channel();
        let hub = Arc::clone(&start_hub);
        let spawned = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run_agent(&source, &rx, &hub, timeout_ms));
        if spawned.is_err() {
            return Err(vm.range_error("could not start an agent thread"));
        }
        start_agents.borrow_mut().push(tx);
        Ok(Value::Undefined)
    });

    let broadcast_agents = Rc::clone(&agents);
    vm.define_host_fn(agent, "broadcast", 2, move |vm, _this, args, _nt| {
        let buffer = args.first().cloned().unwrap_or(Value::Undefined);
        let Some(memory) = vm.shared_memory(&buffer) else {
            return Err(vm.range_error("broadcast needs a SharedArrayBuffer"));
        };
        let max_byte_length = vm.buffer_max_byte_length(&buffer);
        let (received, acks) = mpsc::channel();
        let mut sent = 0;
        for tx in broadcast_agents.borrow().iter() {
            let message = Broadcast { memory: memory.clone(), max_byte_length, received: received.clone() };
            sent += usize::from(tx.send(message).is_ok());
        }
        drop(received);
        // Return only once every agent has the buffer.
        for _ in 0..sent {
            if acks.recv_timeout(Duration::from_millis(timeout_ms)).is_err() {
                break;
            }
        }
        Ok(Value::Undefined)
    });

    vm.define_host_fn(agent, "getReport", 0, move |_vm, _this, _args, _nt| {
        let report = hub.reports.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        Ok(report.map_or(Value::Null, |r| Value::String(Rc::from(r.as_str()))))
    });
}

/// One agent thread: run its script, then hand it the broadcast buffer.
fn run_agent(source: &str, broadcasts: &mpsc::Receiver<Broadcast>, hub: &Arc<AgentHub>, timeout_ms: u64) {
    let mut vm = Vm::new();
    vm.deadline = Some(Instant::now() + Duration::from_millis(timeout_ms));
    vm.set_can_block(true);
    let host = install_262(&mut vm);
    let g = vm.global;
    vm.define(g, Rc::from("$262"), host.clone());
    let Value::Object(host) = host else { return };
    let agent_val = vm.new_object();
    let Value::Object(agent) = agent_val else { return };
    vm.define(host, Rc::from("agent"), agent_val);
    define_agent_common(&mut vm, agent);

    let reports = Arc::clone(hub);
    vm.define_host_fn(agent, "report", 1, move |vm, _this, args, _nt| {
        let value = args.first().cloned().unwrap_or(Value::Undefined);
        let text = vm.to_string(&value)?.to_string();
        reports.reports.lock().unwrap_or_else(|e| e.into_inner()).push_back(text);
        Ok(Value::Undefined)
    });
    vm.define_host_fn(agent, "receiveBroadcast", 1, |vm, _this, args, _nt| {
        let callback = args.first().cloned().unwrap_or(Value::Undefined);
        let g = vm.global;
        vm.define(g, Rc::from("__onBroadcast"), callback);
        Ok(Value::Undefined)
    });
    vm.define_host_fn(agent, "leaving", 0, |_vm, _this, _args, _nt| Ok(Value::Undefined));

    let failed = |vm: &mut Vm, hub: &AgentHub, error: Value| {
        let text = format!("agent error: {}", vm.describe_error(&error));
        hub.reports.lock().unwrap_or_else(|e| e.into_inner()).push_back(text);
    };
    if let Err(e) = vm.eval_script(source) {
        let text = format!("agent error: {}", vm.describe_error(&e));
        hub.reports.lock().unwrap_or_else(|e| e.into_inner()).push_back(text);
        return;
    }
    let g = Value::Object(vm.global);
    let callback = vm.get(&g, "__onBroadcast").unwrap_or(Value::Undefined);
    if !matches!(callback, Value::Undefined) {
        let Ok(message) = broadcasts.recv_timeout(Duration::from_millis(timeout_ms)) else { return };
        let buffer = vm.new_shared_array_buffer(message.memory, message.max_byte_length);
        let _ = message.received.send(());
        if let Err(e) = vm.call(&callback, Value::Undefined, &[buffer]) {
            failed(&mut vm, hub, e);
        }
    }
    if let Err(e) = vm.run_jobs_and_waiters(Duration::from_millis(timeout_ms)) {
        failed(&mut vm, hub, e);
    }
}

/// Pending `setTimeout` callbacks: due time and function. The function is also kept in
/// a global so that the collector can't free it.
type Timers = Rc<RefCell<Vec<(Instant, Value)>>>;

fn install_set_timeout(vm: &mut Vm, timers: &Timers) {
    let timers = Rc::clone(timers);
    let mut next_id = 0u32;
    let g = vm.global;
    let next = RefCell::new(move || {
        next_id += 1;
        next_id
    });
    vm.define_host_fn(g, "setTimeout", 2, move |vm, _this, args, _nt| {
        let callback = args.first().cloned().unwrap_or(Value::Undefined);
        let delay = match args.get(1) {
            Some(v) => vm.to_number(v)?,
            None => 0.0,
        };
        let id = (next.borrow_mut())();
        let g = vm.global;
        vm.define(g, Rc::from(format!("__timer{id}").as_str()), callback.clone());
        let due = Instant::now() + Duration::from_millis(delay.clamp(0.0, 60_000.0) as u64);
        timers.borrow_mut().push((due, callback));
        Ok(Value::Number(f64::from(id)))
    });
}

/// Jobs, `waitAsync` waiters and timers until nothing is left or `budget` has passed.
fn run_event_loop(vm: &mut Vm, timers: &Timers, budget: Duration) -> Result<(), Value> {
    let end = Instant::now() + budget;
    loop {
        if timers.borrow().is_empty() {
            vm.run_jobs_and_waiters(end.saturating_duration_since(Instant::now()))?;
            if timers.borrow().is_empty() {
                return Ok(());
            }
        }
        vm.run_jobs_and_waiters(Duration::ZERO)?;
        let now = Instant::now();
        if now >= end {
            return Ok(());
        }
        let due = {
            let mut timers = timers.borrow_mut();
            let next = timers.iter().enumerate().min_by_key(|(_, (at, _))| *at).map(|(i, (at, _))| (i, *at));
            match next {
                Some((i, at)) if at <= now => Some(timers.remove(i).1),
                _ => None,
            }
        };
        match due {
            Some(callback) => {
                vm.call(&callback, Value::Undefined, &[])?;
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

fn install_262(vm: &mut Vm) -> Value {
    let host_obj_val = vm.new_object();
    let Value::Object(host_obj) = host_obj_val else { return host_obj_val };
    let g = vm.global;
    vm.define(host_obj, Rc::from("global"), Value::Object(g));
    let ams = vm.abstract_module_source();
    vm.define(host_obj, Rc::from("AbstractModuleSource"), ams);
    vm.define_host_fn(host_obj, "detachArrayBuffer", 1, |vm, _this, args, _nt| {
        let buf = args.first().cloned().unwrap_or(Value::Undefined);
        vm.detach_array_buffer(&buf)?;
        Ok(Value::Undefined)
    });
    vm.define_host_fn(host_obj, "gc", 0, |vm, _this, _args, _nt| {
        vm.collect_garbage();
        Ok(Value::Undefined)
    });
    vm.define_host_fn(host_obj, "evalScript", 1, |vm, _this, args, _nt| {
        let src = args.first().cloned().unwrap_or(Value::Undefined);
        let s = vm.to_string(&src)?;
        vm.eval_script(&s)
    });
    vm.define_host_fn(host_obj, "createRealm", 0, |vm, _this, _args, _nt| {
        let id = match vm.create_realm() {
            Ok(id) => id,
            Err(e) => return Err(vm.range_error(&e)),
        };
        let v = vm.with_realm(id, |vm| {
            let v = install_262(vm);
            let g = vm.global;
            vm.define(g, Rc::from("$262"), v.clone());
            v
        });
        Ok(v)
    });
    host_obj_val
}
