//! Brutal integration & stress tests for `nirvana_gpu::webgpu_device`.

use nirvana_gpu::webgpu_device::*;
use std::sync::Arc;

fn make_default_device() -> GpuDevice {
    let mut adapter = GpuAdapter::default_software();
    adapter
        .request_device(&DeviceDescriptor {
            label: Some("test-device".into()),
            required_features: GpuFeatureSet::default_software_features(),
            required_limits: GpuLimits::default_spec_limits(),
            default_queue_label: Some("default-queue".into()),
        })
        .expect("default software device creation must succeed")
}

// ----------------------------------------------------------------------------
// 1. Adapter, Device, Limits & Features
// ----------------------------------------------------------------------------

#[test]
fn test_adapter_feature_and_limit_enforcement() {
    let mut instance = GpuInstance::new();
    let mut adapter = instance.request_adapter(&RequestAdapterOptions {
        power_preference: Some(PowerPreference::LowPower),
        force_fallback_adapter: true,
    });
    assert!(adapter.is_fallback_adapter());

    // Requesting unsupported feature fails and does NOT consume the adapter.
    let bad_feat = DeviceDescriptor {
        required_features: GpuFeatureSet::from_features([GpuFeatureName::Subgroups]),
        ..DeviceDescriptor::default()
    };
    assert!(adapter.request_device(&bad_feat).is_err());

    // Requesting limit exceeding fallback adapter fails.
    let mut bad_limits = GpuLimits::default_spec_limits();
    bad_limits.max_buffer_size = adapter.limits().max_buffer_size + 1;
    let bad_limit_desc = DeviceDescriptor {
        required_limits: bad_limits,
        ..DeviceDescriptor::default()
    };
    assert!(adapter.request_device(&bad_limit_desc).is_err());

    // Requesting non-power-of-two alignment fails.
    let mut bad_align = GpuLimits::default_spec_limits();
    bad_align.min_uniform_buffer_offset_alignment = 192;
    assert!(
        adapter
            .request_device(&DeviceDescriptor {
                required_limits: bad_align,
                ..DeviceDescriptor::default()
            })
            .is_err()
    );

    // Valid request succeeds and consumes the adapter.
    let device = adapter
        .request_device(&DeviceDescriptor::default())
        .expect("valid request_device");
    assert!(!device.is_destroyed());

    // Second request on same adapter must fail.
    assert!(adapter.request_device(&DeviceDescriptor::default()).is_err());
}

#[test]
fn test_device_limit_enforcement_on_resources() {
    let mut limits = GpuLimits::default_spec_limits();
    limits.max_buffer_size = 1024;
    limits.max_texture_dimension_2d = 64;
    limits.max_bind_groups = 2;
    limits.max_compute_workgroups_per_dimension = 16;

    let mut adapter = GpuAdapter::with_capabilities(limits.clone(), GpuFeatureSet::empty());
    let mut device = adapter
        .request_device(&DeviceDescriptor {
            required_limits: limits,
            ..DeviceDescriptor::default()
        })
        .unwrap();

    // Exceed max_buffer_size
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 1028,
                usage: BufferUsage::STORAGE,
                mapped_at_creation: false,
            })
            .is_err()
    );

    // Exceed max_texture_dimension_2d
    assert!(
        device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::d2(65, 32),
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsage::TEXTURE_BINDING,
                view_formats: vec![],
            })
            .is_err()
    );

    // Exceed max_bind_groups in pipeline layout
    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![],
        })
        .unwrap();
    assert!(
        device
            .create_pipeline_layout(&PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: vec![bgl, bgl, bgl],
            })
            .is_err()
    );

    // Exceed max_compute_workgroups_per_dimension
    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_compute_pass(&mut device, ComputePassDescriptor::default())
            .unwrap();
        assert!(pass.dispatch_workgroups(&mut device, 17, 1, 1).is_err());
        let _ = pass.end(&mut device);
    }
    assert!(enc.finish(&mut device).is_err());
}

// ----------------------------------------------------------------------------
// 2. W3C Error Scope Stack Semantics
// ----------------------------------------------------------------------------

#[test]
fn test_error_scope_nested_filtering_and_first_error_capture() {
    let mut device = make_default_device();

    // Popping empty stack returns Validation error.
    assert!(device.pop_error_scope().is_err());

    // Push outer Validation, inner OutOfMemory.
    device.push_error_scope(GpuErrorFilter::Validation);
    device.push_error_scope(GpuErrorFilter::OutOfMemory);
    assert_eq!(device.error_scope_depth(), 2);

    // Trigger two validation errors: they must bypass the inner OutOfMemory scope
    // and only the FIRST must be retained by the outer Validation scope.
    let _ = device.create_buffer(&BufferDescriptor {
        label: Some("bad1".into()),
        size: 16,
        usage: BufferUsage::NONE,
        mapped_at_creation: false,
    });
    let _ = device.create_buffer(&BufferDescriptor {
        label: Some("bad2".into()),
        size: 16,
        usage: BufferUsage::MAP_READ.union(BufferUsage::STORAGE),
        mapped_at_creation: false,
    });

    // Inner OOM scope captured nothing.
    let oom_err = device.pop_error_scope().unwrap();
    assert!(oom_err.is_none());

    // Outer Validation scope captured the FIRST validation error ("empty").
    let val_err = device.pop_error_scope().unwrap().expect("captured validation error");
    assert_eq!(val_err.filter(), GpuErrorFilter::Validation);
    assert!(val_err.message().contains("empty"));

    // Uncaptured error when no scope is active.
    device.record_error(GpuError::internal("synthetic internal fault"));
    assert_eq!(device.uncaptured_errors().len(), 1);
    let drained = device.take_uncaptured_errors();
    assert_eq!(drained[0].filter(), GpuErrorFilter::Internal);
    assert!(device.uncaptured_errors().is_empty());
}

// ----------------------------------------------------------------------------
// 3. Buffer Usage & Mapping State Machine Traps
// ----------------------------------------------------------------------------

#[test]
fn test_buffer_usage_compatibility_traps() {
    let mut device = make_default_device();

    // MAP_READ with COPY_SRC is illegal (only COPY_DST allowed).
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsage::MAP_READ.union(BufferUsage::COPY_SRC),
                mapped_at_creation: false,
            })
            .is_err()
    );

    // MAP_WRITE with COPY_DST is illegal (only COPY_SRC allowed).
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsage::MAP_WRITE.union(BufferUsage::COPY_DST),
                mapped_at_creation: false,
            })
            .is_err()
    );

    // MAP_READ + MAP_WRITE together is illegal.
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsage::MAP_READ.union(BufferUsage::MAP_WRITE),
                mapped_at_creation: false,
            })
            .is_err()
    );

    // mapped_at_creation with non-4-byte-aligned size is illegal.
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 6,
                usage: BufferUsage::COPY_SRC,
                mapped_at_creation: true,
            })
            .is_err()
    );

    // Valid MAP_READ | COPY_DST and MAP_WRITE | COPY_SRC succeed.
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsage::MAP_READ.union(BufferUsage::COPY_DST),
                mapped_at_creation: false,
            })
            .is_ok()
    );
    assert!(
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsage::MAP_WRITE.union(BufferUsage::COPY_SRC),
                mapped_at_creation: false,
            })
            .is_ok()
    );
}

