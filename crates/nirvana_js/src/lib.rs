//! JavaScript realm sandbox for Nirvana, running on priti12 (Nirvana's own engine).
//!
//! One realm per document (see [`runtime::JsRuntime`]), origin-keyed and quota-limited
//! Web Storage, modular DOM/Web API bindings, and a cooperative per-frame script budget.
#![forbid(unsafe_code)]

pub mod budget;
pub mod console;
pub mod dom;
pub mod dom_binding;
pub mod engine;
pub mod events;
pub(crate) mod host;
pub mod idb;
pub mod module_loader;
pub mod net;
pub mod permissions;
pub mod runtime;
pub mod storage;
pub mod streams_bitmap;
pub mod subtle_crypto;
pub mod sw;
pub mod timers;
pub mod wasm;
pub mod web_observers_nav;
pub mod webapi;
pub mod webgl;
pub mod workers;
pub mod ws;

pub use budget::{BudgetAbort, ScriptBudget};
pub use console::{LogEntry, LogLevel};
pub use dom::{DomHandle, FlushKind, HitTester, LayoutFlush, LayoutSnapshot, ScrollIntent, SharedDom, TextLayout, TextLayoutRef};
pub use events::{EventRegistry, EventTargetId};
pub use permissions::{PageRequests, PermissionState, SitePermissions, WebNotification};
pub use runtime::JsRuntime;
pub use storage::{LocalStore, StorageBackend};
pub use streams_bitmap::{
    Adler32, ByteCollectorSink, ByteLengthQueuingStrategy, CanvasFillRule, CanvasLinearGradient,
    CanvasRadialGradient, CanvasStyle, ChunkCollectorSink, CloneableArrayBuffer, ColorGamut,
    ColorSchemePreference, ColorSpaceConversion, CompressionFormat, CompressionStream,
    ContrastPreference, CountQueuingStrategy, Crc32, CssSupportsEvaluator, DecompressionStream,
    DeflateDecoder, DeflateEncoder, DomMatrix, DomMatrixParseError, DomMatrixReadOnly, DomPoint,
    DomPointReadOnly, DomRect as GeometryDomRect, DomRectReadOnly, GlobalCompositeOperation,
    GradientStop, HoverCapability, ImageBitmap, ImageBitmapError, ImageBitmapOptions,
    ImageBitmapSource, ImageData, ImageOrientation, MediaEnvironment, MediaQueryChangeEvent,
    MediaQueryListId, MediaQueryListRegistry, MediaQueryListenerId, MediaType, OffscreenCanvas,
    OffscreenCanvas2DContext, PipeStats, PointerCapability, PremultiplyAlpha, QueuingStrategy,
    ReadableSource, ReadableStream, ReadableStreamDefaultReader, ReducedMotionPreference,
    ResizeQuality, RgbaColor, ScrollBehavior, ScrollContainerMetrics, ScrollIntoViewOptions,
    ScrollIntoViewSolver, ScrollLogicalPosition, ScrollStep, ScrollTargetMetrics, StreamChunk,
    StreamError, StreamPipeOptions, StreamState, StreamTransformer, StructuredCloneEngine,
    StructuredCloneError, StructuredCloneStore, StructuredNode, StructuredNodeId,
    StructuredValueGraph, Transferable, TransformStream, TypedArrayKind, WritableSink,
    WritableStream, WritableStreamDefaultWriter, create_image_bitmap,
};
pub use timers::{Timer, TimerQueue};
pub use web_observers_nav::{
    CallbackId, DecodePromiseId, DecodePromiseState, DomNodeId, DomRect, DomTreeSnapshot,
    ElementBoxMetrics, FrameObserverStepResult, HydrationBoundary, HydrationBoundaryState,
    HydrationBoundaryTracker, HydrationMarkerKind, ImageElementState, ImageId,
    ImageLifecycleEvent, ImageLoadLifecycleManager, ImageLoadingMode, IntersectionDeliveryBatch,
    IntersectionLayoutSnapshot, IntersectionObserverEngine, IntersectionObserverEntry,
    IntersectionObserverInit, MutationDeliveryBatch, MutationObserverInit,
    MutationObserverRegistry, MutationRecord, MutationRecordType, NavigateEvent, NavigateOptions,
    NavigationEntryId, NavigationError, NavigationHistoryEntry, NavigationKey, NavigationResult,
    NavigationType, ObserverId, ResizeCycleOutcome, ResizeDeliveryBatch, ResizeObserverBoxOptions,
    ResizeObserverEngine, ResizeObserverEntry, ResizeObserverLoopError, ResizeObserverSize,
    RootMargin, ScriptExecutionMode, ScriptId, ScriptKind, ScriptLifecycleEvent,
    ScriptLoadCoordinator, ScriptRegistration, ScrollRestoration, SessionHistoryAndNavApi,
    SessionNavigationEvent, StructuredValue, WebObserversAndNavHost,
};
