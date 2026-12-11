//! The generic Array.prototype algorithms of ECMA-262 §23.1.3, written against the
//! object model (HasProperty / Get / Set / DeletePropertyOrThrow) instead of a copy of the
//! elements, so they work on any array-like up to the spec's 2^53 - 1 length limit:
//! `arguments`, NodeLists, `{ length: 2 ** 53 - 1 }`, proxies, typed arrays, frozen
//! arrays and arrays whose prototype carries indexed accessors.
//!
//! The plain-array fast paths in `builtins.rs` handle the common case and fall back here
//! whenever an observable step (a setter, a trap, a non-writable element) could differ.

use super::*;

/// 2^53 - 1, the largest length an array-like may have.
pub(super) const MAX_SAFE: u64 = 9_007_199_254_740_991;

#[inline]
fn key(i: u64) -> Rc<str> {
    Rc::from(i.to_string())
}

#[inline]
fn has(vm: &mut Vm, o: ObjRef, i: u64) -> Result<bool, Val> {
    vm.has_property_v(o, &i.to_string())
}

#[inline]
fn get(vm: &mut Vm, o: ObjRef, i: u64) -> R {
    vm.get_v(&Val::Object(o), &i.to_string())
}

#[inline]
fn set(vm: &mut Vm, o: ObjRef, i: u64, v: Val) -> Result<(), Val> {
    vm.set_v(&Val::Object(o), key(i), v, true)
}

fn del(vm: &mut Vm, o: ObjRef, i: u64) -> Result<(), Val> {
    if !vm.delete_key_v(o, &Val::String(key(i)))? {
        return Err(vm.type_error_v(&format!("Cannot delete property '{i}'")));
    }
    Ok(())
}

/// LengthOfArrayLike(o) as an integer in 0..=2^53-1.
pub(super) fn len_of(vm: &mut Vm, o: ObjRef) -> Result<u64, Val> {
    Ok(length_of(vm, o)? as u64)
}

fn set_len(vm: &mut Vm, o: ObjRef, n: u64) -> Result<(), Val> {
    vm.set_v(&Val::Object(o), Rc::from("length"), Val::Number(n as f64), true)
}

/// A relative index argument resolved against `len` (§23.1.3 "relativeStart" steps):
/// negative values count from the end, the result is clamped to 0..=len.
pub(super) fn relative(vm: &mut Vm, v: &Val, len: u64, default: u64) -> Result<u64, Val> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer_or_infinity(vm.to_number_v(v)?);
    let lf = len as f64;
    Ok(if n < 0.0 { (lf + n).max(0.0) as u64 } else { n.min(lf) as u64 })
}

/// Moves element `from` to `to` (or deletes `to` when `from` is a hole): the inner step
/// shared by shift, unshift, splice and copyWithin.
#[inline]
fn move_elem(vm: &mut Vm, o: ObjRef, from: u64, to: u64) -> Result<(), Val> {
    vm.native_tick()?;
    if has(vm, o, from)? {
        let v = get(vm, o, from)?;
        set(vm, o, to, v)
    } else {
        del(vm, o, to)
    }
}

/// Array.prototype.push (§23.1.3.23).
pub(super) fn push(vm: &mut Vm, this: &Val, args: &[Val]) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    let argc = args.len() as u64;
    if len + argc > MAX_SAFE {
        return Err(vm.type_error_v("Pushing too many elements onto an array-like"));
    }
    for (i, v) in args.iter().enumerate() {
        set(vm, o, len + i as u64, v.clone())?;
    }
    set_len(vm, o, len + argc)?;
    Ok(Val::Number((len + argc) as f64))
}

/// Array.prototype.pop (§23.1.3.22).
pub(super) fn pop(vm: &mut Vm, this: &Val) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    if len == 0 {
        set_len(vm, o, 0)?;
        return Ok(Val::Undefined);
    }
    let v = get(vm, o, len - 1)?;
    del(vm, o, len - 1)?;
    set_len(vm, o, len - 1)?;
    Ok(v)
}

/// Array.prototype.shift (§23.1.3.27).
pub(super) fn shift(vm: &mut Vm, this: &Val) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    if len == 0 {
        set_len(vm, o, 0)?;
        return Ok(Val::Undefined);
    }
    let first = get(vm, o, 0)?;
    for k in 1..len {
        move_elem(vm, o, k, k - 1)?;
    }
    del(vm, o, len - 1)?;
    set_len(vm, o, len - 1)?;
    Ok(first)
}

/// Array.prototype.unshift (§23.1.3.37).
pub(super) fn unshift(vm: &mut Vm, this: &Val, args: &[Val]) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    let argc = args.len() as u64;
    if argc > 0 {
        if len + argc > MAX_SAFE {
            return Err(vm.type_error_v("Unshifting too many elements onto an array-like"));
        }
        let mut k = len;
        while k > 0 {
            move_elem(vm, o, k - 1, k + argc - 1)?;
            k -= 1;
        }
        for (j, v) in args.iter().enumerate() {
            set(vm, o, j as u64, v.clone())?;
        }
    }
    set_len(vm, o, len + argc)?;
    Ok(Val::Number((len + argc) as f64))
}