#[test]
fn test_buffer_mapping_state_machine_and_overlap_traps() {
    let mut device = make_default_device();

    // Create mapped_at_creation buffer without MAP_WRITE; writable until unmap().
    let buf_id = device
        .create_buffer(&BufferDescriptor {
            label: Some("staging".into()),
            size: 64,
            usage: BufferUsage::MAP_READ.union(BufferUsage::COPY_DST),
            mapped_at_creation: true,
        })
        .unwrap();

    {
        let buf = device.buffer_mut(buf_id).unwrap();
        assert_eq!(buf.map_state(), BufferMapState::Mapped);

        // Misaligned offset (not multiple of 8) rejected.
        assert!(buf.get_mapped_range_mut(4, Some(8)).is_err());
        // Misaligned size (not multiple of 4) rejected.
        assert!(buf.get_mapped_range_mut(0, Some(6)).is_err());

        // Write first 32 bytes.
        let r0 = buf.get_mapped_range_mut(0, Some(32)).unwrap();
        r0[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());

        // Overlapping subrange [16, 48) must be rejected!
        assert!(buf.get_mapped_range_mut(16, Some(32)).is_err());

        // Disjoint subrange [32, 64) succeeds.
        let r1 = buf.get_mapped_range_mut(32, Some(32)).unwrap();
        r1[0..4].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());

        // Cannot map_async while already Mapped.
        assert!(buf.map_async(MapMode::Read, 0, None).is_err());

        buf.unmap().unwrap();
        assert_eq!(buf.map_state(), BufferMapState::Unmapped);

        // Cannot get_mapped_range while Unmapped.
        assert!(buf.get_mapped_range(0, None).is_err());

        // MapMode::Write rejected because usage only has MAP_READ.
        assert!(buf.map_async(MapMode::Write, 0, None).is_err());

        // Async Read map: Unmapped -> Pending -> Mapped.
        buf.map_async(MapMode::Read, 0, Some(64)).unwrap();
        assert_eq!(buf.map_state(), BufferMapState::Pending);
        // Cannot get_mapped_range while Pending.
        assert!(buf.get_mapped_range(0, None).is_err());
        buf.complete_pending_map().unwrap();
        assert_eq!(buf.map_state(), BufferMapState::Mapped);

        // Mutable range rejected on read-only map.
        assert!(buf.get_mapped_range_mut(0, Some(32)).is_err());

        let slice = buf.get_mapped_range(0, Some(64)).unwrap();
        assert_eq!(
            u32::from_le_bytes(slice[0..4].try_into().unwrap()),
            0xDEAD_BEEF
        );
        assert_eq!(
            u32::from_le_bytes(slice[32..36].try_into().unwrap()),
            0xCAFE_BABE
        );
        buf.unmap().unwrap();
    }
}

// ----------------------------------------------------------------------------
// 4. Texture, Mip-Chain, Views, Samplers & Copy Alignment
// ----------------------------------------------------------------------------

#[test]
fn test_mip_level_calculator_and_texture_view_validation() {
    assert_eq!(
        MipLevelCalculator::max_mip_level_count(TextureDimension::D2, Extent3d::d2(256, 128)),
        9
    );
    assert_eq!(
        MipLevelCalculator::mip_extent(TextureDimension::D2, Extent3d::d3(64, 32, 6), 2),
        Extent3d::d3(16, 8, 6)
    );
    assert_eq!(
        MipLevelCalculator::mip_extent(TextureDimension::D3, Extent3d::d3(16, 16, 16), 3),
        Extent3d::d3(2, 2, 2)
    );

    let layout = MipLevelCalculator::subresource_byte_layout(
        TextureFormat::Rgba8Unorm,
        TextureDimension::D2,
        Extent3d::d2(10, 10),
        0,
    );
    assert_eq!(layout.tight_bytes_per_row, 40);
    assert_eq!(layout.aligned_bytes_per_row, 256);

    let mut device = make_default_device();

    // Cube texture with 6 square layers.
    let cube_tex = device
        .create_texture(&TextureDescriptor {
            label: Some("skybox".into()),
            size: Extent3d::d3(16, 16, 6),
            mip_level_count: 5,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::TEXTURE_BINDING.union(TextureUsage::COPY_DST),
            view_formats: vec![TextureFormat::Rgba8UnormSrgb],
        })
        .unwrap();

    // Valid Cube view with sRGB view format.
    let cube_view = device
        .create_texture_view(
            cube_tex,
            &TextureViewDescriptor {
                dimension: Some(TextureViewDimension::Cube),
                format: Some(TextureFormat::Rgba8UnormSrgb),
                ..TextureViewDescriptor::default()
            },
        )
        .unwrap();
    assert_eq!(
        device.texture_view(cube_view).unwrap().dimension(),
        TextureViewDimension::Cube
    );

    // Invalid: Cube view with only 5 layers.
    assert!(
        device
            .create_texture_view(
                cube_tex,
                &TextureViewDescriptor {
                    dimension: Some(TextureViewDimension::Cube),
                    array_layer_count: Some(5),
                    ..TextureViewDescriptor::default()
                },
            )
            .is_err()
    );

    // Invalid: undeclared view format.
    assert!(
        device
            .create_texture_view(
                cube_tex,
                &TextureViewDescriptor {
                    format: Some(TextureFormat::Bgra8Unorm),
                    ..TextureViewDescriptor::default()
                },
            )
            .is_err()
    );
}

#[test]
fn test_sampler_anisotropy_and_address_mode_sampling() {
    let mut device = make_default_device();

    // max_anisotropy > 1 requires all filters Linear.
    assert!(
        device
            .create_sampler(&SamplerDescriptor {
                mag_filter: FilterMode::Nearest,
                min_filter: FilterMode::Linear,
                mipmap_filter: MipmapFilterMode::Linear,
                max_anisotropy: 4,
                ..SamplerDescriptor::default()
            })
            .is_err()
    );

    // Valid anisotropic linear sampler.
    let samp_id = device
        .create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            address_mode_v: AddressMode::MirrorRepeat,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Linear,
            max_anisotropy: 8,
            ..SamplerDescriptor::default()
        })
        .unwrap();

    let tex_id = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(2, 2),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::TEXTURE_BINDING.union(TextureUsage::COPY_DST),
            view_formats: vec![],
        })
        .unwrap();
    {
        let tex = device.texture_mut(tex_id).unwrap();
        tex.write_texel_rgba(0, 0, 0, 0, [1.0, 0.0, 0.0, 1.0]);
        tex.write_texel_rgba(0, 1, 0, 0, [0.0, 1.0, 0.0, 1.0]);
        tex.write_texel_rgba(0, 0, 1, 0, [0.0, 0.0, 1.0, 1.0]);
        tex.write_texel_rgba(0, 1, 1, 0, [1.0, 1.0, 1.0, 1.0]);
    }
    let tex = device.texture(tex_id).unwrap();
    let samp = device.sampler(samp_id).unwrap();
    let center = samp.sample_2d(tex, 0.5, 0.5, 0, 0.0);
    // Average of (1,0,0), (0,1,0), (0,0,1), (1,1,1) = (0.5, 0.5, 0.5, 1.0).
    assert!((center[0] - 0.5).abs() < 0.02);
    assert!((center[1] - 0.5).abs() < 0.02);
    assert!((center[2] - 0.5).abs() < 0.02);
}

