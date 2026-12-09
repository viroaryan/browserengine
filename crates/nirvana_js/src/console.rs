//! `console` for page scripts: messages go to a per-realm log buffer the host reads.

use std::sync::{Arc, Mutex};

use priti12::{Value, Vm};

use crate::host::arg;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogLevel {
    Log,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub level: LogLevel,
    pub message: String,
}

pub type LogStore = Arc<Mutex<Vec<LogEntry>>>;

/// Most entries kept per realm; a page that logs in a loop cannot grow memory forever.
const MAX_LOG_ENTRIES: usize = 2_000;

fn push(store: &LogStore, level: LogLevel, message: String) {
    if let Ok(mut logs) = store.lock()
        && logs.len() < MAX_LOG_ENTRIES
    {
        logs.push(LogEntry { level, message });
    }
}

/// Formats console arguments like browsers do: strings as-is, other values displayed,
/// with `%s` / `%d` / `%i` / `%f` / `%o` / `%O` / `%c` substitution in a leading string.
fn format_args(vm: &mut Vm, args: &[Value]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = args;
    if let Some(Value::String(fmt)) = args.first()
        && fmt.contains('%')
    {
        let mut out = String::new();
        let mut used = 1;
        let mut chars = fmt.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some(k @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'c')) => {
                    chars.next();
                    let v = arg(args, used);
                    used += 1;
                    match k {
                        'c' => {}
                        'd' | 'i' => {
                            let n = vm.to_number(&v).unwrap_or(f64::NAN);
                            out.push_str(&vm.display(&Value::Number(n.trunc())));
                        }
                        'f' => {
                            let n = vm.to_number(&v).unwrap_or(f64::NAN);
                            out.push_str(&vm.display(&Value::Number(n)));
                        }
                        _ => out.push_str(&display(vm, &v)),
                    }
                }
                _ => out.push('%'),
            }
        }
        parts.push(out);
        rest = args.get(used..).unwrap_or(&[]);
    }
    for v in rest {
        parts.push(display(vm, v));
    }
    parts.join(" ")
}

fn display(vm: &mut Vm, v: &Value) -> String {
    match v {
        Value::String(s) => s.to_string(),
        Value::Object(_) => {
            let base = vm.display(v);
            if base.contains("Error")
                && let Value::String(st) = crate::host::get(vm, v, "stack")
                && !st.is_empty()
            {
                return format!("{base}\n{st}");
            }
            base
        }
        other => vm.display(other),
    }
}

pub fn init_console(vm: &mut Vm, store: LogStore) {
    let console = vm.new_object();
    let Value::Object(c) = console else { return };
    let levels = [
        ("log", LogLevel::Log),
        ("debug", LogLevel::Log),
        ("trace", LogLevel::Log),
        ("dir", LogLevel::Log),
        ("dirxml", LogLevel::Log),
        ("table", LogLevel::Log),
        ("info", LogLevel::Info),
        ("warn", LogLevel::Warn),
        ("error", LogLevel::Error),
    ];
    for (name, level) in levels {
        let store = store.clone();
        vm.define_host_fn(c, name, 0, move |vm, _this, args, _| {
            let msg = format_args(vm, args);
            push(&store, level.clone(), msg);
            Ok(Value::Undefined)
        });
    }
    {
        let store = store.clone();
        vm.define_host_fn(c, "assert", 0, move |vm, _this, args, _| {
            if !arg(args, 0).truthy() {
                let rest = args.get(1..).unwrap_or(&[]);
                let detail = format_args(vm, rest);
                let msg = if detail.is_empty() { "Assertion failed".to_string() } else { format!("Assertion failed: {detail}") };
                push(&store, LogLevel::Error, msg);
            }
            Ok(Value::Undefined)
        });
    }
    // Grouping, counting and timing don't change what is recorded; they exist so pages
    // that call them keep running.
    for name in ["group", "groupCollapsed", "groupEnd", "time", "timeEnd", "timeLog", "count", "countReset", "clear", "profile", "profileEnd", "timeStamp"] {
        vm.define_host_fn(c, name, 0, |_, _, _, _| Ok(Value::Undefined));
    }
    let g = vm.global;
    vm.define_hidden(g, "console", console);
}
