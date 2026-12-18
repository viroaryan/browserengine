//! JavaScript values.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use crate::bigint::BigInt;
use crate::heap::ObjRef;

/// Unique identifier for a JavaScript `Symbol`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SymId(pub u32);

/// Public JavaScript value (external ABI kept stable for embedders like `nirvana_js`).
/// Objects live in the [`crate::heap::Heap`] and are referenced by index.
#[derive(Clone, Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(Rc<BigInt>),
    String(Rc<str>),
    Symbol(SymId),
    Object(ObjRef),
    /// Internal marker: an uninitialised `let`/`const` (temporal dead zone) or an
    /// array hole. Never visible to scripts.
    Empty,
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::String(Rc::from(s))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn as_object(&self) -> Option<ObjRef> {
        match self {
            Value::Object(o) => Some(*o),
            _ => None,
        }
    }

    /// `ToBoolean`.
    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null | Value::Empty => false,
            Value::Bool(b) => *b,
            Value::Number(n) => !(*n == 0.0 || n.is_nan()),
            Value::BigInt(b) => !b.is_zero(),
            Value::String(s) => !s.is_empty(),
            Value::Symbol(_) | Value::Object(_) => true,
        }
    }
}

/// `IsStrictlyEqual` (`===`).
pub fn strict_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x == y,
        _ => false,
    }
}

/// `SameValueZero` (used by `includes`, `Map`, `Set`).
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_nan() && y.is_nan() => true,
        _ => strict_equals(a, b),
    }
}

/// `SameValue` (used by `Object.is`).
pub fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.is_nan() && y.is_nan()) || (x == y && x.is_sign_negative() == y.is_sign_negative())
        }
        _ => strict_equals(a, b),
    }
}

/// Number of UTF-16 code units, which is what `length` means for JS strings.
#[inline]
pub fn utf16_len(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.encode_utf16().count() }
}

/// The UTF-16 code unit at `index`.
pub fn utf16_at(s: &str, index: usize) -> Option<u16> {
    if s.is_ascii() {
        s.as_bytes().get(index).map(|b| *b as u16)
    } else {
        s.encode_utf16().nth(index)
    }
}