#[test]
fn test_buffer_texture_copy_alignment_and_roundtrip() {
    let mut device = make_default_device();
    let queue = device.queue();

    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("copy-tex".into()),
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::COPY_DST.union(TextureUsage::COPY_SRC),
            view_formats: vec![],
        })
        .unwrap();

    // 4 rows * 256-byte aligned stride = 1024 bytes.
    let src_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("upload".into()),
            size: 1024,
            usage: BufferUsage::COPY_SRC.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    let dst_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("readback".into()),
            size: 1024,
            usage: BufferUsage::COPY_DST.union(BufferUsage::MAP_READ),
            mapped_at_creation: false,
        })
        .unwrap();

    // Fill upload buffer with unique RGBA values per pixel at 256-byte row stride.
    let mut upload = vec![0u8; 1024];
    for y in 0..4usize {
        for x in 0..4usize {
            let off = y * 256 + x * 4;
            upload[off] = (x * 40 + 10) as u8;
            upload[off + 1] = (y * 50 + 20) as u8;
            upload[off + 2] = 200;
            upload[off + 3] = 255;
        }
    }
    queue.write_buffer(&mut device, src_buf, 0, &upload).unwrap();

    // Misaligned bytes_per_row (16 instead of multiple of 256) must fail!
    let mut bad_enc = device.create_command_encoder(None).unwrap();
    assert!(
        bad_enc
            .copy_buffer_to_texture(
                &mut device,
                TexelCopyBufferInfo {
                    buffer: src_buf,
                    layout: TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(16),
                        rows_per_image: Some(4),
                    },
                },
                TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: Origin3d::ZERO,
                    aspect: TextureAspect::All,
                },
                Extent3d::d2(4, 4),
            )
            .is_err()
    );

    // Valid aligned buffer -> texture -> buffer roundtrip.
    let mut enc = device.create_command_encoder(Some("roundtrip")).unwrap();
    enc.copy_buffer_to_texture(
        &mut device,
        TexelCopyBufferInfo {
            buffer: src_buf,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        Extent3d::d2(4, 4),
    )
    .unwrap();
    enc.copy_texture_to_buffer(
        &mut device,
        TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        TexelCopyBufferInfo {
            buffer: dst_buf,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        Extent3d::d2(4, 4),
    )
    .unwrap();
    let mut cb = enc.finish(&mut device).unwrap();
    let stats = queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();
    assert_eq!(stats.bytes_copied, 4 * 4 * 4 * 2);

    // Verify readback via map_sync.
    let buf = device.buffer_mut(dst_buf).unwrap();
    buf.map_sync(MapMode::Read, 0, None).unwrap();
    let mapped = buf.get_mapped_range(0, None).unwrap();
    for y in 0..4usize {
        for x in 0..4usize {
            let off = y * 256 + x * 4;
            assert_eq!(&mapped[off..off + 4], &upload[off..off + 4]);
        }
    }
    buf.unmap().unwrap();
}

// ----------------------------------------------------------------------------
// 5. Bind Group Compatibility Rejection
// ----------------------------------------------------------------------------

#[test]
fn test_bind_group_compatibility_validation() {
    let mut device = make_default_device();

    // Vertex stage cannot have read-write storage buffer.
    assert!(
        device
            .create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: None,
                entries: vec![BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStage::VERTEX,
                    ty: BindingType::Buffer(BufferBindingLayout {
                        ty: BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: 16,
                    }),
                }],
            })
            .is_err()
    );

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("strict-bgl".into()),
            entries: vec![
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStage::FRAGMENT,
                    ty: BindingType::Buffer(BufferBindingLayout {
                        ty: BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: 64,
                    }),
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStage::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::NonFiltering),
                },
                BindGroupLayoutEntry {
                    binding: 2,
                    visibility: ShaderStage::FRAGMENT,
                    ty: BindingType::Texture(TextureBindingLayout {
                        sample_type: TextureSampleType::Uint,
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    }),
                },
            ],
        })
        .unwrap();

    let small_uniform = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 32, // < min_binding_size 64
            usage: BufferUsage::UNIFORM,
            mapped_at_creation: false,
        })
        .unwrap();
    let good_uniform = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 128,
            usage: BufferUsage::UNIFORM,
            mapped_at_creation: false,
        })
        .unwrap();
    let storage_only = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 128,
            usage: BufferUsage::STORAGE,
            mapped_at_creation: false,
        })
        .unwrap();
    let linear_sampler = device
        .create_sampler(&SamplerDescriptor {
            mag_filter: FilterMode::Linear,
            ..SamplerDescriptor::default()
        })
        .unwrap();
    let nearest_sampler = device
        .create_sampler(&SamplerDescriptor::default())
        .unwrap();
    let float_tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::TEXTURE_BINDING,
            view_formats: vec![],
        })
        .unwrap();
    let float_view = device
        .create_texture_view(float_tex, &TextureViewDescriptor::default())
        .unwrap();
    let uint_tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Uint,
            usage: TextureUsage::TEXTURE_BINDING,
            view_formats: vec![],
        })
        .unwrap();
    let uint_view = device
        .create_texture_view(uint_tex, &TextureViewDescriptor::default())
        .unwrap();

    // Reject buffer smaller than min_binding_size.
    assert!(
        device
            .create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: bgl,
                entries: vec![
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: small_uniform,
                            offset: 0,
                            size: None,
                        }),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(nearest_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(uint_view),
                    },
                ],
            })
            .is_err()
    );

    // Reject STORAGE buffer bound to UNIFORM slot.
    assert!(
        device
            .create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: bgl,
                entries: vec![
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: storage_only,
                            offset: 0,
                            size: None,
                        }),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(nearest_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(uint_view),
                    },
                ],
            })
            .is_err()
    );

    // Reject filtering sampler bound to NonFiltering slot.
    assert!(
        device
            .create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: bgl,
                entries: vec![
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: good_uniform,
                            offset: 0,
                            size: None,
                        }),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(linear_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(uint_view),
                    },
                ],
            })
            .is_err()
    );

    // Reject Float texture bound to Uint slot.
    assert!(
        device
            .create_bind_group(&BindGroupDescriptor {
                label: None,
                layout: bgl,
                entries: vec![
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: good_uniform,
                            offset: 0,
                            size: None,
                        }),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(nearest_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(float_view),
                    },
                ],
            })
            .is_err()
    );

    // Valid bind group succeeds.
    assert!(
        device
            .create_bind_group(&BindGroupDescriptor {
                label: Some("valid-bg".into()),
                layout: bgl,
                entries: vec![
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::Buffer(BufferBinding {
                            buffer: good_uniform,
                            offset: 0,
                            size: Some(64),
                        }),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(nearest_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(uint_view),
                    },
                ],
            })
            .is_ok()
    );
}

// ----------------------------------------------------------------------------
// 6. Pipeline Validation
// ----------------------------------------------------------------------------

#[test]
fn test_render_pipeline_validation_rejections() {
    let mut device = make_default_device();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                Some("basic"),
                "@vertex fn vs_main() {}\n@fragment fn fs_main() {}",
            ),
        )
        .unwrap();

    // Duplicate shader_location rejected.
    assert!(
        device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: pl,
                vertex: VertexState {
                    module: shader,
                    entry_point: "vs_main".into(),
                    buffers: vec![VertexBufferLayout {
                        array_stride: 16,
                        step_mode: VertexStepMode::Vertex,
                        attributes: vec![
                            VertexAttribute {
                                format: VertexFormat::Float32x2,
                                offset: 0,
                                shader_location: 0,
                            },
                            VertexAttribute {
                                format: VertexFormat::Float32x2,
                                offset: 8,
                                shader_location: 0,
                            },
                        ],
                    }],
                },
                primitive: PrimitiveState::default(),
                depth_stencil: None,
                multisample: MultisampleState::default(),
                fragment: None,
            })
            .is_err()
    );

    // Blending on non-blendable integer format Rgba8Uint rejected.
    assert!(
        device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: pl,
                vertex: VertexState {
                    module: shader,
                    entry_point: "vs_main".into(),
                    buffers: vec![],
                },
                primitive: PrimitiveState::default(),
                depth_stencil: None,
                multisample: MultisampleState::default(),
                fragment: Some(FragmentState {
                    module: shader,
                    entry_point: "fs_main".into(),
                    targets: vec![Some(ColorTargetState {
                        format: TextureFormat::Rgba8Uint,
                        blend: Some(BlendState::ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                }),
            })
            .is_err()
    );

    // strip_index_format on non-strip topology rejected.
    assert!(
        device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: pl,
                vertex: VertexState {
                    module: shader,
                    entry_point: "vs_main".into(),
                    buffers: vec![],
                },
                primitive: PrimitiveState {
                    topology: PrimitiveTopology::TriangleList,
                    strip_index_format: Some(IndexFormat::Uint16),
                    ..PrimitiveState::default()
                },
                depth_stencil: None,
                multisample: MultisampleState::default(),
                fragment: None,
            })
            .is_err()
    );
}

