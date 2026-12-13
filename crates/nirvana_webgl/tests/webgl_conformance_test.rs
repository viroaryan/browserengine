//! Comprehensive WebGL 1.0 / OpenGL ES 2.0 Conformance Test Suite covering:
//! 1. `TEXTURE_CUBE_MAP` 6-face storage, Table 3.19 projection, filtering, mipmaps, completeness,
//!    packed pixel formats, atlas layouts, SH9, equirectangular, and GGX IBL.
//! 2. Stencil buffer & per-fragment operations (front/back separate func/op/mask, all 8 ops,
//!    clear with scissor & write mask, shadow volumes, clip stack, sample coverage).
//! 3. `POLYGON_OFFSET_FILL` depth slope/units bias & `TriangleDepthPlane`.
//! 4. `OES_standard_derivatives` 2x2 quad `dFdx`, `dFdy`, `fwidth` & `QuadRasterizer`.
//! 5. GLSL ES 1.00 static semantic validator & vertex-to-fragment link verifier.
#![forbid(unsafe_code)]

use nirvana_webgl::cubemap::{
    CubeAtlasLayout, CubeEdge, CubeError, CubeFace, CubeMapManager, MipFilter,
    SphericalHarmonicsL2, TextureCubeMap, UnpackParams, adjacent_face, compute_cube_lod,
    cubemap_memory_bytes, project_direction_derivatives, project_direction_to_cube,
};
use nirvana_webgl::gl;
use nirvana_webgl::glsl_validate::{
    DiagnosticCode, GlslLimits, PrecisionQualifier, ShaderStage, ValType,
    has_reserved_identifier_prefix, is_future_reserved_keyword, validate_glsl_es,
    validate_program_link, validate_swizzle,
};
use nirvana_webgl::stencil::{
    CompareFunc, DepthBuffer, DepthSlopeMetric, DerivativeExtensionState, DerivativeHint,
    FragmentFacing, PerFragmentPipeline, PolygonOffsetState, Quad2x2, QuadDerivativeGrid,
    QuadRasterizer, QuadVertex, SampleCoverageState, ScissorRect, ShadowVolumeMode, StencilBuffer,
    StencilClipStack, StencilOp, StencilShadowVolume, StencilState, TriangleDepthPlane,
    antialiased_step, compute_quad_anisotropy_ratio, compute_quad_texture_lod_2d, dfdx, dfdy,
    fwidth, quad_flat_normal,
};

// ===========================================================================
// 1. CUBEMAP CONFORMANCE TESTS
// ===========================================================================

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_rgba(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    approx_eq(a[0], b[0], eps)
        && approx_eq(a[1], b[1], eps)
        && approx_eq(a[2], b[2], eps)
        && approx_eq(a[3], b[3], eps)
}

#[test]
fn cubemap_all_six_faces_axis_sampling_and_table_3_19_projection() {
    let face_colors: [[u8; 4]; 6] = [
        [255, 0, 0, 255],     // +X Red
        [0, 255, 0, 255],     // -X Green
        [0, 0, 255, 255],     // +Y Blue
        [255, 255, 0, 255],   // -Y Yellow
        [255, 0, 255, 255],   // +Z Magenta
        [0, 255, 255, 255],   // -Z Cyan
    ];
    let cube = TextureCubeMap::from_solid_faces(8, face_colors).unwrap();
    assert!(cube.is_cube_complete());

    let cardinal_dirs: [([f32; 3], CubeFace, [f32; 4]); 6] = [
        ([1.0, 0.0, 0.0], CubeFace::PositiveX, [1.0, 0.0, 0.0, 1.0]),
        ([-1.0, 0.0, 0.0], CubeFace::NegativeX, [0.0, 1.0, 0.0, 1.0]),
        ([0.0, 1.0, 0.0], CubeFace::PositiveY, [0.0, 0.0, 1.0, 1.0]),
        ([0.0, -1.0, 0.0], CubeFace::NegativeY, [1.0, 1.0, 0.0, 1.0]),
        ([0.0, 0.0, 1.0], CubeFace::PositiveZ, [1.0, 0.0, 1.0, 1.0]),
        ([0.0, 0.0, -1.0], CubeFace::NegativeZ, [0.0, 1.0, 1.0, 1.0]),
    ];

    for (dir, expected_face, expected_rgba) in cardinal_dirs {
        let proj = project_direction_to_cube(dir[0], dir[1], dir[2]);
        assert_eq!(proj.face, expected_face);
        assert!(approx_eq(proj.u, 0.5, 1e-6));
        assert!(approx_eq(proj.v, 0.5, 1e-6));

        let sampled = cube.sample_cube(dir[0], dir[1], dir[2]);
        assert!(
            approx_rgba(sampled, expected_rgba, 1e-3),
            "face {expected_face:?}: got {sampled:?}, expected {expected_rgba:?}"
        );
    }

    // Non-unit direction vectors must project identically to normalized ones.
    let p1 = project_direction_to_cube(4.0, -2.0, -2.0);
    let p2 = project_direction_to_cube(1.0, -0.5, -0.5);
    assert_eq!(p1.face, CubeFace::PositiveX);
    assert_eq!(p1.face, p2.face);
    assert!(approx_eq(p1.u, p2.u, 1e-6));
    assert!(approx_eq(p1.v, p2.v, 1e-6));
    // For +X: sc = -rz = 0.5, tc = -ry = 0.5, ma = 1.0 -> u = 0.75, v = 0.75.
    assert!(approx_eq(p1.u, 0.75, 1e-6));
    assert!(approx_eq(p1.v, 0.75, 1e-6));

    // Zero & NaN direction vectors must not panic and must produce finite coordinates.
    let pz = project_direction_to_cube(0.0, 0.0, 0.0);
    assert!(pz.u.is_finite() && pz.v.is_finite());
    let pnan = project_direction_to_cube(f32::NAN, 1.0, 0.0);
    assert!(pnan.u.is_finite() && pnan.v.is_finite());
}