/// Array.prototype.splice (§23.1.3.31).
pub(super) fn splice(vm: &mut Vm, this: &Val, args: &[Val]) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    let start = relative(vm, &arg(args, 0), len, 0)?;
    let item_count = args.len().saturating_sub(2) as u64;
    let delete_count = match args.len() {
        0 => 0,
        1 => len - start,
        _ => {
            let dc = to_integer_or_infinity(vm.to_number_v(&args[1])?);
            dc.clamp(0.0, (len - start) as f64) as u64
        }
    };
    if len + item_count - delete_count > MAX_SAFE {
        return Err(vm.type_error_v("Array.prototype.splice: result length exceeds 2^53 - 1"));
    }
    let mut sink = Sink::new(vm, o, delete_count as f64)?;
    for k in 0..delete_count {
        vm.native_tick()?;
        let from = start + k;
        if has(vm, o, from)? {
            let v = get(vm, o, from)?;
            sink.put(vm, k as usize, v)?;
        }
    }
    let removed = sink.finish(vm, delete_count as usize)?;
    if item_count < delete_count {
        for k in start..len - delete_count {
            move_elem(vm, o, k + delete_count, k + item_count)?;
        }
        let mut k = len;
        while k > len - delete_count + item_count {
            vm.native_tick()?;
            del(vm, o, k - 1)?;
            k -= 1;
        }
    } else if item_count > delete_count {
        let mut k = len - delete_count;
        while k > start {
            move_elem(vm, o, k + delete_count - 1, k + item_count - 1)?;
            k -= 1;
        }
    }
    for (i, v) in args.iter().skip(2).enumerate() {
        set(vm, o, start + i as u64, v.clone())?;
    }
    set_len(vm, o, len - delete_count + item_count)?;
    Ok(removed)
}

/// Array.prototype.fill (§23.1.3.7).
pub(super) fn fill(vm: &mut Vm, this: &Val, args: &[Val]) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    let value = arg(args, 0);
    let start = relative(vm, &arg(args, 1), len, 0)?;
    let end = relative(vm, &arg(args, 2), len, len)?;
    for k in start..end {
        vm.native_tick()?;
        set(vm, o, k, value.clone())?;
    }
    Ok(Val::Object(o))
}

/// Array.prototype.copyWithin (§23.1.3.4).
pub(super) fn copy_within(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let len = len_of(vm, o)?;
    // ToIntegerOrInfinity(undefined) is 0, so an absent target or start means 0.
    let to = relative(vm, &arg(args, 0), len, 0)?;
    let from = relative(vm, &arg(args, 1), len, 0)?;
    let fin = relative(vm, &arg(args, 2), len, len)?;
    let mut count = fin.saturating_sub(from).min(len - to);
    if count == 0 {
        return Ok(Val::Object(o));
    }
    // A plain dense array with nothing observable in the way: one memmove.
    if super::simple_array(vm, &Val::Object(o), false, true)
        && !vm.heap.has_index_props(o)
        && let ObjectKind::Array(el) = &mut vm.heap.get_mut(o).kind
        && el.len() as u64 == len
    {
        let src: Vec<Val> = el[from as usize..(from + count) as usize].to_vec();
        el[to as usize..(to + count) as usize].clone_from_slice(&src);
        return Ok(Val::Object(o));
    }
    if from < to && to < from + count {
        let (mut f, mut t) = (from + count, to + count);
        while count > 0 {
            f -= 1;
            t -= 1;
            move_elem(vm, o, f, t)?;
            count -= 1;
        }
    } else {
        let (mut f, mut t) = (from, to);
        while count > 0 {
            move_elem(vm, o, f, t)?;
            f += 1;
            t += 1;
            count -= 1;
        }
    }
    Ok(Val::Object(o))
}

/// SortCompare (§23.1.3.30.2) for the default (no comparator) ordering, applied to the
/// list collected by SortIndexedProperties: undefineds last, the rest by their strings.
pub(super) fn sort_values(vm: &mut Vm, items: Vec<Val>, cmp: &Val) -> Result<Vec<Val>, Val> {
    let mut undefs = 0usize;
    let mut defined = Vec::with_capacity(items.len());
    for v in items {
        if v.is_undefined() {
            undefs += 1;
        } else {
            defined.push(v);
        }
    }
    let mut sorted = if cmp.is_undefined() {
        let mut keyed: Vec<(Rc<str>, Val)> = Vec::with_capacity(defined.len());
        for v in defined {
            let s = vm.to_string_v(&v)?;
            keyed.push((s, v));
        }
        keyed.sort_by(|(a, _), (b, _)| compare_utf16(a, b));
        keyed.into_iter().map(|(_, v)| v).collect()
    } else {
        merge_sort_with_cmp(vm, defined, cmp)?
    };
    sorted.extend(std::iter::repeat_n(Val::Undefined, undefs));
    Ok(sorted)
}

