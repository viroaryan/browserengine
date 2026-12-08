//! SPIR-V binary module builder: id allocation, logical sections, and interning of
//! types and constants (SPIR-V forbids duplicate non-aggregate type declarations).

use std::collections::HashMap;

/// Opcode numbers from the SPIR-V 1.0 specification.
pub mod op {
    pub const NAME: u32 = 5;
    pub const MEMBER_NAME: u32 = 6;
    pub const EXT_INST_IMPORT: u32 = 11;
    pub const EXT_INST: u32 = 12;
    pub const MEMORY_MODEL: u32 = 14;
    pub const ENTRY_POINT: u32 = 15;
    pub const EXECUTION_MODE: u32 = 16;
    pub const CAPABILITY: u32 = 17;
    pub const TYPE_VOID: u32 = 19;
    pub const TYPE_BOOL: u32 = 20;
    pub const TYPE_INT: u32 = 21;
    pub const TYPE_FLOAT: u32 = 22;
    pub const TYPE_VECTOR: u32 = 23;
    pub const TYPE_IMAGE: u32 = 25;
    pub const TYPE_SAMPLED_IMAGE: u32 = 27;
    pub const TYPE_ARRAY: u32 = 28;
    pub const TYPE_RUNTIME_ARRAY: u32 = 29;
    pub const TYPE_STRUCT: u32 = 30;
    pub const TYPE_POINTER: u32 = 32;
    pub const TYPE_FUNCTION: u32 = 33;
    pub const CONSTANT_TRUE: u32 = 41;
    pub const CONSTANT_FALSE: u32 = 42;
    pub const CONSTANT: u32 = 43;
    pub const CONSTANT_COMPOSITE: u32 = 44;
    pub const FUNCTION: u32 = 54;
    pub const FUNCTION_PARAMETER: u32 = 55;
    pub const FUNCTION_END: u32 = 56;
    pub const FUNCTION_CALL: u32 = 57;
    pub const VARIABLE: u32 = 59;
    pub const LOAD: u32 = 61;
    pub const STORE: u32 = 62;
    pub const ACCESS_CHAIN: u32 = 65;
    pub const DECORATE: u32 = 71;
    pub const MEMBER_DECORATE: u32 = 72;
    pub const VECTOR_EXTRACT_DYNAMIC: u32 = 77;
    pub const VECTOR_SHUFFLE: u32 = 79;
    pub const COMPOSITE_CONSTRUCT: u32 = 80;
    pub const COMPOSITE_EXTRACT: u32 = 81;
    pub const IMAGE_SAMPLE_IMPLICIT_LOD: u32 = 87;
    pub const IMAGE_SAMPLE_EXPLICIT_LOD: u32 = 88;
    pub const IMAGE_FETCH: u32 = 95;
    pub const IMAGE: u32 = 100;
    pub const IMAGE_QUERY_SIZE_LOD: u32 = 103;
    pub const CONVERT_F_TO_U: u32 = 109;
    pub const CONVERT_F_TO_S: u32 = 110;
    pub const CONVERT_S_TO_F: u32 = 111;
    pub const CONVERT_U_TO_F: u32 = 112;
    pub const BITCAST: u32 = 124;
    pub const S_NEGATE: u32 = 126;
    pub const F_NEGATE: u32 = 127;
    pub const I_ADD: u32 = 128;
    pub const F_ADD: u32 = 129;
    pub const I_SUB: u32 = 130;
    pub const F_SUB: u32 = 131;
    pub const I_MUL: u32 = 132;
    pub const F_MUL: u32 = 133;
    pub const U_DIV: u32 = 134;
    pub const S_DIV: u32 = 135;
    pub const F_DIV: u32 = 136;
    pub const U_MOD: u32 = 137;
    pub const S_MOD: u32 = 139;
    pub const F_MOD: u32 = 141;
    pub const VECTOR_TIMES_SCALAR: u32 = 142;
    pub const DOT: u32 = 148;
    pub const ANY: u32 = 154;
    pub const ALL: u32 = 155;
    pub const IS_NAN: u32 = 156;
    pub const IS_INF: u32 = 157;
    pub const LOGICAL_EQUAL: u32 = 164;
    pub const LOGICAL_NOT_EQUAL: u32 = 165;
    pub const LOGICAL_OR: u32 = 166;
    pub const LOGICAL_AND: u32 = 167;
    pub const LOGICAL_NOT: u32 = 168;
    pub const SELECT: u32 = 169;
    pub const I_EQUAL: u32 = 170;
    pub const I_NOT_EQUAL: u32 = 171;
    pub const U_GREATER_THAN: u32 = 172;
    pub const S_GREATER_THAN: u32 = 173;
    pub const U_GREATER_THAN_EQUAL: u32 = 174;
    pub const S_GREATER_THAN_EQUAL: u32 = 175;
    pub const U_LESS_THAN: u32 = 176;
    pub const S_LESS_THAN: u32 = 177;
    pub const U_LESS_THAN_EQUAL: u32 = 178;
    pub const S_LESS_THAN_EQUAL: u32 = 179;
    pub const F_ORD_EQUAL: u32 = 180;
    pub const F_UNORD_NOT_EQUAL: u32 = 183;
    pub const F_ORD_LESS_THAN: u32 = 184;
    pub const F_ORD_GREATER_THAN: u32 = 186;
    pub const F_ORD_LESS_THAN_EQUAL: u32 = 188;
    pub const F_ORD_GREATER_THAN_EQUAL: u32 = 190;
    pub const SHIFT_RIGHT_LOGICAL: u32 = 194;
    pub const SHIFT_RIGHT_ARITHMETIC: u32 = 195;
    pub const SHIFT_LEFT_LOGICAL: u32 = 196;
    pub const BITWISE_OR: u32 = 197;
    pub const BITWISE_XOR: u32 = 198;
    pub const BITWISE_AND: u32 = 199;
    pub const NOT: u32 = 200;
    pub const DPDX: u32 = 207;
    pub const DPDY: u32 = 208;
    pub const FWIDTH: u32 = 209;
    pub const LOOP_MERGE: u32 = 246;
    pub const SELECTION_MERGE: u32 = 247;
    pub const LABEL: u32 = 248;
    pub const BRANCH: u32 = 249;
    pub const BRANCH_CONDITIONAL: u32 = 250;
    pub const KILL: u32 = 252;
    pub const RETURN: u32 = 253;
    pub const RETURN_VALUE: u32 = 254;
    pub const UNREACHABLE: u32 = 255;
}