#[test]
fn cubemap_bilinear_vs_nearest_filtering_on_gradient_face() {
    let mut cube = TextureCubeMap::new();
    cube.set_parameter(gl::TEXTURE_MIN_FILTER, gl::LINEAR).unwrap();
    cube.set_parameter(gl::TEXTURE_MAG_FILTER, gl::LINEAR).unwrap();
    cube.set_parameter(gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE).unwrap();
    cube.set_parameter(gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE).unwrap();

    // 2x2 face on +Z:
    // (0,0)=black, (1,0)=red, (0,1)=green, (1,1)=white
    let z_pixels: [u8; 16] = [
        0, 0, 0, 255,       255, 0, 0, 255,
        0, 255, 0, 255,     255, 255, 255, 255,
    ];
    let solid = [128u8; 16];
    for face in CubeFace::ALL {
        let data: &[u8] = if face == CubeFace::PositiveZ {
            &z_pixels
        } else {
            &solid
        };
        cube.tex_image_2d(
            face.to_gl_target(),
            0,
            gl::RGBA,
            2,
            2,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            Some(data),
            UnpackParams::default(),
        )
        .unwrap();
    }
    assert!(cube.is_cube_complete());

    // Center of +Z (u=0.5, v=0.5) is equidistant from all 4 texels -> exact average:
    // R = (0+1+0+1)/4 = 0.5, G = (0+0+1+1)/4 = 0.5, B = (0+0+0+1)/4 = 0.25.
    let center_linear = cube.sample_cube(0.0, 0.0, 1.0);
    assert!(approx_rgba(center_linear, [0.5, 0.5, 0.25, 1.0], 1e-3));

    // Switch to NEAREST: (0.5, 0.5) maps to texel (1, 1) = white.
    cube.set_parameter(gl::TEXTURE_MAG_FILTER, gl::NEAREST).unwrap();
    let center_nearest = cube.sample_cube(0.0, 0.0, 1.0);
    assert!(approx_rgba(center_nearest, [1.0, 1.0, 1.0, 1.0], 1e-3));
}

#[test]
fn cubemap_mipmap_generation_trilinear_and_lod_gradients() {
    let mut cube = TextureCubeMap::new();
    cube.set_parameter(gl::TEXTURE_MIN_FILTER, gl::LINEAR_MIPMAP_LINEAR)
        .unwrap();
    cube.set_parameter(gl::TEXTURE_MAG_FILTER, gl::LINEAR).unwrap();

    // 4x4 checkerboard on +X (alternating black and white -> average 0.5 gray at mip 1 & 2).
    let mut checker = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = if (x + y) % 2 == 0 { 255u8 } else { 0u8 };
            checker.extend_from_slice(&[v, v, v, 255]);
        }
    }
    for face in CubeFace::ALL {
        cube.tex_image_2d(
            face.to_gl_target(),
            0,
            gl::RGBA,
            4,
            4,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            Some(&checker),
            UnpackParams::default(),
        )
        .unwrap();
    }

    // Incomplete before generate_mipmap because min_filter requires mipmaps!
    assert!(!cube.is_cube_complete());
    assert_eq!(cube.sample_cube(1.0, 0.0, 0.0), [0.0, 0.0, 0.0, 1.0]);

    cube.generate_mipmap().unwrap();
    assert!(cube.is_cube_complete());
    assert_eq!(cube.max_mip_level(), 2); // 4x4 -> 2x2 -> 1x1
    for face in CubeFace::ALL {
        assert_eq!(cube.face(face).num_levels(), 3);
        assert_eq!(cube.face(face).level(1).unwrap().width, 2);
        assert_eq!(cube.face(face).level(2).unwrap().width, 1);
    }

    // At LOD 2.0 (1x1 mip), checkerboard averages to ~0.5.
    let lod2 = cube.sample_cube_lod(1.0, 0.0, 0.0, 2.0);
    assert!(approx_eq(lod2[0], 0.5, 0.02));

    // Verify gradient-based LOD computation.
    let (_proj, duv_dx, duv_dy) =
        project_direction_derivatives([0.0, 0.0, 1.0], [0.5, 0.0, 0.0], [0.0, 0.5, 0.0]);
    let lod = compute_cube_lod(64, duv_dx, duv_dy, 0.0);
    // du/dx = 0.5 * 0.5 = 0.25 -> rho = 0.25 * 64 = 16 -> log2(16) = 4.0.
    assert!(approx_eq(lod, 4.0, 1e-4));

    // Verify linear-sRGB and solid-angle mipmap filters execute cleanly.
    cube.generate_mipmap_with_filter(MipFilter::BoxLinearSrgb)
        .unwrap();
    let srgb_mip = cube.sample_cube_lod(1.0, 0.0, 0.0, 2.0);
    // In linear space, avg(0.0, 1.0) = 0.5 linear -> ~0.735 sRGB!
    assert!(srgb_mip[0] > 0.70 && srgb_mip[0] < 0.76);

    cube.generate_mipmap_with_filter(MipFilter::SolidAngleWeighted)
        .unwrap();
    assert!(cube.is_cube_complete());
}