// ----------------------------------------------------------------------------
// 7. Software Render Pass Execution: Clear, Scissor, Blend, Draw & Indexed Draw
// ----------------------------------------------------------------------------

#[test]
fn test_render_pass_clear_scissor_and_alpha_blend_execution() {
    let mut device = make_default_device();
    let queue = device.queue();

    let target = device
        .create_texture(&TextureDescriptor {
            label: Some("rt".into()),
            size: Extent3d::d2(16, 16),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT.union(TextureUsage::COPY_SRC),
            view_formats: vec![],
        })
        .unwrap();
    let target_view = device
        .create_texture_view(target, &TextureViewDescriptor::default())
        .unwrap();

    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();

    // Fullscreen triangle shader with semi-transparent red (1.0, 0.0, 0.0, 0.5).
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                Some("blend-shader"),
                "@vertex fn vs() {}\n@fragment fn fs() {}",
            )
            .with_vertex_kernel("vs", SoftwareVertexKernel::FullscreenTriangle)
            .with_fragment_kernel("fs", SoftwareFragmentKernel::SolidColor([1.0, 0.0, 0.0, 0.5])),
        )
        .unwrap();

    let pipeline = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("blend-pipe".into()),
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(Some("render")).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: Some("main-pass".into()),
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view: target_view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLUE),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, pipeline).unwrap();
        // Restrict draw to inner 8x8 scissor rect [4..12, 4..12).
        pass.set_scissor_rect(
            &mut device,
            ScissorRect {
                x: 4,
                y: 4,
                width: 8,
                height: 8,
            },
        )
        .unwrap();
        pass.draw(&mut device, 3, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    let stats = queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();
    assert_eq!(stats.render_passes_executed, 1);
    assert_eq!(stats.draw_calls_executed, 1);
    assert_eq!(stats.triangles_rasterized, 1);
    assert_eq!(stats.fragments_shaded, 64);

    let tex = device.texture(target).unwrap();
    // Outside scissor: untouched clear color (blue).
    let outside = tex.read_texel_rgba(0, 1, 1, 0).unwrap();
    assert!((outside[0] - 0.0).abs() < 0.01);
    assert!((outside[2] - 1.0).abs() < 0.01);

    // Inside scissor: 0.5 * red + 0.5 * blue = (0.5, 0.0, 0.5, 1.0).
    let inside = tex.read_texel_rgba(0, 8, 8, 0).unwrap();
    assert!((inside[0] - 0.5).abs() < 0.02);
    assert!((inside[1] - 0.0).abs() < 0.02);
    assert!((inside[2] - 0.5).abs() < 0.02);
}

#[test]
fn test_render_pass_indexed_draw_with_vertex_buffers_and_depth_test() {
    let mut device = make_default_device();
    let queue = device.queue();

    let color_tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let color_view = device
        .create_texture_view(color_tex, &TextureViewDescriptor::default())
        .unwrap();

    let depth_tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Depth32Float,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let depth_view = device
        .create_texture_view(depth_tex, &TextureViewDescriptor::default())
        .unwrap();

    // Two overlapping quads: near green quad at z=0.2, far red quad at z=0.8.
    // Even though far red quad is drawn SECOND, depth test Less keeps green!
    let mut vb_data = Vec::<u8>::new();
    let push_vert = |buf: &mut Vec<u8>, pos: [f32; 3], col: [f32; 4]| {
        for v in pos {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for c in col {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    };
    // Quad 0 (near, green, z = 0.2)
    push_vert(&mut vb_data, [-1.0, -1.0, 0.2], [0.0, 1.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [1.0, -1.0, 0.2], [0.0, 1.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [1.0, 1.0, 0.2], [0.0, 1.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [-1.0, 1.0, 0.2], [0.0, 1.0, 0.0, 1.0]);
    // Quad 1 (far, red, z = 0.8)
    push_vert(&mut vb_data, [-1.0, -1.0, 0.8], [1.0, 0.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [1.0, -1.0, 0.8], [1.0, 0.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [1.0, 1.0, 0.8], [1.0, 0.0, 0.0, 1.0]);
    push_vert(&mut vb_data, [-1.0, 1.0, 0.8], [1.0, 0.0, 0.0, 1.0]);

    let vb = device
        .create_buffer(&BufferDescriptor {
            label: Some("vb".into()),
            size: vb_data.len() as u64,
            usage: BufferUsage::VERTEX.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    queue.write_buffer(&mut device, vb, 0, &vb_data).unwrap();

    let indices_u16: [u16; 12] = [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
    let ib_bytes: Vec<u8> = indices_u16.iter().flat_map(|i| i.to_le_bytes()).collect();
    let ib = device
        .create_buffer(&BufferDescriptor {
            label: Some("ib".into()),
            size: ib_bytes.len() as u64,
            usage: BufferUsage::INDEX.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    queue.write_buffer(&mut device, ib, 0, &ib_bytes).unwrap();

    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                None,
                "@vertex fn vs() {}\n@fragment fn fs() {}",
            )
            .with_vertex_kernel("vs", SoftwareVertexKernel::Passthrough)
            .with_fragment_kernel("fs", SoftwareFragmentKernel::InterpolatedColor),
        )
        .unwrap();

    let pipeline = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![VertexBufferLayout {
                    array_stride: 28,
                    step_mode: VertexStepMode::Vertex,
                    attributes: vec![
                        VertexAttribute {
                            format: VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        VertexAttribute {
                            format: VertexFormat::Float32x4,
                            offset: 12,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: CompareFunction::Less,
                stencil_front: StencilFaceState::default(),
                stencil_back: StencilFaceState::default(),
                stencil_read_mask: 0xFF,
                stencil_write_mask: 0xFF,
                depth_bias: 0,
                depth_bias_slope_scale: 0.0,
                depth_bias_clamp: 0.0,
            }),
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view: color_view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                        view: depth_view,
                        depth_load_op: Some(LoadOp::Clear(1.0)),
                        depth_store_op: Some(StoreOp::Store),
                        depth_read_only: false,
                        stencil_load_op: None,
                        stencil_store_op: None,
                        stencil_read_only: true,
                    }),
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, pipeline).unwrap();
        pass.set_vertex_buffer(&mut device, 0, vb, 0, None).unwrap();
        pass.set_index_buffer(&mut device, ib, IndexFormat::Uint16, 0, None)
            .unwrap();
        pass.draw_indexed(&mut device, 12, 1, 0, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let px = device.texture(color_tex).unwrap().read_texel_rgba(0, 4, 4, 0).unwrap();
    assert!((px[0] - 0.0).abs() < 0.01);
    assert!((px[1] - 1.0).abs() < 0.01);
    assert!((px[2] - 0.0).abs() < 0.01);
}

#[test]
fn test_render_pass_textured_sampling_and_backface_culling() {
    let mut device = make_default_device();
    let queue = device.queue();

    // 2x2 source texture filled with magenta.
    let src_tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(2, 2),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::TEXTURE_BINDING.union(TextureUsage::COPY_DST),
            view_formats: vec![],
        })
        .unwrap();
    let magenta = [255u8, 0, 255, 255];
    let mut tex_bytes = Vec::new();
    for _ in 0..4 {
        tex_bytes.extend_from_slice(&magenta);
    }
    queue
        .write_texture(
            &mut device,
            TexelCopyTextureInfo {
                texture: src_tex,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &tex_bytes,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: Some(2),
            },
            Extent3d::d2(2, 2),
        )
        .unwrap();
    let src_view = device
        .create_texture_view(src_tex, &TextureViewDescriptor::default())
        .unwrap();
    let sampler = device.create_sampler(&SamplerDescriptor::default()).unwrap();

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStage::FRAGMENT,
                    ty: BindingType::Texture(TextureBindingLayout {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    }),
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStage::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                },
            ],
        })
        .unwrap();
    let bg = device
        .create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: vec![
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::TextureView(src_view),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Sampler(sampler),
                },
            ],
        })
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![bgl],
        })
        .unwrap();

    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                None,
                "@vertex fn vs() {}\n@fragment fn fs() {}",
            )
            .with_vertex_kernel("vs", SoftwareVertexKernel::FullscreenTriangle)
            .with_fragment_kernel(
                "fs",
                SoftwareFragmentKernel::SampleTexture {
                    group: 0,
                    texture_binding: 0,
                    sampler_binding: 1,
                },
            ),
        )
        .unwrap();

    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let rt_view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();

    let pipeline = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![],
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleList,
                front_face: FrontFace::Ccw,
                cull_mode: CullMode::Back,
                ..PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view: rt_view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, pipeline).unwrap();
        pass.set_bind_group(&mut device, 0, bg, &[]).unwrap();
        pass.draw(&mut device, 3, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let px = device.texture(rt).unwrap().read_texel_rgba(0, 2, 2, 0).unwrap();
    assert!((px[0] - 1.0).abs() < 0.01);
    assert!((px[1] - 0.0).abs() < 0.01);
    assert!((px[2] - 1.0).abs() < 0.01);
}

