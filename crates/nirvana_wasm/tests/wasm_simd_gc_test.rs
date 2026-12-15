use nirvana_wasm::wasm_simd_gc::{
    ArrayType, CanonAbiEngine, CanonAbiError, CanonType, CanonVal, CompositeType, CopyTransfer,
    CoreValType, FieldType, FuncSigType, GcError, GcExecutor, GcHeap, GcOp, GcRef, GcTypeRegistry,
    GcVal, GcValType, HeapType, I31Ref, LaneShape, LinearMemoryView, MemoryCopyCross, MemoryId,
    MultiMemError, MultiMemorySpace, ResourceTypeId, SimdError, SimdExecutor, SimdMemOp, SimdOp,
    SimdStackVal, StorageType, StringEncoding, StructType, SubType, TailCallDispatcher,
    TailCallError, TailCallTable, TailFunc, TailOp, V128,
};

fn pop_v128(exec: &mut SimdExecutor) -> V128 {
    match exec.pop().expect("expected v128 on stack") {
        SimdStackVal::V128(v) => v,
        other => panic!("expected v128, got {other:?}"),
    }
}

fn pop_i32(exec: &mut SimdExecutor) -> i32 {
    match exec.pop().expect("expected i32 on stack") {
        SimdStackVal::I32(v) => v,
        other => panic!("expected i32, got {other:?}"),
    }
}

#[test]
fn simd_v128_all_lane_shapes_splat_extract_replace() {
    let mut exec = SimdExecutor::new();

    // i8x16
    exec.push_i32(-5);
    exec.execute(SimdOp::I8x16Splat).unwrap();
    exec.push_i32(0xFE);
    exec.execute(SimdOp::I8x16ReplaceLane(3)).unwrap();
    let v = pop_v128(&mut exec);
    assert_eq!(v.extract_lane_i8_s(3).unwrap(), -2);
    assert_eq!(v.extract_lane_i8_u(3).unwrap(), 254);
    assert_eq!(v.extract_lane_i8_s(0).unwrap(), -5);
    assert!(matches!(
        v.extract_lane_i8_s(16),
        Err(SimdError::InvalidLaneIndex {
            shape: LaneShape::I8x16,
            lane: 16,
            max_lanes: 16
        })
    ));

    // i16x8
    exec.push_i32(-1000);
    exec.execute(SimdOp::I16x8Splat).unwrap();
    exec.push_i32(0x8001);
    exec.execute(SimdOp::I16x8ReplaceLane(7)).unwrap();
    let v16 = pop_v128(&mut exec);
    assert_eq!(v16.extract_lane_i16_s(7).unwrap(), -32767);
    assert_eq!(v16.extract_lane_i16_u(7).unwrap(), 32769);
    assert!(v16.extract_lane_i16_s(8).is_err());

    // i32x4
    exec.push_i32(42);
    exec.execute(SimdOp::I32x4Splat).unwrap();
    exec.push_i32(-999_999);
    exec.execute(SimdOp::I32x4ReplaceLane(2)).unwrap();
    let v32 = pop_v128(&mut exec);
    assert_eq!(v32.to_i32x4(), [42, 42, -999_999, 42]);

    // i64x2
    exec.push_i64(0x1122_3344_5566_7788);
    exec.execute(SimdOp::I64x2Splat).unwrap();
    exec.push_i64(-1234567890123);
    exec.execute(SimdOp::I64x2ReplaceLane(1)).unwrap();
    let v64 = pop_v128(&mut exec);
    assert_eq!(v64.to_i64x2(), [0x1122_3344_5566_7788, -1234567890123]);

    // f32x4
    exec.push_f32(1.5);
    exec.execute(SimdOp::F32x4Splat).unwrap();
    exec.push_f32(-7.25);
    exec.execute(SimdOp::F32x4ReplaceLane(1)).unwrap();
    let vf32 = pop_v128(&mut exec);
    assert_eq!(vf32.to_f32x4(), [1.5, -7.25, 1.5, 1.5]);

    // f64x2
    exec.push_f64(2.5);
    exec.execute(SimdOp::F64x2Splat).unwrap();
    exec.push_f64(-9.75);
    exec.execute(SimdOp::F64x2ReplaceLane(0)).unwrap();
    let vf64 = pop_v128(&mut exec);
    assert_eq!(vf64.to_f64x2(), [-9.75, 2.5]);
}

#[test]
fn simd_swizzle_and_shuffle_edge_cases() {
    let mut exec = SimdExecutor::new();
    let a = V128::from_u8x16([10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25]);
    let idx = V128::from_u8x16([15, 0, 16, 255, 7, 8, 100, 1, 2, 3, 4, 5, 6, 14, 13, 12]);
    exec.push_v128(a);
    exec.push_v128(idx);
    exec.execute(SimdOp::I8x16Swizzle).unwrap();
    let swizzled = pop_v128(&mut exec).to_u8x16();
    assert_eq!(
        swizzled,
        [25, 10, 0, 0, 17, 18, 0, 11, 12, 13, 14, 15, 16, 24, 23, 22]
    );

    // Shuffle pulling from both a (0..16) and b (16..32)
    let b = V128::from_u8x16([100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115]);
    exec.push_v128(a);
    exec.push_v128(b);
    exec.execute(SimdOp::I8x16Shuffle([
        0, 16, 1, 17, 2, 18, 3, 19, 15, 31, 14, 30, 13, 29, 12, 28,
    ]))
    .unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_u8x16(),
        [10, 100, 11, 101, 12, 102, 13, 103, 25, 115, 24, 114, 23, 113, 22, 112]
    );

    // Invalid shuffle lane >= 32 traps
    exec.push_v128(a);
    exec.push_v128(b);
    assert!(matches!(
        exec.execute(SimdOp::I8x16Shuffle([32; 16])),
        Err(SimdError::InvalidShuffleLane {
            position: 0,
            lane: 32
        })
    ));
}