#[test]
fn cubemap_completeness_rules_and_error_cases() {
    let mut cube = TextureCubeMap::new();
    cube.set_parameter(gl::TEXTURE_MIN_FILTER, gl::LINEAR).unwrap();
    cube.set_parameter(gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE).unwrap();
    cube.set_parameter(gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE).unwrap();

    // Non-square upload must fail with INVALID_VALUE.
    let err = cube
        .tex_image_2d(
            gl::TEXTURE_CUBE_MAP_POSITIVE_X,
            0,
            gl::RGBA,
            4,
            2,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            None,
            UnpackParams::default(),
        )
        .unwrap_err();
    assert_eq!(err.gl_error(), gl::INVALID_VALUE);

    // Upload only 5 faces -> incomplete.
    for face in &CubeFace::ALL[..5] {
        cube.tex_image_2d(
            face.to_gl_target(),
            0,
            gl::RGBA,
            3,
            3,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            None,
            UnpackParams::default(),
        )
        .unwrap();
    }
    assert!(!cube.is_cube_complete());

    // Upload 6th face with mismatched size (4x4 vs 3x3) -> incomplete.
    cube.tex_image_2d(
        gl::TEXTURE_CUBE_MAP_NEGATIVE_Z,
        0,
        gl::RGBA,
        4,
        4,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        None,
        UnpackParams::default(),
    )
    .unwrap();
    assert!(!cube.is_cube_complete());

    // Fix 6th face to 3x3 (NPOT) with CLAMP_TO_EDGE + LINEAR -> complete!
    cube.tex_image_2d(
        gl::TEXTURE_CUBE_MAP_NEGATIVE_Z,
        0,
        gl::RGBA,
        3,
        3,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        None,
        UnpackParams::default(),
    )
    .unwrap();
    assert!(cube.is_cube_complete());

    // NPOT with REPEAT wrap -> incomplete per GLES 2.0 §3.8.2.
    cube.set_parameter(gl::TEXTURE_WRAP_S, gl::REPEAT).unwrap();
    assert!(!cube.is_cube_complete());

    // NPOT generateMipmap -> INVALID_OPERATION.
    let mip_err = cube.generate_mipmap().unwrap_err();
    assert_eq!(mip_err.gl_error(), gl::INVALID_OPERATION);

    // Mismatched internal format on one face -> incomplete.
    cube.set_parameter(gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE).unwrap();
    cube.tex_image_2d(
        gl::TEXTURE_CUBE_MAP_NEGATIVE_Z,
        0,
        gl::RGB,
        3,
        3,
        gl::RGB,
        gl::UNSIGNED_BYTE,
        None,
        UnpackParams::default(),
    )
    .unwrap();
    assert!(!cube.is_cube_complete());
    assert!(cube.completeness_report().reason.is_some());
}

#[test]
fn cubemap_seamless_filtering_packed_formats_subimage_and_ibl() {
    // 1. Seamless edge adjacency & filtering across +Z / +X boundary.
    assert_eq!(adjacent_face(CubeFace::PositiveZ, CubeEdge::Right), CubeFace::PositiveX);
    assert_eq!(adjacent_face(CubeFace::PositiveZ, CubeEdge::Left), CubeFace::NegativeX);
    assert_eq!(adjacent_face(CubeFace::PositiveZ, CubeEdge::Top), CubeFace::PositiveY);
    assert_eq!(adjacent_face(CubeFace::PositiveZ, CubeEdge::Bottom), CubeFace::NegativeY);

    let mut cube = TextureCubeMap::from_solid_faces(
        4,
        [
            [255, 0, 0, 255],   // +X red
            [0, 255, 0, 255],   // -X green
            [0, 0, 255, 255],   // +Y blue
            [255, 255, 0, 255], // -Y yellow
            [0, 0, 255, 255],   // +Z blue
            [255, 255, 255, 255],
        ],
    )
    .unwrap();
    cube.seamless_filtering = true;
    // Direction right on the +Z/+X seam: should blend blue (+Z) and red (+X).
    let seam = cube.sample_cube(0.999, 0.0, 1.0);
    assert!(seam[0] > 0.2 && seam[2] > 0.2, "expected seamless blend, got {seam:?}");

    // 2. Packed pixel format RGB565 & texSubImage2D.
    let mut packed_cube = TextureCubeMap::new();
    packed_cube.set_parameter(gl::TEXTURE_MIN_FILTER, gl::NEAREST).unwrap();
    packed_cube.set_parameter(gl::TEXTURE_MAG_FILTER, gl::NEAREST).unwrap();
    let pure_red_565: u16 = 0xF800;
    let bytes_565 = pure_red_565.to_le_bytes();
    let face_buf = [bytes_565[0], bytes_565[1]].repeat(4); // 2x2
    for face in CubeFace::ALL {
        packed_cube
            .tex_image_2d(
                face.to_gl_target(),
                0,
                gl::RGB,
                2,
                2,
                gl::RGB,
                gl::UNSIGNED_SHORT_5_6_5,
                Some(&face_buf),
                UnpackParams {
                    alignment: 2,
                    flip_y: false,
                    premultiply_alpha: false,
                },
            )
            .unwrap();
    }
    let s = packed_cube.sample_cube(1.0, 0.0, 0.0);
    assert!(approx_rgba(s, [1.0, 0.0, 0.0, 1.0], 1e-3));

    // Update one pixel with texSubImage2D to pure green (0x07E0).
    let green_565 = 0x07E0u16.to_le_bytes();
    packed_cube
        .tex_sub_image_2d(
            gl::TEXTURE_CUBE_MAP_POSITIVE_X,
            0,
            0,
            0,
            1,
            1,
            gl::RGB,
            gl::UNSIGNED_SHORT_5_6_5,
            &green_565,
            UnpackParams {
                alignment: 1,
                flip_y: false,
                premultiply_alpha: false,
            },
        )
        .unwrap();
    assert!(approx_rgba(
        packed_cube.face(CubeFace::PositiveX).base().unwrap().fetch_texel(0, 0),
        [0.0, 1.0, 0.0, 1.0],
        1e-3
    ));
    assert_eq!(cubemap_memory_bytes(&packed_cube), 6 * 2 * 2 * 4);

    // 3. Spherical Harmonics L2 on a uniform white cubemap -> irradiance ~1.0 everywhere.
    let white_cube = TextureCubeMap::from_solid_faces(4, [[255, 255, 255, 255]; 6]).unwrap();
    let sh = SphericalHarmonicsL2::from_cubemap(&white_cube).unwrap();
    let irr = sh.evaluate_irradiance([0.0, 1.0, 0.0]);
    assert!(approx_eq(irr[0], 1.0, 0.02));
    assert!(approx_eq(irr[1], 1.0, 0.02));
    assert!(approx_eq(irr[2], 1.0, 0.02));

    // 4. GGX specular prefilter & equirectangular roundtrip.
    let prefiltered = white_cube.prefilter_specular_ggx(4, 16).unwrap();
    assert!(prefiltered.is_cube_complete());
    assert_eq!(prefiltered.max_mip_level(), 2);
    let eq = white_cube.to_equirectangular(16, 8).unwrap();
    let from_eq = TextureCubeMap::from_equirectangular(16, 8, &eq, 4).unwrap();
    assert!(from_eq.is_cube_complete());
    assert!(approx_rgba(from_eq.sample_cube(0.0, 1.0, 0.0), [1.0, 1.0, 1.0, 1.0], 0.02));

    // 5. All 4 atlas export layouts & CubeMapManager.
    assert_eq!(white_cube.export_atlas(CubeAtlasLayout::HorizontalStrip).unwrap().0, 24);
    assert_eq!(white_cube.export_atlas(CubeAtlasLayout::VerticalStrip).unwrap().1, 24);
    assert_eq!(white_cube.export_atlas(CubeAtlasLayout::VerticalCross).unwrap().0, 12);

    let mut mgr = CubeMapManager::new(8);
    let id = mgr.create_cubemap();
    mgr.active_texture(gl::TEXTURE0 + 2).unwrap();
    mgr.bind_cubemap(Some(id)).unwrap();
    *mgr.bound_mut().unwrap() = white_cube;
    assert!(approx_rgba(mgr.sample_unit(2, 0.0, 0.0, 1.0), [1.0, 1.0, 1.0, 1.0], 1e-3));
    assert!(mgr.delete_cubemap(id));
    assert!(mgr.is_empty());
    assert_eq!(
        mgr.bind_cubemap(Some(id)).unwrap_err().gl_error(),
        CubeError::InvalidOperation(String::new()).gl_error()
    );
}

