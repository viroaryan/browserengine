#![forbid(unsafe_code)]

pub mod avif_decode;
pub mod background;
pub mod border;
pub mod builder;
pub mod canvas;
pub mod canvas2d;
pub mod codec;
pub mod dark_mode;
pub mod display_list;
pub mod effects;
pub mod filters;
pub mod gradient;
pub mod hit;
pub mod image;
pub mod layer;
pub mod path2d_conic;
pub mod retained_dl;
pub mod shadow;
mod sticky;
pub mod svg;
pub mod tile_compositor;
pub mod webp_anim;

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