// ----------------------------------------------------------------------------
// 8. Compute Pass Workgroup Dispatch (Direct & Indirect)
// ----------------------------------------------------------------------------

#[test]
fn test_compute_pass_direct_and_indirect_dispatch_execution() {
    let mut device = make_default_device();
    let queue = device.queue();

    // 64 f32 elements input & output storage buffers.
    let n = 64usize;
    let byte_size = (n * 4) as u64;
    let src_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("in".into()),
            size: byte_size,
            usage: BufferUsage::STORAGE.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    let dst_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("out".into()),
            size: byte_size,
            usage: BufferUsage::STORAGE.union(BufferUsage::COPY_SRC),
            mapped_at_creation: false,
        })
        .unwrap();
    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("readback".into()),
            size: byte_size,
            usage: BufferUsage::COPY_DST.union(BufferUsage::MAP_READ),
            mapped_at_creation: false,
        })
        .unwrap();
    let indirect_buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("indirect".into()),
            size: 16,
            usage: BufferUsage::INDIRECT.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();

    let input_bytes: Vec<u8> = (0..n).flat_map(|i| (i as f32).to_le_bytes()).collect();
    queue.write_buffer(&mut device, src_buf, 0, &input_bytes).unwrap();
    // Indirect args: dispatch (8, 1, 1) workgroups of size (8, 1, 1) = 64 invocations.
    let indirect_bytes: Vec<u8> = [8u32, 1, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
    queue
        .write_buffer(&mut device, indirect_buf, 0, &indirect_bytes)
        .unwrap();

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStage::COMPUTE,
                    ty: BindingType::Buffer(BufferBindingLayout {
                        ty: BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: 4,
                    }),
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStage::COMPUTE,
                    ty: BindingType::Buffer(BufferBindingLayout {
                        ty: BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: 4,
                    }),
                },
            ],
        })
        .unwrap();
    let bg = device
        .create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: vec![
                BindGroupEntry {
                    binding: 0,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: src_buf,
                        offset: 0,
                        size: None,
                    }),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::Buffer(BufferBinding {
                        buffer: dst_buf,
                        offset: 0,
                        size: None,
                    }),
                },
            ],
        })
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![bgl],
        })
        .unwrap();

    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                Some("scale-add"),
                "@compute @workgroup_size(8, 1, 1)\nfn main() {}",
            )
            .with_compute_kernel(
                "main",
                SoftwareComputeKernel::ScaleAddF32 {
                    src_group: 0,
                    src_binding: 0,
                    dst_group: 0,
                    dst_binding: 1,
                    scale: 3.0,
                    bias: 10.0,
                },
            ),
        )
        .unwrap();
    let pipe = device
        .create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: pl,
            compute: ComputeState {
                module: shader,
                entry_point: "main".into(),
            },
        })
        .unwrap();

    let mut enc = device.create_command_encoder(Some("compute-enc")).unwrap();
    {
        let mut pass = enc
            .begin_compute_pass(&mut device, ComputePassDescriptor::default())
            .unwrap();
        pass.set_pipeline(&mut device, pipe).unwrap();
        pass.set_bind_group(&mut device, 0, bg, &[]).unwrap();
        pass.dispatch_workgroups_indirect(&mut device, indirect_buf, 0)
            .unwrap();
        pass.end(&mut device).unwrap();
    }
    enc.copy_buffer_to_buffer(&mut device, dst_buf, 0, readback, 0, byte_size)
        .unwrap();
    let mut cb = enc.finish(&mut device).unwrap();
    let stats = queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();
    assert_eq!(stats.compute_passes_executed, 1);
    assert_eq!(stats.workgroups_dispatched, 8);
    assert_eq!(stats.compute_invocations_executed, 64);

    let rb = device.buffer_mut(readback).unwrap();
    rb.map_sync(MapMode::Read, 0, None).unwrap();
    let data = rb.get_mapped_range(0, None).unwrap();
    for i in 0..n {
        let val = f32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap());
        assert!((val - (i as f32 * 3.0 + 10.0)).abs() < 1e-5);
    }
    rb.unmap().unwrap();
}