// ===========================================================================
// 2. STENCIL BUFFER & PER-FRAGMENT OPERATIONS CONFORMANCE TESTS
// ===========================================================================

#[test]
fn stencil_separate_front_back_func_op_and_mask() {
    let mut state = StencilState::default();
    state.set_enabled(true);

    // Front: EQUAL 5, mask 0x0F, on pass REPLACE with 5; Back: ALWAYS, INCR_WRAP.
    state
        .stencil_func_separate(gl::FRONT, gl::EQUAL, 5, 0x0F)
        .unwrap();
    state
        .stencil_op_separate(gl::FRONT, gl::KEEP, gl::DECR, gl::REPLACE)
        .unwrap();
    state.stencil_mask_separate(gl::FRONT, 0xFF).unwrap();

    state
        .stencil_func_separate(gl::BACK, gl::ALWAYS, 0, 0xFF)
        .unwrap();
    state
        .stencil_op_separate(gl::BACK, gl::KEEP, gl::KEEP, gl::INCR_WRAP)
        .unwrap();
    state.stencil_mask_separate(gl::BACK, 0x0F).unwrap();

    // WebGL separate mismatch check should detect differing front/back ref & masks.
    assert!(state.has_webgl_separate_mismatch());

    // Query GL parameters.
    assert_eq!(state.get_parameter(gl::STENCIL_FUNC).unwrap(), gl::EQUAL as i32);
    assert_eq!(state.get_parameter(gl::STENCIL_BACK_FUNC).unwrap(), gl::ALWAYS as i32);
    assert_eq!(state.get_parameter(gl::STENCIL_REF).unwrap(), 5);
    assert_eq!(state.get_parameter(gl::STENCIL_BACK_PASS_DEPTH_PASS).unwrap(), gl::INCR_WRAP as i32);
    assert_eq!(state.get_parameter(gl::STENCIL_BACK_WRITEMASK).unwrap(), 0x0F);

    let mut buf = StencilBuffer::new(4, 4, 8);
    // Pixel (1,1) has 0xF5 -> (5 & 0x0F) == (0xF5 & 0x0F) -> passes front EQUAL!
    buf.set(1, 1, 0xF5);
    let out_front_pass = buf.evaluate_and_update(1, 1, FragmentFacing::Front, &state, true);
    assert!(out_front_pass.passed);
    assert_eq!(out_front_pass.new_value, 5); // REPLACE with ref=5

    // Front stencil pass + depth fail -> DECR (5 -> 4).
    let out_dfail = buf.evaluate_and_update(1, 1, FragmentFacing::Front, &state, false);
    assert!(out_dfail.passed);
    assert_eq!(out_dfail.new_value, 4);

    // Now stencil is 4 != 5 -> front stencil fail -> KEEP (stays 4).
    let out_sfail = buf.evaluate_and_update(1, 1, FragmentFacing::Front, &state, true);
    assert!(!out_sfail.passed);
    assert_eq!(out_sfail.new_value, 4);

    // Back face with write_mask = 0x0F: set pixel to 0xA0, INCR_WRAP -> 0xA1 (upper nibble preserved!).
    buf.set(2, 2, 0xA0);
    let out_back = buf.evaluate_and_update(2, 2, FragmentFacing::Back, &state, true);
    assert!(out_back.passed);
    assert_eq!(out_back.new_value, 0xA1);
}

#[test]
fn stencil_all_eight_ops_and_clear_with_scissor_and_write_mask() {
    // Verify all 8 stencil operations on 8-bit buffer.
    let ops_and_expected = [
        (StencilOp::Keep, 0x55, 0xAA, 0x55),
        (StencilOp::Zero, 0x55, 0xAA, 0x00),
        (StencilOp::Replace, 0x55, 0xAA, 0xAA),
        (StencilOp::Incr, 0xFF, 0x00, 0xFF),
        (StencilOp::Decr, 0x00, 0x00, 0x00),
        (StencilOp::Invert, 0x0F, 0x00, 0xF0),
        (StencilOp::IncrWrap, 0xFF, 0x00, 0x00),
        (StencilOp::DecrWrap, 0x00, 0x00, 0xFF),
    ];
    for (op, cur, r, exp) in ops_and_expected {
        assert_eq!(op.apply(cur, r, 0xFF), exp, "op {op:?} failed");
        assert_eq!(StencilOp::from_gl(op.to_gl()), Some(op));
    }

    // Clear with scissor and partial write mask.
    let mut buf = StencilBuffer::new(4, 4, 8);
    buf.clear(0xFF, 0xFF, None);
    assert_eq!(buf.get(0, 0), 0xFF);
    assert_eq!(buf.get(3, 3), 0xFF);

    // Clear only lower nibble inside [1..3, 1..3] to 0x05 -> pixels inside become 0xF5!
    let sc = ScissorRect {
        x: 1,
        y: 1,
        width: 2,
        height: 2,
    };
    buf.clear(0x05, 0x0F, Some(sc));
    assert_eq!(buf.get(0, 0), 0xFF);
    assert_eq!(buf.get(1, 1), 0xF5);
    assert_eq!(buf.get(2, 2), 0xF5);
    assert_eq!(buf.get(3, 3), 0xFF);
}