/// Array.prototype.sort (§23.1.3.30) on anything that is not a plain array: collects the
/// present elements (skipping holes), sorts them, writes them back and deletes the tail.
pub(super) fn sort(vm: &mut Vm, this: &Val, cmp: &Val) -> R {
    let o = vm.to_object_v(this)?;
    let len = len_of(vm, o)?;
    let mut items = Vec::new();
    for k in 0..len {
        vm.native_tick()?;
        if has(vm, o, k)? {
            items.push(get(vm, o, k)?);
        }
    }
    let sorted = sort_values(vm, items, cmp)?;
    let count = sorted.len() as u64;
    for (j, v) in sorted.into_iter().enumerate() {
        set(vm, o, j as u64, v)?;
    }
    for j in count..len {
        vm.native_tick()?;
        del(vm, o, j)?;
    }
    Ok(Val::Object(o))
}

/// True when `o`'s prototype chain is made of ordinary objects with no indexed
/// properties, so writing past the end of a plain array cannot reach a setter or a
/// non-writable inherited element.
pub(super) fn protos_index_free(vm: &Vm, o: ObjRef) -> bool {
    let mut p = vm.heap.get(o).proto;
    let mut depth = 0;
    while let Some(q) = p {
        let obj = vm.heap.get(q);
        match &obj.kind {
            ObjectKind::Array(el) if el.is_empty() => {}
            ObjectKind::Ordinary => {}
            _ => return false,
        }
        if vm.heap.has_index_props(q) {
            return false;
        }
        depth += 1;
        if depth > 8 {
            return false;
        }
        p = obj.proto;
    }
    true
}

#[cfg(test)]
mod tests {
    use crate::vm::Vm;

    fn eval(src: &str) -> String {
        let mut vm = Vm::new();
        match vm.eval_v(src) {
            Ok(v) => vm.to_string_v(&v).map(|s| s.to_string()).unwrap_or_else(|_| "ERR".into()),
            Err(e) => format!("ERR {e}"),
        }
    }

    #[test]
    fn huge_array_likes() {
        assert_eq!(
            eval("var o = {length: 2**53 - 1, [2**53 - 2]: 'x'}; Array.prototype.splice.call(o, 2**53 - 2, 1)[0] + o.length"),
            "x9007199254740990"
        );
        assert_eq!(eval("var o = {length: 2**53 - 1}; try { [].push.call(o, 1); 'no' } catch (e) { e.constructor.name }"), "TypeError");
        assert_eq!(eval("var o = {length: 2**53 - 1}; try { [].unshift.call(o, 1); 'no' } catch (e) { e.constructor.name }"), "TypeError");
        assert_eq!(eval("var o = {length: 2**53 + 5}; [].unshift.call(o); o.length"), "9007199254740991");
        assert_eq!(eval("var o = {length: 2**53 - 1}; [].fill.call(o, 7, 2**53 - 3); o[2**53 - 2]"), "7");
    }

    #[test]
    fn array_like_shift_unshift_splice() {
        assert_eq!(eval("var o = {0:'a', 1:'b', 2:'c', length: 3}; [].shift.call(o) + JSON.stringify(o)"), "a{\"0\":\"b\",\"1\":\"c\",\"length\":2}");
        assert_eq!(eval("var o = {0:'a', length: 1}; [].unshift.call(o, 'x', 'y'); JSON.stringify(o)"), "{\"0\":\"x\",\"1\":\"y\",\"2\":\"a\",\"length\":3}");
        assert_eq!(eval("var o = {0:1, 1:2, 2:3, 3:4, length: 4}; var r = [].splice.call(o, 1, 2, 'a'); JSON.stringify([r, o])"), "[[2,3],{\"0\":1,\"1\":\"a\",\"2\":4,\"length\":3}]");
        assert_eq!(eval("var o = {0:1, 2:3, length: 3}; [].copyWithin.call(o, 0, 1); JSON.stringify(o)"), "{\"1\":3,\"2\":3,\"length\":3}");
        assert_eq!(eval("[1,2,3,4,5].copyWithin(-2, 0, 2).join()"), "1,2,3,1,2");
        assert_eq!(eval("[1,2,3,4,5].copyWithin(1, 0).join()"), "1,1,2,3,4");
    }

    #[test]
    fn frozen_and_inherited_setters() {
        assert_eq!(eval("try { Object.freeze([1]).push(2); 'no' } catch (e) { e.constructor.name }"), "TypeError");
        assert_eq!(eval("try { Object.freeze([]).unshift(); 'no' } catch (e) { e.constructor.name }"), "TypeError");
        assert_eq!(
            eval("var seen = 0; Object.defineProperty(Array.prototype, '0', {set(v) { seen = v }, configurable: true}); var a = []; a.push(5); delete Array.prototype[0]; seen + ':' + a.length"),
            "5:1"
        );
    }

    #[test]
    fn sort_generic() {
        assert_eq!(eval("var o = {0:'b', 2:'a', 3: undefined, length: 5}; [].sort.call(o); JSON.stringify(o)"), "{\"0\":\"a\",\"1\":\"b\",\"length\":5}");
        assert_eq!(eval("try { [].sort.call(null, 1); 'no' } catch (e) { e.constructor.name }"), "TypeError");
    }
}
