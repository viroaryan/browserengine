//! Runs an ES module file and the modules it imports from the same directory tree.
//!
//! `cargo run --release -p priti12 --example runmodule -- path/to/main.js`
//!
//! `console.log(...)` lines go to stdout. The process exits with status 1 when loading,
//! linking or evaluating the module graph fails (also through a top-level `await`).

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use priti12::{ModuleHost, Vm};

struct FsHost {
    root: PathBuf,
}

impl ModuleHost for FsHost {
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Option<String> {
        Some(priti12::vm::resolve_module_specifier(referrer, specifier).to_string())
    }

    fn fetch(&self, url: &str) -> Result<String, String> {
        let rel = url.trim_start_matches("./").trim_start_matches('/');
        let path = self.root.join(rel);
        fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

fn main() {
    let arg = std::env::args().nth(1).expect("usage: runmodule <file.js>");
    let path = PathBuf::from(&arg);
    let root = path.parent().map(PathBuf::from).unwrap_or_default();
    let name = path.file_name().expect("file name").to_string_lossy().to_string();
    let src = fs::read_to_string(&path).expect("read module");
    let mut vm = Vm::new();
    vm.module_host = Some(Rc::new(FsHost { root }));
    let res = vm.eval_module(&format!("./{name}"), &src);
    let jobs = vm.run_jobs_toplevel();
    for line in vm.console.drain(..) {
        println!("{line}");
    }
    if let Err(e) = jobs {
        println!("ERROR {}", vm.describe_error(&e));
        std::process::exit(1);
    }
    if let Err(e) = res {
        println!("ERROR {e}");
        std::process::exit(1);
    }
}