#[test]
fn stencil_shadow_volume_and_hierarchical_clip_stack() {
    // 1. Z-Pass shadow volume: 2 front hits (+2) and 1 back hit (-1) -> stencil = 1 (shadowed).
    let mut state = StencilState::default();
    let mut buf = StencilBuffer::new(2, 2, 8);
    StencilShadowVolume::configure_volume_pass(&mut state, ShadowVolumeMode::ZPass);

    buf.evaluate_and_update(0, 0, FragmentFacing::Front, &state, true);
    buf.evaluate_and_update(0, 0, FragmentFacing::Front, &state, true);
    buf.evaluate_and_update(0, 0, FragmentFacing::Back, &state, true);
    assert_eq!(buf.get(0, 0), 1);

    StencilShadowVolume::configure_lit_pass(&mut state);
    assert!(!state.test(FragmentFacing::Front, buf.get(0, 0))); // shadowed
    assert!(state.test(FragmentFacing::Front, buf.get(1, 1))); // lit (0)

    StencilShadowVolume::configure_shadowed_pass(&mut state);
    assert!(state.test(FragmentFacing::Front, buf.get(0, 0)));

    // 2. Hierarchical clip stack (push -> push -> draw -> pop -> pop).
    let mut clip = StencilClipStack::new();
    let mut sbuf = StencilBuffer::new(4, 4, 8);
    let mut st = StencilState::default();

    assert_eq!(clip.begin_push_clip(&mut st).unwrap(), 1);
    // Outer clip covers (0,0) and (1,1).
    sbuf.evaluate_and_update(0, 0, FragmentFacing::Front, &st, true);
    sbuf.evaluate_and_update(1, 1, FragmentFacing::Front, &st, true);
    assert_eq!(sbuf.get(0, 0), 1);
    assert_eq!(sbuf.get(2, 2), 0);

    assert_eq!(clip.begin_push_clip(&mut st).unwrap(), 2);
    // Inner clip covers (1,1) and (2,2); only (1,1) is inside outer clip!
    sbuf.evaluate_and_update(1, 1, FragmentFacing::Front, &st, true);
    sbuf.evaluate_and_update(2, 2, FragmentFacing::Front, &st, true);
    assert_eq!(sbuf.get(1, 1), 2);
    assert_eq!(sbuf.get(2, 2), 0);

    clip.configure_draw(&mut st).unwrap();
    assert!(!st.test(FragmentFacing::Front, sbuf.get(0, 0)));
    assert!(st.test(FragmentFacing::Front, sbuf.get(1, 1)));
    assert!(!st.test(FragmentFacing::Front, sbuf.get(2, 2)));

    assert_eq!(clip.begin_pop_clip(&mut st).unwrap(), 1);
    sbuf.evaluate_and_update(1, 1, FragmentFacing::Front, &st, true);
    assert_eq!(sbuf.get(1, 1), 1);
}

// ===========================================================================
// 3. POLYGON_OFFSET_FILL & SAMPLE COVERAGE CONFORMANCE TESTS
// ===========================================================================

#[test]
fn polygon_offset_fill_metrics_clamping_and_depth_buffer() {
    let mut po = PolygonOffsetState::new(24);
    po.set_offset(1.5, 2.0);
    // Disabled -> zero offset.
    assert_eq!(po.compute_offset(0.1, 0.2), 0.0);
    assert!(approx_eq(po.apply(0.5, 0.1, 0.2), 0.5, 1e-6));

    // Enabled with MaxAbs metric: m = max(0.3, 0.4) = 0.4.
    po.enabled = true;
    let r = po.minimum_resolvable_difference();
    assert!(approx_eq(po.compute_offset(0.3, 0.4), 0.4 * 1.5 + 2.0 * r, 1e-6));

    // Enabled with Euclidean metric: m = sqrt(0.3^2 + 0.4^2) = 0.5.
    po.slope_metric = DepthSlopeMetric::Euclidean;
    assert!(approx_eq(po.compute_offset(0.3, 0.4), 0.5 * 1.5 + 2.0 * r, 1e-6));

    // Depth clamping to [0, 1].
    assert_eq!(po.apply(0.95, 0.3, 0.4), 1.0);
    po.set_offset(-10.0, 0.0);
    assert_eq!(po.apply(0.2, 0.3, 0.4), 0.0);

    // DepthBuffer NDC mapping & quantization.
    assert!(approx_eq(DepthBuffer::ndc_to_window_depth(-1.0, 0.0, 1.0), 0.0, 1e-6));
    assert!(approx_eq(DepthBuffer::ndc_to_window_depth(0.0, 0.2, 0.8), 0.5, 1e-6));
    assert!(approx_eq(DepthBuffer::ndc_to_window_depth(1.0, 0.0, 1.0), 1.0, 1e-6));

    // SampleCoverageState.
    let mut sc = SampleCoverageState {
        sample_coverage_enabled: true,
        ..Default::default()
    };
    sc.set_coverage(0.5, false);
    assert_eq!(sc.compute_mask(1.0), 0b0011);
    sc.set_coverage(0.5, true);
    assert_eq!(sc.compute_mask(1.0), 0b1100);
}

// ===========================================================================
// 4. OES_standard_derivatives 2x2 QUAD DERIVATIVES & QUAD RASTERIZER TESTS
// ===========================================================================