#[test]
fn test_compute_custom_kernel_with_dynamic_offsets() {
    let mut device = make_default_device();
    let queue = device.queue();

    // 512-byte storage buffer; bind with dynamic offset = 256.
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 512,
            usage: BufferUsage::STORAGE.union(BufferUsage::COPY_SRC),
            mapped_at_creation: false,
        })
        .unwrap();

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStage::COMPUTE,
                ty: BindingType::Buffer(BufferBindingLayout {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: true,
                    min_binding_size: 16,
                }),
            }],
        })
        .unwrap();
    let bg = device
        .create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: vec![BindGroupEntry {
                binding: 0,
                resource: BindingResource::Buffer(BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: Some(64),
                }),
            }],
        })
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![bgl],
        })
        .unwrap();

    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                None,
                "@compute @workgroup_size(4, 2, 1)\nfn fill() {}",
            )
            .with_compute_kernel(
                "fill",
                SoftwareComputeKernel::Custom(Arc::new(|inv, bindings| {
                    let idx = inv.local_invocation_index as usize;
                    bindings.write_u32(0, 0, idx, 1000 + inv.local_invocation_index);
                })),
            ),
        )
        .unwrap();
    let pipe = device
        .create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: pl,
            compute: ComputeState {
                module: shader,
                entry_point: "fill".into(),
            },
        })
        .unwrap();

    // Misaligned dynamic offset (128 instead of 256) must fail.
    let mut bad_enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = bad_enc
            .begin_compute_pass(&mut device, ComputePassDescriptor::default())
            .unwrap();
        assert!(pass.set_bind_group(&mut device, 0, bg, &[128]).is_err());
        let _ = pass.end(&mut device);
    }

    // Valid dynamic offset 256 writes into bytes [256..288).
    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_compute_pass(&mut device, ComputePassDescriptor::default())
            .unwrap();
        pass.set_pipeline(&mut device, pipe).unwrap();
        pass.set_bind_group(&mut device, 0, bg, &[256]).unwrap();
        pass.dispatch_workgroups(&mut device, 1, 1, 1).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let raw = device.buffer(buf).unwrap().raw_bytes();
    // First 256 bytes remain 0.
    assert!(raw[0..256].iter().all(|&b| b == 0));
    // Bytes [256..288) hold 1000..1008.
    for i in 0..8usize {
        let off = 256 + i * 4;
        let v = u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
        assert_eq!(v, 1000 + i as u32);
    }
}

// ----------------------------------------------------------------------------
// 9. Destroyed-Resource Use-After-Destroy & Submit Traps
// ----------------------------------------------------------------------------

#[test]
fn test_use_after_destroy_buffer_and_texture_rejected_at_submit() {
    let mut device = make_default_device();
    let queue = device.queue();

    let a = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsage::COPY_SRC.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    let b = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsage::COPY_DST,
            mapped_at_creation: false,
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    enc.copy_buffer_to_buffer(&mut device, a, 0, b, 0, 64)
        .unwrap();
    let mut cb = enc.finish(&mut device).unwrap();

    // Destroy `a` BEFORE submitting the already-recorded command buffer!
    device.destroy_buffer(a).unwrap();

    device.push_error_scope(GpuErrorFilter::Validation);
    assert!(queue.submit(&mut device, std::slice::from_mut(&mut cb)).is_err());
    let err = device.pop_error_scope().unwrap().expect("must capture validation error");
    assert!(err.message().contains("destroyed"));
}

#[test]
fn test_mapped_buffer_in_submit_rejected_and_double_submit_rejected() {
    let mut device = make_default_device();
    let queue = device.queue();

    let src = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 32,
            usage: BufferUsage::MAP_WRITE.union(BufferUsage::COPY_SRC),
            mapped_at_creation: false,
        })
        .unwrap();
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 32,
            usage: BufferUsage::COPY_DST,
            mapped_at_creation: false,
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    enc.copy_buffer_to_buffer(&mut device, src, 0, dst, 0, 32)
        .unwrap();
    let mut cb = enc.finish(&mut device).unwrap();

    // Map `src` before submit -> submit must fail!
    device
        .buffer_mut(src)
        .unwrap()
        .map_sync(MapMode::Write, 0, None)
        .unwrap();
    assert!(queue.submit(&mut device, std::slice::from_mut(&mut cb)).is_err());

    // Unmap -> first submit succeeds!
    device.buffer_mut(src).unwrap().unmap().unwrap();
    assert!(queue.submit(&mut device, std::slice::from_mut(&mut cb)).is_ok());
    assert!(cb.is_submitted());

    // Second submit of the same command buffer must fail per W3C WebGPU spec!
    assert!(queue.submit(&mut device, std::slice::from_mut(&mut cb)).is_err());
}

#[test]
fn test_device_destroy_lifecycle_and_lost_info() {
    let mut device = make_default_device();
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsage::COPY_DST,
            mapped_at_creation: false,
        })
        .unwrap();
    let tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::COPY_DST,
            view_formats: vec![],
        })
        .unwrap();

    device.destroy();
    assert!(device.is_destroyed());
    assert_eq!(
        device.lost_info().unwrap().reason,
        DeviceLostReason::Destroyed
    );
    assert!(device.buffer(buf).unwrap().is_destroyed());
    assert!(device.texture(tex).unwrap().is_destroyed());

    // Creating new resources or writing queue after destroy fails.
    assert!(device.create_command_encoder(None).is_err());
    assert!(device.queue().write_buffer(&mut device, buf, 0, &[0, 0, 0, 0]).is_err());
}

// ----------------------------------------------------------------------------
// 10. Additional Validation & Edge-Case Stress Tests
// ----------------------------------------------------------------------------

#[test]
fn test_clear_buffer_and_copy_buffer_alignment_and_execution() {
    let mut device = make_default_device();
    let queue = device.queue();

    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsage::COPY_DST.union(BufferUsage::COPY_SRC),
            mapped_at_creation: false,
        })
        .unwrap();
    queue.write_buffer(&mut device, buf, 0, &[0xFFu8; 64]).unwrap();

    // Misaligned clear_buffer offset fails.
    let mut bad = device.create_command_encoder(None).unwrap();
    assert!(bad.clear_buffer(&mut device, buf, 2, Some(8)).is_err());

    // Valid clear of middle [16..48).
    let mut enc = device.create_command_encoder(None).unwrap();
    enc.clear_buffer(&mut device, buf, 16, Some(32)).unwrap();
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let raw = device.buffer(buf).unwrap().raw_bytes();
    assert!(raw[0..16].iter().all(|&b| b == 0xFF));
    assert!(raw[16..48].iter().all(|&b| b == 0x00));
    assert!(raw[48..64].iter().all(|&b| b == 0xFF));
}

#[test]
fn test_copy_texture_to_texture_mip_chain() {
    let mut device = make_default_device();
    let queue = device.queue();

    let src = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 2,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::COPY_SRC.union(TextureUsage::COPY_DST),
            view_formats: vec![],
        })
        .unwrap();
    let dst = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 2,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::COPY_DST,
            view_formats: vec![],
        })
        .unwrap();

    // Write mip 1 (4x4) of src.
    let mip1_data = vec![42u8; 4 * 4 * 4];
    queue
        .write_texture(
            &mut device,
            TexelCopyTextureInfo {
                texture: src,
                mip_level: 1,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &mip1_data,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: Some(4),
            },
            Extent3d::d2(4, 4),
        )
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    enc.copy_texture_to_texture(
        &mut device,
        TexelCopyTextureInfo {
            texture: src,
            mip_level: 1,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        TexelCopyTextureInfo {
            texture: dst,
            mip_level: 1,
            origin: Origin3d::ZERO,
            aspect: TextureAspect::All,
        },
        Extent3d::d2(4, 4),
    )
    .unwrap();
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    assert_eq!(device.texture(dst).unwrap().mip_bytes(1).unwrap(), &mip1_data[..]);
}

#[test]
fn test_render_pass_viewport_and_scissor_validation() {
    let mut device = make_default_device();
    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(16, 16),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        // Out-of-bounds viewport fails.
        assert!(
            pass.set_viewport(
                &mut device,
                Viewport {
                    x: 8.0,
                    y: 0.0,
                    width: 12.0,
                    height: 16.0,
                    min_depth: 0.0,
                    max_depth: 1.0,
                },
            )
            .is_err()
        );
        // Inverted depth range fails.
        assert!(
            pass.set_viewport(
                &mut device,
                Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: 16.0,
                    height: 16.0,
                    min_depth: 0.8,
                    max_depth: 0.2,
                },
            )
            .is_err()
        );
        // Out-of-bounds scissor fails.
        assert!(
            pass.set_scissor_rect(
                &mut device,
                ScissorRect {
                    x: 10,
                    y: 10,
                    width: 8,
                    height: 8,
                },
            )
            .is_err()
        );
        let _ = pass.end(&mut device);
    }
    assert!(enc.finish(&mut device).is_err());
}