#[test]
fn simd_i8x16_and_i16x8_saturating_and_q15mulr() {
    let mut exec = SimdExecutor::new();

    // i8x16.add_sat_s & sub_sat_s
    let a = V128::from_i8x16([120, -120, 50, -50, 127, -128, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let b = V128::from_i8x16([20, -20, 10, -10, 1, -1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    exec.push_v128(a);
    exec.push_v128(b);
    exec.execute(SimdOp::I8x16AddSatS).unwrap();
    let res = pop_v128(&mut exec).to_i8x16();
    assert_eq!(res[0], 127);
    assert_eq!(res[1], -128);
    assert_eq!(res[4], 127);
    assert_eq!(res[5], -128);

    // i8x16.add_sat_u & sub_sat_u
    let ua = V128::from_u8x16([250, 5, 200, 10, 0, 255, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let ub = V128::from_u8x16([20, 10, 100, 50, 1, 1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    exec.push_v128(ua);
    exec.push_v128(ub);
    exec.execute(SimdOp::I8x16AddSatU).unwrap();
    let r_add_u = pop_v128(&mut exec).to_u8x16();
    assert_eq!(r_add_u[0], 255);
    assert_eq!(r_add_u[2], 255);

    exec.push_v128(ua);
    exec.push_v128(ub);
    exec.execute(SimdOp::I8x16SubSatU).unwrap();
    let r_sub_u = pop_v128(&mut exec).to_u8x16();
    assert_eq!(r_sub_u[1], 0);
    assert_eq!(r_sub_u[3], 0);
    assert_eq!(r_sub_u[4], 0);

    // i8x16.avgr_u: (255 + 255 + 1) >> 1 = 255, (1 + 2 + 1) >> 1 = 2
    exec.push_v128(V128::from_u8x16([255, 1, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    exec.push_v128(V128::from_u8x16([255, 2, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    exec.execute(SimdOp::I8x16AvgrU).unwrap();
    let avgr = pop_v128(&mut exec).to_u8x16();
    assert_eq!(&avgr[..4], &[255, 2, 0, 15]);

    // i16x8.q15mulr_sat_s: -32768 * -32768 saturates to 32767
    exec.push_v128(V128::from_i16x8([-32768, 16384, -16384, 32767, 0, 0, 0, 0]));
    exec.push_v128(V128::from_i16x8([-32768, 16384, 16384, 32767, 0, 0, 0, 0]));
    exec.execute(SimdOp::I16x8Q15MulrSatS).unwrap();
    let q15 = pop_v128(&mut exec).to_i16x8();
    assert_eq!(&q15[..4], &[32767, 8192, -8192, 32766]);

    // i8x16.narrow_i16x8_s & u
    exec.push_v128(V128::from_i16x8([-500, -128, 0, 127, 500, 10, -10, 200]));
    exec.push_v128(V128::from_i16x8([300, -300, 42, -42, 128, -129, 1, -1]));
    exec.execute(SimdOp::I8x16NarrowI16x8S).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i8x16(),
        [-128, -128, 0, 127, 127, 10, -10, 127, 127, -128, 42, -42, 127, -128, 1, -1]
    );
}

#[test]
fn simd_widening_extmul_extadd_pairwise_and_dot() {
    let mut exec = SimdExecutor::new();

    // i16x8.extadd_pairwise_i8x16_s
    exec.push_v128(V128::from_i8x16([
        100, 100, -100, -100, 50, -20, 127, 127, 1, 2, 3, 4, -1, 1, 0, 0,
    ]));
    exec.execute(SimdOp::I16x8ExtAddPairwiseI8x16S).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i16x8(),
        [200, -200, 30, 254, 3, 7, 0, 0]
    );

    // i32x4.dot_i16x8_s (including -32768 * -32768 + -32768 * -32768 wrapping to -2^31)
    exec.push_v128(V128::from_i16x8([2, 3, -4, 5, 100, 200, -32768, -32768]));
    exec.push_v128(V128::from_i16x8([4, 5, 6, 7, 10, -20, -32768, -32768]));
    exec.execute(SimdOp::I32x4DotI16x8S).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i32x4(),
        [23, 11, -3000, i32::MIN]
    );

    // i64x2.extmul_high_i32x4_s
    exec.push_v128(V128::from_i32x4([1, 2, 1_000_000, -2_000_000]));
    exec.push_v128(V128::from_i32x4([3, 4, 3_000_000, 4_000_000]));
    exec.execute(SimdOp::I64x2ExtMulHighI32x4S).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i64x2(),
        [3_000_000_000_000, -8_000_000_000_000]
    );
}

#[test]
fn simd_bitmask_all_true_any_true_bitselect_and_shifts() {
    let mut exec = SimdExecutor::new();

    // v128.any_true
    exec.push_v128(V128::ZERO);
    exec.execute(SimdOp::V128AnyTrue).unwrap();
    assert_eq!(pop_i32(&mut exec), 0);

    exec.push_v128(V128::from_i32x4([0, 0, 1, 0]));
    exec.execute(SimdOp::V128AnyTrue).unwrap();
    assert_eq!(pop_i32(&mut exec), 1);

    // i32x4.all_true & bitmask
    exec.push_v128(V128::from_i32x4([-1, 5, -9, 10]));
    exec.execute(SimdOp::I32x4AllTrue).unwrap();
    assert_eq!(pop_i32(&mut exec), 1);

    exec.push_v128(V128::from_i32x4([-1, 5, -9, 10]));
    exec.execute(SimdOp::I32x4Bitmask).unwrap();
    assert_eq!(pop_i32(&mut exec), 0b0101);

    // v128.bitselect
    let a = V128::from_u32x4([0xAAAA_AAAA; 4]);
    let b = V128::from_u32x4([0x5555_5555; 4]);
    let mask = V128::from_u32x4([0xFFFF_0000; 4]);
    exec.push_v128(a);
    exec.push_v128(b);
    exec.push_v128(mask);
    exec.execute(SimdOp::V128Bitselect).unwrap();
    assert_eq!(pop_v128(&mut exec).to_u32x4(), [0xAAAA_5555; 4]);

    // Shift count masking: i8x16.shl by 9 == shl by (9 & 7) == 1
    exec.push_v128(V128::splat_i8(3));
    exec.push_i32(9);
    exec.execute(SimdOp::I8x16Shl).unwrap();
    assert_eq!(pop_v128(&mut exec).to_u8x16(), [6; 16]);
}

#[test]
fn simd_f32x4_and_f64x2_nan_zero_min_max_pmin_pmax_nearest() {
    let mut exec = SimdExecutor::new();

    // f32x4.min vs pmin with -0.0 / +0.0 and NaN
    let a = V128::from_f32x4([0.0, -0.0, f32::NAN, 5.0]);
    let b = V128::from_f32x4([-0.0, 0.0, 3.0, f32::NAN]);
    exec.push_v128(a);
    exec.push_v128(b);
    exec.execute(SimdOp::F32x4Min).unwrap();
    let mins = pop_v128(&mut exec).to_f32x4();
    assert!(mins[0] == 0.0 && mins[0].is_sign_negative());
    assert!(mins[1] == 0.0 && mins[1].is_sign_negative());
    assert!(mins[2].is_nan());
    assert!(mins[3].is_nan());

    // pmin(a, b) = b < a ? b : a (does NOT propagate NaN when b is NaN!)
    exec.push_v128(a);
    exec.push_v128(b);
    exec.execute(SimdOp::F32x4PMin).unwrap();
    let pmins = pop_v128(&mut exec).to_f32x4();
    assert!(pmins[2].is_nan()); // b=3.0 < NaN is false -> returns a (NaN)
    assert_eq!(pmins[3], 5.0); // b=NaN < 5.0 is false -> returns a (5.0)

    // f32x4.nearest (roundTiesToEven)
    exec.push_v128(V128::from_f32x4([2.5, 3.5, -0.5, -2.5]));
    exec.execute(SimdOp::F32x4Nearest).unwrap();
    let near = pop_v128(&mut exec).to_f32x4();
    assert_eq!(near[0], 2.0);
    assert_eq!(near[1], 4.0);
    assert!(near[2] == 0.0 && near[2].is_sign_negative());
    assert_eq!(near[3], -2.0);

    // f64x2.max with -0.0 / +0.0 and sqrt
    exec.push_v128(V128::from_f64x2([-0.0, 16.0]));
    exec.push_v128(V128::from_f64x2([0.0, 9.0]));
    exec.execute(SimdOp::F64x2Max).unwrap();
    let max64 = pop_v128(&mut exec).to_f64x2();
    assert!(max64[0] == 0.0 && max64[0].is_sign_positive());
    assert_eq!(max64[1], 16.0);

    exec.push_v128(V128::from_f64x2([25.0, -1.0]));
    exec.execute(SimdOp::F64x2Sqrt).unwrap();
    let sq = pop_v128(&mut exec).to_f64x2();
    assert_eq!(sq[0], 5.0);
    assert!(sq[1].is_nan());
}

#[test]
fn simd_trunc_sat_and_conversions() {
    let mut exec = SimdExecutor::new();

    exec.push_v128(V128::from_f32x4([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -42.75]));
    exec.execute(SimdOp::I32x4TruncSatF32x4S).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i32x4(),
        [0, i32::MAX, i32::MIN, -42]
    );

    exec.push_v128(V128::from_f32x4([f32::NAN, f32::INFINITY, -10.0, 123.9]));
    exec.execute(SimdOp::I32x4TruncSatF32x4U).unwrap();
    assert_eq!(pop_v128(&mut exec).to_u32x4(), [0, u32::MAX, 0, 123]);

    exec.push_v128(V128::from_f64x2([1e20, -1e20]));
    exec.execute(SimdOp::I32x4TruncSatF64x2SZero).unwrap();
    assert_eq!(
        pop_v128(&mut exec).to_i32x4(),
        [i32::MAX, i32::MIN, 0, 0]
    );

    exec.push_v128(V128::from_f64x2([1.25, -2.5]));
    exec.execute(SimdOp::F32x4DemoteF64x2Zero).unwrap();
    assert_eq!(pop_v128(&mut exec).to_f32x4(), [1.25, -2.5, 0.0, 0.0]);
}

#[test]
fn simd_relaxed_fma_laneselect_and_dot() {
    let mut exec = SimdExecutor::new();

    // f32x4.relaxed_madd: a * b + c
    exec.push_v128(V128::from_f32x4([2.0, 3.0, 4.0, 5.0]));
    exec.push_v128(V128::from_f32x4([10.0, 20.0, 30.0, 40.0]));
    exec.push_v128(V128::from_f32x4([1.0, 2.0, 3.0, 4.0]));
    exec.execute(SimdOp::F32x4RelaxedMadd).unwrap();
    assert_eq!(pop_v128(&mut exec).to_f32x4(), [21.0, 62.0, 123.0, 204.0]);

    // f64x2.relaxed_nmadd: -(a * b) + c
    exec.push_v128(V128::from_f64x2([3.0, 5.0]));
    exec.push_v128(V128::from_f64x2([4.0, 6.0]));
    exec.push_v128(V128::from_f64x2([20.0, 10.0]));
    exec.execute(SimdOp::F64x2RelaxedNmadd).unwrap();
    assert_eq!(pop_v128(&mut exec).to_f64x2(), [8.0, -20.0]);

    // i32x4.relaxed_laneselect (MSB selects lane from a vs b)
    exec.push_v128(V128::from_i32x4([100, 200, 300, 400]));
    exec.push_v128(V128::from_i32x4([1, 2, 3, 4]));
    exec.push_v128(V128::from_i32x4([-1, 0, i32::MIN, i32::MAX]));
    exec.execute(SimdOp::I32x4RelaxedLaneselect).unwrap();
    assert_eq!(pop_v128(&mut exec).to_i32x4(), [100, 2, 300, 4]);

    // i32x4.relaxed_dot_i8x16_i7x16_add_s
    exec.push_v128(V128::from_i8x16([1, 2, 3, 4, 5, 6, 7, 8, -1, -2, -3, -4, 10, 10, 10, 10]));
    exec.push_v128(V128::from_i8x16([1, 1, 1, 1, 2, 2, 2, 2, 1, 1, 1, 1, 2, 3, 4, 5]));
    exec.push_v128(V128::from_i32x4([100, 200, 300, 400]));
    exec.execute(SimdOp::I32x4RelaxedDotI8x16I7x16AddS).unwrap();
    assert_eq!(pop_v128(&mut exec).to_i32x4(), [110, 252, 290, 540]);
    assert_eq!(exec.stats().relaxed_ops_executed, 4);
}

#[test]
fn simd_memory_loads_stores_and_oob_traps() {
    let mut exec = SimdExecutor::new();
    let mut mem = vec![0u8; 64];
    for (i, b) in mem.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(3);
    }

    exec.execute_mem(SimdMemOp::V128Load, &mut mem, 0, 0).unwrap();
    let loaded = pop_v128(&mut exec);
    assert_eq!(loaded.as_bytes(), &mem[0..16]);

    // Store at offset 32
    exec.push_v128(loaded);
    exec.execute_mem(SimdMemOp::V128Store, &mut mem, 16, 16).unwrap();
    assert_eq!(&mem[32..48], &mem[0..16]);

    // Load32Zero & Load32Lane
    exec.execute_mem(SimdMemOp::V128Load32Zero, &mut mem, 0, 0).unwrap();
    exec.execute_mem(SimdMemOp::V128Load32Lane(2), &mut mem, 4, 0).unwrap();
    let v = pop_v128(&mut exec).to_u32x4();
    assert_eq!(v[0], u32::from_le_bytes([0, 3, 6, 9]));
    assert_eq!(v[1], 0);
    assert_eq!(v[2], u32::from_le_bytes([12, 15, 18, 21]));
    assert_eq!(v[3], 0);

    // Out-of-bounds trap
    assert!(matches!(
        exec.execute_mem(SimdMemOp::V128Load, &mut mem, 56, 0),
        Err(SimdError::MemoryOutOfBounds { .. })
    ));
}

#[test]
fn simd_binary_encode_decode_roundtrip() {
    let ops = [
        SimdOp::V128Const(V128::from_u32x4([1, 2, 3, 4])),
        SimdOp::I8x16Shuffle([0, 1, 2, 3, 16, 17, 18, 19, 4, 5, 6, 7, 20, 21, 22, 23]),
        SimdOp::I16x8ExtractLaneS(5),
        SimdOp::I16x8Q15MulrSatS,
        SimdOp::I32x4DotI16x8S,
        SimdOp::F64x2RelaxedMadd,
        SimdOp::I32x4RelaxedDotI8x16I7x16AddS,
    ];
    let mut buf = Vec::new();
    for op in &ops {
        op.encode(&mut buf);
    }
    let mut offset = 0usize;
    for expected in &ops {
        let (decoded, consumed) = SimdOp::decode(&buf[offset..]).unwrap();
        assert_eq!(decoded, *expected);
        assert_eq!(decoded.opcode(), expected.opcode());
        offset += consumed;
    }
    assert_eq!(offset, buf.len());
}

#[test]
fn wasmgc_subtype_hierarchy_and_rec_groups() {
    let mut reg = GcTypeRegistry::new();

    // Base extensible struct: { x: i32 (immut), tag: (ref null any) (immut) }
    let base = reg
        .define_type(SubType::extensible(
            None,
            CompositeType::Struct(StructType::new(vec![
                FieldType::immutable(StorageType::Val(GcValType::I32)),
                FieldType::immutable(StorageType::Val(GcValType::ref_null(HeapType::Any))),
            ])),
        ))
        .unwrap();

    // Valid subtype: narrows immutable field 1 to non-null (ref eq) and adds field 2
    let derived = reg
        .define_type(SubType::final_subtype(
            base,
            CompositeType::Struct(StructType::new(vec![
                FieldType::immutable(StorageType::Val(GcValType::I32)),
                FieldType::immutable(StorageType::Val(GcValType::ref_non_null(HeapType::Eq))),
                FieldType::mutable(StorageType::Val(GcValType::F64)),
            ])),
        ))
        .unwrap();

    assert!(reg.is_subtype_of(derived, base));
    assert!(!reg.is_subtype_of(base, derived));
    assert_eq!(reg.type_depth(derived), 1);
    assert!(reg.is_heap_subtype(HeapType::Concrete(derived), HeapType::Struct));
    assert!(reg.is_heap_subtype(HeapType::Concrete(derived), HeapType::Eq));
    assert!(reg.is_heap_subtype(HeapType::Concrete(derived), HeapType::Any));
    assert!(reg.is_heap_subtype(HeapType::None, HeapType::Concrete(derived)));

    // Subtyping a `sub final` type must fail!
    let err = reg.define_type(SubType::final_subtype(
        derived,
        CompositeType::Struct(StructType::new(vec![
            FieldType::immutable(StorageType::Val(GcValType::I32)),
            FieldType::immutable(StorageType::Val(GcValType::ref_non_null(HeapType::Eq))),
            FieldType::mutable(StorageType::Val(GcValType::F64)),
        ])),
    ));
    assert!(matches!(err, Err(GcError::CannotSubtypeFinal { .. })));

    // Recursive group of mutually-referencing types (Node <-> Edge)
    let (_gid, ids) = reg
        .define_rec_group(vec![
            SubType::final_type(CompositeType::Struct(StructType::new(vec![
                FieldType::mutable(StorageType::Val(GcValType::I32)),
                FieldType::mutable(StorageType::Val(GcValType::ref_null(HeapType::Any))),
            ]))),
            SubType::final_type(CompositeType::Func(FuncSigType {
                params: vec![GcValType::ref_null(HeapType::Any)],
                results: vec![GcValType::I32],
            })),
        ])
        .unwrap();
    assert_eq!(ids.len(), 2);
    assert!(reg.is_heap_subtype(HeapType::Concrete(ids[1]), HeapType::Func));
}

#[test]
fn wasmgc_struct_packed_and_immutability() {
    let mut reg = GcTypeRegistry::new();
    let ty = reg
        .define_type(SubType::final_type(CompositeType::Struct(StructType::new(
            vec![
                FieldType::immutable(StorageType::PackedI8),
                FieldType::mutable(StorageType::PackedI16),
                FieldType::mutable(StorageType::Val(GcValType::I32)),
            ],
        ))))
        .unwrap();

    let mut heap = GcHeap::default();
    let obj = heap
        .alloc_struct(&reg, ty, vec![GcVal::I32(0xFF), GcVal::I32(0x8002), GcVal::I32(77)])
        .unwrap();

    assert_eq!(heap.struct_get_s(&reg, obj, ty, 0).unwrap(), -1);
    assert_eq!(heap.struct_get_u(&reg, obj, ty, 0).unwrap(), 255);
    assert_eq!(heap.struct_get_s(&reg, obj, ty, 1).unwrap(), -32766);
    assert_eq!(heap.struct_get_u(&reg, obj, ty, 1).unwrap(), 32770);
    assert_eq!(heap.struct_get(&reg, obj, ty, 2).unwrap(), GcVal::I32(77));

    // Unpacked struct.get on packed field must fail
    assert!(matches!(
        heap.struct_get(&reg, obj, ty, 0),
        Err(GcError::PackedMismatch { .. })
    ));

    // Writing immutable field 0 must fail
    assert!(matches!(
        heap.struct_set(&reg, obj, ty, 0, GcVal::I32(5)),
        Err(GcError::ImmutableField { .. })
    ));

    // Writing mutable packed field 1 succeeds
    heap.struct_set(&reg, obj, ty, 1, GcVal::I32(-5)).unwrap();
    assert_eq!(heap.struct_get_s(&reg, obj, ty, 1).unwrap(), -5);
}

#[test]
fn wasmgc_array_ops_fill_and_overlapping_copy() {
    let mut reg = GcTypeRegistry::new();
    let arr_ty = reg
        .define_type(SubType::final_type(CompositeType::Array(ArrayType::new(
            FieldType::mutable(StorageType::Val(GcValType::I32)),
        ))))
        .unwrap();

    let mut heap = GcHeap::default();
    let arr = heap
        .alloc_array_fixed(
            &reg,
            arr_ty,
            (0..8).map(GcVal::I32).collect(),
        )
        .unwrap();
    assert_eq!(heap.array_len(arr).unwrap(), 8);

    // Overlapping forward copy: copy [0..5] to [2..7]
    heap.array_copy(&reg, arr, arr_ty, 2, arr, arr_ty, 0, 5).unwrap();
    let vals: Vec<i32> = (0..8)
        .map(|i| match heap.array_get(&reg, arr, arr_ty, i).unwrap() {
            GcVal::I32(v) => v,
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(vals, vec![0, 1, 0, 1, 2, 3, 4, 7]);

    // Fill [1..4] with 99
    heap.array_fill(&reg, arr, arr_ty, 1, GcVal::I32(99), 3).unwrap();
    assert_eq!(heap.array_get(&reg, arr, arr_ty, 1).unwrap(), GcVal::I32(99));
    assert_eq!(heap.array_get(&reg, arr, arr_ty, 3).unwrap(), GcVal::I32(99));
    assert_eq!(heap.array_get(&reg, arr, arr_ty, 4).unwrap(), GcVal::I32(2));

    // Out-of-bounds trap
    assert!(matches!(
        heap.array_get(&reg, arr, arr_ty, 8),
        Err(GcError::ArrayOutOfBounds { .. })
    ));
}

#[test]
fn wasmgc_i31_and_ref_test_ref_cast() {
    let mut exec = GcExecutor::default();
    let base = exec
        .registry
        .define_type(SubType::extensible(
            None,
            CompositeType::Struct(StructType::new(vec![FieldType::immutable(
                StorageType::Val(GcValType::I32),
            )])),
        ))
        .unwrap();
    let sub = exec
        .registry
        .define_type(SubType::final_subtype(
            base,
            CompositeType::Struct(StructType::new(vec![
                FieldType::immutable(StorageType::Val(GcValType::I32)),
                FieldType::immutable(StorageType::Val(GcValType::I64)),
            ])),
        ))
        .unwrap();

    // i31 sign/zero extension
    let i31 = I31Ref::new(-1);
    assert_eq!(i31.get_s(), -1);
    assert_eq!(i31.get_u(), 0x7FFF_FFFF);
    assert_eq!(I31Ref::new(0x4000_0000).get_s(), -1_073_741_824);

    exec.push(GcVal::I32(0x4000_0000));
    exec.execute(GcOp::RefI31).unwrap();
    exec.execute(GcOp::I31GetS).unwrap();
    assert_eq!(exec.pop(), Some(GcVal::I32(-1_073_741_824)));

    // Create `sub`, test against `base`, cast to `base`, then fail cast to `i31`
    exec.push(GcVal::I32(10));
    exec.push(GcVal::I64(20));
    exec.execute(GcOp::StructNew(sub)).unwrap();
    let obj_ref = exec.pop().unwrap();

    exec.push(obj_ref);
    exec.execute(GcOp::RefTest {
        nullable: false,
        heap_type: HeapType::Concrete(base),
    })
    .unwrap();
    assert_eq!(exec.pop(), Some(GcVal::I32(1)));

    exec.push(obj_ref);
    exec.execute(GcOp::RefCast {
        nullable: false,
        heap_type: HeapType::Concrete(base),
    })
    .unwrap();
    assert!(matches!(
        exec.execute(GcOp::RefCast {
            nullable: false,
            heap_type: HeapType::I31,
        }),
        Err(GcError::CastFailure { .. })
    ));
}

#[test]
fn wasmgc_mark_sweep_gc_cyclic_graph_stress() {
    let mut reg = GcTypeRegistry::new();
    let node_ty = reg
        .define_type(SubType::final_type(CompositeType::Struct(StructType::new(
            vec![
                FieldType::mutable(StorageType::Val(GcValType::I32)),
                FieldType::mutable(StorageType::Val(GcValType::ref_null(HeapType::Any))),
            ],
        ))))
        .unwrap();

    let mut heap = GcHeap::default();

    // Build a 2,000-node reachable cycle
    let mut live_nodes = Vec::with_capacity(2000);
    for i in 0..2000 {
        let r = heap
            .alloc_struct(&reg, node_ty, vec![GcVal::I32(i), GcVal::Ref(GcRef::Null(HeapType::Any))])
            .unwrap();
        live_nodes.push(r);
    }
    for i in 0..2000 {
        let next = live_nodes[(i + 1) % 2000];
        heap.struct_set(&reg, live_nodes[i], node_ty, 1, GcVal::Ref(next))
            .unwrap();
    }
    heap.add_root(live_nodes[0]);

    // Build 3,000 unreachable cyclic nodes (2-cycles)
    let mut dead_sample = GcRef::Null(HeapType::Any);
    for i in 0..1500 {
        let a = heap
            .alloc_struct(&reg, node_ty, vec![GcVal::I32(i), GcVal::Ref(GcRef::Null(HeapType::Any))])
            .unwrap();
        let b = heap
            .alloc_struct(&reg, node_ty, vec![GcVal::I32(-i), GcVal::Ref(a)])
            .unwrap();
        heap.struct_set(&reg, a, node_ty, 1, GcVal::Ref(b)).unwrap();
        if i == 0 {
            dead_sample = a;
        }
    }
    assert_eq!(heap.live_objects(), 5000);

    let stats = heap.collect(&[]);
    assert_eq!(stats.marked, 2000);
    assert_eq!(stats.swept, 3000);
    assert_eq!(stats.live_after, 2000);
    assert_eq!(heap.live_objects(), 2000);

    // Reachable node still intact
    assert_eq!(
        heap.struct_get(&reg, live_nodes[1999], node_ty, 0).unwrap(),
        GcVal::I32(1999)
    );
    // Collected node handle traps as InvalidHeapRef
    assert!(matches!(
        heap.struct_get(&reg, dead_sample, node_ty, 0),
        Err(GcError::InvalidHeapRef(_))
    ));
}

#[test]
fn wasmgc_executor_stack_pipeline() {
    let mut exec = GcExecutor::default();
    let arr_ty = exec
        .registry
        .define_type(SubType::final_type(CompositeType::Array(ArrayType::new(
            FieldType::mutable(StorageType::Val(GcValType::I32)),
        ))))
        .unwrap();

    // Allocate unreachable garbage first
    let _garbage = exec
        .heap
        .alloc_array_default(&exec.registry, arr_ty, 10)
        .unwrap();

    // Allocate live array via stack op
    exec.push(GcVal::I32(10));
    exec.push(GcVal::I32(20));
    exec.push(GcVal::I32(30));
    exec.execute(GcOp::ArrayNewFixed(arr_ty, 3)).unwrap();

    // Collect garbage: stack-rooted array survives, garbage is swept
    let gc_stats = exec.collect_garbage();
    assert_eq!(gc_stats.marked, 1);
    assert_eq!(gc_stats.swept, 1);

    exec.execute(GcOp::ArrayLen).unwrap();
    assert_eq!(exec.pop(), Some(GcVal::I32(3)));
}

#[test]
fn multi_memory_grow_fill_init_and_isolation() {
    let mut space = MultiMemorySpace::new();
    let m0 = space.add_memory(1, Some(2), false).unwrap();
    let m1 = space.add_memory(1, Some(4), true).unwrap();
    let m2 = space.add_memory64(1, Some(2), false).unwrap();
    assert_eq!(space.memory_count(), 3);
    assert!(space.get(m2).unwrap().is_memory64());
    assert!(space.get(m1).unwrap().is_shared());

    // Grow within limit vs exceeding limit
    assert_eq!(space.memory_grow(m0, 1).unwrap(), 1);
    assert_eq!(space.memory_size(m0).unwrap(), 2);
    assert_eq!(space.memory_grow(m0, 1).unwrap(), -1);

    // Fill m0 and init m1 without affecting each other
    space.memory_fill(m0, 100, 0xAB, 32).unwrap();
    let payload = b"NirvanaWasmMultiMemory!";
    space.memory_init(m1, 256, payload, 0, payload.len() as u64).unwrap();

    assert_eq!(space.load_bytes(m0, 100, 4).unwrap(), &[0xAB; 4]);
    assert_eq!(space.load_bytes(m1, 100, 4).unwrap(), &[0u8; 4]);
    assert_eq!(space.load_bytes(m1, 256, payload.len()).unwrap(), payload);
}

#[test]
fn multi_memory_cross_copy_overlap_and_bounds_traps() {
    let mut space = MultiMemorySpace::new();
    let m0 = space.add_memory(1, Some(2), false).unwrap();
    let m1 = space.add_memory(1, Some(2), false).unwrap();
    let mut copier = MemoryCopyCross::new();

    let data: Vec<u8> = (0..128u8).collect();
    space.store_bytes(m0, 1024, &data).unwrap();

    // Cross-memory copy m0 -> m1
    copier.copy_direct(&mut space, m1, 4096, m0, 1024, 128).unwrap();
    assert_eq!(space.load_bytes(m1, 4096, 128).unwrap(), &data[..]);
    assert_eq!(copier.cross_memory_copies(), 1);

    // Same-memory overlapping forward copy
    copier.copy_direct(&mut space, m1, 4100, m1, 4096, 64).unwrap();
    assert_eq!(space.load_bytes(m1, 4100, 64).unwrap(), &data[..64]);

    // Zero-length out-of-bounds copy MUST trap
    assert!(matches!(
        copier.copy_direct(&mut space, m1, 65_537, m0, 0, 0),
        Err(MultiMemError::OutOfBounds {
            memory: MemoryId(1),
            ..
        })
    ));

    // u64 overflow trap
    assert!(matches!(
        copier.copy_direct(&mut space, m1, u64::MAX - 4, m0, 0, 16),
        Err(MultiMemError::OutOfBounds { .. })
    ));

    // Atomic copy_batch fails before mutating if second transfer is OOB
    let before = space.load_bytes(m0, 0, 16).unwrap().to_vec();
    let batch_res = copier.copy_batch(
        &mut space,
        &[
            CopyTransfer {
                dst_mem: m0,
                dst_offset: 0,
                src_mem: m1,
                src_offset: 4096,
                len: 16,
            },
            CopyTransfer {
                dst_mem: m1,
                dst_offset: 65_530,
                src_mem: m0,
                src_offset: 0,
                len: 32,
            },
        ],
    );
    assert!(batch_res.is_err());
    assert_eq!(space.load_bytes(m0, 0, 16).unwrap(), &before[..]);
}

#[test]
fn tail_call_100k_direct_recursion_o1_stack() {
    // sum(n, acc) = if n == 0 { acc } else { return_call sum(n - 1, acc + n) }
    let mut vm = TailCallDispatcher::new(16);
    let sum_fn = vm.register_func(TailFunc {
        type_idx: 0,
        param_count: 2,
        extra_locals: 0,
        result_count: 1,
        body: vec![
            TailOp::LocalGet(0),          // 0: n
            TailOp::BranchIfNonZero(4),   // 1: if n != 0 goto 4
            TailOp::LocalGet(1),          // 2: acc
            TailOp::Return,               // 3: return acc
            TailOp::LocalGet(0),          // 4: n
            TailOp::I64Const(1),          // 5: 1
            TailOp::I64Sub,               // 6: n - 1
            TailOp::LocalGet(1),          // 7: acc
            TailOp::LocalGet(0),          // 8: n
            TailOp::I64Add,               // 9: acc + n
            TailOp::ReturnCall { func_idx: 0 }, // 10: tail recurse!
        ],
    });

    let res = vm.invoke(sum_fn, &[100_000, 0]).unwrap();
    assert_eq!(res, vec![5_000_050_000]);
    assert_eq!(vm.stats().peak_stack_depth, 1);
    assert_eq!(vm.stats().total_tail_calls, 100_000);
    assert_eq!(vm.stats().total_normal_calls, 0);
}

#[test]
fn tail_call_100k_mutual_indirect_recursion_o1_stack() {
    // Mutual tail recursion via return_call_indirect:
    // is_even(n): if n == 0 return 1; else return_call_indirect table[1](n - 1)
    // is_odd(n):  if n == 0 return 0; else return_call_indirect table[0](n - 1)
    let mut vm = TailCallDispatcher::new(8);
    let is_even = vm.register_func(TailFunc {
        type_idx: 7,
        param_count: 1,
        extra_locals: 0,
        result_count: 1,
        body: vec![
            TailOp::LocalGet(0),
            TailOp::BranchIfNonZero(4),
            TailOp::I64Const(1),
            TailOp::Return,
            TailOp::LocalGet(0),
            TailOp::I64Const(1),
            TailOp::I64Sub,
            TailOp::I64Const(1), // table slot 1 = is_odd
            TailOp::ReturnCallIndirect {
                table_idx: 0,
                type_idx: 7,
            },
        ],
    });
    let is_odd = vm.register_func(TailFunc {
        type_idx: 7,
        param_count: 1,
        extra_locals: 0,
        result_count: 1,
        body: vec![
            TailOp::LocalGet(0),
            TailOp::BranchIfNonZero(4),
            TailOp::I64Const(0),
            TailOp::Return,
            TailOp::LocalGet(0),
            TailOp::I64Const(1),
            TailOp::I64Sub,
            TailOp::I64Const(0), // table slot 0 = is_even
            TailOp::ReturnCallIndirect {
                table_idx: 0,
                type_idx: 7,
            },
        ],
    });
    let bad_type_fn = vm.register_func(TailFunc {
        type_idx: 99,
        param_count: 1,
        extra_locals: 0,
        result_count: 1,
        body: vec![TailOp::I64Const(0), TailOp::Return],
    });
    vm.register_table(TailCallTable::new(vec![
        Some(is_even),
        Some(is_odd),
        Some(bad_type_fn),
        None,
    ]));

    assert_eq!(vm.invoke(is_even, &[100_000]).unwrap(), vec![1]);
    assert_eq!(vm.stats().peak_stack_depth, 1);
    assert_eq!(vm.stats().total_tail_calls, 100_000);

    assert_eq!(vm.invoke(is_even, &[100_001]).unwrap(), vec![0]);
    assert_eq!(vm.stats().peak_stack_depth, 1);
    assert_eq!(vm.stats().total_tail_calls, 100_001);

    // Type mismatch trap on return_call_indirect
    let caller_bad = vm.register_func(TailFunc {
        type_idx: 7,
        param_count: 1,
        extra_locals: 0,
        result_count: 1,
        body: vec![
            TailOp::LocalGet(0),
            TailOp::I64Const(2),
            TailOp::ReturnCallIndirect {
                table_idx: 0,
                type_idx: 7,
            },
        ],
    });
    assert!(matches!(
        vm.invoke(caller_bad, &[1]),
        Err(TailCallError::IndirectCallTypeMismatch {
            expected_type: 7,
            actual_type: 99
        })
    ));
}

#[test]
fn tail_call_vs_normal_call_stack_exhaustion() {
    let mut vm = TailCallDispatcher::new(32);
    let non_tail = vm.register_func(TailFunc {
        type_idx: 0,
        param_count: 1,
        extra_locals: 0,
        result_count: 1,
        body: vec![
            TailOp::LocalGet(0),
            TailOp::BranchIfNonZero(4),
            TailOp::I64Const(0),
            TailOp::Return,
            TailOp::LocalGet(0),
            TailOp::I64Const(1),
            TailOp::I64Sub,
            TailOp::Call { func_idx: 0 },
            TailOp::I64Const(1),
            TailOp::I64Add,
            TailOp::Return,
        ],
    });
    assert!(matches!(
        vm.invoke(non_tail, &[100]),
        Err(TailCallError::CallStackExhausted { limit: 32 })
    ));
    assert_eq!(vm.invoke(non_tail, &[20]).unwrap(), vec![20]);
    assert_eq!(vm.stats().peak_stack_depth, 21);
}

#[test]
fn canon_abi_primitives_and_string_encodings() {
    let mut mem = LinearMemoryView::new(65_536, 262_144, 64);

    for enc in [
        StringEncoding::Utf8,
        StringEncoding::Utf16,
        StringEncoding::Latin1OrUtf16,
    ] {
        let mut abi = CanonAbiEngine::new(enc);
        for sample in ["", "hello-latin1-é", "Nirvana 🚀 日本語"] {
            let val = CanonVal::String(sample.to_string());
            let ptr = abi.lower_and_alloc(&CanonType::String, &val, &mut mem).unwrap();
            let lifted = abi.lift_from_memory(&CanonType::String, &mem, ptr).unwrap();
            assert_eq!(lifted, val);
        }
    }

    // Reject invalid UTF-8 bytes
    let mut utf8_abi = CanonAbiEngine::new(StringEncoding::Utf8);
    let bad_ptr = mem.cabi_realloc(0, 0, 1, 2).unwrap();
    mem.write_bytes(bad_ptr, &[0xFF, 0xFE], 1).unwrap();
    let str_slot = mem.cabi_realloc(0, 0, 4, 8).unwrap();
    mem.write_u32(str_slot, bad_ptr).unwrap();
    mem.write_u32(str_slot + 4, 2).unwrap();
    assert!(matches!(
        utf8_abi.lift_from_memory(&CanonType::String, &mem, str_slot),
        Err(CanonAbiError::InvalidUtf8 { .. })
    ));

    // Reject unpaired UTF-16 surrogate
    let mut utf16_abi = CanonAbiEngine::new(StringEncoding::Utf16);
    let surr_ptr = mem.cabi_realloc(0, 0, 2, 2).unwrap();
    mem.write_u16(surr_ptr, 0xD800).unwrap();
    mem.write_u32(str_slot, surr_ptr).unwrap();
    mem.write_u32(str_slot + 4, 1).unwrap();
    assert!(matches!(
        utf16_abi.lift_from_memory(&CanonType::String, &mem, str_slot),
        Err(CanonAbiError::InvalidUtf16 {
            code_unit: 0xD800,
            index: 0
        })
    ));

    // Reject invalid char scalar value (0xD800)
    let char_slot = mem.cabi_realloc(0, 0, 4, 4).unwrap();
    mem.write_u32(char_slot, 0xD800).unwrap();
    assert!(matches!(
        utf8_abi.lift_from_memory(&CanonType::Char, &mem, char_slot),
        Err(CanonAbiError::InvalidChar { code_point: 0xD800 })
    ));
}

#[test]
fn canon_abi_records_tuples_lists_and_alignment() {
    let mut mem = LinearMemoryView::new(65_536, 262_144, 64);
    let mut abi = CanonAbiEngine::new(StringEncoding::Utf8);

    let item_ty = CanonType::Record(vec![
        ("flag".into(), CanonType::Bool),
        ("id".into(), CanonType::U64),
        ("label".into(), CanonType::String),
        ("coords".into(), CanonType::Tuple(vec![CanonType::F32, CanonType::F64])),
    ]);
    // Check exact alignment & offsets: flag@0(1), id@8(8), label@16(8), coords@24(16: f32@0, f64@8) => size 40, align 8
    assert_eq!(item_ty.align_of(), 8);
    assert_eq!(item_ty.size_of(), 40);

    let list_ty = CanonType::List(Box::new(item_ty));
    let val = CanonVal::List(vec![
        CanonVal::Record(vec![
            ("flag".into(), CanonVal::Bool(true)),
            ("id".into(), CanonVal::U64(0xCAFE_BABE_1234_5678)),
            ("label".into(), CanonVal::String("alpha".into())),
            (
                "coords".into(),
                CanonVal::Tuple(vec![CanonVal::F32(1.25), CanonVal::F64(-99.5)]),
            ),
        ]),
        CanonVal::Record(vec![
            ("flag".into(), CanonVal::Bool(false)),
            ("id".into(), CanonVal::U64(999)),
            ("label".into(), CanonVal::String("beta-🔥".into())),
            (
                "coords".into(),
                CanonVal::Tuple(vec![CanonVal::F32(-0.5), CanonVal::F64(42.0)]),
            ),
        ]),
    ]);

    let ptr = abi.lower_and_alloc(&list_ty, &val, &mut mem).unwrap();
    let lifted = abi.lift_from_memory(&list_ty, &mem, ptr).unwrap();
    assert_eq!(lifted, val);

    // Unaligned pointer trap
    assert!(matches!(
        abi.lift_from_memory(&CanonType::U64, &mem, 12),
        Err(CanonAbiError::UnalignedPointer { ptr: 12, align: 8 })
    ));
}

#[test]
fn canon_abi_variants_enums_options_results_flags() {
    let mut mem = LinearMemoryView::new(65_536, 262_144, 64);
    let mut abi = CanonAbiEngine::new(StringEncoding::Utf8);

    // Variant
    let var_ty = CanonType::Variant(vec![
        ("none".into(), None),
        ("num".into(), Some(CanonType::S64)),
        ("msg".into(), Some(CanonType::String)),
    ]);
    let v_msg = CanonVal::Variant {
        case_index: 2,
        payload: Some(Box::new(CanonVal::String("variant-ok".into()))),
    };
    let p = abi.lower_and_alloc(&var_ty, &v_msg, &mut mem).unwrap();
    assert_eq!(abi.lift_from_memory(&var_ty, &mem, p).unwrap(), v_msg);

    // Option & Result
    let res_ty = CanonType::Result {
        ok: Some(Box::new(CanonType::Option(Box::new(CanonType::U32)))),
        err: Some(Box::new(CanonType::String)),
    };
    let r_ok = CanonVal::Result(Ok(Some(Box::new(CanonVal::Option(Some(Box::new(
        CanonVal::U32(12345),
    )))))));
    let p_ok = abi.lower_and_alloc(&res_ty, &r_ok, &mut mem).unwrap();
    assert_eq!(abi.lift_from_memory(&res_ty, &mem, p_ok).unwrap(), r_ok);

    let r_err = CanonVal::Result(Err(Some(Box::new(CanonVal::String("boom".into())))));
    let p_err = abi.lower_and_alloc(&res_ty, &r_err, &mut mem).unwrap();
    assert_eq!(abi.lift_from_memory(&res_ty, &mem, p_err).unwrap(), r_err);

    // Flags (40 flags -> 8 bytes, masks out bits >= 40)
    let flags_ty = CanonType::Flags((0..40).map(|i| format!("f{i}")).collect());
    let f_val = CanonVal::Flags((1u64 << 0) | (1u64 << 39) | (1u64 << 50));
    let p_f = abi.lower_and_alloc(&flags_ty, &f_val, &mut mem).unwrap();
    assert_eq!(
        abi.lift_from_memory(&flags_ty, &mem, p_f).unwrap(),
        CanonVal::Flags((1u64 << 0) | (1u64 << 39))
    );

    // Invalid enum discriminant trap
    let enum_ty = CanonType::Enum(vec!["a".into(), "b".into()]);
    let e_slot = mem.cabi_realloc(0, 0, 1, 1).unwrap();
    mem.write_u8(e_slot, 5).unwrap();
    assert!(matches!(
        abi.lift_from_memory(&enum_ty, &mem, e_slot),
        Err(CanonAbiError::InvalidDiscriminant {
            discriminant: 5,
            max_cases: 2
        })
    ));
}

#[test]
fn canon_abi_flat_lift_lower_and_variant_coercion() {
    let mut mem = LinearMemoryView::new(65_536, 262_144, 64);
    let mut abi = CanonAbiEngine::new(StringEncoding::Utf8);

    // Variant whose cases have heterogeneous flat types: f32 vs i64 -> joined to [I32, I64]
    let var_ty = CanonType::Variant(vec![
        ("flt".into(), Some(CanonType::F32)),
        ("big".into(), Some(CanonType::S64)),
        ("empty".into(), None),
    ]);
    assert_eq!(var_ty.flat_types(), vec![CoreValType::I32, CoreValType::I64]);

    let v0 = CanonVal::Variant {
        case_index: 0,
        payload: Some(Box::new(CanonVal::F32(-6.5))),
    };
    let flat0 = abi.lower_flat(&var_ty, &v0, &mut mem).unwrap();
    assert_eq!(flat0.len(), 2);
    assert_eq!(abi.lift_flat(&var_ty, &flat0, &mem).unwrap(), v0);

    let v1 = CanonVal::Variant {
        case_index: 1,
        payload: Some(Box::new(CanonVal::S64(-9_876_543_210))),
    };
    let flat1 = abi.lower_flat(&var_ty, &v1, &mut mem).unwrap();
    assert_eq!(abi.lift_flat(&var_ty, &flat1, &mem).unwrap(), v1);
}

#[test]
fn canon_abi_resource_handles_own_borrow_and_lend_rules() {
    let mut mem = LinearMemoryView::new(65_536, 262_144, 64);
    let mut abi = CanonAbiEngine::new(StringEncoding::Utf8);
    let file_ty = ResourceTypeId(1);
    let sock_ty = ResourceTypeId(2);

    let own_h = abi.resources.new_own(file_ty, 0xDEAD_BEEF);
    let borrow_h = abi.resources.new_borrow(file_ty, 0xCAFE_0001);

    // Lend own_h -> cannot lower/transfer own_h while lend_count > 0!
    assert_eq!(abi.resources.lend_own(own_h, file_ty).unwrap(), 0xDEAD_BEEF);
    assert!(matches!(
        abi.lower_and_alloc(&CanonType::Own(file_ty), &CanonVal::Own(own_h), &mut mem),
        Err(CanonAbiError::ResourceHasActiveBorrows {
            handle,
            lend_count: 1
        }) if handle == own_h
    ));

    // Cannot transfer a borrow as own
    assert!(matches!(
        abi.resources.take_own(borrow_h, file_ty),
        Err(CanonAbiError::CannotTransferBorrow(h)) if h == borrow_h
    ));

    // Type mismatch traps
    assert!(matches!(
        abi.resources.get_rep(own_h, sock_ty),
        Err(CanonAbiError::ResourceTypeMismatch {
            expected: ResourceTypeId(2),
            actual: ResourceTypeId(1),
            ..
        })
    ));

    // End borrow, then transfer own_h through memory & lift new own handle
    abi.resources.end_borrow(own_h).unwrap();
    let ptr = abi
        .lower_and_alloc(&CanonType::Own(file_ty), &CanonVal::Own(own_h), &mut mem)
        .unwrap();
    // Old handle is now consumed
    assert!(matches!(
        abi.resources.get_rep(own_h, file_ty),
        Err(CanonAbiError::UnknownResourceHandle(h)) if h == own_h
    ));
    let lifted = abi.lift_from_memory(&CanonType::Own(file_ty), &mem, ptr).unwrap();
    match lifted {
        CanonVal::Own(new_h) => {
            assert_eq!(abi.resources.get_rep(new_h, file_ty).unwrap(), 0xDEAD_BEEF);
        }
        other => panic!("expected Own handle, got {other:?}"),
    }
}