#[test]
fn standard_derivatives_coarse_vs_fine_vectors_lod_and_grid() {
    // Non-linear bilinear scalar field: f(x,y) = x * y -> [0, 0, 0, 1]
    let q = Quad2x2::new(0.0f32, 0.0, 0.0, 1.0);
    // Coarse: dFdx = lane1 - lane0 = 0.0 everywhere; Fine: bottom=0.0, top=1.0!
    assert_eq!(dfdx(&q, DerivativeHint::Fastest), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(dfdx(&q, DerivativeHint::Nicest), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(dfdy(&q, DerivativeHint::Nicest), [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(fwidth(&q, DerivativeHint::Nicest), [0.0, 1.0, 1.0, 2.0]);

    // Vector derivatives (`vec3` flat normal on tilted plane z = x + 2y).
    let pos_quad = Quad2x2::new(
        [0.0f32, 0.0, 0.0],
        [1.0, 0.0, 1.0],
        [0.0, 1.0, 2.0],
        [1.0, 1.0, 3.0],
    );
    let normals = quad_flat_normal(&pos_quad, DerivativeHint::Nicest);
    // cross((1,0,1), (0,1,2)) = (-1, -2, 1) / sqrt(6)
    let inv_s6 = 1.0 / 6.0f32.sqrt();
    assert!(approx_eq(normals[0][0], -inv_s6, 1e-5));
    assert!(approx_eq(normals[0][1], -2.0 * inv_s6, 1e-5));
    assert!(approx_eq(normals[0][2], inv_s6, 1e-5));

    // UV quad LOD & anisotropy ratio (stretched 4:1 along X).
    let uv_quad = Quad2x2::new(
        [0.0f32, 0.0],
        [0.125, 0.0], // du/dx = 0.125 * 64 = 8 texels
        [0.0, 0.03125], // dv/dy = 0.03125 * 64 = 2 texels
        [0.125, 0.03125],
    );
    let lods = compute_quad_texture_lod_2d(&uv_quad, 64, 64, DerivativeHint::Nicest, 0.0);
    assert!(approx_eq(lods[0], 3.0, 1e-5)); // log2(8) = 3
    let aniso = compute_quad_anisotropy_ratio(&uv_quad, 64, 64, 16.0, DerivativeHint::Nicest);
    assert!(approx_eq(aniso[0], 4.0, 1e-5)); // 8 / 2 = 4

    // Full QuadDerivativeGrid over a 4x4 plane f(x,y) = 2x - 3y.
    let mut grid = QuadDerivativeGrid::<f32>::new(4, 4);
    for y in 0..4 {
        for x in 0..4 {
            grid.set(x, y, 2.0 * x as f32 - 3.0 * y as f32);
        }
    }
    let (dx_all, dy_all, fw_all) = grid.compute_all(DerivativeHint::Nicest);
    for i in 0..16 {
        assert!(approx_eq(dx_all[i], 2.0, 1e-5));
        assert!(approx_eq(dy_all[i], -3.0, 1e-5));
        assert!(approx_eq(fw_all[i], 5.0, 1e-5));
    }

    // Antialiased step & DerivativeExtensionState.
    assert!(approx_eq(antialiased_step(0.5, 0.5, 0.1), 0.5, 1e-5));
    assert_eq!(antialiased_step(0.5, 0.0, 0.1), 0.0);
    assert_eq!(antialiased_step(0.5, 1.0, 0.1), 1.0);

    let mut ext = DerivativeExtensionState::default();
    ext.set_hint(gl::FRAGMENT_SHADER_DERIVATIVE_HINT_OES, gl::NICEST)
        .unwrap();
    assert_eq!(ext.get_hint(), gl::NICEST);
}

#[test]
fn quad_rasterizer_integrates_stencil_depth_polygon_offset_and_derivatives() {
    let mut pipeline = PerFragmentPipeline::default();
    pipeline.depth.test_enabled = true;
    pipeline.depth.func = CompareFunc::Less;
    pipeline.polygon_offset.enabled = true;
    pipeline.polygon_offset.set_offset(0.0, 0.0);
    pipeline.stencil.set_enabled(true);
    pipeline.stencil.stencil_func(gl::ALWAYS, 1, 0xFF).unwrap();
    pipeline
        .stencil
        .stencil_op(gl::KEEP, gl::KEEP, gl::INCR)
        .unwrap();

    let mut depth_buf = DepthBuffer::new(8, 8, 24);
    let mut stencil_buf = StencilBuffer::new(8, 8, 8);

    // Triangle covering [0..8, 0..8] bottom-left half with linear UV = (x/8, y/8).
    let v0 = QuadVertex {
        pos: [0.0, 0.0, 0.5],
        inv_w: 1.0,
        uv: [0.0, 0.0],
    };
    let v1 = QuadVertex {
        pos: [8.0, 0.0, 0.5],
        inv_w: 1.0,
        uv: [1.0, 0.0],
    };
    let v2 = QuadVertex {
        pos: [0.0, 8.0, 0.5],
        inv_w: 1.0,
        uv: [0.0, 1.0],
    };

    let mut checked = 0usize;
    let passed = QuadRasterizer::rasterize_triangle(
        v0,
        v1,
        v2,
        gl::CCW,
        &pipeline,
        DerivativeHint::Nicest,
        &mut depth_buf,
        &mut stencil_buf,
        |frag| {
            // Even on edge pixels (using helper lanes!), dFdx(u) == 1/8 and dFdy(v) == 1/8!
            assert!(approx_eq(frag.duv_dx[0], 0.125, 1e-4));
            assert!(approx_eq(frag.duv_dy[1], 0.125, 1e-4));
            assert!(approx_eq(frag.fwidth_uv[0], 0.125, 1e-4));
            assert_eq!(frag.test_result.new_stencil, 1);
            checked += 1;
        },
    );
    assert!(passed > 20);
    assert_eq!(passed, checked);
    assert_eq!(stencil_buf.get(1, 1), 1);
    assert_eq!(stencil_buf.get(7, 7), 0); // outside triangle

    // Verify TriangleDepthPlane facing detection.
    let plane = TriangleDepthPlane::from_screen_vertices(v0.pos, v1.pos, v2.pos);
    assert_eq!(plane.facing(gl::CCW), FragmentFacing::Front);
    assert_eq!(plane.facing(gl::CW), FragmentFacing::Back);
}

// ===========================================================================
// 5. GLSL ES 1.00 STATIC SEMANTIC VALIDATION & LINK VERIFICATION TESTS
// ===========================================================================

#[test]
fn glsl_validate_precision_rules() {
    // Fragment shader missing float precision -> MissingFragmentFloatPrecision.
    let fs_no_prec = r#"
        uniform float uTime;
        void main() {
            gl_FragColor = vec4(uTime, 0.0, 0.0, 1.0);
        }
    "#;
    let r = validate_glsl_es(fs_no_prec, ShaderStage::Fragment);
    assert!(r.has_error(DiagnosticCode::MissingFragmentFloatPrecision));

    // Fragment shader with explicit precision on every float variable -> OK.
    let fs_explicit = r#"
        uniform highp float uTime;
        void main() {
            gl_FragColor = vec4(uTime, 0.0, 0.0, 1.0);
        }
    "#;
    let r2 = validate_glsl_es(fs_explicit, ShaderStage::Fragment);
    assert!(r2.is_ok(), "unexpected errors: {}", r2.info_log());

    // Invalid precision target (`precision mediump bool;`) -> InvalidPrecisionTarget.
    let fs_bad_prec = r#"
        precision mediump float;
        precision highp bool;
        void main() {
            gl_FragColor = vec4(1.0);
        }
    "#;
    let r3 = validate_glsl_es(fs_bad_prec, ShaderStage::Fragment);
    assert!(r3.has_error(DiagnosticCode::InvalidPrecisionTarget));

    // Vertex shader has default `highp float` without explicit precision statement.
    let vs = r#"
        attribute vec3 aPos;
        void main() {
            gl_Position = vec4(aPos, 1.0);
        }
    "#;
    let rv = validate_glsl_es(vs, ShaderStage::Vertex);
    assert!(rv.is_ok(), "unexpected errors: {}", rv.info_log());
    assert_eq!(rv.default_float_precision, Some(PrecisionQualifier::Highp));
}

#[test]
fn glsl_validate_swizzle_bounds_mixed_sets_and_lvalue_duplicates() {
    // Direct unit checks on validate_swizzle.
    assert_eq!(
        validate_swizzle(&ValType::Vec2, "z", false),
        Err(DiagnosticCode::SwizzleOutOfBounds)
    );
    assert_eq!(
        validate_swizzle(&ValType::Vec3, "w", false),
        Err(DiagnosticCode::SwizzleOutOfBounds)
    );
    assert_eq!(
        validate_swizzle(&ValType::Vec4, "xyrg", false),
        Err(DiagnosticCode::SwizzleMixedSets)
    );
    assert_eq!(
        validate_swizzle(&ValType::Vec4, "xyzxy", false),
        Err(DiagnosticCode::SwizzleTooLong)
    );
    assert_eq!(
        validate_swizzle(&ValType::Float, "x", false),
        Err(DiagnosticCode::SwizzleOnNonVector)
    );
    assert_eq!(
        validate_swizzle(&ValType::Vec3, "xx", true),
        Err(DiagnosticCode::SwizzleDuplicateLValue)
    );
    assert_eq!(validate_swizzle(&ValType::Vec3, "xx", false), Ok(ValType::Vec2));

    // End-to-end shader checks for `.z` on `vec2` and duplicate L-value swizzle.
    let fs_oob = r#"
        precision mediump float;
        void main() {
            vec2 uv = vec2(0.5, 0.5);
            float bad = uv.z;
            gl_FragColor = vec4(bad, 0.0, 0.0, 1.0);
        }
    "#;
    assert!(
        validate_glsl_es(fs_oob, ShaderStage::Fragment)
            .has_error(DiagnosticCode::SwizzleOutOfBounds)
    );

    let fs_dup_lval = r#"
        precision mediump float;
        void main() {
            vec3 c = vec3(0.0);
            c.rr = vec2(1.0, 0.5);
            gl_FragColor = vec4(c, 1.0);
        }
    "#;
    assert!(
        validate_glsl_es(fs_dup_lval, ShaderStage::Fragment)
            .has_error(DiagnosticCode::SwizzleDuplicateLValue)
    );
}

#[test]
fn glsl_validate_stage_rules_reserved_keywords_and_readonly_writes() {
    assert!(is_future_reserved_keyword("class"));
    assert!(is_future_reserved_keyword("double"));
    assert!(is_future_reserved_keyword("sampler3D"));
    assert!(has_reserved_identifier_prefix("gl_Custom"));
    assert!(has_reserved_identifier_prefix("foo__bar"));

    // `attribute` forbidden in fragment shader.
    let fs_attr = r#"
        precision mediump float;
        attribute vec3 aPos;
        void main() { gl_FragColor = vec4(aPos, 1.0); }
    "#;
    assert!(
        validate_glsl_es(fs_attr, ShaderStage::Fragment)
            .has_error(DiagnosticCode::AttributeInFragmentShader)
    );

    // `gl_FragColor` and `discard` forbidden in vertex shader.
    let vs_frag = r#"
        void main() {
            gl_FragColor = vec4(1.0);
            discard;
        }
    "#;
    let rv = validate_glsl_es(vs_frag, ShaderStage::Vertex);
    assert!(rv.has_error(DiagnosticCode::BuiltInWrongStage));
    assert_eq!(
        rv.diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::BuiltInWrongStage)
            .count(),
        2
    );

    // Reserved keyword as variable name (`float half = 0.5;`).
    let fs_kw = r#"
        precision mediump float;
        void main() {
            float half = 0.5;
            gl_FragColor = vec4(half);
        }
    "#;
    assert!(
        validate_glsl_es(fs_kw, ShaderStage::Fragment)
            .has_error(DiagnosticCode::ReservedKeyword)
    );

    // Writing to read-only uniform & fragment varying & gl_FragCoord.
    let fs_ro = r#"
        precision mediump float;
        uniform float uVal;
        varying vec2 vUv;
        void main() {
            uVal = 1.0;
            vUv = vec2(0.0);
            gl_FragCoord = vec4(0.0);
            gl_FragColor = vec4(1.0);
        }
    "#;
    let rro = validate_glsl_es(fs_ro, ShaderStage::Fragment);
    assert_eq!(
        rro.diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::ReadOnlyWrite)
            .count(),
        3
    );

    // Derivatives require `#extension GL_OES_standard_derivatives : enable`.
    let fs_deriv_no_ext = r#"
        precision mediump float;
        varying vec2 vUv;
        void main() {
            vec2 fw = fwidth(vUv);
            gl_FragColor = vec4(fw, 0.0, 1.0);
        }
    "#;
    assert!(
        validate_glsl_es(fs_deriv_no_ext, ShaderStage::Fragment)
            .has_error(DiagnosticCode::DerivativesExtensionRequired)
    );

    let fs_deriv_ok = r#"
        #extension GL_OES_standard_derivatives : enable
        precision mediump float;
        varying vec2 vUv;
        void main() {
            vec2 dx = dFdx(vUv);
            vec2 dy = dFdy(vUv);
            vec2 fw = fwidth(vUv);
            gl_FragColor = vec4(dx + dy + fw, 0.0, 1.0);
        }
    "#;
    let r_ok = validate_glsl_es(fs_deriv_ok, ShaderStage::Fragment);
    assert!(r_ok.is_ok(), "unexpected errors: {}", r_ok.info_log());
    assert!(r_ok.uses_derivatives);
}

#[test]
fn glsl_validate_strict_type_checking_and_program_link_verification() {
    // No implicit int -> float conversion in GLSL ES 1.00.
    let fs_implicit = r#"
        precision mediump float;
        void main() {
            float x = 1;
            gl_FragColor = vec4(x);
        }
    "#;
    assert!(
        validate_glsl_es(fs_implicit, ShaderStage::Fragment)
            .has_error(DiagnosticCode::TypeMismatch)
    );

    // Link error 1: Varying type mismatch (`vec2` in VS vs `vec3` in FS).
    let vs1 = r#"
        attribute vec3 aPos;
        varying mediump vec2 vData;
        void main() {
            vData = aPos.xy;
            gl_Position = vec4(aPos, 1.0);
        }
    "#;
    let fs1 = r#"
        precision mediump float;
        varying vec3 vData;
        void main() {
            gl_FragColor = vec4(vData, 1.0);
        }
    "#;
    let link1 = validate_program_link(vs1, fs1, GlslLimits::default());
    assert!(!link1.is_ok());
    assert!(link1.has_error(DiagnosticCode::LinkVaryingTypeMismatch));

    // Link error 2: Varying precision mismatch (`highp` in VS vs `mediump` in FS).
    let vs2 = r#"
        attribute vec3 aPos;
        varying vec2 vUv;
        void main() {
            vUv = aPos.xy;
            gl_Position = vec4(aPos, 1.0);
        }
    "#;
    let fs2 = r#"
        precision mediump float;
        varying vec2 vUv;
        void main() {
            gl_FragColor = vec4(vUv, 0.0, 1.0);
        }
    "#;
    let link2 = validate_program_link(vs2, fs2, GlslLimits::default());
    assert!(!link2.is_ok());
    assert!(link2.has_error(DiagnosticCode::LinkVaryingPrecisionMismatch));

    // Link error 3: Fragment varying not declared in vertex shader.
    let vs3 = r#"
        attribute vec3 aPos;
        void main() { gl_Position = vec4(aPos, 1.0); }
    "#;
    let fs3 = r#"
        precision mediump float;
        varying vec2 vMissing;
        void main() { gl_FragColor = vec4(vMissing, 0.0, 1.0); }
    "#;
    let link3 = validate_program_link(vs3, fs3, GlslLimits::default());
    assert!(link3.has_error(DiagnosticCode::LinkVaryingNotDeclaredInVertex));

    // Link error 4: Shared uniform type mismatch across stages.
    let vs4 = r#"
        uniform mediump float uScale;
        void main() { gl_Position = vec4(uScale); }
    "#;
    let fs4 = r#"
        precision mediump float;
        uniform vec2 uScale;
        void main() { gl_FragColor = vec4(uScale, 0.0, 1.0); }
    "#;
    let link4 = validate_program_link(vs4, fs4, GlslLimits::default());
    assert!(link4.has_error(DiagnosticCode::LinkUniformTypeMismatch));

    // Link error 5: Exceeding MAX_VARYING_VECTORS.
    let vs5 = r#"
        varying mediump mat4 vM1;
        varying mediump mat4 vM2;
        varying mediump vec4 vExtra;
        void main() { gl_Position = vec4(0.0); }
    "#;
    let fs5 = r#"
        precision mediump float;
        varying mat4 vM1;
        varying mat4 vM2;
        varying vec4 vExtra;
        void main() { gl_FragColor = vExtra; }
    "#;
    let link5 = validate_program_link(vs5, fs5, GlslLimits::default());
    assert!(link5.has_error(DiagnosticCode::LinkResourceLimitExceeded));

    // Valid cubemap shader pair links cleanly!
    let vs_cube = r#"
        attribute vec3 aPos;
        uniform mat4 uViewProj;
        varying mediump vec3 vDir;
        void main() {
            vDir = aPos;
            gl_Position = uViewProj * vec4(aPos, 1.0);
        }
    "#;
    let fs_cube = r#"
        precision mediump float;
        uniform samplerCube uEnv;
        varying vec3 vDir;
        void main() {
            gl_FragColor = textureCube(uEnv, normalize(vDir));
        }
    "#;
    let link_ok = validate_program_link(vs_cube, fs_cube, GlslLimits::default());
    assert!(link_ok.is_ok(), "unexpected errors: {:?}", link_ok.link_diagnostics);
}