pub const MAGIC: u32 = 0x0723_0203;
pub const VERSION_1_0: u32 = 0x0001_0000;

/// Appends one instruction.
pub fn emit(buf: &mut Vec<u32>, opcode: u32, operands: &[u32]) {
    buf.push(((operands.len() as u32 + 1) << 16) | opcode);
    buf.extend_from_slice(operands);
}

/// A literal string: UTF-8, NUL-terminated, padded to whole words.
pub fn str_words(s: &str) -> Vec<u32> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum TypeKey {
    Void,
    Bool,
    Int(bool),
    Float,
    Vector(u32, u32),
    Image(u32),
    SampledImage(u32),
    Array(u32, u32, u32),
    RuntimeArray(u32, u32),
    Pointer(u32, u32),
    Function(u32, Vec<u32>),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ConstKey {
    Scalar(u32, u32),
    Bool(bool),
    Composite(u32, Vec<u32>),
}

#[derive(Default)]
pub struct Module {
    bound: u32,
    capabilities: Vec<u32>,
    cap_list: Vec<u32>,
    pub ext_imports: Vec<u32>,
    pub entry_points: Vec<u32>,
    pub execution_modes: Vec<u32>,
    pub debug: Vec<u32>,
    pub annotations: Vec<u32>,
    pub globals: Vec<u32>,
    pub functions: Vec<u32>,
    types: HashMap<TypeKey, u32>,
    consts: HashMap<ConstKey, u32>,
}

impl Module {
    pub fn new() -> Self {
        Self { bound: 1, ..Default::default() }
    }

    pub fn id(&mut self) -> u32 {
        let id = self.bound;
        self.bound += 1;
        id
    }

    pub fn capability(&mut self, cap: u32) {
        if !self.cap_list.contains(&cap) {
            self.cap_list.push(cap);
            emit(&mut self.capabilities, op::CAPABILITY, &[cap]);
        }
    }

    pub fn name(&mut self, id: u32, name: &str) {
        let mut ops = vec![id];
        ops.extend(str_words(name));
        emit(&mut self.debug, op::NAME, &ops);
    }

    pub fn member_name(&mut self, id: u32, member: u32, name: &str) {
        let mut ops = vec![id, member];
        ops.extend(str_words(name));
        emit(&mut self.debug, op::MEMBER_NAME, &ops);
    }

    pub fn decorate(&mut self, id: u32, decoration: u32, extra: &[u32]) {
        let mut ops = vec![id, decoration];
        ops.extend_from_slice(extra);
        emit(&mut self.annotations, op::DECORATE, &ops);
    }

    pub fn member_decorate(&mut self, id: u32, member: u32, decoration: u32, extra: &[u32]) {
        let mut ops = vec![id, member, decoration];
        ops.extend_from_slice(extra);
        emit(&mut self.annotations, op::MEMBER_DECORATE, &ops);
    }

    fn interned(&mut self, key: TypeKey, opcode: u32, operands: impl FnOnce(u32) -> Vec<u32>) -> (u32, bool) {
        if let Some(&id) = self.types.get(&key) {
            return (id, false);
        }
        let id = self.id();
        let ops = operands(id);
        emit(&mut self.globals, opcode, &ops);
        self.types.insert(key, id);
        (id, true)
    }

    pub fn t_void(&mut self) -> u32 {
        self.interned(TypeKey::Void, op::TYPE_VOID, |id| vec![id]).0
    }
    pub fn t_bool(&mut self) -> u32 {
        self.interned(TypeKey::Bool, op::TYPE_BOOL, |id| vec![id]).0
    }
    pub fn t_int(&mut self, signed: bool) -> u32 {
        self.interned(TypeKey::Int(signed), op::TYPE_INT, |id| vec![id, 32, signed as u32]).0
    }
    pub fn t_float(&mut self) -> u32 {
        self.interned(TypeKey::Float, op::TYPE_FLOAT, |id| vec![id, 32]).0
    }
    pub fn t_vector(&mut self, component: u32, n: u32) -> u32 {
        self.interned(TypeKey::Vector(component, n), op::TYPE_VECTOR, |id| vec![id, component, n]).0
    }
    /// A sampled 2D float image (`texture2D` in Vulkan GLSL).
    pub fn t_image_2d(&mut self) -> u32 {
        let f = self.t_float();
        self.interned(TypeKey::Image(f), op::TYPE_IMAGE, |id| vec![id, f, 1, 0, 0, 0, 1, 0]).0
    }
    pub fn t_sampled_image(&mut self, image: u32) -> u32 {
        self.interned(TypeKey::SampledImage(image), op::TYPE_SAMPLED_IMAGE, |id| vec![id, image]).0
    }
    pub fn t_array(&mut self, elem: u32, len: u32, stride: u32) -> u32 {
        let u = self.t_int(false);
        let len_id = self.c_scalar(u, len);
        let (id, new) = self.interned(TypeKey::Array(elem, len, stride), op::TYPE_ARRAY, |id| vec![id, elem, len_id]);
        if new {
            self.decorate(id, 6, &[stride]);
        }
        id
    }
    pub fn t_runtime_array(&mut self, elem: u32, stride: u32) -> u32 {
        let (id, new) = self.interned(TypeKey::RuntimeArray(elem, stride), op::TYPE_RUNTIME_ARRAY, |id| vec![id, elem]);
        if new {
            self.decorate(id, 6, &[stride]);
        }
        id
    }
    /// Structs are never interned: each block gets its own type to carry its decorations.
    pub fn t_struct(&mut self, members: &[u32]) -> u32 {
        let id = self.id();
        let mut ops = vec![id];
        ops.extend_from_slice(members);
        emit(&mut self.globals, op::TYPE_STRUCT, &ops);
        id
    }
    pub fn t_pointer(&mut self, storage: u32, ty: u32) -> u32 {
        self.interned(TypeKey::Pointer(storage, ty), op::TYPE_POINTER, |id| vec![id, storage, ty]).0
    }
    pub fn t_function(&mut self, ret: u32, params: &[u32]) -> u32 {
        self.interned(TypeKey::Function(ret, params.to_vec()), op::TYPE_FUNCTION, |id| {
            let mut v = vec![id, ret];
            v.extend_from_slice(params);
            v
        })
        .0
    }

    pub fn c_scalar(&mut self, ty: u32, bits: u32) -> u32 {
        let key = ConstKey::Scalar(ty, bits);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let id = self.id();
        emit(&mut self.globals, op::CONSTANT, &[ty, id, bits]);
        self.consts.insert(key, id);
        id
    }
    pub fn c_bool(&mut self, v: bool) -> u32 {
        let key = ConstKey::Bool(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let t = self.t_bool();
        let id = self.id();
        emit(&mut self.globals, if v { op::CONSTANT_TRUE } else { op::CONSTANT_FALSE }, &[t, id]);
        self.consts.insert(key, id);
        id
    }
    pub fn c_composite(&mut self, ty: u32, parts: &[u32]) -> u32 {
        let key = ConstKey::Composite(ty, parts.to_vec());
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let id = self.id();
        let mut ops = vec![ty, id];
        ops.extend_from_slice(parts);
        emit(&mut self.globals, op::CONSTANT_COMPOSITE, &ops);
        self.consts.insert(key, id);
        id
    }

    /// Serializes the module in the section order the specification requires.
    pub fn finish(self) -> Vec<u32> {
        let mut out = vec![MAGIC, VERSION_1_0, 0, self.bound, 0];
        out.extend(self.capabilities);
        out.extend(self.ext_imports);
        emit(&mut out, op::MEMORY_MODEL, &[0, 1]); // Logical, GLSL450
        out.extend(self.entry_points);
        out.extend(self.execution_modes);
        out.extend(self.debug);
        out.extend(self.annotations);
        out.extend(self.globals);
        out.extend(self.functions);
        out
    }
}
