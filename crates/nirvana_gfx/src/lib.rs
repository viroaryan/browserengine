#![forbid(unsafe_code)]

pub mod avif_decode;
pub mod background;
pub mod border;
pub mod builder;
pub mod canvas;
pub mod canvas2d;
pub mod codec;
pub mod damage;
pub mod dark_mode;
pub mod display_list;
pub mod effects;
pub mod filters;
pub mod gradient;
pub mod hit;
pub mod image;
pub mod layer;
pub mod native_controls;
pub mod paint_controls_svg;
pub mod retained_dl;
pub mod safe_image_decode;
pub mod shadow;
mod sticky;
pub use sticky::element_sticky_boxes;
pub mod svg;
pub mod svg_filter;
pub mod tile_compositor;
pub mod transform_geometry;

pub use builder::{
    build_display_list, build_display_list_full, build_display_list_full_with_viewport, build_display_list_with_images,
    FormState,
    InputBuffer,
};
pub use canvas::Canvas;
pub use display_list::{DisplayCommand, DisplayList};
pub use image::{decode_image, DecodedImage, ImageError, ImageMap};
pub use tile_compositor::{
    AnimatedPropertyKind, AnimatedValue, AnimationTrack, BackdropBlurCache, BackdropBlurKey,
    BackdropBlurStats, CompositeReport, CompositorAnimator, CompositorFilterOp,
    CompositorFrameSummary, ContentEpoch, DamageTracker, DownsampledBlurSurface, EasingFunction,
    EvaluatedLayerStyle, FillMode, FilterList, FrameDeadline, FramePacer, FrameTimingSample,
    FrameUploadPlan, JankReport, Keyframe, LayerId, LayerMemoryUsage, Mat4, PlaybackDirection,
    RefreshRate, StepPosition, TileBuffer, TileCache, TileCacheError, TileCacheStats,
    TileCompositorPipeline, TileCoord, TileEntry, TileGrid, TilePayload, TileRange, TileRect,
    TileState, TileUploadRequest, TileUploadScheduler, TransformList, TransformOp,
    UploadBudgetConfig, UploadPriority, UploadSchedulerStats, ViewportSpec,
    apply_compositor_filters_rgba, TILE_BYTE_SIZE, TILE_PIXEL_COUNT, TILE_SIZE,
};
pub use retained_dl::{
    Affine2D, BfCacheBlockingReason, BfCacheConfig, BfCacheEligibility, BfCacheEntry,
    BfCachePageSignals, BfCacheRestoreResult, BfCacheStore, BfCacheStoreOutcome,
    BfCacheStoreStats, BlendMode, BoxId, BoxPaintFragment, BoxPaintProperties, CancelReason,
    ColorRgba, ConnectionType, CornerRadii, DecodeScaleError, DecodedCacheKey, DecodedImageCache,
    DecodedImageCacheStats, DecodedImageEntry, DirtyFragmentTracker, DirtyReason, DisplayListDiff,
    DisplaySizeDecoder, DisplaySizeRequest, EdgeInsets, FetchPriority, FragmentVersion,
    FrameCoordinatorSummary, IdleCallbackScheduler, IdleDeadline, IdleExecutionRecord,
    IdlePriority, IdleSchedulerStats, IdleSliceReport, IdleTaskHandle, IdleTaskOptions,
    IdleTaskOutcome, ImageHash, ImageLoadingMode, LazyImageEntry, LazyImageScheduler,
    LazyImageState, LazyLoadAction, LazyLoadConfig, LazySchedulerStats, MemorySavingsReport,
    PaintCommand, PaintEpoch, PropertyPatchKind, RectF, RetainedDisplayList,
    RetainedDisplayListSnapshot, RetainedDisplayListStats, RetainedDlError,
    RetainedFrameCoordinator, ScaleFilter, ScrollVelocity, DEFAULT_BFCACHE_MAX_BYTES,
    DEFAULT_BFCACHE_MAX_ENTRIES, DEFAULT_BFCACHE_TTL_MS, DEFAULT_DECODED_BUDGET,
    DEFAULT_FRAME_BUDGET_MS, DEFAULT_MIN_RUNNABLE_SLACK_MS, MAX_IDLE_SLICE_MS,
    MAX_TARGET_DIMENSION, MIN_DECODED_BUDGET,
};
pub use paint_controls_svg::{
    AccentColor, AlphaMask, AspectAlign, BandingMetrics, CaretSpec, CheckboxValue, CircleRadius,
    CircleSpec, ClipPathParseError, ClipPathRasterizer, ClipPathShape, ConicGradientSpec,
    ControlKind, ControlPaintMetrics, ControlState, ControlTheme, ControlThemePalette, CssLength,
    DitherMode, DitheredGradientPainter, EllipseSpec, FillRule, FlattenedContour, FocusRingSpec,
    FocusRingStyle, ForeignHtmlBlock, GradientColorRamp, GradientInterpolation, GradientPaintStats,
    GradientSpec, GradientSpread, GradientStop, GradientStopSummary, InsetSpec,
    LinearGradientSpec, LinearRgba, MeterRegion, MeterSpec, NativeControlPainter, OklabColor,
    OklchColor, PaintSurface, PathClipSpec, Point2D, PolygonSpec, Position2D, PreserveAspectRatio,
    ProgressSpec, RadialGradientSpec, Radii2D, RangeOrientation, RangeSpec, RangeTickMark, Rect2D,
    ResolvedSvgStyle, ResolvedUseNode, Rgba8, SelectSpec, SelectionHandleKind, SelectionHandleSpec,
    SelectionRangeSpec, SvgEmbeddedPainter, SvgForeignObjectBox, SvgForeignObjectContent, SvgNode,
    SvgNodeKind, SvgPaint, SvgPaintReport, SvgPathCommand, SvgStyleProps, SvgSymbolRegistry,
    SvgUseError, SvgUseResolutionReport, SvgUseResolver, SvgViewBox, Transform2D,
    dither_threshold, flatten_svg_path, linear_to_srgb_f32, linear_to_srgb_u8,
    normalize_css_gradient_stops, parse_svg_path_data, srgb_f32_to_linear, srgb_u8_to_linear,
};
pub use safe_image_decode::{
    AnimationBudgetDecision, AnimationCapReason, ColorSpaceHint, CorruptRecoveryAction,
    CorruptRecoveryReport, DecodeRejectionReason, DecodedAssetRecord, DecodedAssetRegistry,
    DomPlaceholderSwatch, DownscaleColorMode, DownscaleKernelKind, EvictedAssetSummary,
    EvictionBatchReport, ExifOrientation, FormatCountHistogram, HeaderSniffError,
    IcoDirectoryEntry, IcoSelectionReason, IcoSelectionResult, ImageContainerFormat,
    ImageDecodeStatsReport, ImageMemoryBudgetConfig, ImagePriority, IsoBmffBoxHeader,
    JpegScanMode, MemoryPressureLevel, PlaceholderSource, PngColorType, RgbaDownscaleKernel,
    SafeAnimatedFrame, SafeAnimatedImageResult, SafeDecodeError, SafeDecodeOptions,
    SafeDecodedStaticResult, SniffOptions, SniffWarning, SniffedImageHeader, TabBudgetState,
    TabImageMemoryGovernor, TargetDecodePlan, TargetDisplaySpec, ABSOLUTE_MAX_DECODE_PIXELS,
    ABSOLUTE_MAX_IMAGE_DIMENSION_PX, DEFAULT_DESKTOP_BUDGET_BYTES,
    DEFAULT_LOW_RAM_MOBILE_BUDGET_BYTES, DEFAULT_MAX_ANIMATED_TOTAL_BYTES,
    DEFAULT_MAX_DECODED_DIMENSION_PX, DEFAULT_MAX_SINGLE_IMAGE_BYTES,
    DEFAULT_MIN_ANIM_FRAME_DELAY_MS, DEFAULT_MOBILE_GLOBAL_BUDGET_BYTES,
    DEFAULT_SNIFF_SCAN_BYTES, DEFAULT_TAB_HARD_CAP_BYTES, DEFAULT_TAB_SOFT_CAP_BYTES,
    apply_exif_orientation_rgba8, build_corrupt_fallback_image, recover_corrupt_image_bytes,
    safe_decode_bounded, safe_decode_with_animation_bounded, safe_decode_with_animation_shared,
    safe_prepare_animated_frames, select_best_ico_entry, sniff_image_header,
    sniff_image_header_with_options,
};
