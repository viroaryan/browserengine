//! `setTimeout` / `setInterval` queue for one realm. The host advances it with
//! [`crate::JsRuntime::step_timers`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use priti12::{ObjRef, Value, Vm};

use crate::host::{arg, arg_num, global_set, host_fn};

#[derive(Clone)]
pub struct Timer {
    pub id: u32,
    pub callback: ObjRef,
    /// Extra arguments passed to the callback (`setTimeout(fn, ms, a, b)`).
    pub args: Vec<Value>,
    pub delay_ms: u64,
    pub remaining_ms: u64,
    pub is_interval: bool,
}

#[derive(Default, Clone)]
pub struct TimerQueue {
    pub next_id: Rc<RefCell<u32>>,
    pub timers: Rc<RefCell<Vec<Timer>>>,
    pub virtual_ms: Rc<Cell<u64>>,
}

impl TimerQueue {
    pub fn new() -> Self {
        Self {
            next_id: Rc::new(RefCell::new(1)),
            timers: Rc::new(RefCell::new(Vec::new())),
            virtual_ms: Rc::new(Cell::new(0)),
        }
    }

    pub fn advance_virtual(&self, delta_ms: u64) {
        self.virtual_ms.set(self.virtual_ms.get().saturating_add(delta_ms));
    }

    pub fn virtual_ms(&self) -> u64 {
        self.virtual_ms.get()
    }

    pub fn add_timer(&self, callback: ObjRef, args: Vec<Value>, delay_ms: u64, is_interval: bool) -> u32 {
        let mut id_guard = self.next_id.borrow_mut();
        let id = *id_guard;
        *id_guard += 1;
        self.timers.borrow_mut().push(Timer {
            id,
            callback,
            args,
            delay_ms,
            remaining_ms: delay_ms,
            is_interval,
        });
        id
    }

    pub fn remove_timer(&self, id: u32) {
        self.timers.borrow_mut().retain(|t| t.id != id);
    }

    pub fn clear(&self) {
        self.timers.borrow_mut().clear();
    }

    /// Every callback and argument object, for the GC root set.
    pub fn roots(&self, out: &mut Vec<ObjRef>) {
        for t in self.timers.borrow().iter() {
            out.push(t.callback);
            out.extend(t.args.iter().filter_map(Value::as_object));
        }
    }
}

pub fn init_timers(vm: &mut Vm, queue: TimerQueue) {
    for (name, is_interval) in [("setTimeout", false), ("setInterval", true)] {
        let q = queue.clone();
        let f = host_fn(vm, name, 2, move |vm, _this, args, _| {
            let Value::Object(cb) = arg(args, 0) else { return Ok(Value::Number(0.0)) };
            if !vm.is_callable(&Value::Object(cb)) {
                return Ok(Value::Number(0.0));
            }
            let delay = arg_num(vm, args, 1, 0.0);
            let delay = if delay.is_finite() { delay.max(0.0) as u64 } else { 0 };
            let extra = args.get(2..).map(<[Value]>::to_vec).unwrap_or_default();
            Ok(Value::Number(q.add_timer(cb, extra, delay, is_interval) as f64))
        });
        global_set(vm, name, Value::Object(f));
    }
    for name in ["clearTimeout", "clearInterval"] {
        let q = queue.clone();
        let f = host_fn(vm, name, 1, move |vm, _this, args, _| {
            let id = arg_num(vm, args, 0, 0.0);
            if id.is_finite() && id > 0.0 {
                q.remove_timer(id as u32);
            }
            Ok(Value::Undefined)
        });
        global_set(vm, name, Value::Object(f));
    }
    let q_virt = queue;
    let virt_fn = host_fn(vm, "__nirvanaVirtualMs", 0, move |_vm, _this, _args, _| {
        Ok(Value::Number(q_virt.virtual_ms() as f64))
    });
    global_set(vm, "__nirvanaVirtualMs", Value::Object(virt_fn));
}
