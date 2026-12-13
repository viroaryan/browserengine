//! Integration tests for `nirvana_gpu::backdrop_blur`:
//! compiles all GLSL 4.50 shaders to genuine Vulkan SPIR-V 1.0 bytecode via `nirvana_shader::compile`,
//! validates SPIR-V magic `0x07230203` and headers, and verifies Gaussian tap folding & multi-pass planning.

use nirvana_gpu::backdrop_blur::*;

#[test]
fn compiles_all_backdrop_blur_shaders_to_valid_spirv() {
    let compiled = compile_backdrop_blur_shaders()
        .expect("all backdrop-blur GLSL 4.50 shaders must compile to SPIR-V");

    for shader in [
        &compiled.vert,
        &compiled.downscale_frag,
        &compiled.blur_frag,
        &compiled.composite_frag,
    ] {
        assert!(
            shader.words.len() >= 16,
            "{} produced unexpectedly tiny SPIR-V ({} words)",
            shader.name,
            shader.words.len()
        );
        assert_eq!(
            shader.words[0], SPIRV_MAGIC,
            "{} missing SPIR-V magic 0x07230203",
            shader.name
        );
        assert_eq!(shader.header.magic, 0x0723_0203);
        assert!(shader.header.version_major >= 1);
        assert!(shader.header.id_bound > 5);

        let bytes = shader.to_bytes();
        assert_eq!(bytes.len(), shader.byte_len());
        assert_eq!(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            0x0723_0203
        );
    }
}

#[test]
fn gaussian_kernel_bilinear_folding_preserves_unity_weight_and_halves_taps() {
    for &sigma in &[0.0f32, 0.5, 2.0, 4.0, 8.0, 14.0] {
        let k = GaussianKernel::from_sigma(sigma);
        assert!(
            (k.total_weight() - 1.0).abs() < 1e-4,
            "sigma={sigma}: kernel weights sum to {} != 1.0",
            k.total_weight()
        );
        // Bilinear folding must reduce tap count vs discrete_radius + 1 for sigma >= 2
        if k.discrete_radius >= 4 {
            assert!(
                k.taps.len() < (k.discrete_radius as usize + 1),
                "expected bilinear folding to reduce taps for sigma={sigma}"
            );
        }
        // std430 buffer is 16 bytes per tap
        let buf = k.to_std430_bytes();
        assert_eq!(buf.len(), k.taps.len() * 16);
    }
}

#[test]
fn multipass_backdrop_blur_plan_downscale_pingpong_and_roi_clamping() {
    // 1. Small blur (sigma=3px) -> 0 downscales, 3 passes (H, V, Composite)
    let small = BackdropBlurPlan::build(BackdropBlurConfig {
        viewport_width: 1920,
        viewport_height: 1080,
        roi: RegionOfInterest::new(100, 50, 400, 120),
        sigma_px: 3.0,
        corner_radius_px: 12.0,
        tint_rgba: [1.0, 1.0, 1.0, 0.15],
        saturation: 1.4,
        brightness: 1.05,
    })
    .unwrap();
    assert_eq!(small.downscale_levels, 0);
    assert_eq!(small.passes.len(), 3);
    assert!(matches!(small.passes[0].kind, BlurPassKind::BlurHorizontal(_)));
    assert!(matches!(small.passes[1].kind, BlurPassKind::BlurVertical(_)));
    assert!(matches!(small.passes[2].kind, BlurPassKind::Composite(_)));
    assert_eq!(small.passes[2].dst_target, 0);

    // 2. Large frosted-glass blur (sigma=24px) -> 2 downscales + H + V + Composite = 5 passes
    let large = BackdropBlurPlan::build(BackdropBlurConfig {
        viewport_width: 1920,
        viewport_height: 1080,
        roi: RegionOfInterest::new(0, 0, 1920, 80),
        sigma_px: 24.0,
        corner_radius_px: 0.0,
        tint_rgba: [0.1, 0.1, 0.15, 0.35],
        saturation: 1.8,
        brightness: 1.0,
    })
    .unwrap();
    assert_eq!(large.downscale_levels, 2);
    assert_eq!(large.passes.len(), 5);
    assert!(matches!(large.passes[0].kind, BlurPassKind::Downscale(_)));
    assert!(matches!(large.passes[1].kind, BlurPassKind::Downscale(_)));
    assert!(matches!(large.passes[2].kind, BlurPassKind::BlurHorizontal(_)));
    assert!(matches!(large.passes[3].kind, BlurPassKind::BlurVertical(_)));
    assert!(matches!(large.passes[4].kind, BlurPassKind::Composite(_)));

    // Expanded ROI at top edge must clamp cleanly to y=0 and height <= 1080
    assert_eq!(large.expanded_roi.x, 0);
    assert_eq!(large.expanded_roi.y, 0);
    assert_eq!(large.expanded_roi.width, 1920);
    assert_eq!(large.expanded_roi.height, 80 + 72); // 3 * 24 = 72px margin

    // Verify descriptor layout and push constant serialization sizes
    assert_eq!(large.descriptor_layout.bindings.len(), 2);
    assert_eq!(large.descriptor_layout.push_constant_bytes, 64);
    assert!(large.estimated_vram_bytes() > 0);
    if let BlurPassKind::BlurHorizontal(pc) = large.passes[2].kind {
        assert_eq!(pc.to_bytes().len(), BlurPushConstants::BYTE_SIZE);
        assert!(pc.uv_clamp[0] >= 0.0 && pc.uv_clamp[2] <= 1.0);
        assert!(pc.uv_clamp[1] >= 0.0 && pc.uv_clamp[3] <= 1.0);
    } else {
        panic!("expected BlurHorizontal pass");
    }
}