#[test]
fn test_render_pass_store_op_discard_clears_output() {
    let mut device = make_default_device();
    let queue = device.queue();

    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::WHITE),
                        store_op: StoreOp::Discard,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let px = device.texture(rt).unwrap().read_texel_rgba(0, 0, 0, 0).unwrap();
    assert_eq!(px, [0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn test_render_pass_color_write_mask_and_blend_constant() {
    let mut device = make_default_device();
    let queue = device.queue();

    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(None, "@vertex fn vs() {}\n@fragment fn fs() {}")
                .with_vertex_kernel("vs", SoftwareVertexKernel::FullscreenTriangle)
                .with_fragment_kernel("fs", SoftwareFragmentKernel::SolidColor([1.0, 1.0, 1.0, 1.0])),
        )
        .unwrap();

    let pipeline = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: Some(BlendState {
                        color: BlendComponent {
                            src_factor: BlendFactor::Constant,
                            dst_factor: BlendFactor::Zero,
                            operation: BlendOperation::Add,
                        },
                        alpha: BlendComponent::REPLACE,
                    }),
                    write_mask: ColorWrites::RED.union(ColorWrites::ALPHA),
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::GREEN),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, pipeline).unwrap();
        pass.set_blend_constant(&mut device, Color::new(0.5, 0.5, 0.5, 1.0))
            .unwrap();
        pass.draw(&mut device, 3, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    // Red updated to 0.5 via Constant blend factor; Green preserved at 1.0 via write_mask!
    let px = device.texture(rt).unwrap().read_texel_rgba(0, 1, 1, 0).unwrap();
    assert!((px[0] - 0.5).abs() < 0.02);
    assert!((px[1] - 1.0).abs() < 0.02);
    assert!((px[2] - 0.0).abs() < 0.02);
}

#[test]
fn test_shader_module_wgsl_validation_and_workgroup_size_limits() {
    let mut device = make_default_device();

    // Unbalanced braces in WGSL rejected.
    assert!(
        device
            .create_shader_module(&ShaderModuleDescriptor::from_wgsl(
                None,
                "@compute @workgroup_size(1) fn bad() { "
            ))
            .is_err()
    );

    // Workgroup invocations exceeding max_compute_invocations_per_workgroup (256) rejected.
    let too_big = device
        .create_shader_module(&ShaderModuleDescriptor::from_wgsl(
            None,
            "@compute @workgroup_size(16, 16, 2)\nfn huge() {}",
        ))
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    assert!(
        device
            .create_compute_pipeline(&ComputePipelineDescriptor {
                label: None,
                layout: pl,
                compute: ComputeState {
                    module: too_big,
                    entry_point: "huge".into(),
                },
            })
            .is_err()
    );
}

#[test]
fn test_stencil_test_and_replace_operation() {
    let mut device = make_default_device();
    let queue = device.queue();

    let color = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let color_view = device
        .create_texture_view(color, &TextureViewDescriptor::default())
        .unwrap();

    let ds = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Depth24PlusStencil8,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let ds_view = device
        .create_texture_view(ds, &TextureViewDescriptor::default())
        .unwrap();

    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(None, "@vertex fn vs() {}\n@fragment fn fs() {}")
                .with_vertex_kernel("vs", SoftwareVertexKernel::FullscreenTriangle)
                .with_fragment_kernel("fs", SoftwareFragmentKernel::SolidColor([1.0, 0.0, 0.0, 1.0])),
        )
        .unwrap();

    // Only passes where stencil == ref (ref = 7, cleared to 7).
    let pipe = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: Some(DepthStencilState {
                format: TextureFormat::Depth24PlusStencil8,
                depth_write_enabled: false,
                depth_compare: CompareFunction::Always,
                stencil_front: StencilFaceState {
                    compare: CompareFunction::Equal,
                    fail_op: StencilOperation::Keep,
                    depth_fail_op: StencilOperation::Keep,
                    pass_op: StencilOperation::IncrementClamp,
                },
                stencil_back: StencilFaceState::default(),
                stencil_read_mask: 0xFF,
                stencil_write_mask: 0xFF,
                depth_bias: 0,
                depth_bias_slope_scale: 0.0,
                depth_bias_clamp: 0.0,
            }),
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view: color_view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                        view: ds_view,
                        depth_load_op: Some(LoadOp::Clear(1.0)),
                        depth_store_op: Some(StoreOp::Store),
                        depth_read_only: false,
                        stencil_load_op: Some(LoadOp::Clear(7)),
                        stencil_store_op: Some(StoreOp::Store),
                        stencil_read_only: false,
                    }),
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, pipe).unwrap();
        pass.set_stencil_reference(&mut device, 7).unwrap();
        pass.draw(&mut device, 3, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    let col_px = device.texture(color).unwrap().read_texel_rgba(0, 2, 2, 0).unwrap();
    assert!((col_px[0] - 1.0).abs() < 0.01);
    let ds_px = device.texture(ds).unwrap().read_texel_rgba(0, 2, 2, 0).unwrap();
    assert_eq!(ds_px[1] as u32, 8); // incremented from 7 -> 8
}

#[test]
fn test_debug_group_mismatch_rejected() {
    let mut device = make_default_device();
    let mut enc = device.create_command_encoder(None).unwrap();
    // Popping with no push fails.
    assert!(enc.pop_debug_group(&mut device).is_err());

    let mut enc2 = device.create_command_encoder(None).unwrap();
    enc2.push_debug_group(&mut device, "unclosed").unwrap();
    // Finishing with unclosed debug group fails.
    assert!(enc2.finish(&mut device).is_err());
}

#[test]
fn test_texture_format_f16_srgb_and_rgb10a2_roundtrip() {
    let mut buf = [0u8; 16];

    TextureFormat::Rgba16Float.encode_rgba_f32([0.5, -1.25, 2.0, 1.0], &mut buf);
    let d16 = TextureFormat::Rgba16Float.decode_rgba_f32(&buf);
    assert!((d16[0] - 0.5).abs() < 0.01);
    assert!((d16[1] + 1.25).abs() < 0.01);
    assert!((d16[2] - 2.0).abs() < 0.01);

    TextureFormat::Rgba8UnormSrgb.encode_rgba_f32([0.5, 0.25, 0.75, 1.0], &mut buf);
    let dsrgb = TextureFormat::Rgba8UnormSrgb.decode_rgba_f32(&buf);
    assert!((dsrgb[0] - 0.5).abs() < 0.02);
    assert!((dsrgb[1] - 0.25).abs() < 0.02);
    assert!((dsrgb[2] - 0.75).abs() < 0.02);

    TextureFormat::Rgb10a2Unorm.encode_rgba_f32([0.25, 0.5, 0.75, 1.0], &mut buf);
    let d10 = TextureFormat::Rgb10a2Unorm.decode_rgba_f32(&buf);
    assert!((d10[0] - 0.25).abs() < 0.01);
    assert!((d10[1] - 0.5).abs() < 0.01);
    assert!((d10[2] - 0.75).abs() < 0.01);
    assert!((d10[3] - 1.0).abs() < 0.01);
}