/// The substring between UTF-16 offsets `start..end` (clamped).
pub fn utf16_slice(s: &str, start: usize, end: usize) -> String {
    if s.is_ascii() {
        let end = end.min(s.len());
        let start = start.min(end);
        return s[start..end].to_string();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let end = end.min(units.len());
    let start = start.min(end);
    String::from_utf16_lossy(&units[start..end])
}

// ---------------------------------------------------------------------------
// Internal VM value representation: O(1) lazy String Ropes + inline SmallBigInt

/// Byte length above which string concatenation builds a lazy balanced Rope instead of copying.
pub(crate) const ROPE_FLAT_THRESHOLD: usize = 64;

/// Maximum ECMAScript string length (2^30 code units, bounded conservatively at 512 MiB).
pub(crate) const MAX_ROPE_BYTES: usize = 1 << 29;

#[derive(Clone, Debug)]
pub(crate) enum RopeChild {
    Flat(Rc<str>),
    /// The first `len` bytes of an append buffer shared by successive strings: `s + "x"`
    /// pushes onto the buffer when `s` ends at the buffer's end, so strings built by
    /// repeated appends share one buffer instead of copying a tree path per append.
    Buf(AppendBuf),
    Node(Rc<RopeNode>),
}

/// A view of the first `len` bytes (`utf16` code units) of a shared, append-only buffer.
/// Bytes past `len` belong to longer strings built on this one, never to this string.
#[derive(Clone, Debug)]
pub(crate) struct AppendBuf {
    buf: Rc<RefCell<String>>,
    len: usize,
    utf16: usize,
}

/// Size an append buffer grows to before appends start a new one.
const APPEND_BUF_MAX: usize = 4096;

impl AppendBuf {
    fn new(first: &Val, blen: usize) -> AppendBuf {
        let mut s = String::with_capacity(128.max(blen));
        let utf16 = append_val_into_buf(first, &mut s);
        AppendBuf { len: s.len(), buf: Rc::new(RefCell::new(s)), utf16 }
    }

    /// Whether `b` bytes can be appended in place: this view ends at the buffer's end and
    /// the buffer has room.
    fn can_extend(&self, b: usize) -> bool {
        let buf = self.buf.borrow();
        buf.len() == self.len && self.len + b <= APPEND_BUF_MAX
    }

    /// Appends `b` to the buffer (after [`AppendBuf::can_extend`]) and returns its UTF-16
    /// length.
    fn extend(&self, b: &Val) -> usize {
        // Flatten first: `b` may be a view of this very buffer (`s + s`).
        let piece: Rc<str> = match b {
            Val::String(s) => Rc::clone(s),
            Val::Rope(r) => r.flatten(),
            _ => unreachable!(),
        };
        self.buf.borrow_mut().push_str(&piece);
        utf16_len(&piece)
    }

    fn push_to(&self, out: &mut String) {
        out.push_str(&self.buf.borrow()[..self.len]);
    }

    fn to_rc(&self) -> Rc<str> {
        Rc::from(&self.buf.borrow()[..self.len])
    }
}

impl RopeChild {
    #[inline]
    fn height(&self) -> u16 {
        match self {
            RopeChild::Flat(_) | RopeChild::Buf(_) => 0,
            RopeChild::Node(n) => n.height,
        }
    }

    #[inline]
    fn byte_len(&self) -> usize {
        match self {
            RopeChild::Flat(s) => s.len(),
            RopeChild::Buf(b) => b.len,
            RopeChild::Node(n) => n.byte_len,
        }
    }

    #[inline]
    fn utf16_len(&self) -> usize {
        match self {
            RopeChild::Flat(s) => utf16_len(s),
            RopeChild::Buf(b) => b.utf16,
            RopeChild::Node(n) => n.utf16_len,
        }
    }

    #[inline]
    fn unwrap_flat(self) -> Self {
        match self {
            RopeChild::Node(ref n) => {
                if let Some(s) = n.flat.get() {
                    RopeChild::Flat(Rc::clone(s))
                } else {
                    self
                }
            }
            flat => flat,
        }
    }
}

/// Immutable, AVL-balanced, lazily-flattened string concatenation tree.
#[derive(Debug)]
pub(crate) struct RopeNode {
    pub byte_len: usize,
    pub utf16_len: usize,
    height: u16,
    left: RopeChild,
    right: RopeChild,
    flat: OnceCell<Rc<str>>,
}

impl RopeNode {
    #[inline]
    fn make_node(left: RopeChild, right: RopeChild) -> RopeChild {
        let byte_len = left.byte_len() + right.byte_len();
        let utf16_len = left.utf16_len() + right.utf16_len();
        let height = left.height().max(right.height()).saturating_add(1);
        RopeChild::Node(Rc::new(RopeNode {
            byte_len,
            utf16_len,
            height,
            left,
            right,
            flat: OnceCell::new(),
        }))
    }

    /// `head` followed by a new append buffer holding `b`, with the buffer at the top right
    /// so the following appends find it. The previous buffer (if `head` ends in one) folds
    /// into the balanced left side.
    fn with_new_buf(head: RopeChild, b: &Val, blen: usize) -> Rc<RopeNode> {
        let left = match head {
            RopeChild::Node(n) if matches!(n.right, RopeChild::Buf(_)) => Self::concat_balanced(n.left.clone(), n.right.clone()),
            other => other,
        };
        let RopeChild::Node(n) = Self::make_node(left, RopeChild::Buf(AppendBuf::new(b, blen))) else { unreachable!() };
        n
    }

    /// Balances `left` + `right` via AVL single/double rotations so tree depth stays `O(log N)`.
    fn concat_balanced(left: RopeChild, right: RopeChild) -> RopeChild {
        let lh = left.height();
        let rh = right.height();
        if lh > rh + 1 {
            let RopeChild::Node(ln) = left else { unreachable!() };
            let ll = &ln.left;
            let lr = &ln.right;
            if ll.height() >= lr.height() {
                let new_right = Self::concat_balanced(lr.clone(), right);
                Self::make_node(ll.clone(), new_right)
            } else {
                let RopeChild::Node(lrn) = lr else { unreachable!() };
                let new_left = Self::make_node(ll.clone(), lrn.left.clone());
                let new_right = Self::concat_balanced(lrn.right.clone(), right);
                Self::make_node(new_left, new_right)
            }
        } else if rh > lh + 1 {
            let RopeChild::Node(rn) = right else { unreachable!() };
            let rl = &rn.left;
            let rr = &rn.right;
            if rr.height() >= rl.height() {
                let new_left = Self::concat_balanced(left, rl.clone());
                Self::make_node(new_left, rr.clone())
            } else {
                let RopeChild::Node(rln) = rl else { unreachable!() };
                let new_left = Self::concat_balanced(left, rln.left.clone());
                let new_right = Self::make_node(rln.right.clone(), rr.clone());
                Self::make_node(new_left, new_right)
            }
        } else {
            Self::make_node(left, right)
        }
    }

    /// Iterative DFS flatten with cached `OnceCell<Rc<str>>` (zero recursion).
    pub fn flatten(&self) -> Rc<str> {
        if let Some(s) = self.flat.get() {
            return Rc::clone(s);
        }
        let mut out = String::with_capacity(self.byte_len);
        let mut stack: Vec<&RopeChild> = Vec::with_capacity((self.height as usize) + 2);
        stack.push(&self.right);
        stack.push(&self.left);
        while let Some(part) = stack.pop() {
            match part {
                RopeChild::Flat(s) => out.push_str(s),
                RopeChild::Buf(b) => b.push_to(&mut out),
                RopeChild::Node(n) => {
                    if let Some(s) = n.flat.get() {
                        out.push_str(s);
                    } else {
                        stack.push(&n.right);
                        stack.push(&n.left);
                    }
                }
            }
        }
        let rc: Rc<str> = Rc::from(out);
        let _ = self.flat.set(Rc::clone(&rc));
        rc
    }
}

/// Internal VM value carrying lazy string ropes and inline `i64` BigInts.
/// Size remains 24 bytes on 64-bit, matching [`Value`].
#[derive(Clone, Debug)]
pub(crate) enum Val {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    SmallBigInt(i64),
    BigInt(Rc<BigInt>),
    String(Rc<str>),
    Rope(Rc<RopeNode>),
    Symbol(SymId),
    Object(ObjRef),
    Empty,
}

impl Val {
    #[inline]
    pub fn str(s: &str) -> Self {
        Val::String(Rc::from(s))
    }

    #[inline]
    pub fn from_bigint(b: BigInt) -> Self {
        match b.as_i64() {
            Some(n) => Val::SmallBigInt(n),
            None => Val::BigInt(Rc::new(b)),
        }
    }

    #[inline]
    pub fn from_bigint_rc(b: Rc<BigInt>) -> Self {
        match b.as_i64() {
            Some(n) => Val::SmallBigInt(n),
            None => Val::BigInt(b),
        }
    }

    #[inline]
    pub fn from_value(v: Value) -> Self {
        match v {
            Value::Undefined => Val::Undefined,
            Value::Null => Val::Null,
            Value::Bool(b) => Val::Bool(b),
            Value::Number(n) => Val::Number(n),
            Value::BigInt(b) => Self::from_bigint_rc(b),
            Value::String(s) => Val::String(s),
            Value::Symbol(s) => Val::Symbol(s),
            Value::Object(o) => Val::Object(o),
            Value::Empty => Val::Empty,
        }
    }

    #[inline]
    pub fn from_value_ref(v: &Value) -> Self {
        Self::from_value(v.clone())
    }

    /// Normalizes internal representation (`Rope`, `SmallBigInt`) into public [`Value`].
    #[inline]
    pub fn into_value(self) -> Value {
        match self {
            Val::Undefined => Value::Undefined,
            Val::Null => Value::Null,
            Val::Bool(b) => Value::Bool(b),
            Val::Number(n) => Value::Number(n),
            Val::SmallBigInt(n) => Value::BigInt(Rc::new(BigInt::from_i64(n))),
            Val::BigInt(b) => Value::BigInt(b),
            Val::String(s) => Value::String(s),
            Val::Rope(r) => Value::String(r.flatten()),
            Val::Symbol(s) => Value::Symbol(s),
            Val::Object(o) => Value::Object(o),
            Val::Empty => Value::Empty,
        }
    }

    #[inline]
    pub fn is_nullish(&self) -> bool {
        matches!(self, Val::Undefined | Val::Null)
    }

    #[inline]
    pub fn is_undefined(&self) -> bool {
        matches!(self, Val::Undefined)
    }

    #[inline]
    pub fn is_str(&self) -> bool {
        matches!(self, Val::String(_) | Val::Rope(_))
    }

    #[inline]
    pub fn as_object(&self) -> Option<ObjRef> {
        match self {
            Val::Object(o) => Some(*o),
            _ => None,
        }
    }

    #[inline]
    pub fn str_byte_len(&self) -> Option<usize> {
        match self {
            Val::String(s) => Some(s.len()),
            Val::Rope(r) => Some(r.byte_len),
            _ => None,
        }
    }

    /// Materializes `String` or `Rope` into a flat `Rc<str>`.
    #[inline]
    pub fn flatten_str(&self) -> Option<Rc<str>> {
        match self {
            Val::String(s) => Some(Rc::clone(s)),
            Val::Rope(r) => Some(r.flatten()),
            _ => None,
        }
    }

    #[inline]
    fn into_rope_child(self) -> RopeChild {
        match self {
            Val::String(s) => RopeChild::Flat(s),
            Val::Rope(r) => RopeChild::Node(r).unwrap_flat(),
            _ => unreachable!("non-string into_rope_child"),
        }
    }

    /// `ToBoolean`.
    #[inline]
    pub fn truthy(&self) -> bool {
        match self {
            Val::Undefined | Val::Null | Val::Empty => false,
            Val::Bool(b) => *b,
            Val::Number(n) => !(*n == 0.0 || n.is_nan()),
            Val::SmallBigInt(n) => *n != 0,
            Val::BigInt(b) => !b.is_zero(),
            Val::String(s) => !s.is_empty(),
            Val::Rope(r) => r.byte_len > 0,
            Val::Symbol(_) | Val::Object(_) => true,
        }
    }
}

#[inline]
fn append_val_into_buf(b: &Val, buf: &mut String) -> usize {
    match b {
        Val::String(s) => {
            buf.push_str(s);
            utf16_len(s)
        }
        Val::Rope(rb) => {
            let u = rb.utf16_len;
            buf.push_str(&rb.flatten());
            u
        }
        _ => unreachable!(),
    }
}

/// Concatenates two string values (`Val::String` or `Val::Rope`) in O(1) via balanced Rope
/// when total byte length exceeds [`ROPE_FLAT_THRESHOLD`].
#[inline]
pub(crate) fn concat_str_vals(mut a: Val, b: Val) -> Option<Val> {
    let alen = a.str_byte_len()?;
    let blen = b.str_byte_len()?;
    if alen == 0 {
        return Some(b);
    }
    if blen == 0 {
        return Some(a);
    }
    let total = alen.saturating_add(blen);
    if total > MAX_ROPE_BYTES {
        return None;
    }
    if total <= ROPE_FLAT_THRESHOLD {
        let sa = a.flatten_str()?;
        let sb = b.flatten_str()?;
        let mut s = String::with_capacity(total);
        s.push_str(&sa);
        s.push_str(&sb);
        return Some(Val::String(Rc::from(s)));
    }
    if let Val::Rope(ref mut r) = a
        && let RopeChild::Buf(ref ab) = r.right
        && ab.can_extend(blen)
    {
        let b_u16 = ab.extend(&b);
        let view = AppendBuf { buf: Rc::clone(&ab.buf), len: ab.len + blen, utf16: ab.utf16 + b_u16 };
        if let Some(node) = Rc::get_mut(r) {
            node.right = RopeChild::Buf(view);
            node.byte_len += blen;
            node.utf16_len += b_u16;
            node.flat.take();
            return Some(a);
        }
        // Shared (the variable still holds `a`): a new node over the same buffer.
        return Some(Val::Rope(Rc::new(RopeNode {
            byte_len: r.byte_len + blen,
            utf16_len: r.utf16_len + b_u16,
            height: r.height,
            left: r.left.clone(),
            right: RopeChild::Buf(view),
            flat: OnceCell::new(),
        })));
    }
    if blen <= 256 {
        return Some(Val::Rope(RopeNode::with_new_buf(a.into_rope_child(), &b, blen)));
    }
    match RopeNode::concat_balanced(a.into_rope_child(), b.into_rope_child()) {
        RopeChild::Flat(s) => Some(Val::String(s)),
        RopeChild::Buf(b) => Some(Val::String(b.to_rc())),
        RopeChild::Node(n) => Some(Val::Rope(n)),
    }
}

#[inline]
pub(crate) fn val_strict_equals(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
        (Val::Bool(x), Val::Bool(y)) => x == y,
        (Val::Number(x), Val::Number(y)) => x == y,
        (Val::SmallBigInt(x), Val::SmallBigInt(y)) => x == y,
        (Val::BigInt(x), Val::BigInt(y)) => x == y,
        (Val::String(x), Val::String(y)) => x == y,
        (Val::Rope(x), Val::Rope(y)) => {
            Rc::ptr_eq(x, y) || (x.byte_len == y.byte_len && x.utf16_len == y.utf16_len && x.flatten() == y.flatten())
        }
        (Val::Rope(x), Val::String(y)) | (Val::String(y), Val::Rope(x)) => {
            x.byte_len == y.len() && x.flatten() == *y
        }
        (Val::Symbol(x), Val::Symbol(y)) => x == y,
        (Val::Object(x), Val::Object(y)) => x == y,
        _ => false,
    }
}

#[inline]
pub(crate) fn val_same_value_zero(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Number(x), Val::Number(y)) if x.is_nan() && y.is_nan() => true,
        _ => val_strict_equals(a, b),
    }
}

#[inline]
pub(crate) fn val_same_value(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Number(x), Val::Number(y)) => {
            (x.is_nan() && y.is_nan()) || (x == y && x.is_sign_negative() == y.is_sign_negative())
        }
        _ => val_strict_equals(a, b),
    }
}