#[test]
fn test_stress_1000_compute_workgroups_and_multi_pass_submission() {
    let mut device = make_default_device();
    let queue = device.queue();

    let count = 4096usize;
    let byte_size = (count * 4) as u64;
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("stress".into()),
            size: byte_size,
            usage: BufferUsage::STORAGE.union(BufferUsage::COPY_SRC),
            mapped_at_creation: false,
        })
        .unwrap();

    let bgl = device
        .create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: vec![BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStage::COMPUTE,
                ty: BindingType::Buffer(BufferBindingLayout {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: 4,
                }),
            }],
        })
        .unwrap();
    let bg = device
        .create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: vec![BindGroupEntry {
                binding: 0,
                resource: BindingResource::Buffer(BufferBinding {
                    buffer: buf,
                    offset: 0,
                    size: None,
                }),
            }],
        })
        .unwrap();
    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![bgl],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(
                None,
                "@compute @workgroup_size(4, 1, 1)\nfn fill_linear() {}",
            )
            .with_compute_kernel(
                "fill_linear",
                SoftwareComputeKernel::FillLinearU32 {
                    group: 0,
                    binding: 0,
                    scale: 7,
                    bias: 3,
                },
            ),
        )
        .unwrap();
    let pipe = device
        .create_compute_pipeline(&ComputePipelineDescriptor {
            label: None,
            layout: pl,
            compute: ComputeState {
                module: shader,
                entry_point: "fill_linear".into(),
            },
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_compute_pass(&mut device, ComputePassDescriptor::default())
            .unwrap();
        pass.set_pipeline(&mut device, pipe).unwrap();
        pass.set_bind_group(&mut device, 0, bg, &[]).unwrap();
        pass.dispatch_workgroups(&mut device, 1024, 1, 1).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    let stats = queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();
    assert_eq!(stats.workgroups_dispatched, 1024);
    assert_eq!(stats.compute_invocations_executed, 4096);

    let raw = device.buffer(buf).unwrap().raw_bytes();
    for i in 0..count {
        let v = u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(v, (i as u32) * 7 + 3);
    }
}

#[test]
fn test_render_pass_point_and_line_topologies() {
    let mut device = make_default_device();
    let queue = device.queue();

    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();

    let mut vb_bytes = Vec::new();
    for pos in [[-0.75f32, 0.0], [0.75f32, 0.0]] {
        vb_bytes.extend_from_slice(&pos[0].to_le_bytes());
        vb_bytes.extend_from_slice(&pos[1].to_le_bytes());
    }
    let vb = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: vb_bytes.len() as u64,
            usage: BufferUsage::VERTEX.union(BufferUsage::COPY_DST),
            mapped_at_creation: false,
        })
        .unwrap();
    queue.write_buffer(&mut device, vb, 0, &vb_bytes).unwrap();

    let pl = device
        .create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: vec![],
        })
        .unwrap();
    let shader = device
        .create_shader_module(
            &ShaderModuleDescriptor::from_wgsl(None, "@vertex fn vs() {}\n@fragment fn fs() {}")
                .with_vertex_kernel("vs", SoftwareVertexKernel::Passthrough)
                .with_fragment_kernel("fs", SoftwareFragmentKernel::SolidColor([0.0, 1.0, 1.0, 1.0])),
        )
        .unwrap();
    let line_pipe = device
        .create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: pl,
            vertex: VertexState {
                module: shader,
                entry_point: "vs".into(),
                buffers: vec![VertexBufferLayout {
                    array_stride: 8,
                    step_mode: VertexStepMode::Vertex,
                    attributes: vec![VertexAttribute {
                        format: VertexFormat::Float32x2,
                        offset: 0,
                        shader_location: 0,
                    }],
                }],
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::LineList,
                ..PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: shader,
                entry_point: "fs".into(),
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
            }),
        })
        .unwrap();

    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.set_pipeline(&mut device, line_pipe).unwrap();
        pass.set_vertex_buffer(&mut device, 0, vb, 0, None).unwrap();
        pass.draw(&mut device, 2, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    queue.submit(&mut device, std::slice::from_mut(&mut cb)).unwrap();

    // Midpoint (4, 4) along horizontal line at y=0 (screen y=4) must be cyan.
    let mid = device.texture(rt).unwrap().read_texel_rgba(0, 4, 4, 0).unwrap();
    assert!((mid[1] - 1.0).abs() < 0.01);
    assert!((mid[2] - 1.0).abs() < 0.01);
}

#[test]
fn test_render_pass_missing_pipeline_or_index_buffer_fails_at_submit() {
    let mut device = make_default_device();
    let queue = device.queue();

    let rt = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(4, 4),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsage::RENDER_ATTACHMENT,
            view_formats: vec![],
        })
        .unwrap();
    let view = device
        .create_texture_view(rt, &TextureViewDescriptor::default())
        .unwrap();

    // Draw without setting a pipeline.
    let mut enc = device.create_command_encoder(None).unwrap();
    {
        let mut pass = enc
            .begin_render_pass(
                &mut device,
                RenderPassDescriptor {
                    label: None,
                    color_attachments: vec![Some(RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        load_op: LoadOp::Clear(Color::BLACK),
                        store_op: StoreOp::Store,
                    })],
                    depth_stencil_attachment: None,
                },
            )
            .unwrap();
        pass.draw(&mut device, 3, 1, 0, 0).unwrap();
        pass.end(&mut device).unwrap();
    }
    let mut cb = enc.finish(&mut device).unwrap();
    assert!(queue.submit(&mut device, std::slice::from_mut(&mut cb)).is_err());
}

#[test]
fn test_compressed_texture_feature_gate_and_block_alignment() {
    // Device WITHOUT TextureCompressionBc rejects BC1 texture.
    let mut no_bc_adapter =
        GpuAdapter::with_capabilities(GpuLimits::default_spec_limits(), GpuFeatureSet::empty());
    let mut no_bc_dev = no_bc_adapter
        .request_device(&DeviceDescriptor::default())
        .unwrap();
    assert!(
        no_bc_dev
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::d2(8, 8),
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Bc1RgbaUnorm,
                usage: TextureUsage::TEXTURE_BINDING,
                view_formats: vec![],
            })
            .is_err()
    );

    // Device WITH TextureCompressionBc accepts 8x8 BC1, rejects non-4x4-aligned 6x8 BC1.
    let mut dev = make_default_device();
    assert!(
        dev.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(6, 8),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Bc1RgbaUnorm,
            usage: TextureUsage::TEXTURE_BINDING,
            view_formats: vec![],
        })
        .is_err()
    );
    assert!(
        dev.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d::d2(8, 8),
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Bc1RgbaUnorm,
            usage: TextureUsage::TEXTURE_BINDING,
            view_formats: vec![],
        })
        .is_ok()
    );
}

#[test]
fn test_multisampled_texture_validation_rules() {
    let mut device = make_default_device();

    // Sample count 2 is invalid (only 1 or 4).
    assert!(
        device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::d2(8, 8),
                mip_level_count: 1,
                sample_count: 2,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsage::RENDER_ATTACHMENT,
                view_formats: vec![],
            })
            .is_err()
    );

    // Multisampled with mip_level_count > 1 is invalid.
    assert!(
        device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::d2(8, 8),
                mip_level_count: 2,
                sample_count: 4,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsage::RENDER_ATTACHMENT,
                view_formats: vec![],
            })
            .is_err()
    );

    // Valid 4x MSAA render attachment.
    assert!(
        device
            .create_texture(&TextureDescriptor {
                label: None,
                size: Extent3d::d2(8, 8),
                mip_level_count: 1,
                sample_count: 4,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsage::RENDER_ATTACHMENT,
                view_formats: vec![],
            })
            .is_ok()
    );
}
