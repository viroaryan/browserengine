//! Core browser engine state machine for Android embedding.
//!
//! The engine is the trust boundary between parsed web content and the UI thread. Every
//! resource it keeps is capped by a [`crate::sandbox::BudgetLimits`] profile, every
//! subresource passes the [`nirvana_net::sandbox::SecurityGate`], and the JS realm is
//! rebuilt per document. Failures are contained: panics bump a per-tab counter, an
//! overrunning `render()` trips a watchdog that marks the tab crashed, and a crashed tab
//! shows an error page instead of taking the process down.

use crate::hit_test::{resolve_hit_target, HitTestResult};
use crate::sandbox::{
    count_layout_boxes, error_page_html, json_escape, prune_dom_tree, prune_layout_tree,
    BudgetLimits, ResourceBudget, SandboxProfile,
};
use nirvana_core::geometry::{Point, Rect, Size};
use nirvana_css::ast::StyleSheet;
use nirvana_css::parser::{parse_css, parse_css_for_viewport};
use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_gfx::builder::{build_display_list_full_with_viewport, FormState, InputBuffer};
use nirvana_gfx::canvas::Canvas;
use nirvana_gfx::display_list::DisplayList;
use nirvana_gfx::image::{decode_image_with_animation, AnimatedImage, ImageMap};
use nirvana_html::{ParseOptions, parse_html_with_options};
use nirvana_js::budget::ScriptBudget;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document_with_context;
use nirvana_layout::tree_builder::LayoutContext;
use nirvana_net::loader::ResourceLoader;
use nirvana_net::sandbox::{RequestKind, SandboxCounters, SecurityGate};
use nirvana_style::compute::{compute_styles_scrolled, ContainerSizes, StyleTree};
use nirvana_style::scroll_timeline::{TimelineRef, TimelineSnapshot};
use nirvana_url::Url;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The page [`NirvanaEngine::warm_up_script_environment`] lays out and paints once: the
/// common elements, sans-serif, serif and monospace text in regular, bold and italic.
const WARM_UP_PAGE: &str = "<!DOCTYPE html><html><head><meta name=viewport content='width=device-width'>\
<style>body{font-family:system-ui,sans-serif;margin:8px}h1,h2{font-weight:700}.c{display:flex;gap:4px}\
.g{display:grid;grid-template-columns:1fr 1fr}pre{font-family:monospace}</style></head><body>\
<h1>Warm up</h1><h2>Ready</h2><p>The quick brown fox <b>jumps</b> over the <i>lazy</i> dog, 0123456789.</p>\
<p style='font-family:serif'>Serif text <a href='#'>link</a> <code>code</code></p><pre>let x = 1;</pre>\
<ul><li>One</li><li>Two</li></ul><ol><li>Three</li></ol><div class=c><span>A</span><span>B</span></div>\
<div class=g><div>C</div><div>D</div></div><table><tr><th>E</th><td>F</td></tr></table>\
<form><input type=text value=G><input type=checkbox checked><button>H</button><select><option>I</option></select>\
<textarea>J</textarea></form><hr><img alt='' width=8 height=8></body></html>";

/// Upper bound on concurrent image fetch+decode threads for one page.
const IMAGE_FETCH_WORKERS: usize = 8;
const MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// High-resolution performance metrics for individual rendering lifecycle stages.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameMetrics {
    pub parse_time_ms: f32,
    pub style_time_ms: f32,
    pub layout_time_ms: f32,
    pub raster_time_ms: f32,
    /// The part of `raster_time_ms` spent building the display list (paint order, clips,
    /// text runs); the rest is rasterizing that list into pixels.
    pub display_list_time_ms: f32,
    pub total_frame_time_ms: f32,
    /// The last render reused the previous style tree because nothing it depends on changed.
    pub style_reused: bool,
    /// The last render reused the previous layout tree as well.
    pub layout_reused: bool,
}

/// The inputs of the style pass a script can ask for (see `connect_animation_host`).
#[derive(Default, Debug)]
struct StyleFlush {
    sheets: std::rc::Rc<Vec<StyleSheet>>,
    viewport: (f32, f32),
    /// The DOM version and sheets the timeline last saw styled.
    styled: Option<(u64, usize)>,
    /// Measured query container sizes, for `@container` rules.
    container_sizes: Option<std::sync::Arc<ContainerSizes>>,
    /// The scroll and view timelines measured after the last layout.
    scroll_timelines: Option<std::sync::Arc<TimelineSnapshot>>,
}

/// Everything computed styles depend on. Two renders with equal keys produce equal style trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StyleKey {
    dom_version: u64,
    sheets_gen: u64,
    font_gen: u64,
    viewport_bits: (u32, u32),
    focused: Option<NodeId>,
    /// The animation clock while CSS animations or transitions run (0 otherwise), so
    /// each frame of a running animation restyles.
    anim_time_bits: u64,
    /// Bumped when a script changes an animation (`currentTime = ...`, `pause()`).
    anim_epoch: u64,
    /// Bumped when a scroll or view timeline a scroll-driven animation follows moved.
    scroll_timeline_epoch: u64,
}

/// Everything layout depends on beyond the style tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutKey {
    style: StyleKey,
    image_dims: u64,
    max_boxes: usize,
}

/// The content-box size of every query container (`container-type` other than
/// `normal`) in a layout tree, keyed by element.
pub(crate) fn measure_query_containers(styles: &StyleTree, root: Option<&LayoutBox>) -> ContainerSizes {
    let mut out = ContainerSizes::new();
    let Some(root) = root else {
        return out;
    };
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        if let nirvana_layout::box_type::BoxType::BlockNode(id) | nirvana_layout::box_type::BoxType::InlineNode(id) =
            b.box_type
            && styles
                .get_style(id)
                .is_some_and(|cs| cs.container_type != nirvana_style::values::ContainerKind::Normal)
        {
            out.entry(id).or_insert((b.dimensions.content.width(), b.dimensions.content.height()));
        }
        stack.extend(b.children.iter());
    }
    out
}

/// Equal sets of containers whose sizes differ by less than a hundredth of a pixel.
pub(crate) fn same_container_sizes(a: &ContainerSizes, b: &ContainerSizes) -> bool {
    a.len() == b.len()
        && a.iter().all(|(id, (w, h))| {
            b.get(id).is_some_and(|(w2, h2)| (w - w2).abs() < 0.01 && (h - h2).abs() < 0.01)
        })
}

/// Order-independent fingerprint of the intrinsic image sizes handed to layout.
fn image_dims_fingerprint(dims: &HashMap<NodeId, (f32, f32)>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut acc = dims.len() as u64;
    for (id, (w, h)) in dims {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        w.to_bits().hash(&mut hasher);
        h.to_bits().hash(&mut hasher);
        acc = acc.wrapping_add(hasher.finish());
    }
    acc
}

/// One animated image's playback state. The frames are shared `Arc`s; only the index
/// and the swap deadline move.
#[derive(Debug)]
struct AnimatedState {
    frames: Vec<std::sync::Arc<nirvana_gfx::image::DecodedImage>>,
    delays_ms: Vec<u32>,
    loop_count: u16,
    idx: usize,
    next_swap: std::time::Instant,
    loops_done: u32,
    /// Set when a finite loop count ran out; the last frame stays on screen.
    finished: bool,
}

impl AnimatedState {
    /// Two keys over one animation share the same frame `Arc`s.
    fn from_parts(
        frames: &[std::sync::Arc<nirvana_gfx::image::DecodedImage>],
        delays_ms: Vec<u32>,
        loop_count: u16,
    ) -> Self {
        let first_delay = u64::from(delays_ms[0]);
        Self {
            frames: frames.to_vec(),
            delays_ms,
            loop_count,
            idx: 0,
            next_swap: std::time::Instant::now() + std::time::Duration::from_millis(first_delay),
            loops_done: 0,
            finished: false,
        }
    }
}

/// Orchestrates HTML parsing, CSS style computation, layout geometry,
/// and pixel rasterization into a 32-bit RGBA framebuffer.
/// Which box a touch scroll gesture moves. It is decided by the gesture's first movement
/// and kept until the next gesture starts, as touch browsers do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureTarget {
    Undecided,
    Page,
    Element(NodeId),
}

/// A decoded page image: its URL, its key, the still image and its frames when animated.
type DecodedImageEntry = (String, String, Arc<nirvana_gfx::image::DecodedImage>, Option<AnimatedImage>);

/// One drag of a finger across the page, as the page sees it: touch events go to the
/// element the finger went down on, pointer events to the element under it (or the one
/// that captured the pointer) until the browser takes the gesture for scrolling.
#[derive(Debug, Clone, Copy)]
struct PageDrag {
    touch_target: NodeId,
    /// The page handles the gesture (it cancelled a touch event, or `touch-action`
    /// leaves the browser no pan in this direction): the app must not scroll for it.
    page_owns: bool,
    /// Pointer events still flow (no `pointercancel` yet).
    pointer_live: bool,
    moved: bool,
}

#[derive(Debug)]
pub struct NirvanaEngine {
    width: u32,
    height: u32,
    dom: Option<DomTree>,
    stylesheets: std::rc::Rc<Vec<StyleSheet>>,
    /// The `:hover` compounds of `stylesheets` (and the user-agent sheet), for the
    /// `sheets_gen` they were collected at.
    hover_selectors: Option<(u64, std::rc::Rc<nirvana_style::hover_dependence::HoverSelectors>)>,
    /// Frames painted only in the rows their display list changed (see `nirvana_gfx::damage`).
    partial_frames: u64,
    external_stylesheets: Vec<StyleSheet>,
    /// What a script's `getAnimations()` needs to bring styles up to date first.
    style_flush: std::rc::Rc<std::cell::RefCell<StyleFlush>>,
    /// What scripts' forced style and layout passes need (see `crate::sync_layout`).
    sync_layout: std::rc::Rc<std::cell::RefCell<crate::sync_layout::SyncLayoutState>>,
    /// Scripts run in every page before its own (see `add_document_start_script`).
    document_start_scripts: Vec<String>,
    /// Query container sizes measured by the last layout (`@container`).
    container_sizes: Option<std::sync::Arc<ContainerSizes>>,
    /// Used box geometry of the last layout, for `getComputedStyle`'s resolved values.
    script_used_boxes: std::sync::Arc<crate::resolved_style::UsedBoxes>,
    external_stylesheet_sources: Vec<String>,
    /// Request URL of each external sheet, to honour `<link disabled>` on rebuilds.
    external_stylesheet_urls: Vec<String>,
    /// The URL the document's `<link>` hrefs resolve against while a navigation is being
    /// committed (before `current_url` is set), to put sheets in document order.
    sheet_base_url: Option<String>,
    /// Absolute URLs of every stylesheet link already requested, blocked or refused, so
    /// later script waves only fetch links that scripts really added.
    attempted_stylesheet_urls: std::collections::HashSet<String>,
    author_css: Option<StyleSheet>,
    author_css_source: Option<String>,
    inline_css_cache: HashMap<(u32, u32, String), StyleSheet>,
    last_media_viewport: (f32, f32),
    style_tree: Option<std::sync::Arc<StyleTree>>,
    layout_root: Option<LayoutBox>,
    /// `<video>` boxes of the current layout (node, content rect in document px), built on
    /// first use after each layout.
    video_boxes: Option<Vec<(NodeId, Rect)>>,
    /// Inputs the current `style_tree` was computed from; a render whose inputs match
    /// reuses the tree instead of restyling every element.
    style_key: Option<StyleKey>,
    /// Inputs the current `layout_root` was computed from.
    layout_key: Option<LayoutKey>,
    /// Bumped whenever `stylesheets` is replaced or cleared.
    sheets_gen: u64,
    /// Number of times `render` has run; lets callers tell whether a frame was painted.
    render_count: u64,
    /// Element under the pointer, or the one tapped last (`:hover`).
    hovered_element: Option<NodeId>,
    /// Element named by the URL fragment (`:target`).
    target_element: Option<NodeId>,
    /// A `<select>` the user tapped, waiting for the app to show its picker; then the one
    /// whose picker is open, until the pick comes back.
    pending_select_picker: Option<NodeId>,
    /// A finger dragging on the page (see [`NirvanaEngine::drag_start`]).
    drag: Option<PageDrag>,
    /// An `<input type=file>` the user tapped (or a tap's script clicked), waiting for the
    /// app's file chooser; then the one whose chooser is open, with the files received.
    pending_file_chooser: Option<NodeId>,
    /// A date, time or colour input the user tapped (or a tap's `showPicker()`), waiting
    /// for the app's picker; then the one whose picker is open, with its kind.
    pending_value_picker: Option<NodeId>,
    /// The word the keyboard is still composing (a predictive keyboard's underlined
    /// word): the field, and its start and length in characters.
    composition: Option<(NodeId, usize, usize)>,
    /// Find in page, while the find bar is searching: the words and the current match.
    find_state: Option<(String, usize)>,
    /// Back or forward: where the page was scrolled when it was left, for the next page
    /// that loads.
    scroll_restore_next: Option<(f32, f32)>,
    /// That place while the page is still growing to reach it (pictures and fonts loading),
    /// and since when.
    scroll_restore: Option<(f32, f32, std::time::Instant)>,
    /// The scroll place the scroll anchor was picked at, for the layout now on screen; a
    /// new pick is needed once the page scrolls or is laid out again.
    anchor_picked_at: Option<(f32, f32)>,
    /// The focused one-line field and how far its text is scrolled left (CSS px), so the
    /// caret stays in view while typing past the box's width.
    field_scroll: (Option<NodeId>, f32),
    open_value_picker: Option<(NodeId, &'static str)>,
    /// A slider being dragged, with its value when the drag started (for `change`).
    slider_drag: Option<(NodeId, String)>,
    /// Whether the app was last told to keep the screen on for a wake lock.
    wake_lock_on: bool,
    open_file_chooser: Option<(NodeId, Vec<std::sync::Arc<nirvana_dom::FileData>>)>,
    open_select_picker: Option<NodeId>,
    /// Shared with scripts' hit testing (`elementFromPoint`).
    display_list: Option<std::rc::Rc<DisplayList>>,
    /// Where the last navigation's fetch time went (see `PreparedNavigation::load_breakdown`).
    last_load_breakdown: String,
    /// Web fonts of this page that arrive after its first paint.
    late_web_fonts: Option<LateWebFonts>,
    cached_doc_extent: (f32, f32),
    display_list_has_overlays: bool,
    last_blit_scroll_px: Option<(i64, i64)>,
    /// The render scale (bits), canvas colour and font generation (glyph fallback reads
    /// the font list while painting) the canvas was last painted with, next to
    /// `last_blit_scroll_px`: together they say which frame of `display_list` it holds.
    canvas_paint_params: Option<(u32, nirvana_core::color::Rgba, u64)>,
    /// Frames whose display list matched the one already on the canvas, so nothing was
    /// rasterized again (see `render_frame`).
    unchanged_frames: u64,
    /// Scroll frames drawn by shifting the previous frame (see [`Self::shifted_scroll_frames`]).
    shifted_scroll_frames: u64,
    scroll_x: f32,
    scroll_y: f32,
    /// Scroll offsets of element scroll containers (`overflow: auto | scroll | hidden`).
    element_scroll: HashMap<NodeId, (f32, f32)>,
    /// Where the current touch gesture started (screen px), and what it scrolls.
    gesture_anchor: Option<(f32, f32)>,
    gesture_target: GestureTarget,
    /// Chrome-style dominant-axis gesture lock & horizontal boundary arbiter.
    axis_lock_arbiter: nirvana_layout::mobile_viewport::AxisLockGestureArbiter,
    /// Latest mobile viewport containment report (clamped boxes & inner scrollers).
    last_containment_report: Option<nirvana_layout::mobile_viewport::ContainmentReport>,
    /// Scroll events owed to the page: the viewport, and element scroll containers.
    page_scrolled: bool,
    scrolled_elements: Vec<NodeId>,
    /// Layout changed since observers last looked: `IntersectionObserver` and
    /// `ResizeObserver` targets may have moved or resized.
    observers_due: bool,
    /// The CSS viewport changed size since scripts last heard: fire `resize`.
    resize_due: bool,
    canvas: Canvas,
    canvas_bg: nirvana_core::color::Rgba,
    framebuffer_dirty: bool,
    gpu: crate::gpu_paint::GpuPainter,
    loader: ResourceLoader,
    current_url: Option<String>,
    /// A URL the page moved to in place, waiting for the app (`take_url_change`).
    url_change: Option<String>,
    page_title: Option<String>,
    /// Decoded images by URL. Shared with the page's canvas read-back (`getImageData`).
    images: std::rc::Rc<std::cell::RefCell<ImageMap>>,
    /// Multi-frame images (GIF / APNG / animated WebP) on the page, keyed as in `images`.
    /// `advance_animations` walks each one and swaps the current frame's `Arc` into
    /// `images`, so painting stays a plain lookup.
    animated: HashMap<String, AnimatedState>,
    /// CSS animations and transitions: when each started.
    css_timeline: nirvana_style::animation::Timeline,
    /// The animation clock (ms), advanced by `step_timers`.
    anim_time_ms: f64,
    /// The clock time styles were last sampled at. While animations run it moves in
    /// steps no shorter than a few times the cost of a frame, so a heavy page with an
    /// endless spinner does not spend every frame restyling.
    anim_sample_ms: f64,
    /// What the last restyle and relayout cost (ms).
    anim_frame_cost_ms: f32,
    /// Counts script changes to animations, so the next frame restyles.
    anim_epoch: u64,
    /// Scroll-driven animations: the timelines measured after the last layout, what the
    /// last style pass asked for, and a counter bumped whenever a measurement changed.
    scroll_timelines: Option<std::sync::Arc<TimelineSnapshot>>,
    scroll_timeline_requests: Vec<(nirvana_style::animation::AnimTarget, TimelineRef)>,
    scroll_timeline_epoch: u64,
    /// The page ran its scripts and `DOMContentLoaded`; the window's `load` fires after the
    /// first layout.
    window_load_pending: bool,
    /// Monotonic baseline instant for VSync / smooth-scroll coordinator timing.
    sched_origin: std::time::Instant,
    /// Adaptive VSync frame budget, touch priority, animation coalescer & scroll-blit coordinator.
    smooth_sched: crate::smooth_scroll_sched::SmoothScrollCoordinator,
    cached_discovered_images: Vec<(NodeId, String)>,
    images_cache_dirty: bool,
    /// `blob:` images were read from the page and stored (or failed) during a frame: the
    /// next tick fires their `load` / `error`, as background loads do when they arrive.
    blob_images_settled: bool,
    failed_bg_urls: HashSet<String>,
    failed_dom_image_urls: HashSet<String, nirvana_gfx::image::UrlKeyState>,
    loaded_image_nodes: HashSet<(NodeId, String)>,
    /// Image elements already told that their source failed (`error` fired).
    errored_image_nodes: HashSet<(NodeId, String)>,
    executed_scripts: HashSet<NodeId>,
    focused_element: Option<NodeId>,
    /// The focus the script DOM held when the engine last synced with it: a different
    /// value there later means script called `focus()` / `blur()`.
    script_focus_seen: Option<NodeId>,
    /// A submitted `method=post` form waiting for the app to open its URL: (url, body,
    /// when). The next navigation to that URL sends the body; it is used once.
    pending_form_post: std::cell::RefCell<Option<(String, NavPost, std::time::Instant)>>,
    input_buffers: HashMap<NodeId, InputBuffer>,
    shared_dom: Option<std::rc::Rc<std::cell::RefCell<DomTree>>>,
    js_runtime: Option<nirvana_js::JsRuntime>,
    /// Script realms of pages that were navigated away from. Tearing one down frees its
    /// whole heap (tens of milliseconds for a big page), so it happens on an idle timer
    /// tick after the new page is on screen, not while the new page is being committed.
    retired_js_runtimes: Vec<nirvana_js::JsRuntime>,
    cookie_jar: std::rc::Rc<std::cell::RefCell<nirvana_net::cookie::CookieJar>>,
    storage_backend: std::rc::Rc<std::cell::RefCell<nirvana_js::storage::StorageBackend>>,
    /// When set, `<img>` downloads and decodes run on background threads and land through
    /// `image_inbox` on later timer ticks, so a page paints (and scrolls) before its images
    /// arrive. Off by default: tests and tools get every image inside `render`.
    background_images: bool,
    image_inbox: Option<std::sync::mpsc::Receiver<ImageDelivery>>,
    image_sender: Option<std::sync::mpsc::Sender<ImageDelivery>>,
    /// Sources handed to the background loader and not yet delivered.
    images_in_flight: HashSet<String>,
    /// Bumped per document, so loaders of a page the user left stop early.
    image_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Per-tab OOM-safe image decode budget, bomb blocker, and animated frame cap governor.
    image_governor: Arc<std::sync::Mutex<nirvana_gfx::safe_image_decode::TabImageMemoryGovernor>>,
    /// Mobile video streaming recovery, ABR hysteresis, and container resilience coordinator.
    media_resilience: nirvana_media::streaming_resilience::StreamingSessionCoordinator,
    /// Per-site compatibility policy resolver and active document fix profile.
    site_policy_resolver: crate::runtime_health_guard::SitePolicyResolver,
    site_policy: crate::runtime_health_guard::AdaptiveSiteFixPolicy,
    /// Unified runtime health hub aggregating search, viewport, smoothness, and media/image safety.
    health_hub: crate::runtime_health_guard::UnifiedRuntimeHealthHub,
    /// A committed page's scripts, waiting for the next timer tick (progressive commit).
    pending_page_scripts: Option<Box<PendingPageScripts>>,
    /// When the progressive commit painted, so scripts wait until that frame was shown.
    first_paint_at: Option<std::time::Instant>,
    /// Script-inserted scripts being downloaded in the background after first paint:
    /// URL -> `None` while in flight, then `Some(Some(code))` or `Some(None)` on failure.
    script_downloads: Arc<std::sync::Mutex<HashMap<String, Option<Option<String>>>>>,
    /// Script-inserted scripts were left waiting when a time slice ran out; the next
    /// timer tick keeps running them.
    dynamic_scripts_pending: bool,
    /// IndexedDB / CacheStorage / OPFS shared by the profile's tabs (disk-backed);
    /// `None` gives every page its own in-memory store (private tabs, tests).
    storage_hub: Option<nirvana_storage::StorageHub>,
    site_permissions: std::rc::Rc<std::cell::RefCell<nirvana_js::SitePermissions>>,
    page_requests: std::rc::Rc<std::cell::RefCell<nirvana_js::PageRequests>>,
    csp_policy: Option<nirvana_net::security::CspPolicy>,
    last_metrics: FrameMetrics,
    last_http_status: u16,
    adblock: std::rc::Rc<std::cell::RefCell<nirvana_adblock::AdBlockEngine>>,
    custom_ad_rules: Vec<String>,
    sandbox_profile: SandboxProfile,
    budget: ResourceBudget,
    counters: SandboxCounters,
    panic_count: u64,
    crashed: bool,
    crash_reason: Option<String>,
    last_budget_report: Option<String>,
    pub last_nav_error: Option<String>,
    /// A file the last navigation turned out to be, for the app to download (JSON, see
    /// [`crate::document_viewer::download_offer`]); the current page stays.
    pub pending_download: Option<String>,
    /// Files the page asked to save with `<a download>` (or `a.click()` on one): the
    /// offer's JSON and, for a `blob:`/`data:` file, its bytes. Taken by the app.
    file_saves: std::collections::VecDeque<(String, Option<Vec<u8>>)>,
    /// The bytes of the script download the app took last, for it to write to a file.
    script_download_bytes: Option<Vec<u8>>,
    pub scale_factor: f32,
    /// Page zoom from the document's `<meta name="viewport">`: device CSS width divided
    /// by the layout viewport width (1.0 for `width=device-width`, about 0.42 for a page
    /// without a viewport tag laid out at 980px on a 412px screen).
    page_zoom: f32,
    /// True while the document came from `load_html` rather than a network navigation.
    content_is_app_html: bool,
    /// See [`NirvanaEngine::set_device_width_layout`].
    device_width_layout: bool,
    pub desktop_mode: bool,
    pub https_only: bool,
    pub do_not_track: bool,
    pub js_enabled: bool,
    pub force_dark_mode: bool,
    /// Real-time Chrome-aligned navigation progress tracker (`L-01`, `I-01`).
    loading_progress: crate::loading_metrics::NavigationProgressTracker,
    /// Real-time Core Web Vitals tracker (`TTFB`/`FP`/`FCP`/`LCP`/`CLS`, `L-25`).
    web_vitals: crate::loading_metrics::WebVitalsTracker,
    /// Host-only 512 KiB circular diagnostic ring buffer (`I-02`).
    diag_ring: crate::loading_metrics::DiagRingBuffer,
    /// Decoupled lock-free compositor shared state (`S-01`).
    compositor_state: std::sync::Arc<crate::compositor::CompositorSharedState>,
    /// Pinch-zoom and visual viewport controller (`S-11`).
    pinch_zoom: crate::compositor::PinchZoomController,
    /// CSS scroll anchoring tracker across late relayouts (`S-18`).
    scroll_anchor: crate::compositor::ScrollAnchorTracker,
    /// Back-Forward Cache store for instant `<1ms` back/forward navigation (`L-22`, `L-23`).
    bfcache: nirvana_gfx::retained_dl::BfCacheStore,
    /// W3C `requestIdleCallback` frame-budget scheduler (`L-24`).
    idle_scheduler: nirvana_gfx::retained_dl::IdleCallbackScheduler,
    /// Android IME composition and grapheme-safe `InputConnection` controller (`F-20`).
    ime: crate::ime_pointer::ImeController,
    /// W3C Pointer Events Level 3 multi-touch, stylus, capture & click dispatcher.
    pointer_dispatcher: crate::ime_pointer::PointerEventDispatcher,
    /// Unified Web Platform runtime bridging `nirvana_wasm`, `nirvana_webgl`, `nirvana_workers`, `nirvana_sw`, and `nirvana_storage` (`F-04..F-07`).
    web_platform: crate::web_platform_bridge::WebPlatformRuntime,
    /// Unified Media, TalkBack Accessibility & Print-to-PDF bridge (`I-09`, `I-10`, `K-02`).
    media_a11y_pdf: crate::media_a11y_bridge::MediaA11yPdfBridge,
    /// Unified DevTools, Multi-Process Tab Isolation, Downloads, Reader Mode & Find-in-Page bridge (`I-11..I-13`, `K-06`, `S-19`).
    browser_ux: crate::browser_ux_bridge::BrowserUxBridge,
    /// Unified Android Autofill, Credential Manager/WebAuthn Passkeys, Chrome Autoplay/MEI, User Activation, Fullscreen/Orientation/PiP & Tab UX hub (`F-13`, `I-03..I-08`, `I-14..I-20`, `K-01..K-05`).
    autofill_media_ux: crate::autofill_media_ux::AutofillMediaUxHub,
}

/// Thread-safe snapshot of engine network & policy configuration for lock-free off-thread navigation prefetching.
#[derive(Debug, Clone)]
pub struct NavSnapshot {
    pub loader: ResourceLoader,
    pub desktop_mode: bool,
    pub https_only: bool,
    pub js_enabled: bool,
    pub do_not_track: bool,
    pub adblock_enabled: bool,
    pub custom_ad_rules: Vec<String>,
    pub initial_cookie: Option<String>,
    /// Shared sandbox counters, so the worker can record refusals on another thread.
    pub counters: SandboxCounters,
    /// Resource caps applied to the prefetched subresources.
    pub limits: BudgetLimits,
    /// Live CSS viewport width/height for `@media` evaluation during prefetch.
    pub viewport_w: f32,
    pub viewport_h: f32,
    /// Images are loaded in the background after the first paint (the app), so the
    /// navigation itself must not wait for them.
    pub defer_images: bool,
    /// Shared per-tab image memory governor for OOM-safe wave prefetch decoding.
    pub image_governor: Arc<std::sync::Mutex<nirvana_gfx::safe_image_decode::TabImageMemoryGovernor>>,
    /// The request body when this navigation submits a `method=post` form.
    pub post: Option<NavPost>,
}

/// The body of a navigation that submits a `method=post` form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavPost {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Kind of `<script>` element discovered in the DOM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptKind {
    Classic,
    Module,
    ImportMap,
}

/// One `<script>` element discovered in document order.
#[derive(Debug, Clone)]
pub struct DiscoveredScript {
    pub node_id: NodeId,
    pub kind: ScriptKind,
    pub src: Option<String>,
    pub code: Option<String>,
    pub nonce: Option<String>,
}

/// Completed off-thread document download, decoded subresources, stylesheets, and prefetched scripts.
#[derive(Debug)]
pub struct PreparedNavigation {
    pub final_url: Url,
    pub dom: DomTree,
    /// The response is a file to save, not a page (JSON offer): committing it keeps the
    /// current page and leaves the offer in [`NirvanaEngine::pending_download`].
    pub download: Option<String>,
    pub page_title: Option<String>,
    pub parse_time_ms: f32,
    pub csp_policy: Option<nirvana_net::security::CspPolicy>,
    /// The response's COOP and COEP headers isolate the document.
    pub cross_origin_isolated: bool,
    pub raw_set_cookies: Vec<(Url, String)>,
    pub external_stylesheets: Vec<StyleSheet>,
    pub external_stylesheet_sources: Vec<String>,
    pub external_stylesheet_urls: Vec<String>,
    pub decoded_images: Vec<(String, String, Arc<nirvana_gfx::image::DecodedImage>)>,
    /// Animated images among `decoded_images`: (raw key, canonical key, frames).
    pub animated_images: Vec<(String, String, nirvana_gfx::image::AnimatedImage)>,
    pub ordered_scripts: Vec<DiscoveredScript>,
    pub prefetched_modules: Vec<(String, String)>,
    pub loaded_web_fonts: Vec<(String, u16, bool, Vec<u8>)>,
    pub blocked_delta: u64,
    /// Stable `budget_exhausted` reasons collected during the prefetch.
    pub budget_truncations: Vec<&'static str>,
    /// HTTP status of the main document response (0 for non-HTTP navigations).
    pub http_status: u16,
    /// Where the fetch time went, for the app's diagnostics log.
    pub load_breakdown: String,
    /// External scripts and module preloads still downloading. The first paint does not
    /// need them (it shows the script-free page), so they finish in the background and
    /// the scripts run once they are in.
    pub script_downloads: Option<ScriptDownloads>,
    /// Web fonts still downloading after the first paint (see `FONT_BLOCK`).
    pub late_web_fonts: Option<LateWebFonts>,
}

/// A downloaded web font: family, weight, italic, file bytes.
pub type WebFont = (String, u16, bool, Vec<u8>);

/// Web fonts that missed the first paint, delivered as each one lands.
pub type LateWebFonts = std::sync::mpsc::Receiver<WebFont>;

/// How long the first paint waits for web fonts before drawing with fallback fonts.
const FONT_BLOCK: std::time::Duration = std::time::Duration::from_millis(500);

/// How long the font download keeps starting new requests.
const FONT_DOWNLOAD_BUDGET: std::time::Duration = std::time::Duration::from_secs(6);

/// Background download of a page's scripts: code by index into `ordered_scripts`, and
/// `(url, source)` of `<link rel="modulepreload">` modules.
pub type ScriptDownloads = std::thread::JoinHandle<(Vec<(usize, String)>, Vec<(String, String)>)>;

/// How long the background script download keeps starting new requests.
const SCRIPT_DOWNLOAD_BUDGET: std::time::Duration = std::time::Duration::from_secs(8);

impl NirvanaEngine {
    /// Creates a new `NirvanaEngine` instance with given viewport dimensions.
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.clamp(1, 16384);
        let height = height.clamp(1, 16384);
        Self {
            width,
            height,
            dom: None,
            stylesheets: std::rc::Rc::new(Vec::new()),
            hover_selectors: None,
            partial_frames: 0,
            external_stylesheets: Vec::new(),
            style_flush: std::rc::Rc::new(std::cell::RefCell::new(StyleFlush::default())),
            sync_layout: std::rc::Rc::new(std::cell::RefCell::new(crate::sync_layout::SyncLayoutState::default())),
            document_start_scripts: Vec::new(),
            container_sizes: None,
            script_used_boxes: Default::default(),
            external_stylesheet_sources: Vec::new(),
            external_stylesheet_urls: Vec::new(),
            sheet_base_url: None,
            attempted_stylesheet_urls: std::collections::HashSet::new(),
            author_css: None,
            author_css_source: None,
            inline_css_cache: HashMap::new(),
            last_media_viewport: (width as f32, height as f32),
            style_tree: None,
            layout_root: None,
            style_key: None,
            layout_key: None,
            video_boxes: None,
            sheets_gen: 0,
            render_count: 0,
            hovered_element: None,
            target_element: None,
            pending_select_picker: None,
            drag: None,
            pending_file_chooser: None,
            pending_value_picker: None,
            composition: None,
            find_state: None,
            scroll_restore_next: None,
            scroll_restore: None,
            anchor_picked_at: None,
            field_scroll: (None, 0.0),
            open_value_picker: None,
            slider_drag: None,
            wake_lock_on: false,
            open_file_chooser: None,
            open_select_picker: None,
            display_list: None,
            last_load_breakdown: String::new(),
            late_web_fonts: None,
            cached_doc_extent: (width as f32, height as f32),
            display_list_has_overlays: false,
            last_blit_scroll_px: None,
            canvas_paint_params: None,
            unchanged_frames: 0,
            shifted_scroll_frames: 0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            element_scroll: HashMap::new(),
            gesture_anchor: None,
            gesture_target: GestureTarget::Undecided,
            axis_lock_arbiter: nirvana_layout::mobile_viewport::AxisLockGestureArbiter::new(
                nirvana_layout::mobile_viewport::AxisLockConfig {
                    touch_slop_px: 4.0,
                    ..nirvana_layout::mobile_viewport::AxisLockConfig::default()
                },
            ),
            last_containment_report: None,
            page_scrolled: false,
            scrolled_elements: Vec::new(),
            observers_due: false,
            resize_due: false,
            canvas: Canvas::new(width, height),
            canvas_bg: nirvana_core::color::Rgba::WHITE,
            framebuffer_dirty: false,
            gpu: crate::gpu_paint::GpuPainter::from_env(),
            loader: ResourceLoader::new(),
            current_url: None,
            url_change: None,
            page_title: None,
            images: std::rc::Rc::new(std::cell::RefCell::new(ImageMap::new())),
            animated: HashMap::new(),
            css_timeline: nirvana_style::animation::Timeline::new(),
            anim_time_ms: 0.0,
            anim_sample_ms: 0.0,
            anim_frame_cost_ms: 0.0,
            anim_epoch: 0,
            scroll_timelines: None,
            scroll_timeline_requests: Vec::new(),
            scroll_timeline_epoch: 0,
            window_load_pending: false,
            sched_origin: std::time::Instant::now(),
            smooth_sched: crate::smooth_scroll_sched::SmoothScrollCoordinator::with_defaults(
                width.max(1) as i64,
                height.max(1) as i64,
                1.0,
                crate::smooth_scroll_sched::DisplayRefreshSpec::Hz60,
            )
            .unwrap_or_else(|_| {
                // Safe fallback with guaranteed 1x1 viewport if caller passed oversized dimensions.
                crate::smooth_scroll_sched::SmoothScrollCoordinator::with_defaults(
                    1,
                    1,
                    1.0,
                    crate::smooth_scroll_sched::DisplayRefreshSpec::Hz60,
                )
                .unwrap_or_else(|e| panic!("unreachable 1x1 coordinator init failure: {e}"))
            }),
            cached_discovered_images: Vec::new(),
            images_cache_dirty: true,
            blob_images_settled: false,
            failed_bg_urls: HashSet::new(),
            failed_dom_image_urls: HashSet::default(),
            loaded_image_nodes: HashSet::new(),
            errored_image_nodes: HashSet::new(),
            executed_scripts: HashSet::new(),
            focused_element: None,
            script_focus_seen: None,
            pending_form_post: std::cell::RefCell::new(None),
            input_buffers: HashMap::new(),
            shared_dom: None,
            js_runtime: None,
            retired_js_runtimes: Vec::new(),
            cookie_jar: std::rc::Rc::new(std::cell::RefCell::new(nirvana_net::cookie::CookieJar::new())),
            storage_backend: std::rc::Rc::new(std::cell::RefCell::new(nirvana_js::storage::StorageBackend::new())),
            storage_hub: None,
            dynamic_scripts_pending: false,
            background_images: false,
            pending_page_scripts: None,
            first_paint_at: None,
            script_downloads: Arc::new(std::sync::Mutex::new(HashMap::new())),
            image_inbox: None,
            image_sender: None,
            images_in_flight: HashSet::new(),
            image_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            image_governor: Arc::new(std::sync::Mutex::new(
                nirvana_gfx::safe_image_decode::TabImageMemoryGovernor::mobile_default(),
            )),
            media_resilience: nirvana_media::streaming_resilience::StreamingSessionCoordinator::mobile_default(),
            site_policy_resolver: crate::runtime_health_guard::SitePolicyResolver::new(),
            site_policy: crate::runtime_health_guard::AdaptiveSiteFixPolicy::default(),
            health_hub: crate::runtime_health_guard::UnifiedRuntimeHealthHub::default(),
            site_permissions: std::rc::Rc::new(std::cell::RefCell::new(nirvana_js::SitePermissions::new())),
            page_requests: std::rc::Rc::new(std::cell::RefCell::new(nirvana_js::PageRequests::new())),
            csp_policy: None,
            last_metrics: FrameMetrics::default(),
            last_http_status: 0,
            adblock: std::rc::Rc::new(std::cell::RefCell::new(nirvana_adblock::AdBlockEngine::new())),
            custom_ad_rules: Vec::new(),
            sandbox_profile: SandboxProfile::Standard,
            budget: ResourceBudget::new(BudgetLimits::for_profile(SandboxProfile::Standard)),
            counters: SandboxCounters::default(),
            panic_count: 0,
            crashed: false,
            crash_reason: None,
            last_budget_report: None,
            last_nav_error: None,
            pending_download: None,
            file_saves: std::collections::VecDeque::new(),
            script_download_bytes: None,
            scale_factor: 1.0,
            page_zoom: 1.0,
            content_is_app_html: true,
            device_width_layout: false,
            desktop_mode: false,
            https_only: false,
            do_not_track: true,
            js_enabled: true,
            force_dark_mode: false,
            loading_progress: crate::loading_metrics::NavigationProgressTracker::new(),
            web_vitals: crate::loading_metrics::WebVitalsTracker::new(0.0, width as f32, height as f32),
            diag_ring: crate::loading_metrics::DiagRingBuffer::new(),
            compositor_state: crate::compositor::CompositorSharedState::new_shared(),
            pinch_zoom: crate::compositor::PinchZoomController::new(
                crate::compositor::CompositorSize::new(width as f32, height as f32),
            ),
            scroll_anchor: crate::compositor::ScrollAnchorTracker::new(),
            bfcache: nirvana_gfx::retained_dl::BfCacheStore::default(),
            idle_scheduler: nirvana_gfx::retained_dl::IdleCallbackScheduler::new(),
            ime: crate::ime_pointer::ImeController::new(),
            pointer_dispatcher: crate::ime_pointer::PointerEventDispatcher::new(),
            web_platform: crate::web_platform_bridge::WebPlatformRuntime::new(),
            media_a11y_pdf: crate::media_a11y_bridge::MediaA11yPdfBridge::new(),
            browser_ux: crate::browser_ux_bridge::BrowserUxBridge::new(),
            autofill_media_ux: crate::autofill_media_ux::AutofillMediaUxHub::new(),
        }
    }

    /// Returns a shared reference to the Web Platform runtime (`F-04..F-07`).
    #[inline]
    pub fn web_platform(&self) -> &crate::web_platform_bridge::WebPlatformRuntime {
        &self.web_platform
    }

    /// Returns a mutable reference to the Web Platform runtime (`F-04..F-07`).
    #[inline]
    pub fn web_platform_mut(&mut self) -> &mut crate::web_platform_bridge::WebPlatformRuntime {
        &mut self.web_platform
    }

    /// Returns a shared reference to the Media/A11y/PDF bridge (`I-09`, `I-10`, `K-02`).
    #[inline]
    pub fn media_a11y_pdf(&self) -> &crate::media_a11y_bridge::MediaA11yPdfBridge {
        &self.media_a11y_pdf
    }

    /// Returns a mutable reference to the Media/A11y/PDF bridge (`I-09`, `I-10`, `K-02`).
    #[inline]
    pub fn media_a11y_pdf_mut(&mut self) -> &mut crate::media_a11y_bridge::MediaA11yPdfBridge {
        &mut self.media_a11y_pdf
    }

    /// Returns a shared reference to the DevTools/IPC/Downloads/Reader/Find bridge (`I-11..I-13`, `K-06`, `S-19`).
    #[inline]
    pub fn browser_ux(&self) -> &crate::browser_ux_bridge::BrowserUxBridge {
        &self.browser_ux
    }

    /// Returns a mutable reference to the DevTools/IPC/Downloads/Reader/Find bridge (`I-11..I-13`, `K-06`, `S-19`).
    #[inline]
    pub fn browser_ux_mut(&mut self) -> &mut crate::browser_ux_bridge::BrowserUxBridge {
        &mut self.browser_ux
    }

    /// Returns a shared reference to the Autofill, Passkeys, Autoplay, User Activation, Fullscreen/PiP & Tab UX hub (`F-13`, `I-03..I-08`, `I-14..I-20`, `K-01..K-05`).
    #[inline]
    pub fn autofill_media_ux(&self) -> &crate::autofill_media_ux::AutofillMediaUxHub {
        &self.autofill_media_ux
    }

    /// Returns a mutable reference to the Autofill, Passkeys, Autoplay, User Activation, Fullscreen/PiP & Tab UX hub (`F-13`, `I-03..I-08`, `I-14..I-20`, `K-01..K-05`).
    #[inline]
    pub fn autofill_media_ux_mut(&mut self) -> &mut crate::autofill_media_ux::AutofillMediaUxHub {
        &mut self.autofill_media_ux
    }

    /// Evaluates Chrome-aligned autoplay policy for `origin` given muted, audio-only, and background flags (`F-13`, `I-14..I-15`).
    pub fn check_autoplay_allowed(
        &mut self,
        origin: &str,
        muted: bool,
        audio_only: bool,
        in_background: bool,
        now_ms: u64,
    ) -> bool {
        self.autofill_media_ux
            .check_autoplay_allowed(origin, muted, audio_only, in_background, now_ms)
            .allowed
    }

    /// Records a user activation gesture on the main frame (`I-16`).
    pub fn notify_user_activation(&mut self, now_ms: u64) -> bool {
        self.autofill_media_ux.notify_user_activation(
            crate::autofill_media_ux::UserActivationTracker::MAIN_FRAME_ID,
            crate::autofill_media_ux::ActivationTrigger::Click,
            now_ms,
        )
    }

    /// Exports the current Android TalkBack `AccessibilityNodeInfo` tree as JSON (`I-10`, `K-02`).
    pub fn export_talkback_tree_json(&self) -> String {
        self.media_a11y_pdf.a11y.export_talkback_json()
    }

    /// Dispatches a raw JSON-RPC 2.0 DevTools request (`I-11`).
    pub fn dispatch_devtools_rpc(&mut self, request_json: &str) -> String {
        let mut fallback_dom = DomTree::new();
        let dom = self.dom.as_mut().unwrap_or(&mut fallback_dom);
        self.browser_ux.devtools.dispatch_rpc_raw(
            request_json,
            dom,
            self.style_tree.as_deref(),
            self.layout_root.as_ref(),
        )
    }

    /// Exports a JSON snapshot of DevTools, Tab Isolation, Downloads, Reader & Find state.
    pub fn browser_ux_status_json(&self) -> String {
        self.browser_ux.snapshot_stats_json().to_string()
    }

    /// Returns a shared reference to the engine's Back-Forward Cache store (`L-22`, `L-23`).
    #[inline]
    pub fn bfcache(&self) -> &nirvana_gfx::retained_dl::BfCacheStore {
        &self.bfcache
    }

    /// Returns a mutable reference to the engine's Back-Forward Cache store (`L-22`, `L-23`).
    #[inline]
    pub fn bfcache_mut(&mut self) -> &mut nirvana_gfx::retained_dl::BfCacheStore {
        &mut self.bfcache
    }

    /// Returns a shared reference to the engine's `requestIdleCallback` scheduler (`L-24`).
    #[inline]
    pub fn idle_scheduler(&self) -> &nirvana_gfx::retained_dl::IdleCallbackScheduler {
        &self.idle_scheduler
    }

    /// Returns a mutable reference to the engine's `requestIdleCallback` scheduler (`L-24`).
    #[inline]
    pub fn idle_scheduler_mut(&mut self) -> &mut nirvana_gfx::retained_dl::IdleCallbackScheduler {
        &mut self.idle_scheduler
    }

    /// Returns a shared reference to the Android IME composition controller (`F-20`).
    #[inline]
    pub fn ime_controller(&self) -> &crate::ime_pointer::ImeController {
        &self.ime
    }

    /// Returns a mutable reference to the Android IME composition controller (`F-20`).
    #[inline]
    pub fn ime_controller_mut(&mut self) -> &mut crate::ime_pointer::ImeController {
        &mut self.ime
    }

    /// Returns a shared reference to the W3C Pointer Events Level 3 dispatcher.
    #[inline]
    pub fn pointer_dispatcher(&self) -> &crate::ime_pointer::PointerEventDispatcher {
        &self.pointer_dispatcher
    }

    /// Returns a mutable reference to the W3C Pointer Events Level 3 dispatcher.
    #[inline]
    pub fn pointer_dispatcher_mut(&mut self) -> &mut crate::ime_pointer::PointerEventDispatcher {
        &mut self.pointer_dispatcher
    }

    /// Commits text through the Android IME controller (`F-20`) and synchronizes
    /// any focused DOM input element if present.
    pub fn ime_commit_text(&mut self, text: &str) -> bool {
        let committed = self.ime.commit_text(text, 1);
        if committed && self.focused_element.is_some() {
            self.insert_text(text);
        }
        committed
    }

    /// Updates the active IME composition text (`F-20`) on the engine's IME controller.
    pub fn ime_set_composing_text(&mut self, text: &str) -> bool {
        self.ime.set_composing_text(text, 1)
    }

    /// Returns the current navigation progress in `[0.0, 1.0]` (`L-01`, `I-01`).
    pub fn load_progress(&self) -> f32 {
        self.loading_progress.current_update().progress
    }

    /// Returns the latest Core Web Vitals snapshot (`TTFB`/`FP`/`FCP`/`LCP`/`CLS`).
    pub fn web_vitals_snapshot(&self) -> crate::loading_metrics::WebVitalsSnapshot {
        self.web_vitals.snapshot()
    }

    /// Returns a compact single-line summary of Core Web Vitals for the current page.
    pub fn web_vitals_summary(&self) -> String {
        let s = self.web_vitals.snapshot();
        format!(
            "ttfb={}ms fcp={}ms lcp={}ms cls={:.3}",
            s.ttfb_ms.map_or(-1, |v| v.round() as i64),
            s.fcp_ms.map_or(-1, |v| v.round() as i64),
            s.lcp_ms.map_or(-1, |v| v.round() as i64),
            s.cls,
        )
    }

    /// Returns the active scale factor (e.g. mobile device pixel ratio).
    #[inline]
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Updates the display scale factor (density ratio).
    pub fn set_scale_factor(&mut self, scale: f32) {
        let s = scale.clamp(0.5, 10.0);
        if (self.scale_factor - s).abs() > 0.001 {
            self.scale_factor = s;
            if let Some(dom) = self.dom.clone() {
                self.update_page_zoom(&dom);
                self.reparse_stylesheets_if_viewport_changed();
                self.render_guarded();
            }
        }
    }

    /// Device pixels per CSS pixel that layout sees: the display density times the page
    /// zoom chosen by the meta viewport.
    #[inline]
    fn layout_scale(&self) -> f32 {
        (self.scale_factor * self.page_zoom).max(0.05)
    }

    /// Device pixels per CSS pixel actually used to paint: the layout scale times the
    /// user's pinch zoom, which magnifies the page without laying it out again.
    #[inline]
    pub fn render_scale(&self) -> f32 {
        (self.layout_scale() * self.pinch_zoom.scale()).max(0.05)
    }

    /// The user's pinch zoom over the page's own zoom (1 = not zoomed).
    pub fn pinch_scale(&self) -> f32 {
        self.pinch_zoom.scale()
    }

    /// Starts a two-finger pinch at `focal` (screen px) with the fingers `span` px apart.
    /// `false` when the page does not let the user zoom (`user-scalable=no`).
    pub fn begin_pinch(&mut self, focal_x: f32, focal_y: f32, span: f32) -> bool {
        let (vw, vh) = self.css_viewport();
        self.pinch_zoom.set_layout_viewport_size(crate::compositor::CompositorSize::new(vw, vh));
        let ls = self.layout_scale();
        self.pinch_zoom.begin_pinch(crate::compositor::CompositorPoint::new(focal_x / ls, focal_y / ls), span);
        self.pinch_zoom.is_pinching()
    }

    /// Moves the pinch: the page scales with the fingers' spread, and the point between
    /// them stays under them (also while they pan).
    pub fn update_pinch(&mut self, focal_x: f32, focal_y: f32, span: f32) {
        if !self.pinch_zoom.is_pinching() {
            return;
        }
        let ls = self.layout_scale();
        let (doc_w, doc_h) = self.document_dimensions();
        let update = self.pinch_zoom.update_pinch(
            crate::compositor::CompositorPoint::new(focal_x / ls, focal_y / ls),
            span,
            crate::compositor::CompositorPoint::new(self.scroll_x, self.scroll_y),
            crate::compositor::CompositorPoint::new(doc_w, doc_h),
        );
        // The engine keeps one scroll offset: the visual viewport's place on the page.
        let x = update.layout_scroll.x + update.visual_offset.x;
        let y = update.layout_scroll.y + update.visual_offset.y;
        self.apply_pinch(update.scale, x, y);
    }

    /// Ends the pinch.
    pub fn end_pinch(&mut self) {
        self.pinch_zoom.end_pinch();
    }

    /// Double tap: zooms in to fit the text block under the finger to the screen, or back
    /// out when zoomed in. `false` when the page does not let the user zoom.
    pub fn double_tap_zoom(&mut self, screen_x: f32, screen_y: f32) -> bool {
        let (vw, vh) = self.css_viewport();
        self.pinch_zoom.set_layout_viewport_size(crate::compositor::CompositorSize::new(vw, vh));
        let block = self.hit_test(screen_x, screen_y).and_then(|hit| {
            let root = self.layout_root.as_ref()?;
            let dom = self.dom.as_ref()?;
            // The nearest box at least a fifth of the screen wide: the paragraph or column.
            let mut node = Some(hit.node_id);
            while let Some(n) = node {
                if let Some(b) = find_box_for_node(root, n) {
                    let bb = b.dimensions.border_box();
                    if bb.width() >= vw * 0.2 {
                        return Some(crate::compositor::CompositorRect::new(bb.x(), bb.y(), bb.width(), bb.height()));
                    }
                }
                node = dom.parent(n);
            }
            None
        });
        let before = self.pinch_zoom.scale();
        let ls = self.layout_scale();
        let (doc_w, doc_h) = self.document_dimensions();
        let plan = self.pinch_zoom.plan_double_tap_zoom(
            crate::compositor::CompositorPoint::new(screen_x / ls, screen_y / ls),
            block,
            crate::compositor::CompositorPoint::new(self.scroll_x, self.scroll_y),
            crate::compositor::CompositorPoint::new(doc_w, doc_h),
        );
        let x = plan.target_layout_scroll.x + plan.target_visual_offset.x;
        let y = plan.target_layout_scroll.y + plan.target_visual_offset.y;
        self.apply_pinch(plan.target_scale, x, y);
        (self.pinch_zoom.scale() - before).abs() > 0.001
    }

    /// Whether a double tap zooms on this page, as in Chrome: not on pages made for phones
    /// (a meta viewport with `width=device-width` or an initial scale of 1 or more) or on
    /// the app's own pages, whose taps then need not wait to see if a second one follows;
    /// not where the page forbids zoom.
    pub fn double_tap_zooms(&self) -> bool {
        if self.content_is_app_html {
            return false;
        }
        let Some(dom) = self.dom.as_ref() else { return false };
        let (user_scalable, _) = meta_viewport_user_zoom(dom);
        user_scalable && !meta_viewport_mobile_optimized(dom)
    }

    /// Sets the pinch zoom and the visual viewport's place on the page, and repaints.
    fn apply_pinch(&mut self, scale: f32, x: f32, y: f32) {
        let old = self.pinch_zoom.scale();
        self.pinch_zoom.apply_zoom_state(scale, crate::compositor::CompositorPoint::ZERO);
        if (self.pinch_zoom.scale() - old).abs() > 1e-4 {
            // Every pixel changes: paint the frame again rather than shift it.
            self.framebuffer_dirty = true;
            self.last_blit_scroll_px = None;
        }
        self.scroll_to(x, y);
        // scroll_to ignores a move to where it is; the frame still has to be painted.
        self.framebuffer_dirty = true;
        self.last_blit_scroll_px = None;
    }

    /// The current page zoom set by the document's meta viewport (1.0 = none).
    #[inline]
    pub fn page_zoom(&self) -> f32 {
        self.page_zoom
    }

    /// The layout viewport in CSS px (what `vw`, `@media (width)` and layout see).
    #[inline]
    /// Whether any author rule sits inside an `@container` block (cached per sheet set).
    fn css_viewport(&self) -> (f32, f32) {
        let s = self.layout_scale();
        (
            (self.width as f32 / s).max(10.0),
            (self.height as f32 / s).max(10.0),
        )
    }

    /// The device screen in CSS px, before any page zoom.
    #[inline]
    fn device_css_viewport(&self) -> (f32, f32) {
        (
            (self.width as f32 / self.scale_factor).max(10.0),
            (self.height as f32 / self.scale_factor).max(10.0),
        )
    }

    /// Chooses the page zoom from `<meta name="viewport">` the way mobile Chromium does.
    ///
    /// Web pages without a viewport tag get the 980px desktop layout, zoomed out to fit.
    /// HTML handed in by the host app (`load_html`) is written for the device, so there a
    /// missing tag means the device width.
    fn update_page_zoom(&mut self, dom: &DomTree) {
        let (device_w, _) = self.device_css_viewport();
        let layout_w = if self.desktop_mode && !self.content_is_app_html {
            DEFAULT_LAYOUT_VIEWPORT_WIDTH
        } else {
            let default_w = if self.content_is_app_html || self.device_width_layout {
                device_w
            } else {
                DEFAULT_LAYOUT_VIEWPORT_WIDTH
            };
            meta_viewport_layout_width(dom, device_w).unwrap_or(default_w)
        };
        self.page_zoom = (device_w / layout_w.max(1.0)).clamp(0.1, 5.0);
        // A new page starts unzoomed, with the zoom the page allows.
        let (user_scalable, max_scale) = meta_viewport_user_zoom(dom);
        self.pinch_zoom.set_constraints(crate::compositor::ViewportConstraints {
            min_scale: 1.0,
            max_scale: max_scale.map_or(5.0, |m| (m / self.page_zoom).clamp(1.0, 5.0)),
            initial_scale: 1.0,
            user_scalable,
        });
        self.pinch_zoom.reset();
    }

    fn reparse_stylesheets_if_viewport_changed(&mut self) {
        let (vw, vh) = self.css_viewport();
        if (self.last_media_viewport.0 - vw).abs() < 1.0
            && (self.last_media_viewport.1 - vh).abs() < 1.0
        {
            return;
        }
        self.last_media_viewport = (vw, vh);
        if !self.external_stylesheet_sources.is_empty() {
            self.external_stylesheets = self
                .external_stylesheet_sources
                .iter()
                .enumerate()
                .map(|(i, src)| {
                    let mut sheet = parse_css_for_viewport(src, vw, vh);
                    if let Some(url) = self.external_stylesheet_urls.get(i) {
                        rebase_sheet_urls(&mut sheet, url);
                    }
                    sheet
                })
                .collect();
        }
        if let Some(ref src) = self.author_css_source {
            self.author_css = Some(parse_css_for_viewport(src, vw, vh));
        }
        if let Some(dom) = self.dom.clone() {
            self.rebuild_stylesheets(&dom);
        }
    }

    /// Lays out pages without a `<meta name="viewport">` at the device width (zoom 1), as
    /// desktop browsers and the Web Platform Tests runner do, instead of the 980px mobile
    /// default zoomed out to fit.
    pub fn set_device_width_layout(&mut self, on: bool) {
        self.device_width_layout = on;
    }

    /// Toggles Desktop User-Agent mode.
    pub fn set_desktop_mode(&mut self, desktop: bool) {
        self.desktop_mode = desktop;
    }

    /// Toggles automatic HTTPS-Only upgrade on HTTP navigation.
    pub fn set_https_only(&mut self, enabled: bool) {
        self.https_only = enabled;
    }

    /// Toggles JavaScript script execution for newly loaded pages.
    /// Turns GPU painting (our own Vulkan renderer) on or off. When the GPU is
    /// unavailable, painting silently stays on the CPU canvas.
    pub fn set_gpu_enabled(&mut self, enabled: bool) {
        self.gpu.set_enabled(enabled);
    }

    /// "off", "on: `<adapter>`", or why the GPU is unavailable.
    pub fn gpu_status(&self) -> String {
        self.gpu.status()
    }

    /// Frames painted on the GPU and the time the last one took (ms).
    pub fn gpu_frames(&self) -> (u64, f32) {
        (self.gpu.frames, self.gpu.last_ms)
    }

    /// Attaches an acquired Android `ANativeWindow*` handle (`usize`) for zero-readback Vulkan presentation.
    pub fn attach_android_surface(&mut self, window: usize, surface_w: u32, surface_h: u32) -> bool {
        self.gpu.attach_android_window(window, surface_w, surface_h)
    }

    /// Detaches any active Vulkan swapchain/surface cleanly before window teardown.
    pub fn detach_surface(&mut self) {
        self.gpu.detach_surface();
    }

    /// True when direct zero-readback Vulkan swapchain presentation is active.
    pub fn has_vulkan_surface(&self) -> bool {
        self.gpu.has_surface()
    }

    /// Presents the cached display list directly onto the attached Vulkan swapchain.
    pub fn present_surface(&mut self) -> bool {
        if !self.gpu.has_surface() {
            return false;
        }
        let s = self.render_scale();
        if !self.framebuffer_dirty && self.canvas.width == self.width && self.canvas.height == self.height {
            // The canvas already holds this frame (scrolling shifts it and repaints only
            // the new rows), so present it as one image instead of painting the page again.
            return self.present_canvas_image(s);
        }
        let layered = self
            .display_list
            .as_ref()
            .is_some_and(|l| l.commands.iter().any(|c| matches!(c, nirvana_gfx::display_list::DisplayCommand::PushLayer(_))));
        if layered && let Some(list) = self.display_list.clone() {
            // Compositing layers (filters, clip-path, blending, 3D) are painted by the
            // CPU renderer; the finished frame goes to the swapchain as one image.
            self.canvas.clear_with_color(self.canvas_bg);
            self.canvas.render_display_list_with_scale(&list, -self.scroll_x, -self.scroll_y, s);
            self.framebuffer_dirty = false;
            self.last_blit_scroll_px = Some(((self.scroll_x * s).round() as i64, (self.scroll_y * s).round() as i64));
            self.canvas_paint_params = Some((s.to_bits(), self.canvas_bg, nirvana_font::font_generation()));
            return self.present_canvas_image(s);
        }
        if let Some(ref list) = self.display_list {
            return self.gpu.present(list, self.width, self.height, -self.scroll_x, -self.scroll_y, s, self.canvas_bg);
        }
        let empty = DisplayList::new();
        self.gpu.present(&empty, self.width, self.height, -self.scroll_x, -self.scroll_y, s, self.canvas_bg)
    }

    /// Appends one timed step to [`Self::last_load_breakdown`].
    pub fn note_load_step(&mut self, step: &str) {
        self.last_load_breakdown.push_str(step);
    }

    /// Where the last navigation's fetch time went, for diagnostics.
    pub fn last_load_breakdown(&self) -> &str {
        &self.last_load_breakdown
    }

    /// Sends the CPU canvas to the GPU swapchain as one full-screen image.
    fn present_canvas_image(&mut self, s: f32) -> bool {
        let img = nirvana_gfx::image::DecodedImage::new(self.canvas.width, self.canvas.height, self.canvas.pixels.clone());
        let mut frame = DisplayList::new();
        frame.push(nirvana_gfx::display_list::DisplayCommand::FixedBegin);
        frame.push(nirvana_gfx::display_list::DisplayCommand::DrawImage {
            rect: nirvana_core::geometry::Rect::new(0.0, 0.0, self.canvas.width as f32 / s, self.canvas.height as f32 / s),
            image: std::sync::Arc::new(img),
        });
        frame.push(nirvana_gfx::display_list::DisplayCommand::FixedEnd);
        self.gpu.present(&frame, self.width, self.height, 0.0, 0.0, s, self.canvas_bg)
    }

    /// Follows the system theme for `prefers-color-scheme` and `color-scheme: light dark`
    /// (process-wide; applies to pages loaded after the call).
    pub fn set_prefers_dark(&mut self, dark: bool) {
        nirvana_css::set_prefers_dark(dark);
    }

    /// Viewport background colour used under the page.
    pub fn canvas_background(&self) -> nirvana_core::color::Rgba {
        self.canvas_bg
    }

    pub fn set_js_enabled(&mut self, enabled: bool) {
        self.js_enabled = enabled;
    }

    /// Toggles Do-Not-Track (`DNT: 1`) HTTP request header.
    pub fn set_do_not_track(&mut self, enabled: bool) {
        self.do_not_track = enabled;
    }

    /// Toggles Forced Dark Web Contents mode and re-renders active document.
    pub fn set_force_dark_mode(&mut self, enabled: bool) {
        if self.force_dark_mode != enabled {
            self.force_dark_mode = enabled;
            if let Some(dom) = self.dom.clone() {
                self.rebuild_stylesheets(&dom);
                self.render_guarded();
            }
        }
    }

    /// Returns the active sandbox profile.
    #[inline]
    pub fn sandbox_profile(&self) -> SandboxProfile {
        self.sandbox_profile
    }

    /// Switches the sandbox profile and re-derives every resource cap.
    ///
    /// The active document keeps rendering; the next load and every later `render()`
    /// apply the new, possibly much tighter, budget.
    pub fn set_sandbox_profile(&mut self, profile: SandboxProfile) {
        if self.sandbox_profile == profile {
            return;
        }
        self.sandbox_profile = profile;
        self.budget = ResourceBudget::new(BudgetLimits::for_profile(profile));
    }

    /// Returns the shared sandbox enforcement counters.
    #[inline]
    pub fn counters(&self) -> &SandboxCounters {
        &self.counters
    }

    /// Returns a clone of the shared enforcement counters handle.
    pub fn counters_handle(&self) -> SandboxCounters {
        self.counters.clone()
    }

    /// Returns how many panics this tab has recovered from.
    #[inline]
    pub fn panic_count(&self) -> u64 {
        self.panic_count
    }

    /// Returns whether the tab is marked crashed by the watchdog or a panic.
    #[inline]
    pub fn is_crashed(&self) -> bool {
        self.crashed
    }

    /// Returns the reason the tab was marked crashed, if it was.
    #[inline]
    pub fn crash_reason(&self) -> Option<&str> {
        self.crash_reason.as_deref()
    }

    /// Returns the `budget_exhausted` reasons of the current document.
    pub fn budget_reasons(&self) -> Vec<&'static str> {
        self.budget.reasons()
    }

    /// Returns whether the current document was truncated by a budget.
    #[inline]
    pub fn budget_exhausted(&self) -> bool {
        self.budget.is_truncated()
    }

    /// Clears the crashed mark so the next load starts clean.
    pub fn clear_crash(&mut self) {
        self.crashed = false;
        self.crash_reason = None;
    }

    /// Records a panic recovered by a JNI entry point without rebuilding the page.
    ///
    /// The tab is marked crashed so the UI can show its error surface; the third panic
    /// drops the tab to the strict profile.
    pub fn record_jni_panic(&mut self, reason: &str) {
        self.panic_count = self.panic_count.saturating_add(1);
        self.counters.add_panics(1);
        self.crashed = true;
        if self.crash_reason.is_none() {
            self.crash_reason = Some(reason.to_string());
        }
        if self.panic_count >= 3 && self.sandbox_profile != SandboxProfile::Strict {
            self.set_sandbox_profile(SandboxProfile::Strict);
        }
    }

    /// Records a recovered panic and shows an error page instead of a blank tab.
    ///
    /// The counter is per tab and never reset by navigation; the third recovered panic
    /// switches the tab to the strict profile so a hostile page gets less room.
    pub fn note_panic(&mut self, reason: &str) {
        self.record_jni_panic(reason);
        self.load_error_page(reason);
    }

    /// Marks the tab crashed after the render watchdog deadline was exceeded.
    pub fn mark_watchdog_crash(&mut self, elapsed_ms: f32) {
        self.counters.add_watchdog_trips(1);
        self.crashed = true;
        self.crash_reason = Some(format!("render watchdog tripped after {elapsed_ms:.0}ms"));
    }

    /// Replaces the current document with a self-contained error page and renders it.
    pub fn load_error_page(&mut self, reason: &str) {
        let html = error_page_html(reason);
        self.load_html(&html, None);
    }

    /// Renders under a panic guard and the watchdog deadline.
    ///
    /// A panic is caught here (so the UI thread survives), counted, and replaced by an
    /// error page. A render that exceeds the profile deadline marks the tab crashed while
    /// keeping the partial frame on screen.
    pub fn render_guarded(&mut self) {
        let watchdog_ms = self.budget.limits().render_watchdog_ms;
        let started = std::time::Instant::now();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.render()));
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        match outcome {
            Ok(()) => {
                if elapsed as u128 > watchdog_ms {
                    self.mark_watchdog_crash(elapsed);
                }
            }
            Err(payload) => {
                let reason = panic_message(payload);
                self.note_panic(&format!("render panicked: {reason}"));
            }
        }
    }

    /// Returns the read-only sandbox telemetry document consumed by the settings screen.
    ///
    /// Nothing here is writable from outside; counters are cumulative for the tab lifetime.
    pub fn telemetry_json(&self) -> String {
        let c = &self.counters;
        let storage = self.storage_backend.borrow();
        format!(
            concat!(
                "{{\"profile\":\"{}\",",
                "\"crashed\":{},\"panic_count\":{},",
                "\"blocked_scripts\":{},\"csp_violations\":{},",
                "\"mixed_content_blocked\":{},\"blocked_schemes\":{},",
                "\"cross_origin_redirects\":{},",
                "\"quota_rejections\":{},\"storage_bytes\":{},\"storage_bytes_evicted\":{},",
                "\"script_budget_aborts\":{},\"budget_truncations\":{},",
                "\"watchdog_trips\":{},\"panics\":{},",
                "\"third_party_cookies_rejected\":{},",
                "\"budget_exhausted\":{},\"budget_reasons\":[{}]}}"
            ),
            self.sandbox_profile.label(),
            self.crashed,
            self.panic_count,
            c.blocked_scripts(),
            c.csp_violations(),
            c.mixed_content_blocked(),
            c.blocked_schemes(),
            c.cross_origin_redirects(),
            c.quota_rejections(),
            storage.usage_bytes(),
            c.storage_bytes_evicted(),
            c.script_budget_aborts(),
            c.budget_truncations(),
            c.watchdog_trips(),
            c.panics(),
            c.third_party_cookies_rejected(),
            self.budget.is_truncated(),
            self.budget
                .reasons()
                .iter()
                .map(|r| format!("\"{}\"", json_escape(r)))
                .collect::<Vec<_>>()
                .join(","),
        )
    }

    /// Returns the crash surface as JSON: whether the tab is crashed, why, and how often.
    pub fn crash_state_json(&self) -> String {
        format!(
            "{{\"crashed\":{},\"panic_count\":{},\"reason\":{},\"last_error\":{}}}",
            self.crashed,
            self.panic_count,
            self.crash_reason
                .as_deref()
                .map(|r| format!("\"{}\"", json_escape(r)))
                .unwrap_or_else(|| "null".to_string()),
            self.last_nav_error
                .as_deref()
                .map(|r| format!("\"{}\"", json_escape(r)))
                .unwrap_or_else(|| "null".to_string()),
        )
    }

    /// Returns the `<title>` extracted from the current document, if available.
    #[inline]
    pub fn page_title(&self) -> Option<&str> {
        self.page_title.as_deref()
    }

    /// Find in page: counts every occurrence of `query` in the page's text (ignoring
    /// case), highlights them all (the `match_index`th brighter, wrapping around) and
    /// scrolls that one into view. An empty query clears the highlights. Returns the count.
    pub fn find_in_page(&mut self, query: &str, match_index: usize) -> usize {
        let query = query.trim();
        if query.is_empty() {
            if self.find_state.take().is_some() {
                self.render_guarded();
            }
            return 0;
        }
        let matches = self.with_page_text(|geometry, dom| geometry.find(dom, query)).unwrap_or_default();
        let count = matches.len();
        let active = if count > 0 { match_index % count } else { 0 };
        self.find_state = Some((query.to_string(), active));
        if let Some(first) = matches.get(active).and_then(|m| m.first()) {
            // Scroll only when the match is not already in the part of the screen the
            // keyboard and the find bar leave free, and then put it near the top.
            let (_, vh) = self.css_viewport();
            let top = self.scroll_y;
            let bottom = self.scroll_y + vh * 0.45;
            if first.y() < top || first.y() + first.height() > bottom {
                self.scroll_to(self.scroll_x, (first.y() - vh * 0.2).max(0.0));
            }
        }
        self.render_guarded();
        count
    }

    /// The text geometry of the page as laid out now, with the DOM it was read against.
    fn with_page_text<R>(&self, f: impl FnOnce(&nirvana_layout::text_geometry::TextGeometry, &DomTree) -> R) -> Option<R> {
        let root = self.layout_root.as_ref()?;
        if let Some(shared) = self.shared_dom.as_ref()
            && let Ok(dom) = shared.try_borrow()
        {
            let geometry = nirvana_layout::text_geometry::TextGeometry::collect(root, &dom);
            return Some(f(&geometry, &dom));
        }
        let dom = self.dom.as_ref()?;
        let geometry = nirvana_layout::text_geometry::TextGeometry::collect(root, dom);
        Some(f(&geometry, dom))
    }

    /// A screen point as a page point (CSS px).
    fn page_point(&self, screen_x: f32, screen_y: f32) -> (f32, f32) {
        let s = self.render_scale();
        (screen_x / s + self.scroll_x, screen_y / s + self.scroll_y)
    }

    /// Sets the user's selection through the page's `Selection`, from `a` to `b` (DOM
    /// boundary points), so the page sees `selectionchange` and `getSelection()`.
    fn set_user_selection(&mut self, a: (NodeId, usize), b: (NodeId, usize)) -> bool {
        let Some(js) = self.js_runtime.as_mut() else { return false };
        let _ = js.eval(&format!("__nirvanaSelOffsets=[{},{}]", a.1, b.1));
        let ok = js.call_global_with_nodes("__nirvanaUserSelect", &[a.0, b.0]).unwrap_or(false);
        self.render_guarded();
        ok
    }

    /// Long press on text: selects the word under the point (letters and digits of any
    /// script, with the marks and joiners they carry, and apostrophes inside a word).
    /// `false` when the point is not on text.
    pub fn select_word_at(&mut self, screen_x: f32, screen_y: f32) -> bool {
        let (x, y) = self.page_point(screen_x, screen_y);
        let word = self.with_page_text(|geometry, dom| {
            let (node, offset) = geometry.caret_at(dom, None, x, y)?;
            // Only text under the finger, not the nearest text to a blank area.
            let data = dom.character_data(node)?;
            let len = data.chars().count();
            let on_text = geometry
                .text_rects(dom, node, 0, len)
                .iter()
                .any(|r| x >= r.x() - 2.0 && x <= r.x() + r.width() + 2.0 && y >= r.y() && y <= r.y() + r.height());
            if !on_text {
                return None;
            }
            let chars: Vec<char> = data.chars().collect();
            let word = |i: usize| chars.get(i).is_some_and(|&c| is_word_char(c) || (is_apostrophe(c) && i > 0 && i + 1 < chars.len() && is_word_char(chars[i - 1]) && is_word_char(chars[i + 1])));
            // The caret may sit just after the word when the finger is on its last half.
            let mut at = offset.min(len);
            if !word(at) && at > 0 && word(at - 1) {
                at -= 1;
            }
            if !word(at) {
                return None;
            }
            let mut start = at;
            while start > 0 && word(start - 1) {
                start -= 1;
            }
            let mut end = at;
            while end < len && word(end) {
                end += 1;
            }
            Some(((node, start), (node, end)))
        });
        match word.flatten() {
            Some((a, b)) => self.set_user_selection(a, b),
            None => false,
        }
    }

    /// Drags a selection handle to the screen point: the other end stays and this end
    /// follows the finger, character by character. `start` says which handle.
    pub fn drag_selection_handle(&mut self, start: bool, screen_x: f32, screen_y: f32) -> bool {
        let (x, y) = self.page_point(screen_x, screen_y);
        let ends = self.with_page_text(|geometry, dom| {
            let range = dom.selection()?;
            let fixed = if start { (range.end_container(), range.end_offset()) } else { (range.start_container(), range.start_offset()) };
            let moved = geometry.caret_at(dom, None, x, y)?;
            Some((fixed, moved))
        });
        match ends.flatten() {
            Some((fixed, moved)) if fixed != moved => self.set_user_selection(fixed, moved),
            _ => false,
        }
    }

    /// Select all: the page's whole text.
    pub fn select_all_text(&mut self) {
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.eval("typeof __nirvanaUserSelectAll === 'function' && __nirvanaUserSelectAll()");
        }
        self.render_guarded();
    }

    /// Ends the user's selection (a tap elsewhere, Copy done).
    pub fn clear_text_selection(&mut self) {
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.eval("typeof __nirvanaUserClearSelection === 'function' && __nirvanaUserClearSelection()");
        }
        self.render_guarded();
    }

    /// The selected text as a reader sees it (for Copy, Share and Search).
    pub fn selected_text(&self) -> Option<String> {
        self.with_page_text(|geometry, dom| dom.selection().map(|r| geometry.range_text(dom, r)))
            .flatten()
            .filter(|t| !t.is_empty())
    }

    /// Where the selection's handles go, as JSON in screen px:
    /// `{"start":[x,y,height],"end":[x,y,height],"box":[left,top,right,bottom]}`: the
    /// start handle under the first character's left edge, the end handle under the last
    /// one's right edge, and the box the toolbar floats above. `None` with no selection.
    pub fn selection_handles(&self) -> Option<String> {
        let rects = self.with_page_text(|geometry, dom| dom.selection().map(|r| geometry.range_rects(dom, r)))??;
        let mut sorted = rects;
        sorted.sort_by(|a, b| a.y().total_cmp(&b.y()).then(a.x().total_cmp(&b.x())));
        let first = *sorted.first()?;
        let last = *sorted.last()?;
        let s = self.render_scale();
        let sx = |x: f32| (x - self.scroll_x) * s;
        let sy = |y: f32| (y - self.scroll_y) * s;
        let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for rect in &sorted {
            l = l.min(rect.x());
            t = t.min(rect.y());
            r = r.max(rect.x() + rect.width());
            b = b.max(rect.y() + rect.height());
        }
        Some(format!(
            "{{\"start\":[{:.1},{:.1},{:.1}],\"end\":[{:.1},{:.1},{:.1}],\"box\":[{:.1},{:.1},{:.1},{:.1}]}}",
            sx(first.x()),
            sy(first.y()),
            first.height() * s,
            sx(last.x() + last.width()),
            sy(last.y()),
            last.height() * s,
            sx(l),
            sy(t),
            sx(r),
            sy(b)
        ))
    }

    /// The picture under a screen point (a long press on an image, also inside a link),
    /// as a whole address, or `None` when there is none.
    pub fn image_address_at(&self, screen_x: f32, screen_y: f32) -> Option<String> {
        let hit = self.hit_test(screen_x, screen_y)?;
        let dom = self.dom.as_ref()?;
        let (x, y) = self.page_point(screen_x, screen_y);
        let is_img = |n: NodeId| dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("img"));
        let mut node = if is_img(hit.node_id) { Some(hit.node_id) } else { None };
        if node.is_none() {
            // A link or picture element around the image: the image under the point.
            let root = self.layout_root.as_ref()?;
            let mut stack = vec![hit.node_id];
            while let Some(n) = stack.pop() {
                if is_img(n)
                    && let Some(b) = find_box_for_node(root, n)
                {
                    let bb = b.dimensions.border_box();
                    if x >= bb.x() && x <= bb.x() + bb.width() && y >= bb.y() && y <= bb.y() + bb.height() {
                        node = Some(n);
                        break;
                    }
                }
                stack.extend(dom.children(n));
            }
        }
        let src = img_chosen_src(dom, node?)?;
        let lower = src.to_ascii_lowercase();
        if lower.starts_with("data:") || lower.starts_with("blob:") {
            return Some(src);
        }
        let base = self.current_url.as_deref().and_then(|u| Url::parse(u).ok())?;
        let mut doc_base = base.clone();
        let mut stack = vec![dom.root_id()];
        while let Some(n) = stack.pop() {
            if dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("base"))
                && let Some(href) = dom.get_attribute(n, "href")
                && let Ok(b) = base.join(href.trim())
            {
                doc_base = b;
                break;
            }
            stack.extend(dom.children(n).into_iter().rev());
        }
        doc_base.join(&src).ok().map(|u| u.as_str().to_string())
    }

    /// "Save image": offers the picture at `address` for saving, as a download link
    /// would ([`Self::take_script_download`]): a web picture's address, or a `data:` or
    /// `blob:` picture's bytes. `false` when it cannot be saved.
    pub fn save_image(&mut self, address: &str) -> bool {
        let lower = address.trim().to_ascii_lowercase();
        let inline = lower.starts_with("data:") || lower.starts_with("blob:");
        if !inline && !lower.starts_with("http://") && !lower.starts_with("https://") {
            return false;
        }
        // A web address whose last part has no extension is saved as "image".
        let name = if inline {
            "image"
        } else {
            let named = Url::parse(address).ok().map(|u| crate::document_viewer::file_name(&u)).is_some_and(|n| n.contains('.'));
            if named { "" } else { "image" }
        };
        let before = self.file_saves.len();
        if let Some(js) = self.js_runtime.as_mut() {
            let mut call = String::from("typeof __nirvanaDownload === 'function' && __nirvanaDownload(");
            crate::interaction::push_json_str(&mut call, address.trim());
            call.push(',');
            crate::interaction::push_json_str(&mut call, name);
            call.push(')');
            let _ = js.eval(&call);
        }
        self.collect_script_downloads();
        if self.file_saves.len() > before {
            return true;
        }
        // No script on the page: a web picture is still downloaded by its address.
        if !inline
            && let Ok(url) = Url::parse(address.trim())
            && let Some(offer) = crate::document_viewer::link_download_offer(&url, name, None)
        {
            self.file_saves.push_back((offer, None));
            return true;
        }
        false
    }

    /// Back or forward to a page: it opens where it was scrolled when it was left, as in
    /// other browsers. Applies to the next page that loads; the place is kept while the
    /// page grows (pictures and fonts loading) for up to ten seconds, and given up when the
    /// user scrolls or the page asks for `history.scrollRestoration = "manual"`.
    pub fn restore_scroll_on_next_load(&mut self, x: f32, y: f32) {
        self.scroll_restore_next = (x.is_finite() && y.is_finite() && (x > 0.5 || y > 0.5)).then_some((x.max(0.0), y.max(0.0)));
    }

    /// CSS Scroll Anchoring: picks the text or picture at the top of the screen, from the
    /// layout about to be replaced. Not at the top of the page (a new banner there shows),
    /// and never inside `overflow-anchor: none` or fixed and absolute boxes.
    fn select_scroll_anchor(&mut self) {
        use crate::compositor::{AnchorCandidate, CompositorPoint, CompositorRect, CompositorSize};
        use nirvana_style::values::Position;
        if self.anchor_picked_at == Some((self.scroll_x, self.scroll_y)) {
            return;
        }
        let Some(root) = self.layout_root.as_ref() else { return };
        self.anchor_picked_at = Some((self.scroll_x, self.scroll_y));
        let scale = self.render_scale();
        let scroll = CompositorPoint::new(self.scroll_x, self.scroll_y);
        let view = CompositorSize::new(self.width as f32 / scale, self.height as f32 / scale);
        if self.scroll_y <= 0.5 {
            self.scroll_anchor.clear();
            return;
        }
        let styles = self.style_tree.clone();
        let (top, bottom) = (self.scroll_y, self.scroll_y + view.height);
        let mut candidates = Vec::new();
        let mut stack = vec![(root, 0u32, false)];
        while let Some((b, depth, excluded)) = stack.pop() {
            let id = b.node_id();
            let excluded = excluded
                || matches!(b.position_mode, Position::Fixed | Position::Absolute)
                || id.is_some_and(|id| {
                    styles.as_ref().and_then(|t| t.get_style(id)).is_some_and(|c| c.overflow_anchor_none)
                });
            if excluded {
                continue;
            }
            let r = b.dimensions.border_box();
            let leaf = b.children.is_empty();
            if let Some(id) = id
                && leaf
                && r.height() > 0.0
                && r.y() < bottom
                && r.y() + r.height() > top
            {
                candidates.push(AnchorCandidate {
                    node_id: u64::from(id.raw()),
                    rect: CompositorRect::new(r.x(), r.y(), r.width(), r.height()),
                    is_visible: true,
                    is_excluded: false,
                    depth,
                    has_content: b.text_content.is_some() || b.intrinsic_size.is_some(),
                });
            }
            stack.extend(b.children.iter().map(|c| (c, depth + 1, false)));
        }
        self.scroll_anchor.select_anchor(scroll, view, &candidates);
    }

    /// After layout: scrolls by however far the anchor moved.
    fn apply_scroll_anchor(&mut self) {
        use crate::compositor::{CompositorPoint, CompositorRect};
        if self.last_metrics.layout_reused {
            return;
        }
        self.anchor_picked_at = None;
        let Some(anchor) = self.scroll_anchor.active_anchor() else { return };
        let Some(root) = self.layout_root.as_ref() else { return };
        let mut found = None;
        let mut stack = vec![root];
        while let Some(b) = stack.pop() {
            if b.children.is_empty() && b.node_id().is_some_and(|id| u64::from(id.raw()) == anchor.node_id) {
                let r = b.dimensions.border_box();
                found = Some(CompositorRect::new(r.x(), r.y(), r.width(), r.height()));
                break;
            }
            stack.extend(b.children.iter());
        }
        let Some(rect) = found else {
            self.scroll_anchor.clear();
            return;
        };
        let (mx, my) = self.max_scroll();
        let adjust = self.scroll_anchor.compute_adjustment(
            &[(anchor.node_id, rect)],
            CompositorPoint::new(self.scroll_x, self.scroll_y),
            CompositorPoint::new(mx, my),
        );
        if let Some(a) = adjust {
            self.scroll_to(self.scroll_x + a.delta_x, self.scroll_y + a.delta_y);
        }
    }

    /// Scrolls toward the place being restored, once the page is tall enough.
    fn apply_scroll_restore(&mut self) {
        let Some((x, y, since)) = self.scroll_restore.take() else { return };
        if since.elapsed() > std::time::Duration::from_secs(10) {
            return;
        }
        let manual = self
            .js_runtime
            .as_mut()
            .and_then(|js| js.eval("history.scrollRestoration").ok())
            .is_some_and(|v| v.trim_matches('"') == "manual");
        if manual {
            return;
        }
        self.scroll_to(x, y);
        let reached = (self.scroll_x - x).abs() < 1.0 && (self.scroll_y - y).abs() < 1.0;
        if !reached {
            self.scroll_restore = Some((x, y, since));
        }
    }

    /// Ends Find in page: the highlights go.
    pub fn clear_find(&mut self) {
        self.find_in_page("", 0);
    }

    /// Reader view: the page's article, found the way Firefox's Readability finds it (text
    /// density and link density of each container, with class and id hints), kept with its
    /// pictures (lazy-loaded ones too), lists, quotes, code, tables and links, and headed by
    /// its title, author and date. Its addresses are made whole against the page. Pages with
    /// no article fall back to their headings and paragraphs; `None` when there is no text.
    pub fn extract_reader_html(&self) -> Option<String> {
        let dom = self.dom.as_ref()?;
        let article = nirvana_ipc::reader_find::ReaderModeExtractor::default().extract(dom);
        let (title, byline, body_html) = match article {
            Some(doc) => {
                let mut byline = Vec::new();
                if let Some(b) = doc.byline.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
                    byline.push(escape_html(b));
                }
                if let Some(d) = doc.published_time.as_deref().and_then(reader_date) {
                    byline.push(escape_html(&d));
                }
                let body = drop_leading_title(&demote_h1(&doc.content_html), &doc.title);
                (doc.title, byline.join(" · "), body)
            }
            None => {
                let mut sections = Vec::new();
                collect_reader_blocks(dom, dom.root_id(), &mut sections);
                if sections.is_empty() {
                    return None;
                }
                let title = self.page_title.clone().unwrap_or_else(|| "Reader View".to_string());
                (title, String::new(), sections.join("\n"))
            }
        };
        // The reader page is shown without the article's address as its base, so its
        // pictures and links carry whole addresses (against the page's `<base>`).
        let page_base = self.current_url.as_deref().and_then(|u| Url::parse(u).ok()).map(|u| {
            let mut stack = vec![dom.root_id()];
            while let Some(n) = stack.pop() {
                if dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("base"))
                    && let Some(href) = dom.get_attribute(n, "href")
                    && let Ok(b) = u.join(href.trim())
                {
                    return b;
                }
                stack.extend(dom.children(n).into_iter().rev());
            }
            u
        });
        let body_html = match page_base.as_ref() {
            Some(b) => absolutize_reader_urls(&body_html, b),
            None => body_html,
        };
        let byline_html = if byline.is_empty() { String::new() } else { format!("<p class=\"reader-byline\">{byline}</p>") };
        let escaped_title = escape_html(&title);
        Some(format!(
            "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>{escaped_title}</title>\
            <style>\
            body {{ padding: 18px; background-color: #FAF9F5; color: #191918; font-size: 17px; line-height: 1.6; }}\
            h1 {{ font-size: 24px; color: #191918; margin-bottom: 12px; }}\
            h2 {{ font-size: 20px; color: #191918; margin-top: 16px; margin-bottom: 8px; }}\
            p {{ margin-top: 10px; margin-bottom: 10px; }}\
            img {{ max-width: 100%; height: auto; }}\
            figure {{ margin: 16px 0; }} figcaption {{ font-size: 14px; color: #6B6A66; }}\
            pre {{ overflow-x: auto; background: #F0EEE8; padding: 10px; font-size: 14px; }}\
            table {{ border-collapse: collapse; }} td, th {{ border: 1px solid #DDD9CF; padding: 4px 8px; }}\
            .reader-badge {{ font-size: 12px; color: #D97757; margin-bottom: 6px; font-weight: bold; }}\
            .reader-byline {{ font-size: 14px; color: #6B6A66; margin-top: -4px; }}\
            </style></head><body>\
            <div class=\"reader-badge\">NIRVANA READER VIEW</div>\
            <h1>{escaped_title}</h1>\
            {byline_html}\
            {body_html}\
            </body></html>"
        ))
    }

    /// Returns extracted plain-text snippet of the active document (used for challenge checks & previews).
    pub fn page_text_snippet(&self, max_chars: usize) -> String {
        let Some(ref dom) = self.dom else {
            return String::new();
        };
        let mut buf = String::new();
        collect_visible_text(dom, dom.root_id(), &mut buf, max_chars);
        buf
    }

    /// Returns reference to the sovereign AdBlock engine.
    #[inline]
    pub fn adblock_engine(&self) -> std::rc::Rc<std::cell::RefCell<nirvana_adblock::AdBlockEngine>> {
        self.adblock.clone()
    }

    /// Returns the total number of blocked ad and tracker requests.
    #[inline]
    pub fn blocked_requests_count(&self) -> u64 {
        self.adblock.borrow().blocked_count()
    }

    /// Enables or disables ad blocking globally.
    #[inline]
    pub fn set_adblock_enabled(&mut self, enabled: bool) {
        self.adblock.borrow_mut().set_enabled(enabled);
    }

    /// Returns true if ad blocking is currently active.
    #[inline]
    pub fn is_adblock_enabled(&self) -> bool {
        self.adblock.borrow().is_enabled()
    }

    /// Dynamically parses and registers a custom AdBlock Plus / uBlock filter rule.
    pub fn add_adblock_rule(&mut self, rule: &str) {
        self.adblock.borrow_mut().add_rule(rule);
        if !self.custom_ad_rules.iter().any(|r| r == rule) {
            self.custom_ad_rules.push(rule.to_string());
        }
    }

    /// Captures a lock-free network configuration snapshot for off-thread navigation prefetching.
    pub fn create_nav_snapshot(&self, url_str: &str) -> NavSnapshot {
        let initial_cookie = Url::parse(url_str.trim())
            .ok()
            .and_then(|u| self.cookie_jar.borrow().get_cookie_header_value(&u, true));
        NavSnapshot {
            loader: self.loader.clone(),
            desktop_mode: self.desktop_mode,
            https_only: self.https_only,
            js_enabled: self.js_enabled,
            do_not_track: self.do_not_track,
            adblock_enabled: self.adblock.borrow().is_enabled(),
            custom_ad_rules: self.custom_ad_rules.clone(),
            initial_cookie,
            counters: self.counters.clone(),
            limits: *self.budget.limits(),
            viewport_w: (self.width as f32 / self.scale_factor).max(10.0),
            viewport_h: (self.height as f32 / self.scale_factor).max(10.0),
            defer_images: self.background_images,
            image_governor: self.image_governor.clone(),
            post: self.take_form_post_for(url_str),
        }
    }

    /// The POST body for a navigation to `url_str`, when a form submitted just now (by a
    /// tap or by script) asked for one. Taken once; stale ones (older than a minute) are
    /// dropped so a later visit to the same URL is a plain GET.
    fn take_form_post_for(&self, url_str: &str) -> Option<NavPost> {
        let same = |a: &str| a.trim() == url_str.trim();
        if let Some(js) = self.js_runtime.as_ref()
            && let Some(fp) = js.take_pending_form_post()
        {
            let (content_type, body) = crate::interaction::encode_form_values(
                &fp.enctype,
                &fp.entries,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as u64),
            );
            let resolved = Url::parse(&fp.url).map(|u| u.as_str().to_string()).unwrap_or(fp.url);
            *self.pending_form_post.borrow_mut() =
                Some((resolved, NavPost { content_type, body }, std::time::Instant::now()));
        }
        let mut slot = self.pending_form_post.borrow_mut();
        let fresh = slot.as_ref().is_some_and(|(_, _, at)| at.elapsed() < std::time::Duration::from_secs(60));
        if !fresh {
            *slot = None;
            return None;
        }
        if slot.as_ref().is_some_and(|(u, _, _)| same(u) || Url::parse(url_str.trim()).is_ok_and(|p| p.as_str() == *u)) {
            return slot.take().map(|(_, p, _)| p);
        }
        None
    }

    /// Resets the count of blocked requests.
    #[inline]
    pub fn reset_blocked_count(&self) {
        self.adblock.borrow().reset_blocked_count();
    }

    /// Returns the high-resolution performance metrics from the most recent rendering cycle.
    #[inline]
    pub fn frame_metrics(&self) -> FrameMetrics {
        self.last_metrics
    }

    /// HTTP status of the most recent main-document navigation (0 if not over HTTP).
    #[inline]
    pub fn last_http_status(&self) -> u16 {
        self.last_http_status
    }

    /// Returns the current viewport dimensions (width, height).
    #[inline]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns a direct byte slice reference to the 32-bit RGBA framebuffer pixels.
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        &self.canvas.pixels
    }

    /// Returns true when the engine currently owns a rasterized framebuffer.
    ///
    /// A released framebuffer keeps the DOM, JavaScript realm, cookie jar, and scroll
    /// offset alive; only the ~`width * height * 4` pixel buffer is dropped.
    #[inline]
    pub fn has_framebuffer(&self) -> bool {
        !self.canvas.pixels.is_empty()
    }

    /// Releases the rasterized framebuffer to reclaim memory while keeping all page state.
    ///
    /// Used by tab selection so that only the visible tab holds a pixel buffer.
    pub fn release_framebuffer(&mut self) {
        self.canvas = Canvas::new(0, 0);
        self.last_blit_scroll_px = None;
        self.canvas_paint_params = None;
    }

    /// Allocates the framebuffer again when it was released and re-rasterizes the document.
    pub fn ensure_framebuffer(&mut self) {
        if self.has_framebuffer() && !self.framebuffer_dirty {
            return;
        }
        if self.framebuffer_dirty
            && let Some(ref list) = self.display_list
        {
            if self.canvas.width != self.width || self.canvas.height != self.height {
                self.canvas = Canvas::new(self.width, self.height);
            }
            let s = self.render_scale();
            if !self.gpu.paint(&mut self.canvas, list, -self.scroll_x, -self.scroll_y, s, self.canvas_bg) {
                self.canvas.clear_with_color(self.canvas_bg);
                self.canvas.render_display_list_with_scale(list, -self.scroll_x, -self.scroll_y, s);
            }
            self.framebuffer_dirty = false;
            self.last_blit_scroll_px = Some(((self.scroll_x * s).round() as i64, (self.scroll_y * s).round() as i64));
            self.canvas_paint_params = Some((s.to_bits(), self.canvas_bg, nirvana_font::font_generation()));
            return;
        }
        self.framebuffer_dirty = false;
        if self.dom.is_some() {
            self.render_guarded();
        } else {
            self.canvas = Canvas::new(self.width, self.height);
        }
    }

    /// Replaces the engine's sovereign cookie jar, e.g. to share one jar across all
    /// non-private tabs of a session while private tabs keep a throwaway jar.
    pub fn set_cookie_jar(
        &mut self,
        jar: std::rc::Rc<std::cell::RefCell<nirvana_net::cookie::CookieJar>>,
    ) {
        self.cookie_jar = jar;
    }

    /// Uses the profile's shared site-permission decisions (private tabs keep a store that
    /// blocks everything).
    pub fn set_site_permissions(
        &mut self,
        store: std::rc::Rc<std::cell::RefCell<nirvana_js::SitePermissions>>,
    ) {
        self.site_permissions = store.clone();
        if let Some(js) = self.js_runtime.as_mut() {
            js.set_permission_stores(store, self.page_requests.clone());
        }
    }

    /// The site-permission decisions this tab uses.
    pub fn site_permissions(&self) -> std::rc::Rc<std::cell::RefCell<nirvana_js::SitePermissions>> {
        self.site_permissions.clone()
    }

    /// Takes what the page is waiting on the app for, as JSON, or `None` when nothing is
    /// waiting:
    /// `{"prompts":[{"origin","kind"}],"notifications":[{"id","origin","title","body","icon","tag","silent"}],"closed":[id]}`.
    ///
    /// Show each prompt and report the answer with [`NirvanaEngine::answer_permission`];
    /// show each notification and report clicks with [`NirvanaEngine::notification_event`].
    pub fn take_site_requests_json(&mut self) -> Option<String> {
        let mut out = self.page_requests.borrow_mut();
        if out.is_empty() {
            return None;
        }
        let prompts = out.take_prompts();
        let notes = out.take_notifications();
        let closed = out.take_closed();
        drop(out);
        let mut json = String::from("{\"prompts\":[");
        for (i, (origin, kind)) in prompts.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                "{{\"origin\":\"{}\",\"kind\":\"{}\"}}",
                crate::sandbox::json_escape(origin),
                crate::sandbox::json_escape(kind)
            ));
        }
        json.push_str("],\"notifications\":[");
        for (i, n) in notes.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                "{{\"id\":{},\"origin\":\"{}\",\"title\":\"{}\",\"body\":\"{}\",\"icon\":\"{}\",\"tag\":\"{}\",\"silent\":{}}}",
                n.id,
                crate::sandbox::json_escape(&n.origin),
                crate::sandbox::json_escape(&n.title),
                crate::sandbox::json_escape(&n.body),
                crate::sandbox::json_escape(&n.icon),
                crate::sandbox::json_escape(&n.tag),
                n.silent
            ));
        }
        json.push_str("],\"closed\":[");
        json.push_str(&closed.iter().map(u64::to_string).collect::<Vec<_>>().join(","));
        json.push_str("]}");
        Some(json)
    }

    /// Records the user's answer to a permission prompt (`None` = dismissed without
    /// choosing, so the site may ask again on a later visit) and resolves the page's
    /// pending `requestPermission()` promises. Returns true when the page is still on that
    /// origin and was told.
    pub fn answer_permission(&mut self, origin: &str, kind: &str, granted: Option<bool>) -> bool {
        if !nirvana_js::permissions::KNOWN_PERMISSIONS.contains(&kind) {
            return false;
        }
        self.site_permissions.borrow_mut().set(origin, kind, granted);
        let page_origin = self
            .current_url
            .as_deref()
            .and_then(|u| Url::parse(u).ok())
            .map(|u| nirvana_net::security::Origin::from_url(&u).storage_key());
        if page_origin.as_deref() != Some(origin) {
            return false;
        }
        let script = format!(
            "typeof __nirvanaPermissionAnswered === 'function' && __nirvanaPermissionAnswered('{kind}')"
        );
        self.evaluate_js(&script).is_ok()
    }

    /// Tells the page that the user clicked (`"click"`) or dismissed (`"close"`) one of its
    /// notifications. Returns true when the page still knew the notification.
    pub fn notification_event(&mut self, id: u64, event: &str) -> bool {
        let event = if event == "click" { "click" } else { "close" };
        let script = format!(
            "typeof __nirvanaNotificationEvent === 'function' && __nirvanaNotificationEvent({id}, '{event}')"
        );
        self.evaluate_js(&script).as_deref() == Ok("true")
    }

    /// Replaces the whole Web Storage backend, e.g. to give a rebuilt tab back the
    /// `sessionStorage` it had before it was frozen.
    pub fn set_storage_backend(
        &mut self,
        backend: std::rc::Rc<std::cell::RefCell<nirvana_js::storage::StorageBackend>>,
    ) {
        self.storage_backend = backend;
    }

    /// Makes this tab's `localStorage` the shared `store` (every non-private tab of a
    /// profile uses one store, so values are shared across tabs and survive a tab being
    /// frozen). This tab keeps its own `sessionStorage`, which starts empty.
    pub fn set_local_store(
        &mut self,
        store: std::rc::Rc<std::cell::RefCell<nirvana_js::LocalStore>>,
    ) {
        let backend = nirvana_js::storage::StorageBackend::with_local_store(store);
        self.storage_backend = std::rc::Rc::new(std::cell::RefCell::new(backend));
    }

    /// Clears the in-memory decoded image cache, freeing bitmap buffers.
    /// Returns `(stylesheet_count, rules, background_declarations)` for diagnostics.
    pub fn stylesheet_stats(&self) -> (usize, usize, usize) {
        let mut rules = 0usize;
        let mut backgrounds = 0usize;
        for sheet in self.stylesheets.iter().chain(self.external_stylesheets.iter()) {
            for rule in &sheet.rules {
                rules += 1;
                backgrounds += rule
                    .declarations
                    .iter()
                    .filter(|d| d.name.starts_with("background"))
                    .count();
            }
        }
        for sheet in self.external_stylesheets.iter() {
            let _ = sheet;
        }
        (
            self.stylesheets.len() + self.external_stylesheets.len(),
            rules,
            backgrounds,
        )
    }

    /// Writes the current framebuffer to a PNG file (debugging / probes / Android export).
    pub fn save_png<P: AsRef<std::path::Path>>(&self, path: P) -> Result<(), std::io::Error> {
        self.canvas.save_png(path)
    }

    /// Returns the display list produced by the most recent render pass, if any.
    pub fn display_list(&self) -> Option<&DisplayList> {
        self.display_list.as_deref()
    }

    pub fn clear_image_cache(&mut self) {
        self.images.borrow_mut().clear();
        self.animated.clear();
        self.image_governor.lock().unwrap_or_else(|e| e.into_inner()).release_tab(1);
        self.css_timeline.reset();
        self.images.borrow_mut().shrink_to_fit();
    }

    /// Releases excess capacity held by internal collections.
    pub fn shrink_to_fit(&mut self) {
        self.images.borrow_mut().shrink_to_fit();
        if let Some(v) = std::rc::Rc::get_mut(&mut self.stylesheets) {
            v.shrink_to_fit();
        }
        self.external_stylesheets.shrink_to_fit();
        self.input_buffers.shrink_to_fit();
    }

    /// Returns the current loaded document URL string, if any.
    #[inline]
    pub fn current_url(&self) -> Option<&str> {
        self.current_url.as_deref()
    }

    /// Returns a reference to the loaded DOM tree, if any.
    #[inline]
    pub fn dom(&self) -> Option<&DomTree> {
        self.dom.as_ref()
    }

    /// Returns a reference to the computed layout root box, if any.
    #[inline]
    pub fn layout_root(&self) -> Option<&LayoutBox> {
        self.layout_root.as_ref()
    }

    /// Returns a reference to the computed style tree, if any.
    #[inline]
    pub fn style_tree(&self) -> Option<&StyleTree> {
        self.style_tree.as_deref()
    }

    /// The author stylesheets the last style pass cascaded, in order (for diagnostics).
    pub fn author_stylesheets(&self) -> &[StyleSheet] {
        &self.stylesheets
    }

    /// Returns the first `NodeId` whose element matches the given class name.
    pub fn find_node_by_class(&self, class_name: &str) -> Option<NodeId> {
        let dom = self.dom.as_ref()?;
        let mut stack = vec![dom.root_id()];
        while let Some(node_id) = stack.pop() {
            if let Some(node) = dom.get_node(node_id)
                && let NodeData::Element(ref elem) = node.data
                && let Some(classes) = elem.get_attribute("class")
                && classes.split_whitespace().any(|c| c == class_name)
            {
                return Some(node_id);
            }
            for child in dom.children(node_id) {
                stack.push(child);
            }
        }
        None
    }

    /// Checks if a given DOM node is present in the computed layout tree.
    pub fn is_node_in_layout(&self, node_id: NodeId) -> bool {
        if let Some(ref root) = self.layout_root {
            find_box_for_node(root, node_id).is_some()
        } else {
            false
        }
    }

    /// Loads and parses an HTML document string, with optional user/author CSS.
    ///
    /// The document is parsed under the DOM node budget of the active profile; markup past
    /// the cap is dropped and recorded as a `budget_exhausted` reason, and the kept prefix
    /// still renders.
    pub fn load_html(&mut self, html: &str, css: Option<&str>) {
        self.url_change = None;
        self.budget = ResourceBudget::new(BudgetLimits::for_profile(self.sandbox_profile));
        self.last_budget_report = None;

        let parse_start = std::time::Instant::now();
        let (mut dom, dom_truncated) = parse_html_with_options(
            html,
            ParseOptions {
                scripting: self.js_enabled,
                max_nodes: self.budget.limits().max_dom_nodes,
            },
        );
        if dom_truncated {
            let dropped = html.len().saturating_sub(dom.nodes().count());
            self.budget.record_dom_truncation(dropped.max(1));
        }
        let pruned = prune_dom_tree(&mut dom, self.budget.limits().max_dom_nodes);
        if pruned > 0 {
            self.budget.record_dom_truncation(pruned);
        }
        nirvana_html::hydrate_lazy_media(&mut dom);
        dom.promote_declarative_shadow_roots();
        self.record_budget_exhaustion();
        self.last_metrics.parse_time_ms = parse_start.elapsed().as_secs_f32() * 1000.0;
        self.page_title = discover_title(&dom);
        self.images.borrow_mut().clear();
        self.animated.clear();
        self.image_governor.lock().unwrap_or_else(|e| e.into_inner()).release_tab(1);
        self.css_timeline.reset();
        self.failed_bg_urls.clear();
        self.images_cache_dirty = true;
        self.fetch_and_decode_images(&dom, None);
        self.stylesheets = std::rc::Rc::new(Vec::new());
        self.style_flush.borrow_mut().sheets = self.stylesheets.clone();
        self.sheets_gen += 1;
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.scroll_restore = self.scroll_restore_next.take().map(|(x, y)| (x, y, std::time::Instant::now()));
        self.scroll_anchor.clear();
        self.display_list = None;
        self.last_blit_scroll_px = None;
        self.canvas_paint_params = None;
        self.csp_policy = None;
        self.focused_element = None;
        self.composition = None;
        self.find_state = None;
        self.script_focus_seen = None;
        self.hovered_element = None;
        self.target_element = None;
        self.pending_select_picker = None;
        self.open_select_picker = None;
        self.drag = None;
        self.pending_file_chooser = None;
        self.open_file_chooser = None;
        self.pending_value_picker = None;
        self.open_value_picker = None;
        self.slider_drag = None;
        self.input_buffers.clear();

        self.content_is_app_html = true;
        self.update_page_zoom(&dom);
        let (vw, vh) = self.css_viewport();
        self.last_media_viewport = (vw, vh);
        self.external_stylesheets.clear();
        self.external_stylesheet_sources.clear();
        self.external_stylesheet_urls.clear();
        self.attempted_stylesheet_urls.clear();
        self.inline_css_cache.clear();
        self.failed_dom_image_urls.clear();
        self.loaded_image_nodes.clear();
        self.errored_image_nodes.clear();
        self.executed_scripts.clear();
        self.cancel_background_images();
        self.author_css_source = css.map(|s| s.to_string());
        self.author_css = css.map(|s| parse_css_for_viewport(s, vw, vh));
        self.rebuild_stylesheets(&dom);

        let shared_dom = std::rc::Rc::new(std::cell::RefCell::new(dom));
        // The current URL is the document's base; keep it so a reload of a crashed page
        // keeps the address bar and the storage partition stable.
        let url_str = self
            .current_url
            .clone()
            .unwrap_or_else(|| "about:blank".to_string());
        let origin = match Url::parse(&url_str) {
            Ok(u) => nirvana_net::security::Origin::from_url(&u).storage_key(),
            Err(_) => "null".to_string(),
        };
        self.cookie_jar.borrow_mut().set_top_level_site(Url::parse(&url_str).ok().as_ref());

        let mut js = nirvana_js::JsRuntime::with_full_context_and_hub(
            shared_dom.clone(),
            self.storage_backend.clone(),
            &origin,
            self.cookie_jar.clone(),
            &url_str,
            self.storage_hub.clone(),
        );
        js.set_counters(self.counters.clone());
        let (vw, vh) = self.css_viewport();
        js.set_viewport(vw, vh);
        self.install_js_request_filter(&mut js);
        self.page_requests.borrow_mut().new_page();
        js.set_permission_stores(self.site_permissions.clone(), self.page_requests.clone());
        self.connect_animation_host(&js, &shared_dom);
        self.connect_canvas_backend(&js);
        self.connect_dialog_handler(&js, &url_str);
        self.run_document_start_scripts(&mut js);

        let base_url = self.current_url.clone();
        if self.js_enabled {
            self.fetch_and_run_scripts(&shared_dom, base_url.as_deref(), &mut js);
        }

        let scripted_dom = shared_dom.borrow().clone();
        if js.has_mutated() {
            // Scripts may have added <style> elements (or removed them) during load.
            self.rebuild_stylesheets(&scripted_dom);
        }
        self.dom = Some(scripted_dom);
        self.shared_dom = Some(shared_dom);
        js.clear_mutated();
        if let Some(old) = self.js_runtime.replace(js) {
            self.retire_js_runtime(old);
        }
    }

    /// Keeps the script realm of a page that was replaced, to be torn down later on an
    /// idle tick (see [`Self::retired_js_runtimes`]). Its workers stop now, so the old
    /// page runs nothing in the background meanwhile.
    /// Builds a committed page's script realm over its DOM and connects it to the engine.
    fn create_page_realm(
        &self,
        shared_dom: &std::rc::Rc<std::cell::RefCell<DomTree>>,
        realm: &PendingRealm,
        final_url_str: &str,
    ) -> nirvana_js::JsRuntime {
        let mut js = nirvana_js::JsRuntime::with_full_context_and_hub(
            shared_dom.clone(),
            self.storage_backend.clone(),
            &realm.origin,
            self.cookie_jar.clone(),
            final_url_str,
            self.storage_hub.clone(),
        );
        js.set_counters(self.counters.clone());
        js.set_cross_origin_isolated(realm.cross_origin_isolated);
        let (vw, vh) = self.css_viewport();
        js.set_viewport(vw, vh);
        self.install_js_request_filter(&mut js);
        js.set_permission_stores(self.site_permissions.clone(), self.page_requests.clone());
        self.connect_animation_host(&js, shared_dom);
        self.connect_canvas_backend(&js);
        self.connect_dialog_handler(&js, final_url_str);
        self.run_document_start_scripts(&mut js);
        js
    }

    /// Builds the script realm of the page committed last, when its commit left that for
    /// after the first frame. The app calls it on the thread that committed the page (whose
    /// preludes the start-up warm-up compiled) once that frame is on screen, inside the
    /// wait before the scripts run; [`Self::run_pending_page_scripts`] builds it itself if
    /// that has not happened. Returns whether it built one.
    pub fn prepare_pending_realm(&mut self) -> bool {
        let Some(pending) = self.pending_page_scripts.as_ref() else { return false };
        if pending.js.is_some() {
            return false;
        }
        let js = self.create_page_realm(&pending.shared_dom, &pending.realm, &pending.final_url_str);
        if let Some(pending) = self.pending_page_scripts.as_mut() {
            pending.js = Some(js);
        }
        true
    }

    /// Whether the page committed last still waits for its script realm to be built.
    pub fn pending_realm_deferred(&self) -> bool {
        self.pending_page_scripts.as_ref().is_some_and(|p| p.js.is_none())
    }

    fn retire_js_runtime(&mut self, mut js: nirvana_js::JsRuntime) {
        js.shut_down_background_work();
        self.retired_js_runtimes.push(js);
        // Rapid navigation: keep at most two waiting, so memory stays bounded.
        while self.retired_js_runtimes.len() > 2 {
            drop(self.retired_js_runtimes.remove(0));
        }
    }

    /// Prepares the calling thread to commit pages: compiles the script environment that
    /// every page gets (the preludes are cached per thread) and warms the style, font and
    /// paint caches with a tiny page. The app runs it on its network thread at start-up,
    /// where pages are committed, so the first page skips that one-time work.
    pub fn warm_up_script_environment() {
        // Process-wide parts (the user-agent style sheet, the system font list and the
        // default face) on a helper thread, in parallel with the per-thread work.
        let shared = std::thread::Builder::new()
            .name("nirvana-warmup".into())
            .spawn(|| {
                let _ = nirvana_style::user_agent::user_agent_stylesheet();
                let _ = nirvana_font::registry::default_resolved();
            })
            .ok();
        // One small page through style, layout and paint on this thread. Its script realm
        // (built even with scripts off) compiles the DOM and Web API preludes into this
        // thread's cache, and the first real page finds the font faces, glyph caches and
        // per-thread style state ready.
        let mut engine = NirvanaEngine::new(64, 64);
        engine.set_js_enabled(false);
        engine.load_html(WARM_UP_PAGE, None);
        engine.render();
        if let Some(handle) = shared {
            let _ = handle.join();
        }
    }

    /// Tears down the script realms of replaced pages (see `retire_js_runtime`).
    pub fn drop_retired_js_runtimes(&mut self) {
        self.retired_js_runtimes.clear();
    }

    /// How many replaced pages' script realms still wait to be torn down.
    pub fn retired_js_runtime_count(&self) -> usize {
        self.retired_js_runtimes.len()
    }

    #[cfg(target_os = "android")]
    #[allow(unsafe_code)]
    fn log_android(msg: &str) {
        use std::ffi::CString;
        unsafe extern "C" {
            fn __android_log_print(
                prio: std::os::raw::c_int,
                tag: *const std::os::raw::c_char,
                fmt: *const std::os::raw::c_char,
                ...
            ) -> std::os::raw::c_int;
        }
        let tag = CString::new("NirvanaEngine").unwrap_or_default();
        let fmt = CString::new("%s").unwrap_or_default();
        let message = CString::new(msg).unwrap_or_default();
        unsafe {
            __android_log_print(6, tag.as_ptr(), fmt.as_ptr(), message.as_ptr());
        }
    }

    #[cfg(not(target_os = "android"))]
    fn log_android(msg: &str) {
        eprintln!("[NirvanaEngine] {msg}");
    }

    fn build_request_headers<'a>(&self, cookie_val: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
        let mut h = Vec::new();
        h.push(("User-Agent", if self.desktop_mode { DESKTOP_UA } else { MOBILE_UA }));
        if self.do_not_track {
            h.push(("DNT", "1"));
        }
        if let Some(c) = cookie_val {
            h.push(("Cookie", c));
        }
        h
    }

    /// Navigates to a given URL string, resolving redirects, stylesheets, images, and scripts.
    pub fn navigate(&mut self, url_str: &str) -> Result<(), String> {
        self.url_change = None;
        self.loading_progress.start_navigation(url_str, 0.0);
        self.web_vitals.reset(0.0, self.width as f32, self.height as f32);
        self.diag_ring.log_navigation_phase(
            url_str,
            0.0,
            crate::loading_metrics::NavigationPhase::Connecting,
            0.05,
        );
        let snap = self.create_nav_snapshot(url_str);
        let started = std::time::Instant::now();
        let fetched = fetch_navigation_offline_safe(url_str, &snap);
        let fetch_ms = started.elapsed().as_secs_f64() * 1000.0;
        let profile = std::env::var_os("NIRVANA_PROFILE").is_some();
        if profile {
            eprintln!("PROFILE navigation fetch: {} ms", started.elapsed().as_millis());
        }
        match fetched {
            Ok(prepared) => {
                self.web_vitals.record_ttfb(fetch_ms);
                self.loading_progress.on_headers_received(prepared.http_status, None, fetch_ms);
                self.clear_crash();
                let applied = std::time::Instant::now();
                self.apply_prepared_navigation(prepared);
                let total_ms = started.elapsed().as_secs_f64() * 1000.0;
                // A blocking load has no idle ticks to come: the old page goes now that
                // the new one is fully loaded (and its time is not counted in the load).
                self.drop_retired_js_runtimes();
                self.loading_progress.on_complete(total_ms);
                self.web_vitals.record_load(total_ms);
                self.diag_ring.log_web_vitals(url_str, total_ms, &self.web_vitals.snapshot());
                if profile {
                    eprintln!("PROFILE apply navigation: {} ms", applied.elapsed().as_millis());
                }
                Ok(())
            }
            Err(e) => {
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                self.loading_progress.cancel(crate::loading_metrics::StopReason::NetworkError, elapsed_ms);
                self.last_nav_error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Commits an off-thread `PreparedNavigation` into engine state and renders the page.
    pub fn apply_prepared_navigation(&mut self, nav: PreparedNavigation) {
        if nav.download.is_some() {
            self.pending_download = nav.download;
            return;
        }
        self.begin_prepared_navigation(nav, false);
        self.run_pending_page_scripts();
    }

    /// The file the last navigation turned out to be, once: the app downloads it.
    pub fn take_download_offer(&mut self) -> Option<String> {
        self.pending_download.take()
    }

    /// Moves the files the page's script asked to save into the engine's queue.
    fn collect_script_downloads(&mut self) {
        let Some(js) = self.js_runtime.as_ref() else { return };
        let asked = js.take_pending_downloads();
        if asked.is_empty() {
            return;
        }
        let base = self.current_url.as_deref().and_then(|u| Url::parse(u).ok());
        for d in asked {
            let Ok(url) = (match &base {
                Some(b) => b.join(d.url.trim()),
                None => Url::parse(d.url.trim()),
            }) else {
                continue;
            };
            let Some(offer) = crate::document_viewer::link_download_offer(&url, &d.name, d.data.as_ref()) else {
                continue;
            };
            self.file_saves.push_back((offer, d.data.map(|(bytes, _)| bytes)));
        }
    }

    /// A file the page asked to save (`<a download>`, a web app's Export button), once, as
    /// JSON (`{"url","filename","mime","size","inline"}`). With `inline` true the file's
    /// bytes are in [`Self::take_script_download_bytes`]; otherwise the app downloads the
    /// address.
    pub fn take_script_download(&mut self) -> Option<String> {
        self.collect_script_downloads();
        let (offer, bytes) = self.file_saves.pop_front()?;
        self.script_download_bytes = bytes;
        Some(offer)
    }

    /// The bytes of the `blob:`/`data:` file [`Self::take_script_download`] returned last.
    pub fn take_script_download_bytes(&mut self) -> Option<Vec<u8>> {
        self.script_download_bytes.take()
    }

    /// Commits a fetched page the way a browser shows one: the parsed HTML and CSS are laid
    /// out and painted at once, and the page's scripts run on the next timer tick
    /// ([`Self::step_timers`]), after that first frame is on screen. A heavy script then
    /// delays only what it changes, not the whole page.
    pub fn apply_prepared_navigation_progressive(&mut self, nav: PreparedNavigation) {
        if nav.download.is_some() {
            self.pending_download = nav.download;
            return;
        }
        self.begin_prepared_navigation(nav, true);
    }

    /// Whether a committed page still has its scripts waiting to run.
    pub fn has_pending_page_scripts(&self) -> bool {
        self.pending_page_scripts.is_some()
    }

    fn begin_prepared_navigation(&mut self, nav: PreparedNavigation, paint_first: bool) {
        let apply_started = std::time::Instant::now();
        self.last_load_breakdown = nav.load_breakdown.clone();
        let nav_url_str = nav.final_url.as_str();
        self.site_policy = self.site_policy_resolver.resolve_policy(&nav_url_str);
        let ms = self.now_sched_ms();
        self.health_hub.notify_navigation(1, nav_url_str, ms);
        // A page that was still waiting for its scripts is replaced before they ran.
        if let Some(js) = self.pending_page_scripts.take().and_then(|p| p.js) {
            self.retire_js_runtime(js);
        }
        // The old page is gone for good: its MediaSource stores (up to
        // `MAX_TRACK_BYTES` per track in the process-wide registry) must not outlive it.
        self.close_page_media_sources();
        self.last_nav_error = None;
        self.budget = ResourceBudget::new(BudgetLimits::for_profile(self.sandbox_profile));
        self.last_budget_report = None;
        for reason in &nav.budget_truncations {
            self.budget.note_reason(reason);
        }
        if let Some(reason) = nav.budget_truncations.first() {
            self.last_budget_report = Some((*reason).to_string());
        }
        self.record_budget_exhaustion();
        self.last_metrics.parse_time_ms = nav.parse_time_ms;
        self.last_http_status = nav.http_status;
        self.page_title = nav.page_title;
        self.csp_policy = nav.csp_policy;
        self.adblock.borrow().add_blocked_count(nav.blocked_delta);

        {
            let mut jar = self.cookie_jar.borrow_mut();
            jar.set_top_level_site(Some(&nav.final_url));
            for (cookie_url, raw_val) in &nav.raw_set_cookies {
                let dom_host = cookie_url.host().unwrap_or("");
                let dom_path = cookie_url.path();
                if let Some(cookie) = nirvana_net::cookie::parse_set_cookie(
                    raw_val,
                    dom_host,
                    nirvana_net::cookie::default_cookie_path(dom_path),
                ) {
                    jar.store(cookie, cookie_url);
                }
            }
        }

        self.images.borrow_mut().clear();
        self.animated.clear();
        self.image_governor.lock().unwrap_or_else(|e| e.into_inner()).release_tab(1);
        self.css_timeline.reset();
        self.failed_bg_urls.clear();
        self.images_cache_dirty = true;
        for (src, canonical, arc_img) in nav.decoded_images {
            self.images.borrow_mut().insert(src, arc_img.clone());
            self.images.borrow_mut().insert(canonical, arc_img);
        }
        for (src, canonical, anim) in nav.animated_images {
            if anim.frames.len() > 1 {
                let frames: Vec<std::sync::Arc<nirvana_gfx::image::DecodedImage>> =
                    anim.frames.iter().map(|f| std::sync::Arc::new(f.image.clone())).collect();
                let delays_ms: Vec<u32> = anim.frames.iter().map(|f| f.duration_ms.max(16)).collect();
                let loop_count = anim.loop_count;
                let second = (canonical != src).then(|| AnimatedState::from_parts(&frames, delays_ms.clone(), loop_count));
                self.animated.insert(src, AnimatedState::from_parts(&frames, delays_ms, loop_count));
                if let Some(second) = second {
                    self.animated.insert(canonical, second);
                }
            }
        }

        self.late_web_fonts = nav.late_web_fonts;
        for (family, weight, italic, bytes) in nav.loaded_web_fonts {
            let _ = nirvana_font::register_web_font(&family, weight, italic, &bytes);
        }

        self.external_stylesheets = nav.external_stylesheets;
        self.external_stylesheet_sources = nav.external_stylesheet_sources;
        self.external_stylesheet_urls = nav.external_stylesheet_urls;
        self.sheet_base_url = Some(nav.final_url.as_str().to_string());
        self.attempted_stylesheet_urls = discover_linked_stylesheets(&nav.dom)
            .into_iter()
            .filter_map(|href| nav.final_url.join(&href).ok().map(|u| u.as_str().to_string()))
            .chain(self.external_stylesheet_urls.iter().cloned())
            .collect();
        self.author_css = None;
        self.author_css_source = None;
        // The prefetch evaluated @media against the device width; a meta viewport that
        // picks another layout width means the sheets are re-evaluated for it.
        self.content_is_app_html = false;
        self.update_page_zoom(&nav.dom);
        let (vw, vh) = self.css_viewport();
        let (dw, dh) = self.device_css_viewport();
        if (vw - dw).abs() >= 1.0 || (vh - dh).abs() >= 1.0 {
            self.external_stylesheets = self
                .external_stylesheet_sources
                .iter()
                .enumerate()
                .map(|(i, src)| {
                    let mut sheet = parse_css_for_viewport(src, vw, vh);
                    if let Some(url) = self.external_stylesheet_urls.get(i) {
                        rebase_sheet_urls(&mut sheet, url);
                    }
                    sheet
                })
                .collect();
        }
        self.last_media_viewport = (vw, vh);
        self.inline_css_cache.clear();
        self.rebuild_stylesheets(&nav.dom);
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.scroll_restore = self.scroll_restore_next.take().map(|(x, y)| (x, y, std::time::Instant::now()));
        self.scroll_anchor.clear();
        self.display_list = None;
        self.last_blit_scroll_px = None;
        self.canvas_paint_params = None;

        let final_url_str = nav.final_url.as_str().to_string();
        let doc_origin = nirvana_net::security::Origin::from_url(&nav.final_url);
        let origin_str = doc_origin.storage_key();
        self.current_url = Some(final_url_str.clone());
        self.focused_element = None;
        self.composition = None;
        self.find_state = None;
        self.script_focus_seen = None;
        self.hovered_element = None;
        self.target_element = None;
        self.pending_select_picker = None;
        self.open_select_picker = None;
        self.drag = None;
        self.pending_file_chooser = None;
        self.open_file_chooser = None;
        self.pending_value_picker = None;
        self.open_value_picker = None;
        self.slider_drag = None;
        self.input_buffers.clear();
        self.failed_dom_image_urls.clear();
        self.loaded_image_nodes.clear();
        self.errored_image_nodes.clear();
        self.executed_scripts.clear();
        self.cancel_background_images();

        let mut nav_dom = nav.dom;
        let pruned = prune_dom_tree(&mut nav_dom, self.budget.limits().max_dom_nodes);
        self.budget.record_dom_truncation(pruned);
        self.record_budget_exhaustion();

        let shared_dom = std::rc::Rc::new(std::cell::RefCell::new(nav_dom));
        self.page_requests.borrow_mut().new_page();
        let realm = PendingRealm { origin: origin_str, cross_origin_isolated: nav.cross_origin_isolated };
        // A progressive commit paints before the page's script realm exists: building it
        // (about 30 ms) waits until that frame is on screen (`prepare_pending_realm`).
        // Document-start scripts are the exception, since they shape the first frame.
        let defer_realm = paint_first && self.document_start_scripts.is_empty();
        let js = if defer_realm {
            None
        } else {
            Some(self.create_page_realm(&shared_dom, &realm, &final_url_str))
        };
        let setup_ms = apply_started.elapsed().as_millis();
        if std::env::var_os("NIRVANA_PROFILE").is_some() {
            eprintln!("PROFILE js setup at {setup_ms} ms (deferred: {defer_realm})");
        }

        let pending = PendingPageScripts {
            js,
            realm,
            script_downloads: nav.script_downloads,
            shared_dom,
            prefetched_modules: nav.prefetched_modules,
            ordered_scripts: nav.ordered_scripts,
            final_url: nav.final_url,
            final_url_str,
            started: apply_started,
        };
        if paint_first {
            // The script-free page, painted now; scripts follow on the next tick.
            self.dom = Some(pending.shared_dom.borrow().clone());
            self.shared_dom = Some(pending.shared_dom.clone());
            if let Some(old) = self.js_runtime.take() {
                self.retire_js_runtime(old);
            }
            self.images_cache_dirty = true;
            self.pending_page_scripts = Some(Box::new(pending));
            self.render_guarded();
            self.first_paint_at = Some(std::time::Instant::now());
            let fp_ms = apply_started.elapsed().as_secs_f64() * 1000.0;
            self.loading_progress.on_first_paint_ready();
            self.web_vitals.record_first_paint(fp_ms);
            self.web_vitals.record_first_contentful_paint(fp_ms);
            self.last_load_breakdown.push_str(&format!(
                " | commit: setup={setup_ms}ms first_render={}ms",
                apply_started.elapsed().as_millis() - setup_ms
            ));
            if std::env::var_os("NIRVANA_PROFILE").is_some() {
                eprintln!("PROFILE progressive first paint at {} ms", apply_started.elapsed().as_millis());
            }
        } else {
            self.pending_page_scripts = Some(Box::new(pending));
        }
    }

    /// Runs the scripts of the page committed last, if they have not run yet (see
    /// [`Self::apply_prepared_navigation_progressive`]), then lays the page out again.
    pub fn run_pending_page_scripts(&mut self) -> bool {
        self.prepare_pending_realm();
        let Some(pending) = self.pending_page_scripts.take() else { return false };
        let PendingPageScripts {
            js,
            realm: _,
            script_downloads,
            shared_dom,
            mut prefetched_modules,
            mut ordered_scripts,
            final_url,
            final_url_str,
            started: apply_started,
        } = *pending;
        let Some(mut js) = js else { return false };
        let scripts_from = self.first_paint_at.map_or(0, |t| t.elapsed().as_millis());
        if let Some(Ok((codes, modules))) = script_downloads.map(std::thread::JoinHandle::join) {
            for (idx, code) in codes {
                if let Some(slot) = ordered_scripts.get_mut(idx) {
                    slot.code = Some(code);
                }
            }
            prefetched_modules.extend(modules);
        }
        // Inputs typed into the script-free page (a search box) stay in the page.
        if self.js_enabled {
            let limits = *self.budget.limits();
            let mut script_budget = ScriptBudget::new(
                limits.frame_script_deadline_ms,
                limits.frame_script_iterations,
                limits.frame_scripts,
            );
            if self.adblock.borrow().is_enabled() {
                let defusers = self.adblock.borrow().defuser_script();
                let _ = js.eval_budgeted(defusers, &mut script_budget);
            }
            // Pass 1: register `<script type="importmap">` and `<link rel="modulepreload">` cache.
            for (mod_url, mod_code) in prefetched_modules {
                js.preload_module_source(&mod_url, mod_code);
            }
            let mut classic_scripts = Vec::new();
            let mut module_scripts = Vec::new();
            for s in ordered_scripts {
                self.executed_scripts.insert(s.node_id);
                match s.kind {
                    ScriptKind::ImportMap => {
                        if let Some(ref json) = s.code {
                            js.register_import_map(json);
                        }
                    }
                    ScriptKind::Classic => classic_scripts.push(s),
                    ScriptKind::Module => module_scripts.push(s),
                }
            }
            // Pass 2: classic scripts in document order.
            let mut script_bytes = 0usize;
            for s in classic_scripts {
                let Some(code) = s.code else { continue };
                if script_bytes + code.len() > 12 * 1024 * 1024 {
                    break;
                }
                script_bytes += code.len();
                js.set_current_script_node(Some(s.node_id));
                js.set_script_name(s.src.as_deref());
                if let Err(err) = js.eval_budgeted(&code, &mut script_budget) {
                    let origin = s.src.as_deref().unwrap_or("inline script");
                    js.report_error(&format!("{origin}: {err}"));
                }
            }
            js.set_current_script_node(None);
            // Pass 3: deferred `<script type="module">` scripts in document order.
            for s in module_scripts {
                if std::env::var_os("NIRVANA_PROFILE").is_some() {
                    eprintln!("PROFILE module {:?}: {} bytes", s.src, s.code.as_ref().map_or(0, |c| c.len()));
                }
                let Some(code) = s.code else { continue };
                if script_bytes + code.len() > 12 * 1024 * 1024 {
                    break;
                }
                script_bytes += code.len();
                let mod_url = s.src.as_deref().and_then(|u| final_url.join(u).ok());
                let mod_url_str = mod_url
                    .as_ref()
                    .map(|u| u.as_str())
                    .unwrap_or_else(|| final_url_str.clone());
                let started = std::time::Instant::now();
                let res = js.eval_module_budgeted(&code, Some(mod_url_str.as_str()), &mut script_budget);
                if std::env::var_os("NIRVANA_PROFILE").is_some() {
                    eprintln!("PROFILE module eval {} ms: {:?}", started.elapsed().as_millis(), res.as_ref().err().map(|e| e.chars().take(300).collect::<String>()));
                }
                if let Err(err) = res {
                    let origin = s.src.as_deref().unwrap_or("inline module");
                    js.report_error(&format!("{origin}: {err}"));
                }
            }
            let ready_started = std::time::Instant::now();
            js.dispatch_dom_content_loaded(Some(&mut script_budget));
            // The window's `load` waits for the first layout (see `fire_window_load`).
            self.window_load_pending = true;
            if std::env::var_os("NIRVANA_PROFILE").is_some() { eprintln!("PROFILE document ready: {} ms (at {} ms)", ready_started.elapsed().as_millis(), apply_started.elapsed().as_millis()); }
            // Scripts that page scripts insert (ads, analytics, widgets) arrive in chained
            // waves that can take many seconds. Give them a short slice, paint the page,
            // and let the timer loop run the rest in small slices after the first paint.
            self.drain_dynamic_scripts_and_styles(
                &shared_dom,
                Some(&final_url_str),
                &mut js,
                &mut script_budget,
                Some(std::time::Instant::now() + FIRST_PAINT_SCRIPT_SLICE),
            );
        }
        if std::env::var_os("NIRVANA_PROFILE").is_some() { eprintln!("PROFILE waves done at {} ms", apply_started.elapsed().as_millis()); }

        let scripted_dom = shared_dom.borrow().clone();
        if js.has_mutated() {
            // Scripts may have added <style> elements (or removed them) during load.
            self.rebuild_stylesheets(&scripted_dom);
            self.images_cache_dirty = true;
        }
        self.dom = Some(scripted_dom);
        self.shared_dom = Some(shared_dom);
        js.clear_mutated();
        if let Some(old) = self.js_runtime.replace(js) {
            self.retire_js_runtime(old);
        }

        let ready_started = std::time::Instant::now();
        self.render_guarded();
        if std::env::var_os("NIRVANA_PROFILE").is_some() { eprintln!("PROFILE first render alone: {} ms", ready_started.elapsed().as_millis()); }
        self.notify_observers_and_image_loads();
        if std::env::var_os("NIRVANA_PROFILE").is_some() { eprintln!("PROFILE first render + observers: {} ms", ready_started.elapsed().as_millis()); }
        Self::log_android(&format!(
            "page scripts ran {scripts_from}..{} ms after first paint",
            self.first_paint_at.map_or(0, |t| t.elapsed().as_millis())
        ));
        true
    }

    /// Records `budget_exhausted` in telemetry when the current document was truncated.
    fn record_budget_exhaustion(&mut self) {
        if self.budget.is_truncated() {
            self.counters.add_budget_truncations(1);
            self.last_budget_report = Some(
                self.budget
                    .reasons()
                    .first()
                    .copied()
                    .unwrap_or("budget_exhausted")
                    .to_string(),
            );
        }
    }

    /// Resizes the viewport and framebuffer canvas.
    pub fn resize(&mut self, width: u32, height: u32) {
        let width = width.clamp(1, 16384);
        let height = height.clamp(1, 16384);
        if self.width == width && self.height == height {
            return;
        }

        self.width = width;
        self.height = height;
        let _ = self
            .smooth_sched
            .on_viewport_resized(width as i64, height as i64);

        if let Some(dom) = self.dom.clone() {
            self.update_page_zoom(&dom);
            self.reparse_stylesheets_if_viewport_changed();
            self.render_guarded();
            self.scroll_to(self.scroll_x, self.scroll_y);
        } else {
            self.canvas = Canvas::new(width, height);
        }
    }

    /// Executes the full styling, layout, and rasterization pipeline onto the canvas.
    /// Pulls the drawing commands of every `<canvas>` changed by script since the last
    /// frame and rasterises each into the image map under its `data-nirvana-canvas` key.
    fn rasterize_canvases(&mut self) {
        let Some(js) = self.js_runtime.as_mut() else {
            return;
        };
        let Ok(dump) = js.eval(
            "typeof __nirvanaCanvasFlush === 'function' ? __nirvanaCanvasFlush() : ''",
        ) else {
            return;
        };
        if dump.is_empty() {
            return;
        }
        let mut current: Option<(String, u32, u32)> = None;
        let mut ops = String::new();
        let mut done: Vec<(String, u32, u32, String)> = Vec::new();
        for line in dump.lines() {
            if let Some(head) = line.strip_prefix("#canvas ") {
                if let Some((key, w, h)) = current.take() {
                    done.push((key, w, h, std::mem::take(&mut ops)));
                }
                let mut parts = head.split(' ');
                let key = parts.next().unwrap_or("").to_string();
                let w = parts.next().and_then(|v| v.parse().ok()).unwrap_or(300);
                let h = parts.next().and_then(|v| v.parse().ok()).unwrap_or(150);
                current = Some((key, w, h));
            } else {
                ops.push_str(line);
                ops.push('\n');
            }
        }
        if let Some((key, w, h)) = current {
            done.push((key, w, h, ops));
        }
        // A canvas drawn into another must be rasterised first, whatever order the page
        // created them in: otherwise the other shows its previous frame (or nothing, on
        // the first). Keys appear in the commands percent-encoded.
        let refs = |ops: &str, key: &str| ops.contains(&format!(" {} ", key.replace(':', "%3A")));
        let mut ordered: Vec<usize> = Vec::with_capacity(done.len());
        fn visit(i: usize, done: &[(String, u32, u32, String)], seen: &mut [u8], out: &mut Vec<usize>, refs: &dyn Fn(&str, &str) -> bool) {
            if seen[i] != 0 {
                return; // done, or on the current path (a cycle keeps page order)
            }
            seen[i] = 1;
            for j in 0..done.len() {
                if j != i && refs(&done[i].3, &done[j].0) {
                    visit(j, done, seen, out, refs);
                }
            }
            seen[i] = 2;
            out.push(i);
        }
        let mut seen = vec![0u8; done.len()];
        for i in 0..done.len() {
            visit(i, &done, &mut seen, &mut ordered, &refs);
        }
        let mut slots: Vec<Option<(String, u32, u32, String)>> = done.into_iter().map(Some).collect();
        let done: Vec<(String, u32, u32, String)> = ordered.into_iter().filter_map(|i| slots[i].take()).collect();
        for (key, w, h, ops) in done {
            let raster = nirvana_gfx::canvas2d::rasterize_canvas2d(w, h, &ops, &self.images.borrow());
            match raster {
                Some(img) => {
                    self.images.borrow_mut().insert(key, std::sync::Arc::new(img));
                }
                None => {
                    self.images.borrow_mut().remove(&key);
                }
            }
        }
    }

    pub fn render(&mut self) {
        // Offsets a script set since the last frame go into this layout; publishing the
        // engine's own map below would otherwise overwrite them.
        self.absorb_js_element_scroll();
        // Scroll anchoring: the content being read is noted before layout, so that if
        // something above it grows or shrinks, the page scrolls along and the text stays put.
        self.select_scroll_anchor();
        self.render_frame();
        self.apply_scroll_anchor();
        // A scroll that script asked for before this layout existed (an inline
        // `scrollTo` during parsing) lands now, against the real page size, as in browsers.
        if self.layout_root.is_some() {
            self.apply_js_scroll_intent();
            if self.window_load_pending {
                self.fire_window_load();
            }
            // Back or forward: the place the page was left at, once it is tall enough.
            self.apply_scroll_restore();
        }
    }

    /// Fires the window's `load` once the page has its first layout, so `load` handlers
    /// that measure (`scrollHeight`, `offsetTop`) or scroll the page see real geometry, as
    /// they do in browsers where `load` follows layout. Whatever they change is drawn.
    fn fire_window_load(&mut self) {
        self.window_load_pending = false;
        let Some(mut js) = self.js_runtime.take() else { return };
        js.dispatch_window_load_events();
        self.drain_load_scripts(&mut js);
        self.js_runtime = Some(js);
        // A handler that scrolled or changed the tree is laid out before its promise
        // reactions run, so `fonts.ready.then(...)` and the like read fresh geometry.
        let scrolled = self.absorb_js_element_scroll();
        let tree_changed = self.js_runtime.as_ref().is_some_and(|js| js.has_mutated());
        let page_scrolled = self.apply_js_scroll_intent();
        if scrolled || tree_changed || page_scrolled {
            self.render();
        }
        let Some(mut js) = self.js_runtime.take() else { return };
        js.flush_microtasks();
        self.drain_load_scripts(&mut js);
        let mutated = js.has_mutated();
        self.js_runtime = Some(js);
        let animations_changed = self.css_timeline.take_dirty();
        if animations_changed {
            self.anim_epoch += 1;
            self.anim_sample_ms = self.anim_time_ms;
        }
        if mutated || animations_changed || self.absorb_js_element_scroll() {
            self.render();
        } else {
            // A reaction that only scrolled the page (`scrollTo`, `scrollingElement.scrollTop`).
            self.apply_js_scroll_intent();
        }
    }

    /// Scripts a `load` handler inserted (or `document.write`s) run now, as they would
    /// have before the first paint.
    fn drain_load_scripts(&mut self, js: &mut nirvana_js::JsRuntime) {
        if js.has_mutated()
            && let Some(s_dom) = self.shared_dom.clone()
        {
            let cur_url = self.current_url.clone();
            let limits = *self.budget.limits();
            let mut budget = ScriptBudget::new(limits.frame_script_deadline_ms, limits.frame_script_iterations, limits.frame_scripts);
            self.drain_dynamic_scripts_and_styles(&s_dom, cur_url.as_deref(), js, &mut budget, Some(std::time::Instant::now() + TICK_SCRIPT_SLICE));
        }
    }

    /// Before a script or timer runs from outside, a page still waiting for its `load`
    /// gets its first layout (and so its `load`) first.
    fn ensure_window_loaded(&mut self) {
        if self.window_load_pending && self.js_runtime.is_some() {
            self.render_guarded();
        }
    }

    /// The element the page's script DOM has focused (`document.activeElement` when it is
    /// not the body), if any.
    fn script_focused(&self) -> Option<NodeId> {
        let s_dom = self.shared_dom.as_ref()?;
        let d = s_dom.try_borrow().ok()?;
        d.element_state().focused.filter(|&n| d.get_node(n).is_some())
    }

    /// Takes the focus a page script gave `node`: the engine's focus (caret at the end
    /// of a text field's value, `:focus`) follows it without telling the page again.
    fn adopt_script_focus(&mut self, node: NodeId) {
        let (text, _, sel) = self.get_input_state(node);
        let end = text.chars().count();
        if self.focused_element != Some(node) {
            self.finish_composing_text();
        }
        self.input_buffers.insert(node, (text, end, sel));
        self.focused_element = Some(node);
        self.script_focus_seen = Some(node);
        self.render_guarded();
    }

    /// Two-way focus sync with the script DOM: a focus change made by `element.focus()` /
    /// `blur()` becomes the engine's focus (caret, `:focus`), and the engine's focus (a
    /// tap) is what `document.activeElement` reads.
    fn sync_focus_with_script(&mut self) {
        let Some(s_dom) = self.shared_dom.clone() else { return };
        let Ok(mut d) = s_dom.try_borrow_mut() else { return };
        let mut st = d.element_state();
        if st.focused != self.script_focus_seen {
            self.focused_element = st.focused.filter(|&n| d.get_node(n).is_some());
        }
        if st.focused != self.focused_element {
            st.focused = self.focused_element;
            d.set_element_state(st);
        }
        self.script_focus_seen = self.focused_element;
    }

    fn render_frame(&mut self) {
        let total_start = std::time::Instant::now();
        self.sync_focus_with_script();

        self.rasterize_canvases();

        let has_mutated = self
            .js_runtime
            .as_ref()
            .map(|js| js.has_mutated())
            .unwrap_or(false);

        if has_mutated {
            if let Some(ref s_dom) = self.shared_dom {
                let fresh_dom = s_dom.borrow().clone();
                self.rebuild_stylesheets(&fresh_dom);
                self.dom = Some(fresh_dom);
                self.images_cache_dirty = true;
            }
            if let Some(ref js) = self.js_runtime {
                js.clear_mutated();
            }
        }

        // Zero-clone DOM access during render: temporarily take ownership of the DomTree
        // instead of deep-cloning thousands of nodes on every frame.
        let Some(mut dom) = self.dom.take() else {
            return;
        };
        self.render_count += 1;
        let state = nirvana_dom::ElementState {
            focused: self.focused_element,
            hovered: self.hovered_element,
            active: None,
            target: self.target_element,
        };
        let before = dom.element_state();
        if before != state
            && before.focused == state.focused
            && before.active == state.active
            && before.target == state.target
            && !self.hover_move_may_restyle(&dom, before.hovered, state.hovered)
        {
            // Only `:hover` moved, and no selector depends on it for the elements whose
            // state flipped: styles and layout stay as they are.
            dom.set_element_state_keeping_version(state);
        } else {
            dom.set_element_state(state);
        }

        let style_start = std::time::Instant::now();
        let (logical_w, logical_h) = self.css_viewport();
        let anim_running = self.css_timeline.is_running();
        self.css_timeline.set_clock(self.anim_time_ms);
        if self.css_timeline.take_dirty() {
            // A script seeked or paused an animation: show it at the current time.
            self.anim_epoch += 1;
            self.anim_sample_ms = self.anim_time_ms;
            self.smooth_sched.notify_animation_script_epoch(self.anim_epoch);
        } else if anim_running {
            let sched_ms = self.anim_time_ms.max(0.0).round() as u64;
            let heavy_or_scrolling = self.anim_frame_cost_ms >= 8.0
                || !self.smooth_sched.should_repaint_animation_tick(sched_ms)
                    && matches!(
                        self.gesture_target,
                        GestureTarget::Page | GestureTarget::Element(_)
                    );
            let sched_interval = if heavy_or_scrolling {
                self.smooth_sched.plan_restyle_interval_ms(sched_ms) as f64
            } else {
                16.0
            };
            let interval = (f64::from(self.anim_frame_cost_ms) * 3.0)
                .clamp(16.0, 250.0)
                .max(sched_interval);
            if self.anim_time_ms - self.anim_sample_ms >= interval - 0.5 {
                self.anim_sample_ms = self.anim_time_ms;
            }
        } else {
            self.anim_sample_ms = self.anim_time_ms;
        }
        // Scroll-driven animations: a scroll moves no box, so the last layout still says
        // where every scroller and subject is. Measure the timelines again and restyle
        // when one moved.
        if !self.scroll_timeline_requests.is_empty()
            && let Some(st) = self.style_tree.clone()
            && self.layout_root.is_some()
            && let Some(snap) = self.measure_scroll_timelines(&dom, &st, self.layout_root.as_ref(), self.cached_doc_extent, (logical_w, logical_h))
        {
            self.set_scroll_timelines(snap);
        }
        let mut style_key = StyleKey {
            dom_version: dom.version(),
            sheets_gen: self.sheets_gen,
            font_gen: nirvana_font::font_generation(),
            viewport_bits: (logical_w.to_bits(), logical_h.to_bits()),
            focused: self.focused_element,
            anim_time_bits: if anim_running { self.anim_sample_ms.to_bits() } else { 0 },
            anim_epoch: self.anim_epoch,
            scroll_timeline_epoch: self.scroll_timeline_epoch,
        };
        let style_reused = self.style_key == Some(style_key) && self.style_tree.is_some();
        let mut style_tree_arc = match self.style_tree.take() {
            Some(tree) if style_reused => tree,
            _ => {
                let sheets: Vec<&StyleSheet> = self.stylesheets.iter().collect();
                {
                    let mut f = self.style_flush.borrow_mut();
                    f.viewport = (logical_w, logical_h);
                    f.styled = Some((dom.version(), std::rc::Rc::as_ptr(&self.stylesheets) as usize));
                }
                let snapshot = self.timeline_snapshot_for_style(logical_w, logical_h);
                let tree = std::sync::Arc::new(compute_styles_scrolled(
                    &dom,
                    &sheets,
                    logical_w,
                    logical_h,
                    Some(&self.css_timeline),
                    self.anim_sample_ms,
                    self.container_sizes.clone(),
                    Some(snapshot.clone()),
                ));
                self.scroll_timeline_requests = snapshot.take_requests();
                tree
            }
        };
        self.style_key = Some(style_key);
        let style_tree: &StyleTree = &style_tree_arc;
        let style_time_ms = style_start.elapsed().as_secs_f32() * 1000.0;

        // Runs on reused styles too: it fetches at most a batch per call, so later renders
        // pick up the rest.
        self.ensure_background_images(style_tree);

        let layout_start = std::time::Instant::now();
        let mut layout_ctx = LayoutContext {
            viewport_width: logical_w,
            ..Default::default()
        };

        if self.images_cache_dirty {
            self.cached_discovered_images = discover_images(&dom);
            self.images_cache_dirty = false;
            let base_url = self.current_url.as_deref().and_then(|u| Url::parse(u).ok());
            if base_url.is_some() {
                self.fetch_and_decode_images(&dom, base_url.as_ref());
            }
        }
        for (node_id, src) in &self.cached_discovered_images {
            if let Some(img) = self.images.borrow().get(src) {
                // `image-orientation: none` lays the image out as stored: a quarter-turned
                // photo keeps its stored width and height.
                let (w, h) = img.natural_size();
                let unturned = style_tree.get_style(*node_id).is_some_and(|s| s.image_orientation_none)
                    && img.exif.is_some_and(|o| o.swaps_axes());
                layout_ctx.image_dimensions.insert(*node_id, if unturned { (h, w) } else { (w, h) });
            }
        }

        let layout_ctx_image_dims = layout_ctx.image_dimensions.clone();
        let viewport = Size::new(logical_w, logical_h);
        let max_boxes = self.budget.limits().max_layout_boxes;
        let mut layout_key = LayoutKey {
            style: style_key,
            image_dims: image_dims_fingerprint(&layout_ctx.image_dimensions),
            max_boxes,
        };
        let layout_reused =
            style_reused && self.layout_key == Some(layout_key) && self.layout_root.is_some();
        let layout_root = if layout_reused {
            self.layout_root.take()
        } else {
            let mut fresh = layout_document_with_context(&dom, &style_tree_arc, viewport, &layout_ctx);
            // `@container` rules and `cq*` units were resolved against the container sizes
            // of the last layout. When this layout measured different sizes, style and lay
            // out again (a container's size does not depend on its contents' container
            // queries, so this settles quickly; nested containers can take another round).
            // Pages without query containers skip this after one cheap walk of the boxes.
            //
            // Scroll-driven animations settle the same way: the timelines this style pass
            // asked for are measured on the fresh layout, and a timeline that differs from
            // what the pass read (a first measurement, a scroller that grew) restyles.
            {
                for _ in 0..3 {
                    let measured = measure_query_containers(&style_tree_arc, fresh.as_ref());
                    let containers_unchanged = match self.container_sizes.as_deref() {
                        Some(old) => same_container_sizes(old, &measured),
                        None => measured.is_empty(),
                    };
                    let timelines = if self.scroll_timeline_requests.is_empty() {
                        None
                    } else {
                        let extent = fresh
                            .as_ref()
                            .map_or((logical_w, logical_h), |root| calculate_content_extent(root, &style_tree_arc, &dom, logical_w));
                        self.measure_scroll_timelines(&dom, &style_tree_arc, fresh.as_ref(), extent, (logical_w, logical_h))
                    };
                    if containers_unchanged && timelines.is_none() {
                        break;
                    }
                    if !containers_unchanged {
                        let measured = std::sync::Arc::new(measured);
                        self.container_sizes = Some(measured.clone());
                        self.style_flush.borrow_mut().container_sizes = Some(measured);
                    }
                    if let Some(snap) = timelines {
                        self.set_scroll_timelines(snap);
                    }
                    let sheets: Vec<&StyleSheet> = self.stylesheets.iter().collect();
                    let snapshot = self.timeline_snapshot_for_style(logical_w, logical_h);
                    style_tree_arc = std::sync::Arc::new(compute_styles_scrolled(
                        &dom,
                        &sheets,
                        logical_w,
                        logical_h,
                        Some(&self.css_timeline),
                        self.anim_sample_ms,
                        self.container_sizes.clone(),
                        Some(snapshot.clone()),
                    ));
                    self.scroll_timeline_requests = snapshot.take_requests();
                    fresh = layout_document_with_context(&dom, &style_tree_arc, viewport, &layout_ctx);
                }
                // The style this layout used includes the timelines measured above.
                if style_key.scroll_timeline_epoch != self.scroll_timeline_epoch {
                    style_key.scroll_timeline_epoch = self.scroll_timeline_epoch;
                    layout_key.style = style_key;
                    self.style_key = Some(style_key);
                }
            }
            let style_tree: &StyleTree = &style_tree_arc;
            // Layout box cap: cut the surplus boxes away and keep painting the rest.
            if let Some(ref mut root) = fresh
                && count_layout_boxes(root) > max_boxes
            {
                let dropped = prune_layout_tree(root, max_boxes);
                self.budget.record_layout_truncation(dropped);
                self.counters.add_budget_truncations(1);
                self.last_budget_report = Some("layout_boxes".to_string());
            }
            if !self.desktop_mode && let Some(ref mut root) = fresh {
                let mut cfg =
                    nirvana_layout::mobile_viewport::ViewportContainmentConfig::for_viewport(
                        logical_w,
                        logical_h,
                    );
                cfg.bleed_tolerance_px = self.site_policy.mobile_bleed_tolerance_px;
                cfg.clamp_negative_origin_shifts = false;
                let guard = nirvana_layout::mobile_viewport::MobileViewportGuard::new(cfg);
                if let Ok(report) = guard.enforce_and_measure(&dom, style_tree, root) {
                    let ms = self.now_sched_ms();
                    self.health_hub.record_containment_report(
                        1,
                        self.width,
                        self.height,
                        self.desktop_mode,
                        &report,
                        ms,
                    );
                    self.last_containment_report = Some(report);
                }
            } else {
                self.last_containment_report = None;
            }
            fresh
        };
        self.layout_key = Some(layout_key);
        let style_tree: &StyleTree = &style_tree_arc;
        let layout_time_ms = layout_start.elapsed().as_secs_f32() * 1000.0;
        self.last_metrics.style_reused = style_reused;
        self.last_metrics.layout_reused = layout_reused;

        let raster_start = std::time::Instant::now();
        let field_scroll_x = self.update_field_scroll(layout_root.as_ref(), style_tree, &dom);
        let form_state = FormState {
            focused_node: self.focused_element,
            inputs: self.input_buffers.clone(),
            scroll_offsets: self.element_scroll.clone(),
            composition: self.composition,
            field_scroll_x,
        };

        // Reuse existing framebuffer when dimensions match to avoid multi-MB allocations per render
        let mut base_color = Self::canvas_base_color(&dom, style_tree);
        // "Dark web pages": recolour at paint time, like Chrome's dark mode filter, and
        // leave pages that are already dark alone.
        let auto_dark = self.force_dark_mode && !nirvana_gfx::dark_mode::page_is_already_dark(base_color);
        if auto_dark {
            base_color = nirvana_gfx::dark_mode::darken_background(base_color);
        }
        self.canvas_bg = base_color;
        let fresh_canvas = self.canvas.width != self.width || self.canvas.height != self.height;
        if fresh_canvas {
            self.canvas = Canvas::new(self.width, self.height);
        }
        let mut display_list_time_ms = 0.0;
        let display_list = if let Some(ref root) = layout_root {
            let (vw, vh) = self.css_viewport();
            let mut list = build_display_list_full_with_viewport(
                root,
                style_tree,
                &dom,
                &self.images.borrow(),
                &form_state,
                nirvana_core::geometry::Size::new(vw, vh),
            );
            paint_document_selection(&mut list, root, &dom);
            if let Some((query, active)) = self.find_state.as_ref() {
                paint_find_matches(&mut list, root, &dom, query, *active);
            }
            if auto_dark {
                nirvana_gfx::dark_mode::apply(&mut list);
            }
            display_list_time_ms = raster_start.elapsed().as_secs_f32() * 1000.0;
            self.display_list_has_overlays = list.commands.iter().any(|c| {
                matches!(
                    c,
                    nirvana_gfx::display_list::DisplayCommand::FixedBegin
                        | nirvana_gfx::display_list::DisplayCommand::StickyBegin { .. }
                        | nirvana_gfx::display_list::DisplayCommand::BackdropBlur { .. }
                        | nirvana_gfx::display_list::DisplayCommand::BackdropFilter { .. }
                )
            });
            let s = self.render_scale();
            let scroll_px = ((self.scroll_x * s).round() as i64, (self.scroll_y * s).round() as i64);
            // The canvas already shows exactly this frame (a frame after scripts that
            // changed nothing, an observer pass): painting it again would change no pixel.
            let canvas_current = !fresh_canvas
                && !self.framebuffer_dirty
                && !self.gpu.has_surface()
                && self.last_blit_scroll_px == Some(scroll_px)
                && self.canvas_paint_params == Some((s.to_bits(), base_color, nirvana_font::font_generation()))
                && self.display_list.as_deref() == Some(&list);
            // The canvas shows the previous list at this scroll position and scale: only
            // the rows the change touches need painting (a `:hover` colour, a caret).
            let damaged_rows = if !canvas_current
                && !fresh_canvas
                && !self.framebuffer_dirty
                && !self.gpu.enabled()
                && self.last_blit_scroll_px == Some(scroll_px)
                && self.canvas_paint_params == Some((s.to_bits(), base_color, nirvana_font::font_generation()))
                && scroll_px.0 == 0
            {
                self.display_list
                    .as_deref()
                    .and_then(|old| nirvana_gfx::damage::changed_rows(old, &list, self.scroll_y, s, self.height))
            } else {
                None
            };
            if canvas_current {
                self.unchanged_frames += 1;
            } else if let Some(rows) = damaged_rows {
                for (y0, y1) in rows {
                    self.canvas.clear_band_with_color(y0, y1, base_color);
                    self.canvas.render_display_list_band_with_scale(&list, -self.scroll_x, -self.scroll_y, s, y0, y1);
                }
                self.partial_frames += 1;
            } else if self.gpu.has_surface() {
                // Direct surface presentation happens via `present_surface` without CPU readback.
                self.framebuffer_dirty = true;
            } else if !self.gpu.paint(&mut self.canvas, &list, -self.scroll_x, -self.scroll_y, s, base_color) {
                self.canvas.clear_with_color(base_color);
                self.canvas.render_display_list_with_scale(&list, -self.scroll_x, -self.scroll_y, s);
                self.framebuffer_dirty = false;
            } else {
                self.framebuffer_dirty = false;
            }
            self.last_blit_scroll_px = Some(scroll_px);
            self.canvas_paint_params = Some((s.to_bits(), base_color, nirvana_font::font_generation()));
            Some(list)
        } else {
            self.canvas.clear_with_color(base_color);
            self.display_list_has_overlays = false;
            self.last_blit_scroll_px = None;
            self.canvas_paint_params = None;
            None
        };
        let raster_time_ms = raster_start.elapsed().as_secs_f32() * 1000.0;
        let total_frame_time_ms = total_start.elapsed().as_secs_f32() * 1000.0;

        self.last_metrics.style_time_ms = style_time_ms;
        self.last_metrics.layout_time_ms = layout_time_ms;
        // Only frames that an animation restyled count: the first frame of a page also
        // loads fonts and would make animations step slowly from the start.
        if !style_reused && anim_running {
            self.anim_frame_cost_ms = style_time_ms + layout_time_ms;
        }
        self.last_metrics.raster_time_ms = raster_time_ms;
        self.last_metrics.display_list_time_ms = display_list_time_ms;
        self.last_metrics.total_frame_time_ms = total_frame_time_ms;
        let sched_ns = self.now_sched_ns();
        let now_ms = self.now_sched_ms();
        // Skip the very first frame (self.render_count <= 1) in freeze/jank smoothness scoring
        // because initial font/raster table warmup runs synchronously before steady-state scrolling.
        if self.render_count > 1 {
            let vsync_ts = crate::smooth_scroll_sched::FrameTimestampNs::from_nanos(sched_ns);
            let jank = self.smooth_sched.record_frame_timings(
                crate::smooth_scroll_sched::FramePhaseTimings {
                    frame_id: self.render_count,
                    vsync_timestamp_ns: vsync_ts,
                    touch_input_ns: 0,
                    lock_wait_ns: 0,
                    script_timers_ns: 0,
                    animation_sample_ns: 0,
                    style_restyle_ns: (style_time_ms.max(0.0) * 1_000_000.0) as u64,
                    layout_ns: (layout_time_ms.max(0.0) * 1_000_000.0) as u64,
                    paint_blit_ns: (raster_time_ms.max(0.0) * 1_000_000.0) as u64,
                    gpu_submit_ns: 0,
                    total_frame_ns: (total_frame_time_ms.max(0.0) * 1_000_000.0) as u64,
                    vsync_budget_ns: 0,
                    was_fast_blit: false,
                    animations_coalesced: 0,
                    loading_events_coalesced: 0,
                },
            );
            let snap = self.smooth_sched.health_snapshot(sched_ns);
            self.health_hub
                .record_smoothness_snapshot(1, &snap, snap.quality_tier, jank, now_ms);
        }
        let stream_rep = self.media_resilience.health_report();
        let img_stats = self.image_memory_stats();
        self.health_hub
            .record_media_and_image_reports(1, &stream_rep, &img_stats, now_ms);

        if !layout_reused && let Some(ref root) = layout_root {
            // Content may have shrunk: keep element scroll offsets in range.
            let st = style_tree;
            let mut gone = Vec::new();
            for (&id, off) in self.element_scroll.iter_mut() {
                let clamped = nirvana_layout::scroll::find_box(root, id)
                    .filter(|_| st.get_style(id).is_some_and(|s| s.is_scroll_container()))
                    .map(|b| scroll_geometry_for(b, st).clamp(*off));
                match clamped {
                    Some(c) => *off = c,
                    None => gone.push(id),
                }
            }
            for id in gone {
                self.element_scroll.remove(&id);
            }
        }
        if let Some(ref js) = self.js_runtime {
            if !style_reused || !layout_reused {
                // Scripts now see this frame: forced passes start from here.
                let shared_version = self.shared_dom.as_ref().and_then(|d| d.try_borrow().ok().map(|d| d.version()));
                let mut sl = self.sync_layout.borrow_mut();
                if let Some(v) = shared_version {
                    sl.frame_published(v, !layout_reused);
                }
                sl.viewport = (logical_w, logical_h);
                sl.element_state = dom.element_state();
                sl.image_dims = layout_ctx_image_dims.clone();
                sl.container_sizes = self.container_sizes.clone();
                sl.scroll_timelines = self.scroll_timelines.clone();
                sl.max_boxes = max_boxes;
                sl.mobile_guard = (!self.desktop_mode).then_some(self.site_policy.mobile_bleed_tolerance_px);
            }
            if !layout_reused {
                let geo = layout_root
                    .as_ref()
                    .map(|root| crate::sync_layout::script_geometry(root, style_tree, &dom, (logical_w, logical_h)));
                let (rects, sticky, metrics, used) = match geo {
                    Some(g) => (g.rects, g.sticky, g.metrics, g.used),
                    None => Default::default(),
                };
                self.script_used_boxes = used;
                js.set_sticky_boxes(sticky);
                js.set_layout_rects(rects);
                js.set_scroll_metrics(metrics);
                js.set_image_natural_sizes(layout_ctx_image_dims.clone());
                if js.set_viewport(logical_w, logical_h) {
                    self.resize_due = true;
                }
                self.observers_due = true;
                js.set_element_scroll(self.element_scroll.clone());
            }
            js.set_scroll_offset(self.scroll_x, self.scroll_y);
            if !style_reused || !layout_reused {
                js.set_computed_style_lookup(crate::sync_layout::resolved_style_lookup(
                    style_tree_arc.clone(),
                    self.script_used_boxes.clone(),
                ));
            }
        }

        if !layout_reused {
            self.video_boxes = None;
            self.cached_doc_extent = layout_root
                .as_ref()
                .map_or((self.width as f32, self.height as f32), |root| {
                    let (mut dw, dh) = calculate_content_extent(root, style_tree, &dom, logical_w);
                    if !self.desktop_mode {
                        let contained_lock = self
                            .last_containment_report
                            .as_ref()
                            .is_some_and(|r| r.extent.is_horizontally_locked());
                        if contained_lock || (dw - logical_w).abs() <= 16.0 {
                            dw = dw.min(logical_w);
                        }
                    }
                    (dw, dh)
                });
        }
        self.style_tree = Some(style_tree_arc);
        self.layout_root = layout_root;
        self.display_list = display_list.map(std::rc::Rc::new);
        self.dom = Some(dom);
        self.publish_hit_tester();
    }

    /// Gives scripts hit testing over the frame just painted (`elementFromPoint`).
    fn publish_hit_tester(&self) {
        let Some(ref js) = self.js_runtime else { return };
        {
            let mut sl = self.sync_layout.borrow_mut();
            sl.element_scroll = self.element_scroll.clone();
        }
        if let (Some(root), Some(dom)) = (self.layout_root.as_ref(), self.dom.as_ref()) {
            js.set_text_layout(crate::sync_layout::text_layout(root, dom));
        }
        let Some(list) = self.display_list.clone() else { return };
        js.set_hit_tester(std::rc::Rc::new(move |x, y, sx, sy| nirvana_gfx::hit::hit_test_all(&list, x, y, sx, sy)));
    }

    /// Resolves the opaque viewport canvas colour: root element background propagation.
    fn canvas_base_color(
        dom: &DomTree,
        style_tree: &nirvana_style::compute::StyleTree,
    ) -> nirvana_core::color::Rgba {
        // The same rules as the painted canvas: no root box paints nothing, and the
        // body's colour reaches the canvas only when it makes a box and neither it nor
        // the root has paint containment (CSS Backgrounds 3 §2.11.2).
        use nirvana_style::values::Display;
        let Some(html) = find_first_tag(dom, "html") else { return nirvana_core::color::Rgba::WHITE };
        let Some(hs) = style_tree.get_style(html) else { return nirvana_core::color::Rgba::WHITE };
        if hs.display == Display::None {
            return nirvana_core::color::Rgba::WHITE;
        }
        if hs.background_color.a > 0 {
            return hs.background_color;
        }
        let html_has_image = hs.background_layers().0.iter().any(|l| !matches!(l.image, nirvana_style::background::BgImage::None));
        if !html_has_image
            && !hs.contain_paint
            && let Some(body) = find_first_tag(dom, "body")
            && let Some(bs) = style_tree.get_style(body)
            && !bs.contain_paint
            && !matches!(bs.display, Display::None | Display::Contents)
            && bs.background_color.a > 0
        {
            return bs.background_color;
        }
        // A root in the dark colour scheme gets the dark Canvas colour, as in Chrome.
        if let Some(id) = find_first_tag(dom, "html")
            && style_tree.get_style(id).is_some_and(|s| s.color_scheme_dark)
        {
            return nirvana_core::color::Rgba::new(0x12, 0x12, 0x12, 255);
        }
        nirvana_core::color::Rgba::WHITE
    }

    /// Downloads and decodes `background-image: url(...)` / `mask-image: url(...)` resources
    /// referenced by computed styles: inline `data:` URLs decode immediately without consuming
    /// the network budget, and external resources fetch in parallel under a frame budget.
    fn ensure_background_images(&mut self, style_tree: &nirvana_style::compute::StyleTree) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        let base = self
            .current_url
            .as_ref()
            .and_then(|u| Url::parse(u).ok());
        let gate = base.as_ref().map(|b| {
            SecurityGate::new(b, self.csp_policy.clone(), self.counters.clone())
        });

        let mut jobs: Vec<(String, Url)> = Vec::new();
        let mut seen = HashSet::new();
        let max_bg = self.budget.limits().max_images.min(48);

        for raw in style_tree.background_image_urls() {
            if self.images.borrow().contains_key(&raw)
                || self.failed_bg_urls.contains(&raw)
                || self.images_in_flight.contains(&raw)
                || self.failed_dom_image_urls.contains(&raw)
                || !seen.insert(raw.clone())
            {
                continue;
            }
            let trimmed = raw.trim();
            if trimmed.starts_with("data:") {
                if let Ok(u) = Url::parse(trimmed) {
                    if let Some(ref g) = gate
                        && g.check(RequestKind::Image, &u).is_err()
                    {
                        self.failed_bg_urls.insert(raw);
                        continue;
                    }
                    if let Ok(r) = self.loader.fetch(&u)
                        && r.status >= 200
                        && r.status < 300
                        && r.body.len() <= self.budget.limits().max_image_bytes
                        && let Some((dec, anim)) = decode_image_safely_with_governor(
                            &r.body,
                            &self.image_governor,
                            self.width,
                            self.height,
                        )
                    {
                        let canonical = u.as_str().to_string();
                        self.store_image_arc(&raw, &canonical, std::sync::Arc::new(dec), anim);
                        continue;
                    }
                }
                self.failed_bg_urls.insert(raw);
                continue;
            }
            let Some(u) = base.as_ref().and_then(|b| b.join(&raw).ok()) else {
                self.failed_bg_urls.insert(raw);
                continue;
            };
            if let Some(ref g) = gate
                && g.check(RequestKind::Image, &u).is_err()
            {
                self.failed_bg_urls.insert(raw);
                continue;
            }
            if jobs.len() < max_bg {
                jobs.push((raw, u));
            }
        }
        if jobs.is_empty() {
            return;
        }

        let max_bytes = self.budget.limits().max_image_bytes;
        let ua = if self.desktop_mode { DESKTOP_UA } else { MOBILE_UA };
        let dnt = self.do_not_track;
        if self.background_images {
            // The page paints now; each image lands on a later frame (as `<img>` ones do).
            let jobs = jobs.into_iter().map(|(raw, u)| (raw, u, None)).collect();
            self.spawn_background_image_jobs(jobs, ua, dnt, max_bytes);
            return;
        }
        let loader = self.loader.clone();
        let decoded_out: Mutex<Vec<DecodedImageEntry>> =
            Mutex::new(Vec::new());
        let failed_out: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let next_idx = AtomicUsize::new(0);
        let budget_start = std::time::Instant::now();
        let workers = jobs.len().min(8);

        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    let mut headers = vec![("User-Agent", ua)];
                    if dnt {
                        headers.push(("DNT", "1"));
                    }
                    loop {
                        if budget_start.elapsed().as_secs_f32() > 0.90 {
                            break;
                        }
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some((raw, target)) = jobs.get(i) else {
                            break;
                        };
                        let ok = loader
                            .fetch_fast_with_headers(target, &headers)
                            .ok()
                            .filter(|r| r.status >= 200 && r.status < 300 && r.body.len() <= max_bytes)
                            .and_then(|r| {
                                decode_image_safely_with_governor(
                                    &r.body,
                                    &self.image_governor,
                                    self.width,
                                    self.height,
                                )
                            });
                        if let Some((dec, anim)) = ok {
                            decoded_out.lock().unwrap_or_else(|e| e.into_inner()).push((
                                raw.clone(),
                                target.as_str(),
                                Arc::new(dec),
                                anim,
                            ));
                        } else {
                            failed_out.lock().unwrap_or_else(|e| e.into_inner()).push(raw.clone());
                        }
                    }
                });
            }
        });

        let decoded = decoded_out.into_inner().unwrap_or_else(|e| e.into_inner());
        if std::env::var_os("NIRVANA_PROFILE").is_some() {
            let failed = failed_out.lock().unwrap_or_else(|e| e.into_inner());
            eprintln!(
                "[profile] css images: {} jobs, {} decoded, {} failed, {:.0} ms {:?}",
                jobs.len(),
                decoded.len(),
                failed.len(),
                budget_start.elapsed().as_secs_f64() * 1000.0,
                failed.iter().map(|u| u.chars().take(80).collect::<String>()).collect::<Vec<_>>()
            );
        }
        for (raw, canonical, arc, anim) in decoded {
            self.store_image_arc(&raw, &canonical, arc, anim);
        }
        for raw in failed_out.into_inner().unwrap_or_else(|e| e.into_inner()) {
            self.failed_bg_urls.insert(raw);
        }
    }
    fn fetch_and_decode_images(&mut self, dom: &DomTree, base_url: Option<&Url>) {
        let discovered = discover_images(dom);
        let mut jobs: Vec<(String, Url, Option<String>)> = Vec::new();
        // Image sources can be multi-megabyte data: URLs; the sampled hasher keeps the
        // duplicate check from hashing every byte of them.
        let mut seen: HashSet<String, nirvana_gfx::image::UrlKeyState> = HashSet::default();

        let gate = base_url.as_ref().map(|base| {
            SecurityGate::new(base, self.csp_policy.clone(), self.counters.clone())
        });
        let max_images = self.budget.limits().max_images;
        let max_image_bytes = self.budget.limits().max_image_bytes;
        let mut refused_by_budget = 0usize;

        let mut blob_srcs: Vec<String> = Vec::new();
        for (_node_id, src) in discovered {
            if self.images.borrow().contains_key(&src)
                || self.failed_dom_image_urls.contains(&src)
                || self.images_in_flight.contains(&src)
                || !seen.insert(src.clone())
            {
                continue;
            }
            // `blob:` URLs name bytes the page holds (`URL.createObjectURL`): an upload
            // preview, a pasted or generated image. They are read from the page, not fetched.
            if src.starts_with("blob:") {
                blob_srcs.push(src);
                continue;
            }
            let img_url = match base_url {
                Some(base) => match base.join(&src) {
                    Ok(u) => u,
                    Err(_) => continue,
                },
                None => match Url::parse(&src) {
                    Ok(u) => u,
                    Err(_) => continue,
                },
            };

            if let Some(ref gate) = gate
                && gate.check(RequestKind::Image, &img_url).is_err()
            {
                continue;
            }
            if self.adblock.borrow().should_block(
                &img_url,
                self.current_url.as_deref(),
                nirvana_adblock::ContentType(nirvana_adblock::ContentType::IMAGE),
            ) {
                continue;
            }

            let canonical = img_url.as_str();
            let existing = self.images.borrow().get(&canonical).cloned();
            if let Some(existing) = existing {
                self.images.borrow_mut().insert(src.clone(), existing);
                continue;
            }

            if jobs.len() >= max_images {
                refused_by_budget += 1;
                continue;
            }

            let img_cookie = self.cookie_jar.borrow().get_cookie_header_value(&img_url, true);
            jobs.push((src, img_url, img_cookie));
        }

        if refused_by_budget > 0 {
            self.budget.record_image_refusals(refused_by_budget);
            self.counters.add_budget_truncations(1);
            self.last_budget_report = Some("images".to_string());
        }

        for src in blob_srcs {
            let bytes = self.js_runtime.as_mut().and_then(|js| js.resolve_blob_bytes(&src));
            let decoded = bytes
                .filter(|b| b.len() <= max_image_bytes)
                .and_then(|b| decode_image_safely_with_governor(&b, &self.image_governor, self.width, self.height));
            match decoded {
                Some((dec, anim)) => self.store_image_arc(&src, &src, Arc::new(dec), anim),
                None => {
                    self.failed_dom_image_urls.insert(src);
                }
            }
            self.blob_images_settled = true;
        }

        if jobs.is_empty() {
            return;
        }

        let ua = if self.desktop_mode { DESKTOP_UA } else { MOBILE_UA };
        let dnt = self.do_not_track;
        let loader = self.loader.clone();

        if self.background_images {
            self.spawn_background_image_jobs(jobs, ua, dnt, max_image_bytes);
            return;
        }

        let results: Vec<(String, String, Arc<nirvana_gfx::image::DecodedImage>, Option<AnimatedImage>)> = if jobs.len() == 1 {
            let (src, img_url, cookie) = &jobs[0];
            let headers = self.build_request_headers(cookie.as_deref());
            match loader.fetch_with_headers(img_url, &headers) {
                Ok(resp)
                    if resp.status >= 200
                        && resp.status < 300
                        && resp.body.len() <= max_image_bytes =>
                {
                    match decode_image_safely_with_governor(
                        &resp.body,
                        &self.image_governor,
                        self.width,
                        self.height,
                    ) {
                        Some((dec, anim)) => vec![(src.clone(), img_url.as_str(), Arc::new(dec), anim)],
                        None => Vec::new(),
                    }
                }
                _ => Vec::new(),
            }
        } else {
            // Bounded worker pool: a page with hundreds of <img> tags must not spawn
            // hundreds of OS threads (each with its own stack and decode buffers).
            let workers = jobs.len().min(IMAGE_FETCH_WORKERS);
            let next = std::sync::atomic::AtomicUsize::new(0);
            let gov_ref = &self.image_governor;
            let (vp_w, vp_h) = (self.width, self.height);
            let slots: Vec<std::sync::Mutex<Option<DecodedImageEntry>>> =
                (0..jobs.len()).map(|_| std::sync::Mutex::new(None)).collect();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    let loader_ref = &loader;
                    let jobs_ref = &jobs;
                    let next_ref = &next;
                    let slots_ref = &slots;
                    s.spawn(move || loop {
                        let i = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((src, img_url, cookie)) = jobs_ref.get(i) else { break };
                        let mut headers = Vec::new();
                        headers.push(("User-Agent", ua));
                        if dnt {
                            headers.push(("DNT", "1"));
                        }
                        if let Some(c) = cookie.as_deref() {
                            headers.push(("Cookie", c));
                        }
                        let out = match loader_ref.fetch_with_headers(img_url, &headers) {
                            Ok(resp)
                                if resp.status >= 200
                                    && resp.status < 300
                                    && resp.body.len() <= max_image_bytes =>
                            {
                                decode_image_safely_with_governor(&resp.body, gov_ref, vp_w, vp_h)
                                    .map(|(dec, anim)| (src.clone(), img_url.as_str(), Arc::new(dec), anim))
                            }
                            _ => None,
                        };
                        if let Ok(mut slot) = slots_ref[i].lock() {
                            *slot = out;
                        }
                    });
                }
            });
            slots
                .into_iter()
                .filter_map(|m| m.into_inner().ok().flatten())
                .collect()
        };

        let mut succeeded_srcs = HashSet::new();
        for (src, canonical, arc_img, anim) in results {
            succeeded_srcs.insert(src.clone());
            self.store_image_arc(&src, &canonical, arc_img, anim);
        }
        for (src, _, _) in &jobs {
            if !succeeded_srcs.contains(src) {
                self.failed_dom_image_urls.insert(src.clone());
            }
        }
    }

    /// Turns background image loading on or off (the app turns it on; see the field).
    pub fn set_background_image_loading(&mut self, on: bool) {
        self.background_images = on;
        if !on {
            self.cancel_background_images();
        }
    }

    /// Drops the current document's pending image jobs; their threads stop at the next job.
    fn cancel_background_images(&mut self) {
        self.image_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.image_inbox = None;
        self.image_sender = None;
        self.images_in_flight.clear();
        // Old downloads finish into the old map and are dropped with it.
        self.script_downloads = Arc::new(std::sync::Mutex::new(HashMap::new()));
    }

    fn spawn_background_image_jobs(
        &mut self,
        jobs: Vec<(String, Url, Option<String>)>,
        ua: &'static str,
        dnt: bool,
        max_image_bytes: usize,
    ) {
        for (src, _, _) in &jobs {
            self.images_in_flight.insert(src.clone());
        }
        // One channel per document: reuse it while it is open.
        let tx = self.image_sender.clone().unwrap_or_else(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            self.image_inbox = Some(rx);
            self.image_sender = Some(tx.clone());
            tx
        });
        let generation = self.image_generation.clone();
        let my_gen = generation.load(std::sync::atomic::Ordering::Relaxed);
        let loader = self.loader.clone();
        let referer = self.current_url.clone();
        let queue = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(jobs)));
        let workers = queue.lock().map_or(1, |q| q.len()).min(IMAGE_FETCH_WORKERS);
        let gov_arc = self.image_governor.clone();
        let (vp_w, vp_h) = (self.width, self.height);
        for _ in 0..workers {
            let queue = queue.clone();
            let tx = tx.clone();
            let generation = generation.clone();
            let loader = loader.clone();
            let referer = referer.clone();
            let gov_arc = gov_arc.clone();
            let spawned = std::thread::Builder::new()
                .name("nirvana-img".into())
                .spawn(move || loop {
                    if generation.load(std::sync::atomic::Ordering::Relaxed) != my_gen {
                        break;
                    }
                    let Some((src, img_url, cookie)) = queue.lock().ok().and_then(|mut q| q.pop_front()) else {
                        break;
                    };
                    let mut headers = vec![("User-Agent", ua)];
                    if let Some(r) = referer.as_deref() {
                        headers.push(("Referer", r));
                    }
                    if dnt {
                        headers.push(("DNT", "1"));
                    }
                    if let Some(c) = cookie.as_deref() {
                        headers.push(("Cookie", c));
                    }
                    let out = match loader.fetch_with_headers(&img_url, &headers) {
                        Ok(resp) if (200..300).contains(&resp.status) && resp.body.len() <= max_image_bytes => {
                            decode_image_safely_with_governor(&resp.body, &gov_arc, vp_w, vp_h)
                                .map(|(dec, anim)| (img_url.as_str().to_string(), Arc::new(dec), anim))
                        }
                        _ => None,
                    };
                    if tx.send((src, out)).is_err() {
                        break;
                    }
                });
            if spawned.is_err() {
                break;
            }
        }
    }

    /// Stores the images the background loader has finished. Returns whether any arrived.
    fn drain_background_images_capped(&mut self, max_per_tick: usize) -> bool {
        let cap = max_per_tick.clamp(1, 64);
        let Some(rx) = self.image_inbox.as_ref() else { return false };
        let mut ready = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            ready.push(msg);
            // Bounded per tick: decoding is done, but storing and relayout are not free.
            if ready.len() >= cap {
                break;
            }
        }
        // A failed image counts as arrived too: its element gets `error` and draws as
        // broken on the next frame. Counting only decoded images left a 404 that came in
        // a tick of its own without its `error` event until something else changed.
        let arrived = !ready.is_empty();
        let had_in_flight = !self.images_in_flight.is_empty();
        for (src, out) in ready {
            self.images_in_flight.remove(&src);
            match out {
                Some((canonical, img, anim)) => {
                    self.store_image_arc(&src, &canonical, img, anim);
                }
                None => {
                    self.failed_dom_image_urls.insert(src);
                }
            }
        }
        if had_in_flight && self.images_in_flight.is_empty() {
            let since = self.first_paint_at.map_or(0, |t| t.elapsed().as_millis());
            Self::log_android(&format!("background images all in, {since} ms after first paint"));
        }
        arrived
    }

    /// Registers web fonts that arrived since the last tick; true when any did (the font
    /// generation in the style key then makes the next frame lay text out again).
    fn drain_late_web_fonts(&mut self) -> bool {
        // An icon font's block period (see `fetch_web_fonts_from_sheets`) ends after 3 s.
        let mut added = nirvana_font::registry::expire_font_blocks();
        let Some(rx) = self.late_web_fonts.as_ref() else { return added };
        loop {
            match rx.try_recv() {
                Ok((family, weight, italic, bytes)) => {
                    added |= nirvana_font::register_web_font(&family, weight, italic, &bytes);
                    added |= nirvana_font::registry::end_font_blocks(Some(&family));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // Downloads are over: a font that never came shows its fallback text.
                    self.late_web_fonts = None;
                    added |= nirvana_font::registry::end_font_blocks(None);
                    break;
                }
            }
        }
        added
    }

    /// Whether background image jobs of this document are still running.
    pub fn has_pending_images(&self) -> bool {
        !self.images_in_flight.is_empty()
    }

    /// Post-layout hook: notifies `IntersectionObserver`/`ResizeObserver` with real layout
    /// rects and dispatches HTML5 `load` events on decoded `<img>` elements (e.g., YouTube
    /// `.ytCoreImageLoaded` visibility reveal), re-rendering if JS mutates the DOM.
    fn notify_observers_and_image_loads(&mut self) {
        if !self.js_enabled {
            return;
        }
        for _pass in 0..3 {
            let mut fired_any = false;
            if let Some(ref mut js) = self.js_runtime {
                let _ = js.eval(
                    "typeof __nirvanaNotifyObservers === 'function' && __nirvanaNotifyObservers();",
                );
                let mut newly_loaded_ids: Vec<NodeId> = Vec::new();
                for (nid, src) in &self.cached_discovered_images {
                    if self.images.borrow().contains_key(src)
                        && self.loaded_image_nodes.insert((*nid, src.clone()))
                    {
                        newly_loaded_ids.push(*nid);
                    }
                }
                // Images that failed to load or decode get `error` (HTML §4.8.4.3.5), and
                // scripts see them as complete but broken.
                let mut newly_failed: Vec<NodeId> = Vec::new();
                for (nid, src) in &self.cached_discovered_images {
                    if self.failed_dom_image_urls.contains(src) && self.errored_image_nodes.insert((*nid, src.clone())) {
                        newly_failed.push(*nid);
                    }
                }
                if !newly_failed.is_empty() {
                    js.set_broken_images(self.errored_image_nodes.iter().map(|(n, _)| *n).collect());
                }
                // `load` on the element itself (it does not bubble), found by id, so
                // detached preloads get it too.
                for nid in newly_loaded_ids {
                    fired_any = true;
                    let _ = js.dispatch_event_non_bubbling(nid, "load");
                }
                for nid in newly_failed {
                    fired_any = true;
                    let _ = js.dispatch_event_non_bubbling(nid, "error");
                }
                js.flush_microtasks();
                if !js.has_mutated() && !fired_any {
                    break;
                }
            } else {
                break;
            }
            // `load` handlers that changed nothing need no new frame: the page on screen
            // already shows these images. A frame here would build the display list and
            // rasterize the whole viewport again for nothing (35 ms on an image-heavy
            // page). Handlers that changed the tree or scrolled are drawn.
            let mutated = self.js_runtime.as_ref().is_some_and(|js| js.has_mutated());
            if mutated || self.absorb_js_element_scroll() || self.apply_js_scroll_intent() {
                self.render_guarded();
            }
        }
    }

    /// Sets the viewport scroll offset to the specified coordinates, clamped to document bounds.
    /// Re-rasterizes the display list cleanly with active DPI `scale_factor`.
    pub fn scroll_to(&mut self, x: f32, y: f32) {
        self.ensure_framebuffer();
        let (max_x, max_y) = self.max_scroll();
        let target_x = if x.is_finite() {
            x.clamp(0.0, max_x)
        } else {
            self.scroll_x
        };
        let target_y = if y.is_finite() {
            y.clamp(0.0, max_y)
        } else {
            self.scroll_y
        };

        if (self.scroll_x - target_x).abs() < f32::EPSILON
            && (self.scroll_y - target_y).abs() < f32::EPSILON
        {
            return;
        }

        self.scroll_x = target_x;
        self.scroll_y = target_y;
        self.page_scrolled = true;
        self.compositor_state
            .publish_scroll(self.scroll_x, self.scroll_y, max_x, max_y);
        if let Some(ref js) = self.js_runtime {
            js.set_scroll_offset(self.scroll_x, self.scroll_y);
        }

        // Scroll-driven animations follow the page's scroll: the frame changes as well as
        // moving, so it is styled and painted again instead of shifted.
        if self.has_scroll_timelines() {
            self.render_guarded();
            return;
        }

        if let Some(ref list) = self.display_list {
            let s = self.render_scale();
            let new_px_x = (self.scroll_x * s).round() as i64;
            let new_px_y = (self.scroll_y * s).round() as i64;

            // Whatever painted the canvas (CPU, GPU readback, or the frame a GPU surface
            // presents, see `present_surface`), it is the current frame: shift it.
            if !self.framebuffer_dirty
                && let Some((old_px_x, old_px_y)) = self.last_blit_scroll_px
                && new_px_x == old_px_x
            {
                let dy_px = new_px_y - old_px_y;
                if dy_px == 0 {
                    return;
                }
                let snapped_y = (new_px_y as f32 / s).clamp(0.0, max_y);
                // Fixed and sticky content does not move with the page: the rows it covers
                // before and after the scroll are repainted along with the exposed strip.
                let overlay_rows = if self.display_list_has_overlays {
                    let old_y = old_px_y as f32 / s;
                    match (
                        nirvana_gfx::canvas::overlay_bands(list, self.scroll_x, old_y, s, self.width),
                        nirvana_gfx::canvas::overlay_bands(list, self.scroll_x, snapped_y, s, self.width),
                    ) {
                        (Some(before), Some(after)) => Some(
                            before
                                .into_iter()
                                .map(|(y0, y1)| (y0 - dy_px, y1 - dy_px))
                                .chain(after)
                                .collect::<Vec<_>>(),
                        ),
                        _ => None,
                    }
                } else {
                    Some(Vec::new())
                };
                let max_shift = ((self.height as i64) * 2) / 3;
                if let Some(overlay_rows) = overlay_rows
                    && dy_px.abs() < max_shift
                {
                    let h = self.height as i64;
                    let mut rows: Vec<(i64, i64)> = overlay_rows
                        .into_iter()
                        .map(|(y0, y1)| (y0.max(0), y1.min(h)))
                        .filter(|(y0, y1)| y1 > y0)
                        .collect();
                    let exposed = if dy_px > 0 { (h - dy_px, h) } else { (0, -dy_px) };
                    rows.push(exposed);
                    rows.sort_unstable();
                    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(rows.len());
                    for (y0, y1) in rows {
                        match merged.last_mut() {
                            Some(last) if y0 <= last.1 => last.1 = last.1.max(y1),
                            _ => merged.push((y0, y1)),
                        }
                    }
                    let repaint: i64 = merged.iter().map(|(a, b)| b - a).sum();
                    // Past this much repainting a full frame costs about the same.
                    if repaint < max_shift
                        && self.canvas.shift_vertical(dy_px as i32).is_some()
                    {
                        // Align logical scroll_y to the exact shifted integer pixel offset to avoid drift.
                        self.scroll_y = snapped_y;
                        for (y0, y1) in merged {
                            let (y0, y1) = (y0 as u32, y1 as u32);
                            self.canvas.clear_band_with_color(y0, y1, self.canvas_bg);
                            self.canvas.render_display_list_band_with_scale(
                                list,
                                -self.scroll_x,
                                -self.scroll_y,
                                s,
                                y0,
                                y1,
                            );
                        }
                        self.last_blit_scroll_px = Some((new_px_x, new_px_y));
                        self.canvas_paint_params = Some((s.to_bits(), self.canvas_bg, nirvana_font::font_generation()));
                        self.shifted_scroll_frames += 1;
                        return;
                    }
                }
            }

            if self.gpu.has_surface() {
                // Keep the canvas current so the next scroll frame can shift it.
                self.canvas.clear_with_color(self.canvas_bg);
                self.canvas.render_display_list_with_scale(list, -self.scroll_x, -self.scroll_y, s);
                self.framebuffer_dirty = false;
            } else if !self.gpu.paint(&mut self.canvas, list, -self.scroll_x, -self.scroll_y, s, self.canvas_bg) {
                self.canvas.clear_with_color(self.canvas_bg);
                self.canvas.render_display_list_with_scale(list, -self.scroll_x, -self.scroll_y, s);
                self.framebuffer_dirty = false;
            } else {
                self.framebuffer_dirty = false;
            }
            self.last_blit_scroll_px = Some((new_px_x, new_px_y));
            self.canvas_paint_params = Some((s.to_bits(), self.canvas_bg, nirvana_font::font_generation()));
        }
    }

    /// How many frames so far found their display list already on the canvas and painted
    /// nothing (see `render_frame`).
    /// Frames painted only in the rows their display list changed.
    pub fn partial_frames(&self) -> u64 {
        self.partial_frames
    }

    pub fn unchanged_frames(&self) -> u64 {
        self.unchanged_frames
    }

    /// How many scroll frames so far were drawn by shifting the previous frame and
    /// repainting only the exposed strip and fixed or sticky content, instead of a full
    /// repaint.
    pub fn shifted_scroll_frames(&self) -> u64 {
        self.shifted_scroll_frames
    }

    /// Returns the latest mobile viewport containment report (clamped boxes & inner scrollers).
    #[inline]
    pub fn last_containment_report(&self) -> Option<&nirvana_layout::mobile_viewport::ContainmentReport> {
        self.last_containment_report.as_ref()
    }

    /// Scrolls the viewport by the given logical delta `(dx, dy)`, clamped to document bounds
    /// with dominant-axis locking on active touch gestures.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        if !(dx.is_finite() && dy.is_finite()) {
            return;
        }
        if self.gesture_target == GestureTarget::Undecided && (dx.abs() > 0.01 || dy.abs() > 0.01) {
            self.gesture_target = match self.gesture_anchor {
                Some(a) => self.pick_scroll_target(a, dx, dy),
                None => GestureTarget::Page,
            };
        }
        if let GestureTarget::Element(id) = self.gesture_target {
            let (x, y) = self.element_scroll_offset(id);
            self.scroll_element_to(id, x + dx, y + dy);
            return;
        }
        let (max_x, max_y) = self.max_scroll();
        let (eff_dx, eff_dy) = if let Some((px, py)) = self.gesture_anchor {
            let bounds = nirvana_layout::mobile_viewport::ScrollBounds::ltr(max_x, max_y);
            let s = self.render_scale().max(1.0);
            let input = nirvana_layout::mobile_viewport::ScrollInputDelta::touch(
                dx,
                dy,
                px / s,
                py / s,
            );
            let res = self.axis_lock_arbiter.process_delta(
                input,
                &bounds,
                nirvana_core::geometry::Point::new(self.scroll_x, self.scroll_y),
            );
            let ts_ms = self.now_sched_ms();
            self.health_hub.record_gesture_audit(
                1,
                crate::runtime_health_guard::GestureAxisAudit {
                    raw_dx: dx,
                    raw_dy: dy,
                    applied_dx: res.applied_dx,
                    applied_dy: res.applied_dy,
                    arbiter_state: res.axis_lock,
                    on_inner_carousel: false,
                    timestamp_ms: ts_ms,
                },
            );
            (res.applied_dx, res.applied_dy)
        } else {
            let clamped_dx = if max_x <= 0.0 { 0.0 } else { dx };
            (clamped_dx, dy)
        };
        if eff_dx.abs() <= 1e-5 && eff_dy.abs() <= 1e-5 && (dx.abs() > 0.01 || dy.abs() > 0.01) {
            self.scroll_to(self.scroll_x, self.scroll_y);
            return;
        }
        let ns = self.now_sched_ns();
        let _ = self.smooth_sched.notify_scroll_delta(ns, eff_dx, eff_dy);
        self.scroll_to(self.scroll_x + eff_dx, self.scroll_y + eff_dy);
    }

    /// Returns current viewport scroll offset `(scroll_x, scroll_y)` in logical units.
    #[inline]
    pub fn scroll_offset(&self) -> (f32, f32) {
        (self.scroll_x, self.scroll_y)
    }

    /// Returns the lock-free shared compositor state handle (`S-01`) for UI/render threads.
    #[inline]
    pub fn compositor_shared_state(&self) -> std::sync::Arc<crate::compositor::CompositorSharedState> {
        std::sync::Arc::clone(&self.compositor_state)
    }

    /// Reads the latest tear-free compositor snapshot (`S-01`).
    #[inline]
    pub fn compositor_snapshot(&self) -> crate::compositor::CompositorSnapshot {
        self.compositor_state.snapshot()
    }

    /// Returns a reference to the pinch-zoom controller (`S-11`).
    #[inline]
    pub fn pinch_zoom_controller(&self) -> &crate::compositor::PinchZoomController {
        &self.pinch_zoom
    }

    /// Returns a mutable reference to the pinch-zoom controller (`S-11`).
    #[inline]
    pub fn pinch_zoom_controller_mut(&mut self) -> &mut crate::compositor::PinchZoomController {
        &mut self.pinch_zoom
    }

    /// Returns a reference to the scroll anchor tracker (`S-18`).
    #[inline]
    pub fn scroll_anchor_tracker(&self) -> &crate::compositor::ScrollAnchorTracker {
        &self.scroll_anchor
    }

    /// Returns a mutable reference to the scroll anchor tracker (`S-18`).
    #[inline]
    pub fn scroll_anchor_tracker_mut(&mut self) -> &mut crate::compositor::ScrollAnchorTracker {
        &mut self.scroll_anchor
    }

    /// Returns the total scrollable document dimensions `(width, height)` in O(1) from cached layout extent.
    #[inline]
    pub fn document_dimensions(&self) -> (f32, f32) {
        if self.layout_root.is_some() {
            self.cached_doc_extent
        } else {
            (self.width as f32, self.height as f32)
        }
    }

    /// Returns the maximum scroll offset `(max_x, max_y)` in logical coordinates.
    pub fn max_scroll(&self) -> (f32, f32) {
        let (doc_w, doc_h) = self.document_dimensions();
        let logical_w = self.width as f32 / self.render_scale();
        let logical_h = self.height as f32 / self.render_scale();
        let max_x = (doc_w - logical_w).max(0.0);
        let max_y = (doc_h - logical_h).max(0.0);
        (max_x, max_y)
    }

    /// Performs hit-testing at physical screen coordinates `(screen_x, screen_y)`.
    /// The page's `<video>` elements that are on screen, for the app to play inline:
    /// `{"layers":[{"node","x","y","w","h","src","poster","autoplay","muted","loop",
    /// "controls","want","t","vis"}]}` with the box in surface pixels. `want` is whether the
    /// page wants it playing (an untouched `autoplay muted` video does); `vis` is the share of
    /// the box on screen. `src` is absolute, or `mse:<id>` / `blob:` for script-fed media.
    pub fn video_layers_json(&mut self) -> String {
        let Some(dom) = self.dom.as_ref() else { return r#"{"layers":[]}"#.to_string() };
        if self.video_boxes.is_none() {
            let mut boxes = Vec::new();
            if let Some(root) = self.layout_root.as_ref() {
                let mut stack = vec![root];
                while let Some(b) = stack.pop() {
                    if let Some(id) = b.node_id()
                        && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("video"))
                    {
                        let c = b.dimensions.content;
                        if c.width() >= 2.0 && c.height() >= 2.0 {
                            boxes.push((id, c));
                        }
                    }
                    stack.extend(b.children.iter());
                }
            }
            self.video_boxes = Some(boxes);
        }
        let scale = self.render_scale();
        let (vw, vh) = (self.width as f32, self.height as f32);
        let mut on_screen = Vec::new();
        for &(id, r) in self.video_boxes.as_deref().unwrap_or(&[]) {
            let (x, y) = ((r.x() - self.scroll_x) * scale, (r.y() - self.scroll_y) * scale);
            let (w, h) = (r.width() * scale, r.height() * scale);
            let ix = (x + w).min(vw) - x.max(0.0);
            let iy = (y + h).min(vh) - y.max(0.0);
            if ix > 0.0 && iy > 0.0 {
                on_screen.push((id, r, x, y, w, h, (ix * iy) / (w * h)));
            }
        }
        if on_screen.is_empty() {
            return r#"{"layers":[]}"#.to_string();
        }
        // The page's own view of each element: playing or not, muted, its clock.
        let states = self
            .evaluate_js("typeof __nirvanaVideoStates==='function'?__nirvanaVideoStates():''")
            .unwrap_or_default();
        let mut by_node: HashMap<usize, (bool, bool, f64, bool)> = HashMap::new();
        for rec in states.split(';') {
            let f: Vec<&str> = rec.split(',').collect();
            if f.len() == 5
                && let Ok(n) = f[0].parse::<usize>()
            {
                by_node.insert(n, (f[1] == "1", f[2] == "1", f[3].parse().unwrap_or(0.0), f[4] == "1"));
            }
        }
        let Some(dom) = self.dom.as_ref() else { return r#"{"layers":[]}"#.to_string() };
        let base = self.current_url.as_deref().and_then(|u| Url::parse(u).ok());
        let resolve = |raw: &str| -> Option<String> {
            if raw.starts_with("mse:") || raw.starts_with("blob:") {
                return Some(raw.to_string());
            }
            let u = match &base {
                Some(b) => b.join(raw).ok()?,
                None => Url::parse(raw).ok()?,
            };
            matches!(u.scheme(), "http" | "https").then(|| u.to_string())
        };
        // Positions also go out in document pixels with the scroll they were taken at, so the
        // app can keep its players on the page while it scrolls between two of these lists.
        let mut out = format!(
            r#"{{"scale":{scale:.4},"sx":{:.2},"sy":{:.2},"layers":["#,
            self.scroll_x, self.scroll_y
        );
        for (i, (id, doc, x, y, w, h, vis)) in on_screen.into_iter().enumerate() {
            let attr = |n: &str| dom.get_attribute(id, n).is_some();
            let src = crate::hit_test::media_source_of(dom, id).and_then(|s| resolve(&s));
            let poster = dom.get_attribute(id, "poster").map(str::trim).filter(|p| !p.is_empty()).and_then(resolve);
            let (want, muted, t, looped) = by_node
                .get(&(id.raw() as usize))
                .copied()
                .unwrap_or((attr("autoplay") && attr("muted"), attr("muted"), 0.0, attr("loop")));
            // Script-fed media: playable once the page has appended video for it.
            let mut ready = true;
            let mut vtrack = String::new();
            if let Some(mse_id) = src.as_deref().and_then(|s| s.strip_prefix("mse:")).and_then(|n| n.parse::<u64>().ok()) {
                let video = nirvana_core::media_source::info(mse_id).and_then(|info| {
                    info.tracks
                        .iter()
                        .enumerate()
                        .find(|(_, (mime, ranges))| mime.starts_with("video/") && !ranges.is_empty())
                        .map(|(i, (mime, _))| (i, mime.clone()))
                });
                ready = video.is_some();
                if let Some((i, mime)) = video {
                    vtrack = format!(r#","vtrack":{i},"vmime":"{}""#, crate::sandbox::json_escape(&mime));
                }
            }
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                r#"{{"node":{},"x":{x:.1},"y":{y:.1},"w":{w:.1},"h":{h:.1},"dx":{:.2},"dy":{:.2},"src":{},"poster":{},"autoplay":{},"muted":{muted},"loop":{looped},"controls":{},"want":{want},"t":{t:.3},"vis":{vis:.3},"ready":{ready}{vtrack}}}"#,
                id.raw(),
                doc.x(),
                doc.y(),
                src.map_or("null".to_string(), |s| format!("\"{}\"", crate::sandbox::json_escape(&s))),
                poster.map_or("null".to_string(), |s| format!("\"{}\"", crate::sandbox::json_escape(&s))),
                attr("autoplay"),
                attr("controls"),
            ));
        }
        out.push_str("]}");
        out
    }

    pub fn hit_test(&self, screen_x: f32, screen_y: f32) -> Option<HitTestResult> {
        let dom = self.dom.as_ref()?;
        let hit_node_id = self.hit_node(screen_x, screen_y)?;
        Some(resolve_hit_target(dom, hit_node_id))
    }

    /// The node painted on top at physical screen point `(screen_x, screen_y)`. It is read
    /// from the display list, so z-order, `overflow` clips, scrolled boxes, fixed and
    /// sticky boxes, transforms and `pointer-events: none` all count. A point that no box
    /// covers lands on the root element, as in browsers.
    fn hit_node(&self, screen_x: f32, screen_y: f32) -> Option<NodeId> {
        let s = self.render_scale();
        let (vx, vy) = (screen_x / s, screen_y / s);
        if !(vx.is_finite() && vy.is_finite()) {
            return None;
        }
        match self.display_list {
            Some(ref list) => nirvana_gfx::hit::hit_test(list, vx, vy, self.scroll_x, self.scroll_y)
                .or_else(|| self.dom.as_ref().and_then(document_element_of)),
            None => self
                .layout_root
                .as_ref()?
                .hit_test(Point::new(vx + self.scroll_x, vy + self.scroll_y)),
        }
    }

    /// The snapshot a style pass reads: the last measured timelines, or an empty one that
    /// only collects what the pass asks for.
    fn timeline_snapshot_for_style(&self, logical_w: f32, logical_h: f32) -> std::sync::Arc<TimelineSnapshot> {
        self.scroll_timelines
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(TimelineSnapshot::new(f64::from(logical_w), f64::from(logical_h), 16.0)))
    }

    /// Measures the timelines the last style pass asked for on `layout`. `None` when
    /// they are where the current snapshot says they are.
    fn measure_scroll_timelines(
        &self,
        dom: &DomTree,
        styles: &StyleTree,
        layout: Option<&LayoutBox>,
        extent: (f32, f32),
        viewport: (f32, f32),
    ) -> Option<TimelineSnapshot> {
        let page = crate::scroll_timelines::PageScroll { offset: (self.scroll_x, self.scroll_y), extent, viewport };
        let measurer = crate::scroll_timelines::TimelineMeasurer::new(dom, styles, layout, &self.element_scroll, page);
        let root_font = document_element_of(dom)
            .and_then(|h| styles.get_style(h))
            .map_or(16.0, |s| f64::from(s.font_size));
        let snap = measurer.measure(&self.scroll_timeline_requests, root_font);
        (!crate::scroll_timelines::unchanged(self.scroll_timelines.as_deref(), &snap)).then_some(snap)
    }

    fn set_scroll_timelines(&mut self, snap: TimelineSnapshot) {
        let snap = std::sync::Arc::new(snap);
        self.style_flush.borrow_mut().scroll_timelines = Some(snap.clone());
        self.scroll_timelines = Some(snap);
        self.scroll_timeline_epoch += 1;
    }

    /// Whether scroll-driven animations follow a scroller, so a scroll has to restyle.
    pub fn has_scroll_timelines(&self) -> bool {
        !self.scroll_timeline_requests.is_empty()
    }

    /// Scroll geometry of `id`'s box, when it has one.
    fn element_scroll_geometry(&self, id: NodeId) -> Option<nirvana_layout::scroll::ScrollGeometry> {
        let root = self.layout_root.as_ref()?;
        let st = self.style_tree.as_ref()?;
        let b = nirvana_layout::scroll::find_box(root, id)?;
        Some(scroll_geometry_for(b, st))
    }

    /// Scroll offset `(left, top)` of element `id` (0, 0 when it is not scrolled).
    pub fn element_scroll_offset(&self, id: NodeId) -> (f32, f32) {
        self.element_scroll.get(&id).copied().unwrap_or((0.0, 0.0))
    }

    /// Scrolls element scroll container `id` to `(x, y)`, clamped to its content. Returns
    /// whether it moved. The page sees a `scroll` event on the element at the next tick.
    pub fn scroll_element_to(&mut self, id: NodeId, x: f32, y: f32) -> bool {
        let Some(geo) = self.element_scroll_geometry(id) else { return false };
        let cur = self.element_scroll_offset(id);
        let next = geo.clamp((x, y));
        if (next.0 - cur.0).abs() < 0.01 && (next.1 - cur.1).abs() < 0.01 {
            return false;
        }
        self.element_scroll.insert(id, next);
        if !self.scrolled_elements.contains(&id) {
            self.scrolled_elements.push(id);
        }
        if let Some(ref js) = self.js_runtime {
            js.set_element_scroll(self.element_scroll.clone());
        }
        self.render_guarded();
        true
    }

    /// Starts a touch gesture at physical screen point `(screen_x, screen_y)`: the scrolls
    /// that follow move the scroll container under that point, or the page.
    pub fn begin_scroll_gesture(&mut self, screen_x: f32, screen_y: f32) {
        // The user scrolls: a place being restored is given up.
        self.scroll_restore = None;
        self.gesture_anchor = Some((screen_x, screen_y));
        self.gesture_target = GestureTarget::Undecided;
        self.axis_lock_arbiter.reset_gesture();
        let ns = self.now_sched_ns();
        self.smooth_sched.begin_touch_scroll(ns, screen_x, screen_y);
        let (max_x, max_y) = self.max_scroll();
        let bounds = nirvana_layout::mobile_viewport::ScrollBounds::ltr(max_x, max_y);
        let s = self.render_scale().max(1.0);
        let _ = self.axis_lock_arbiter.process_delta(
            nirvana_layout::mobile_viewport::ScrollInputDelta::touch_begin(
                screen_x / s,
                screen_y / s,
            ),
            &bounds,
            nirvana_core::geometry::Point::new(self.scroll_x, self.scroll_y),
        );
    }

    /// The innermost scroll container under the gesture's start point that can move in the
    /// direction of `(dx, dy)`, or the page.
    fn pick_scroll_target(&self, (sx, sy): (f32, f32), dx: f32, dy: f32) -> GestureTarget {
        let (Some(dom), Some(st)) = (self.dom.as_ref(), self.style_tree.as_ref()) else {
            return GestureTarget::Page;
        };
        let html = document_element_of(dom);
        let vertical = dy.abs() >= dx.abs();
        let mut cur = self.hit_node(sx, sy);
        while let Some(id) = cur {
            cur = dom.parent(id);
            if dom.node_type(id) != Some(NodeType::Element)
                || Some(id) == html
                || dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("body"))
            {
                continue;
            }
            let Some(s) = st.get_style(id) else { continue };
            if s.is_scroll_container() {
                let (ox, oy) = s.used_overflow();
                if let Some(geo) = self.element_scroll_geometry(id) {
                    let (mx, my) = geo.max_scroll();
                    let (cx, cy) = self.element_scroll_offset(id);
                    let can = |o: nirvana_style::values::Overflow, d: f32, c: f32, m: f32| {
                        o.user_scrollable() && m > 0.5 && ((d > 0.0 && c < m - 0.5) || (d < 0.0 && c > 0.5))
                    };
                    let moves = if vertical { can(oy, dy, cy, my) } else { can(ox, dx, cx, mx) };
                    if moves {
                        return GestureTarget::Element(id);
                    }
                }
            }
            if s.position == nirvana_style::values::Position::Fixed {
                break;
            }
        }
        GestureTarget::Page
    }

    /// Handles a click/touch tap at physical screen coordinates `(screen_x, screen_y)`.
    /// Whether moving `:hover` from `old` to `new` may change a computed style on this
    /// page (see `nirvana_style::hover_dependence`).
    fn hover_move_may_restyle(&mut self, dom: &DomTree, old: Option<NodeId>, new: Option<NodeId>) -> bool {
        let sheets_gen = self.sheets_gen;
        let sel = match &self.hover_selectors {
            Some((g, sel)) if *g == sheets_gen => sel.clone(),
            _ => {
                let sheets: Vec<&StyleSheet> = self.stylesheets.iter().collect();
                let sel = std::rc::Rc::new(nirvana_style::hover_dependence::HoverSelectors::collect(
                    nirvana_style::user_agent::user_agent_stylesheet(),
                    &sheets,
                ));
                self.hover_selectors = Some((sheets_gen, sel.clone()));
                sel
            }
        };
        sel.change_may_restyle(dom, old, new)
    }

    pub fn handle_click(&mut self, screen_x: f32, screen_y: f32) -> Option<HitTestResult> {
        // What the page had focused before its click handlers ran: a handler that focuses
        // something else (a search box it opens) decides where the focus goes.
        let script_focus_before = self.script_focused();
        let mut hit = self.hit_test(screen_x, screen_y);
        let mut default_prevented = false;
        let mut js_nav_url: Option<String> = None;
        let mut js_scroll: Option<nirvana_js::ScrollIntent> = None;
        let renders_before = self.render_count;
        // A tap leaves the tapped element hovered, as touch browsers do, so `:hover`
        // menus open on tap and close when something else is tapped.
        let new_hover = hit.as_ref().map(|h| h.node_id);
        let hover_changed = self.hovered_element != new_hover;
        let target_before = self.target_element;
        self.hovered_element = new_hover;

        if let Some(ref result) = hit {
            let mut dom_mutated = false;
            let scale = self.render_scale();
            let client = (screen_x / scale, screen_y / scale);
            let page = (client.0 + self.scroll_x, client.1 + self.scroll_y);
            if let Some(ref mut js) = self.js_runtime {
                let target = result.node_id;
                // The event sequence a touch screen tap produces. Cancelling `touchstart`
                // or `touchend` suppresses the compatibility mouse events and the click.
                let mut touch_cancelled = false;
                for ev in ["pointerover", "pointerdown", "touchstart", "pointerup", "pointerout", "touchend"] {
                    if let Ok(false) = js.dispatch_pointer_event(target, ev, client, page)
                        && ev.starts_with("touch")
                    {
                        touch_cancelled = true;
                    }
                }
                if touch_cancelled {
                    default_prevented = true;
                } else {
                    for ev in ["mouseover", "mousemove", "mousedown", "mouseup"] {
                        let _ = js.dispatch_pointer_event(target, ev, client, page);
                    }
                    if let Ok(allowed) = js.dispatch_pointer_event(target, "click", client, page) {
                        default_prevented = !allowed;
                    }
                }
                js_nav_url = js.take_pending_navigation();
                js_scroll = js.take_pending_scroll();
                if let Some(sel) = js.take_select_picker_request() {
                    self.pending_select_picker = Some(sel);
                }
                if let Some(input) = js.take_file_chooser_request() {
                    self.pending_file_chooser = Some(input);
                }
                if let Some(input) = js.take_value_picker_request() {
                    self.pending_value_picker = Some(input);
                }
                if js.has_mutated() {
                    dom_mutated = true;
                }
            }

            if dom_mutated {
                self.render_guarded();
            }

            if let Some(intent) = js_scroll {
                match intent {
                    nirvana_js::ScrollIntent::Coords(x, y) => self.scroll_to(x, y),
                    nirvana_js::ScrollIntent::Element(nid) => {
                        if let Some(ref root) = self.layout_root {
                            let clearance = crate::interaction::estimate_top_header_clearance(root);
                            if let Some(ty) = crate::interaction::compute_scroll_y_for_node(root, nid, clearance) {
                                self.scroll_to(self.scroll_x, ty);
                            }
                        }
                    }
                }
            }

            let mut focus_override: Option<NodeId> = None;
            let mut form_submit_url: Option<String> = None;
            let mut handled_href_internally = false;

            if !default_prevented {
                if let Some(ref raw_href) = result.href {
                    let trimmed = raw_href.trim();
                    if self.link_downloads(result.node_id, trimmed) {
                        // `<a download>`: save the file, stay on the page.
                        handled_href_internally = true;
                        if let Some(ref mut js) = self.js_runtime {
                            let name = self
                                .dom
                                .as_ref()
                                .and_then(|d| d.get_attribute(result.node_id, "download"))
                                .unwrap_or_default();
                            let mut call = String::from("__nirvanaDownload(");
                            crate::interaction::push_json_str(&mut call, trimmed);
                            call.push(',');
                            crate::interaction::push_json_str(&mut call, name);
                            call.push(')');
                            let _ = js.eval(&call);
                        }
                        self.collect_script_downloads();
                    } else if let Some(js_code) = trimmed
                        .strip_prefix("javascript:")
                        .or_else(|| trimmed.strip_prefix("JAVASCRIPT:"))
                    {
                        handled_href_internally = true;
                        let mut mutated = false;
                        if let Some(ref mut js) = self.js_runtime {
                            let _ = js.eval(js_code);
                            if js_nav_url.is_none() {
                                js_nav_url = js.take_pending_navigation();
                            }
                            mutated = js.has_mutated();
                        }
                        if mutated {
                            self.render_guarded();
                        }
                    } else if let Some(fragment) = crate::interaction::extract_same_page_fragment(
                        trimmed,
                        self.current_url.as_deref(),
                    ) {
                        let frag_target = self
                            .dom
                            .as_ref()
                            .and_then(|dom| crate::interaction::find_fragment_target(dom, &fragment));
                        if frag_target.is_some() {
                            self.target_element = frag_target;
                        }
                        let target_y_opt = frag_target.and_then(|target_nid| {
                            let root = self.layout_root.as_ref()?;
                            let clearance = crate::interaction::estimate_top_header_clearance(root);
                            crate::interaction::compute_scroll_y_for_node(root, target_nid, clearance)
                        });
                        if let Some(target_y) = target_y_opt {
                            handled_href_internally = true;
                            self.scroll_to(self.scroll_x, target_y);
                        }
                        // The fragment becomes a session history entry: the URL changes in
                        // place and `hashchange` fires, as in browsers.
                        let abs = self
                            .current_url
                            .as_deref()
                            .and_then(|c| Url::parse(c).ok())
                            .and_then(|b| b.join(trimmed).ok())
                            .map(|u| u.as_str());
                        if let (Some(abs), Some(js)) = (abs, self.js_runtime.as_mut()) {
                            let mut call =
                                String::from("typeof __nirvanaFragmentNavigate === 'function' && __nirvanaFragmentNavigate(");
                            crate::interaction::push_json_str(&mut call, &abs);
                            call.push(')');
                            let _ = js.eval(&call);
                            // The engine has scrolled to the target already.
                            let _ = js.take_pending_navigation();
                        }
                        self.sync_document_url();
                    }
                }

                let mut native_dom_changed = false;
                let mut changed_control: Option<NodeId> = None;
                let mut slider_tap: Option<NodeId> = None;
                // A label's activation clicks its control (HTML §4.10.4), so the control's
                // own `click` listeners run, as when the control itself is tapped.
                let mut via_label = false;
                if let Some(ref shared) = self.shared_dom {
                    let mut dom = shared.borrow_mut();
                    let label_target = crate::interaction::resolve_label_target(&dom, result.node_id);
                    let target_id = label_target.unwrap_or(result.node_id);
                    if crate::interaction::toggle_checkable_input(&mut dom, target_id) {
                        native_dom_changed = true;
                        changed_control = Some(target_id);
                        via_label = label_target.is_some_and(|t| t != result.node_id);
                    } else if crate::interaction::toggle_details_if_summary(&mut dom, result.node_id) {
                        native_dom_changed = true;
                    } else if let Some(sel) = crate::interaction::tapped_select(&dom, target_id) {
                        self.pending_select_picker = Some(sel);
                    } else if crate::interaction::is_enabled_file_input(&dom, target_id) {
                        self.pending_file_chooser = Some(target_id);
                    } else if crate::interaction::value_picker_kind(&dom, target_id).is_some() {
                        self.pending_value_picker = Some(target_id);
                    } else if crate::interaction::is_enabled_range(&dom, target_id) {
                        slider_tap = Some(target_id);
                    } else if let Some(lbl_target) = label_target {
                        focus_override = Some(lbl_target);
                    }
                } else if let Some(ref mut dom) = self.dom {
                    let label_target = crate::interaction::resolve_label_target(dom, result.node_id);
                    let target_id = label_target.unwrap_or(result.node_id);
                    if crate::interaction::toggle_checkable_input(dom, target_id) {
                        native_dom_changed = true;
                        changed_control = Some(target_id);
                        via_label = label_target.is_some_and(|t| t != result.node_id);
                    } else if crate::interaction::toggle_details_if_summary(dom, result.node_id) {
                        native_dom_changed = true;
                    } else if let Some(sel) = crate::interaction::tapped_select(dom, target_id) {
                        self.pending_select_picker = Some(sel);
                    } else if crate::interaction::is_enabled_file_input(dom, target_id) {
                        self.pending_file_chooser = Some(target_id);
                    } else if crate::interaction::value_picker_kind(dom, target_id).is_some() {
                        self.pending_value_picker = Some(target_id);
                    } else if crate::interaction::is_enabled_range(dom, target_id) {
                        slider_tap = Some(target_id);
                    } else if let Some(lbl_target) = label_target {
                        focus_override = Some(lbl_target);
                    }
                }
                // A tap on a slider moves its thumb to the tap.
                if let Some(slider) = slider_tap
                    && self.set_slider_at(slider, screen_x)
                {
                    native_dom_changed = true;
                    changed_control = Some(slider);
                }
                if native_dom_changed {
                    if let Some(ref shared) = self.shared_dom {
                        self.dom = Some(shared.borrow().clone());
                    }
                    if let (Some(ctrl_id), Some(ref mut js)) = (changed_control, self.js_runtime.as_mut()) {
                        if via_label {
                            let _ = js.dispatch_event(ctrl_id, "click");
                        }
                        let _ = js.dispatch_event(ctrl_id, "input");
                        let _ = js.dispatch_event(ctrl_id, "change");
                    }
                    self.render_guarded();
                }

                if !handled_href_internally && result.href.is_none() {
                    let form_info = self
                        .dom
                        .as_ref()
                        .and_then(|dom| crate::interaction::find_submit_form(dom, result.node_id));
                    let mut dialog_form = None;
                    if let Some((form_id, submitter_id)) = form_info {
                        let mut submit_allowed = true;
                        if let Some(ref mut js) = self.js_runtime {
                            if let Ok(allowed) = js.dispatch_event(form_id, "submit") {
                                submit_allowed = allowed;
                            }
                            if js_nav_url.is_none() {
                                js_nav_url = js.take_pending_navigation();
                            }
                            if js.has_mutated() {
                                self.render_guarded();
                            }
                        }
                        if submit_allowed && let Some(ref dom) = self.dom {
                            match crate::interaction::build_form_submission(
                                dom,
                                form_id,
                                Some(submitter_id),
                                &self.input_buffers,
                                self.current_url.as_deref(),
                            ) {
                                Some(crate::interaction::FormSubmission::Get(u)) => form_submit_url = Some(u),
                                Some(crate::interaction::FormSubmission::Post { url, content_type, body }) => {
                                    // The fields go in the request body, not the URL.
                                    *self.pending_form_post.borrow_mut() =
                                        Some((url.clone(), NavPost { content_type, body }, std::time::Instant::now()));
                                    form_submit_url = Some(url);
                                }
                                None if crate::interaction::form_method_is_dialog(dom, form_id, Some(submitter_id)) => {
                                    // `method=dialog` closes the dialog around the form with
                                    // the submitter's value (HTML §4.10.21.3).
                                    dialog_form = Some((form_id, submitter_id));
                                }
                                None => {}
                            }
                        }
                    }
                    if let (Some((form_id, submitter_id)), Some(js)) = (dialog_form, self.js_runtime.as_mut()) {
                        let _ = js.call_global_with_nodes("__nirvanaDialogSubmit", &[form_id, submitter_id]);
                        if js.has_mutated() {
                            self.render_guarded();
                        }
                    }
                }
            }

            let focus_node = focus_override.unwrap_or(result.node_id);
            let is_text_input = self.dom.as_ref().is_some_and(|d| {
                d.tag_name(focus_node).is_some_and(|t| {
                    if t.eq_ignore_ascii_case("textarea") {
                        return true;
                    }
                    if t.eq_ignore_ascii_case("input") {
                        let itype = d.get_attribute(focus_node, "type").unwrap_or("text");
                        // Controls with a picker or none (files, colours, dates, ranges,
                        // image buttons) take no keyboard.
                        return !matches!(
                            itype.to_ascii_lowercase().as_str(),
                            "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden" | "file" | "color" | "range"
                                | "image" | "date" | "time" | "datetime-local" | "month" | "week"
                        );
                    }
                    false
                })
            });
            if is_text_input {
                let cursor_idx = self.field_index_at(focus_node, screen_x, screen_y);
                self.focus(focus_node, cursor_idx);
            } else if let Some(moved_to) = self.script_focused().filter(|&n| Some(n) != script_focus_before) {
                // The page's click handler focused something (a search box it just
                // opened): that keeps the focus, as in browsers, and the keyboard follows.
                self.adopt_script_focus(moved_to);
            } else {
                self.blur();
            }

            if let Some(ref mut h) = hit {
                if default_prevented || handled_href_internally {
                    h.href = None;
                }
                if let Some(sub_url) = form_submit_url {
                    h.href = Some(sub_url);
                }
                if let Some(nav_raw) = js_nav_url {
                    if let Some(frag) = crate::interaction::extract_same_page_fragment(
                        &nav_raw,
                        self.current_url.as_deref(),
                    ) {
                        let frag_target = self
                            .dom
                            .as_ref()
                            .and_then(|dom| crate::interaction::find_fragment_target(dom, &frag));
                        if frag_target.is_some() {
                            self.target_element = frag_target;
                        }
                        let target_y_opt = frag_target.and_then(|target_nid| {
                            let root = self.layout_root.as_ref()?;
                            let clearance = crate::interaction::estimate_top_header_clearance(root);
                            crate::interaction::compute_scroll_y_for_node(root, target_nid, clearance)
                        });
                        if let Some(ty) = target_y_opt {
                            self.scroll_to(self.scroll_x, ty);
                        }
                        h.href = None;
                    } else {
                        let resolved = self
                            .current_url
                            .as_deref()
                            .and_then(|cur| Url::parse(cur).ok())
                            .and_then(|base| base.join(&nav_raw).ok())
                            .map(|u| u.as_str().to_string())
                            .unwrap_or(nav_raw);
                        h.href = Some(resolved);
                    }
                }
            }
        } else {
            self.blur();
        }

        // Nothing above repainted, but `:hover` or `:target` styles may differ now.
        let hover_restyles = hover_changed
            && match self.dom.take() {
                Some(dom) => {
                    let shown = dom.element_state().hovered;
                    let may = self.hover_move_may_restyle(&dom, shown, self.hovered_element);
                    self.dom = Some(dom);
                    may
                }
                None => true,
            };
        let state_changed = hover_restyles || self.target_element != target_before;
        if state_changed && self.render_count == renders_before && self.dom.is_some() {
            self.render_guarded();
        }

        hit
    }
    /// Focuses the given form element and places the caret cursor at `cursor_index`.
    pub fn focus(&mut self, node_id: NodeId, cursor_index: usize) {
        let (text, _, sel) = self.get_input_state(node_id);
        let clamped_cursor = cursor_index.min(text.chars().count());
        self.input_buffers.insert(node_id, (text, clamped_cursor, sel));
        let moved = self.focused_element != Some(node_id);
        if moved {
            self.finish_composing_text();
        }
        self.focused_element = Some(node_id);
        if moved {
            self.user_focus_to_script(Some(node_id));
        }
        self.render_guarded();
    }

    /// Tells page script that the user moved focus (a tap, the keyboard's Done): `change`
    /// on a text field left with a new value, then `blur`/`focusout` and
    /// `focus`/`focusin`, as for a focus change made by script.
    fn user_focus_to_script(&mut self, to: Option<NodeId>) {
        let Some(js) = self.js_runtime.as_mut() else { return };
        match to {
            Some(node) => {
                let _ = js.call_global_with_node_and_strings("__nirvanaUserFocus", node, &[]);
            }
            None => {
                let _ = js.eval("typeof __nirvanaUserFocus === 'function' && __nirvanaUserFocus(null)");
            }
        }
        // The script DOM's focus now says `to`; a handler that moved it elsewhere is
        // adopted on the next frame.
        self.script_focus_seen = to;
    }

    /// Runs the page's `keydown` and `beforeinput` for an edit the user is about to make
    /// in `node`. `false` when a listener cancelled it.
    fn user_edit_begins(&mut self, node: NodeId, input_type: &str, data: Option<&str>) -> bool {
        self.user_edit_begins_composing(node, input_type, data, false)
    }

    fn user_edit_begins_composing(&mut self, node: NodeId, input_type: &str, data: Option<&str>, composing: bool) -> bool {
        let Some(js) = self.js_runtime.as_mut() else { return true };
        let flag = composing.then_some("1");
        js.call_global_with_node_and_strings("__nirvanaBeforeUserEdit", node, &[Some(input_type), data, flag])
            .is_none_or(|r| r != "false")
    }

    fn user_composition_event(&mut self, node: NodeId, kind: &str, data: &str) {
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.call_global_with_node_and_strings("__nirvanaUserComposition", node, &[Some(kind), Some(data)]);
        }
    }

    /// Writes `value` into the control and puts the caret at `cursor`.
    fn set_edited_value(&mut self, node: NodeId, value: String, cursor: usize) {
        if let Some(ref s_dom) = self.shared_dom {
            s_dom.borrow_mut().set_control_value(node, &value);
        }
        if let Some(ref mut dom) = self.dom {
            dom.set_control_value(node, &value);
        }
        self.input_buffers.insert(node, (value, cursor, None));
    }

    /// The keyboard's word in progress: `text` replaces the word composed so far (or
    /// the selection, when a new word starts) and the caret follows it. The page gets
    /// `compositionstart` for a new word, then `beforeinput`, `compositionupdate` and
    /// `input` with `inputType` "insertCompositionText" and `isComposing`.
    pub fn set_composing_text(&mut self, text: &str) {
        let Some(node) = self.focused_element else { return };
        let (value, cursor, sel) = self.get_input_state(node);
        let len = value.chars().count();
        let (start, old_len) = match self.composition {
            Some((n, s, l)) if n == node && s + l <= len => (s, l),
            _ => {
                if text.is_empty() {
                    return;
                }
                let (a, b) = sel
                    .map(|(a, b)| (a.min(b).min(len), a.max(b).min(len)))
                    .filter(|(a, b)| a < b)
                    .unwrap_or((cursor.min(len), cursor.min(len)));
                self.user_composition_event(node, "compositionstart", "");
                (a, b - a)
            }
        };
        if !self.user_edit_begins_composing(node, "insertCompositionText", Some(text), true) {
            self.render_guarded();
            return;
        }
        let chars: Vec<char> = value.chars().collect();
        let end = (start + old_len).min(chars.len());
        let start = start.min(end);
        let mut next: String = chars[..start].iter().collect();
        next.push_str(text);
        next.extend(&chars[end..]);
        let new_len = text.chars().count();
        self.set_edited_value(node, next, start + new_len);
        self.composition = (new_len > 0).then_some((node, start, new_len));
        self.user_composition_event(node, "compositionupdate", text);
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.call_global_with_node_and_strings(
                "__nirvanaAfterUserEdit",
                node,
                &[Some("insertCompositionText"), Some(text), Some("1")],
            );
        }
        if new_len == 0 {
            self.user_composition_event(node, "compositionend", "");
        }
        self.render_guarded();
    }

    /// Ends the word in progress where it stands (`compositionend`).
    pub fn finish_composing_text(&mut self) {
        let Some((node, start, len)) = self.composition.take() else { return };
        let (value, _, _) = self.get_input_state(node);
        let word: String = value.chars().skip(start).take(len).collect();
        self.user_composition_event(node, "compositionend", &word);
        self.render_guarded();
    }

    /// Text the keyboard commits: it replaces the word in progress, if there is one, and
    /// ends it; otherwise it is typed at the caret.
    pub fn commit_text(&mut self, text: &str) {
        let composing = self.composition.is_some_and(|(n, _, _)| Some(n) == self.focused_element);
        if !composing {
            self.composition = None;
            if !text.is_empty() {
                self.insert_text(text);
            }
            return;
        }
        let current = {
            let (node, start, len) = self.composition.unwrap_or((NodeId::from_raw(0), 0, 0));
            let (value, _, _) = self.get_input_state(node);
            value.chars().skip(start).take(len).collect::<String>()
        };
        if current != text {
            self.set_composing_text(text);
        }
        self.finish_composing_text();
    }

    /// The suggestions of the focused field's `<datalist>` (`list` attribute) for what is
    /// typed so far, best first (exact, then prefix, word start and substring matches of
    /// an option's value or label), at most 8, as JSON `[{"value","label"}]`. `None`
    /// when the field has no list or nothing matches.
    pub fn datalist_suggestions(&self) -> Option<String> {
        let node = self.focused_element?;
        let dom = self.dom.as_ref()?;
        if !dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("input"))
            || dom.get_attribute(node, "readonly").is_some()
            || dom.get_attribute(node, "disabled").is_some()
        {
            return None;
        }
        let kind = dom.get_attribute(node, "type").unwrap_or("text").trim().to_ascii_lowercase();
        if !matches!(kind.as_str(), "" | "text" | "search" | "url" | "tel" | "email" | "number") {
            return None;
        }
        let list = dom.get_attribute(node, "list")?.trim();
        let filter = nirvana_html::DatalistFilter::from_dom_by_id(dom, list)?;
        let (value, _, _) = self.get_input_state(node);
        let items: Vec<String> = filter
            .filter(&value)
            .into_iter()
            // An option that is already the whole value has nothing left to offer.
            .filter(|m| m.option.value != value)
            .take(8)
            .map(|m| {
                let esc = crate::sandbox::json_escape;
                if m.option.label == m.option.value {
                    format!(r#"{{"value":"{}"}}"#, esc(&m.option.value))
                } else {
                    format!(r#"{{"value":"{}","label":"{}"}}"#, esc(&m.option.value), esc(&m.option.label))
                }
            })
            .collect();
        (!items.is_empty()).then(|| format!("[{}]", items.join(",")))
    }

    /// Fills the focused field with a `<datalist>` suggestion the user picked: the page
    /// gets `beforeinput` and `input` with `inputType` "insertReplacementText". Returns
    /// whether the value changed.
    pub fn choose_datalist_suggestion(&mut self, value: &str) -> bool {
        let Some(node) = self.focused_element else { return false };
        self.finish_composing_text();
        if !self.user_edit_begins(node, "insertReplacementText", Some(value)) {
            self.render_guarded();
            return false;
        }
        let value: String = match self.max_length(node) {
            Some(max) => value.chars().take(max).collect(),
            None => value.to_string(),
        };
        let len = value.chars().count();
        self.set_edited_value(node, value.clone(), len);
        self.user_edit_done(node, "insertReplacementText", Some(&value));
        self.render_guarded();
        true
    }

    /// Where the caret is in the focused field, in characters.
    /// How far the focused one-line field's text is scrolled left to keep the caret in
    /// view, in CSS px (0 when it fits or no such field is focused).
    pub fn focused_field_scroll(&self) -> f32 {
        if self.field_scroll.0 == self.focused_element { self.field_scroll.1 } else { 0.0 }
    }

    pub fn focused_caret(&self) -> Option<usize> {
        let node = self.focused_element?;
        let (value, cursor, _) = self.get_input_state(node);
        Some(cursor.min(value.chars().count()))
    }

    /// Runs the page's `input` and `keyup` after an edit the user made in `node`.
    fn user_edit_done(&mut self, node: NodeId, input_type: &str, data: Option<&str>) {
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.call_global_with_node_and_strings("__nirvanaAfterUserEdit", node, &[Some(input_type), data, None]);
        }
    }

    /// The most characters the focused control takes (`maxlength`), if it sets one.
    fn max_length(&self, node: NodeId) -> Option<usize> {
        let dom = self.dom.as_ref()?;
        let tag = dom.tag_name(node)?;
        if !(tag.eq_ignore_ascii_case("input") || tag.eq_ignore_ascii_case("textarea")) {
            return None;
        }
        dom.get_attribute(node, "maxlength")?.trim().parse::<usize>().ok()
    }

    /// The keyboard's Enter, Go or Search key in the focused field: `keydown`/`keypress`
    /// go to the page, then a textarea gets a new line and a single-line field submits
    /// its form, as a browser does (HTML implicit submission). Returns `true` when the
    /// key submitted a form (the caller can close the keyboard).
    pub fn press_enter(&mut self) -> bool {
        let Some(node) = self.focused_element else { return false };
        self.finish_composing_text();
        let outcome = self
            .js_runtime
            .as_mut()
            .and_then(|js| js.call_global_with_node_and_strings("__nirvanaUserEnter", node, &[]));
        let outcome = match outcome {
            Some(o) => o,
            // Without script the key still does its job.
            None => {
                let is_textarea = self.dom.as_ref().and_then(|d| d.tag_name(node)).is_some_and(|t| t.eq_ignore_ascii_case("textarea"));
                if is_textarea { "newline".to_string() } else { "none".to_string() }
            }
        };
        match outcome.as_str() {
            "newline" => {
                self.edit_insert(node, "\n", "insertLineBreak", None);
                false
            }
            "submit" => {
                self.render_guarded();
                true
            }
            _ => {
                self.render_guarded();
                false
            }
        }
    }

    /// Whether a tap on the link `node` opens a new tab, as in browsers: its `target` (or
    /// the document's `<base target>` when it has none) is `_blank` or a name, since no
    /// frame here has one. `_self`, `_parent` and `_top` keep the tab.
    /// Whether tapping this link saves its file rather than opening it: it has a
    /// `download` attribute and its address is this page's site, a `blob:` or a
    /// `data:` address (a link to another site's file is followed, as in browsers).
    fn link_downloads(&self, node: NodeId, href: &str) -> bool {
        let Some(dom) = self.dom.as_ref() else { return false };
        let is_link = dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("a") || t.eq_ignore_ascii_case("area"));
        if !is_link || dom.get_attribute(node, "download").is_none() {
            return false;
        }
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("blob:") || lower.starts_with("data:") {
            return true;
        }
        let Some(here) = self.current_url.as_deref().and_then(|u| Url::parse(u).ok()) else { return false };
        here.join(href).is_ok_and(|u| u.origin() == here.origin() && matches!(u.scheme(), "http" | "https"))
    }

    pub fn link_opens_new_tab(&self, node: NodeId) -> bool {
        let Some(dom) = self.dom.as_ref() else { return false };
        let is_link = dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("a") || t.eq_ignore_ascii_case("area"))
            && dom.get_attribute(node, "href").is_some();
        if !is_link {
            return false;
        }
        let target = match dom.get_attribute(node, "target") {
            Some(t) => t.trim().to_string(),
            None => {
                let mut base_target = None;
                let mut stack = vec![dom.root_id()];
                while let Some(id) = stack.pop() {
                    if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("base"))
                        && let Some(t) = dom.get_attribute(id, "target")
                    {
                        base_target = Some(t.trim().to_string());
                        break;
                    }
                    stack.extend(dom.children(id).into_iter().rev());
                }
                base_target.unwrap_or_default()
            }
        };
        !target.is_empty()
            && !["_self", "_parent", "_top"].iter().any(|k| target.eq_ignore_ascii_case(k))
    }

    /// What the focused field asks of the on-screen keyboard, as JSON:
    /// `{"tag","type","inputmode","enterkeyhint","autocomplete","multiline","in_form"}`
    /// (the keyboard layout, the Enter key's label, whether to learn what is typed).
    /// `None` when no text field has focus.
    pub fn focused_input_info(&self) -> Option<String> {
        let node = self.focused_element?;
        let dom = self.dom.as_ref()?;
        let tag = dom.tag_name(node)?.to_ascii_lowercase();
        if tag != "input" && tag != "textarea" {
            return None;
        }
        let attr = |name: &str| dom.get_attribute(node, name).map(|v| v.trim().to_ascii_lowercase()).unwrap_or_default();
        let kind = if tag == "textarea" { "textarea".to_string() } else { attr("type") };
        let kind = if kind.is_empty() { "text".to_string() } else { kind };
        let mut in_form = false;
        let mut cur = dom.parent(node);
        while let Some(p) = cur {
            if dom.tag_name(p).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
                in_form = true;
                break;
            }
            cur = dom.parent(p);
        }
        in_form |= !attr("form").is_empty();
        let esc = crate::sandbox::json_escape;
        Some(format!(
            r#"{{"tag":"{}","type":"{}","inputmode":"{}","enterkeyhint":"{}","autocomplete":"{}","multiline":{},"in_form":{},"has_next":{},"has_previous":{}}}"#,
            esc(&tag),
            esc(&kind),
            esc(&attr("inputmode")),
            esc(&attr("enterkeyhint")),
            esc(&attr("autocomplete")),
            tag == "textarea",
            in_form,
            self.adjacent_text_field(true).is_some(),
            self.adjacent_text_field(false).is_some()
        ))
    }

    /// Removes focus from currently focused element.
    pub fn blur(&mut self) {
        if self.focused_element.is_some() {
            self.finish_composing_text();
            self.focused_element = None;
            self.user_focus_to_script(None);
            self.render_guarded();
        }
    }

    /// Returns `true` if an `<input>` or `<textarea>` element currently has focus.
    pub fn is_input_focused(&self) -> bool {
        if let Some(id) = self.focused_element
            && let Some(ref dom) = self.dom
            && let Some(tag) = dom.tag_name(id)
        {
            tag.eq_ignore_ascii_case("input") || tag.eq_ignore_ascii_case("textarea")
        } else {
            false
        }
    }

    /// Returns the NodeId of the currently focused element, if any.
    pub fn focused_element(&self) -> Option<NodeId> {
        self.focused_element
    }

    /// The form a control belongs to: its `form` attribute's form, else the form around it.
    fn form_owner(&self, node: NodeId) -> Option<NodeId> {
        let dom = self.dom.as_ref()?;
        if let Some(id) = dom.get_attribute(node, "form").map(str::trim).filter(|v| !v.is_empty()) {
            let mut stack = vec![dom.root_id()];
            while let Some(n) = stack.pop() {
                if dom.get_attribute(n, "id") == Some(id) {
                    return dom.tag_name(n).filter(|t| t.eq_ignore_ascii_case("form")).map(|_| n);
                }
                stack.extend(dom.children(n).into_iter().rev());
            }
            return None;
        }
        let mut cur = dom.parent(node);
        while let Some(p) = cur {
            if dom.tag_name(p).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
                return Some(p);
            }
            cur = dom.parent(p);
        }
        None
    }

    /// Whether the keyboard types into this control: a textarea or a text-like input that
    /// is shown, enabled and not read-only.
    fn is_keyboard_field(&self, node: NodeId) -> bool {
        let Some(dom) = self.dom.as_ref() else { return false };
        let Some(tag) = dom.tag_name(node) else { return false };
        let textual = if tag.eq_ignore_ascii_case("textarea") {
            true
        } else if tag.eq_ignore_ascii_case("input") {
            let itype = dom.get_attribute(node, "type").unwrap_or("text").trim().to_ascii_lowercase();
            !matches!(
                itype.as_str(),
                "checkbox" | "radio" | "submit" | "button" | "reset" | "hidden" | "file" | "color" | "range"
                    | "image" | "date" | "time" | "datetime-local" | "month" | "week"
            )
        } else {
            false
        };
        textual
            && dom.get_attribute(node, "disabled").is_none()
            && dom.get_attribute(node, "readonly").is_none()
            && dom.get_attribute(node, "tabindex").is_none_or(|t| t.trim().parse::<i32>().is_ok_and(|n| n >= 0))
            && self.layout_root.as_ref().and_then(|r| find_box_for_node(r, node)).is_some_and(|b| {
                let bb = b.dimensions.border_box();
                bb.width() > 0.0 && bb.height() > 0.0
            })
    }

    /// The text field after (or before) the focused one in the same form, in document
    /// order: where the keyboard's Next (or Previous) key goes.
    pub fn adjacent_text_field(&self, forward: bool) -> Option<NodeId> {
        let focused = self.focused_element?;
        let dom = self.dom.as_ref()?;
        let owner = self.form_owner(focused);
        let mut fields = Vec::new();
        let mut stack = vec![dom.root_id()];
        while let Some(n) = stack.pop() {
            if n == focused || (self.is_keyboard_field(n) && self.form_owner(n) == owner) {
                fields.push(n);
            }
            stack.extend(dom.children(n).into_iter().rev());
        }
        let at = fields.iter().position(|&n| n == focused)?;
        if forward { fields.get(at + 1).copied() } else { at.checked_sub(1).and_then(|i| fields.get(i).copied()) }
    }

    /// The keyboard's Next (or Previous) key: focuses the adjacent field of the form with
    /// the caret at its end and scrolls it into the part of the screen the keyboard leaves
    /// free. `false` when there is none.
    pub fn focus_adjacent_field(&mut self, forward: bool) -> bool {
        let Some(node) = self.adjacent_text_field(forward) else { return false };
        let len = self.get_input_state(node).0.chars().count();
        self.focus(node, len);
        if self.focused_element != Some(node) {
            return true;
        }
        let bounds = self
            .layout_root
            .as_ref()
            .and_then(|r| find_box_for_node(r, node))
            .map(|b| b.dimensions.border_box());
        if let Some(bb) = bounds {
            let (_, vh) = self.css_viewport();
            // The keyboard covers about the lower half of the screen.
            let visible_top = self.scroll_y;
            let visible_bottom = self.scroll_y + vh * 0.5;
            if bb.y() < visible_top || bb.y() + bb.height() > visible_bottom {
                let y = (bb.y() - vh * 0.2).max(0.0);
                self.scroll_to(self.scroll_x, y);
            }
        }
        true
    }

    /// Returns the text content of the currently focused form element.
    pub fn focused_text(&self) -> Option<String> {
        let node_id = self.focused_element?;
        Some(self.get_input_state(node_id).0)
    }

    /// Returns the physical viewport screen bounds of the currently focused form element.
    pub fn focused_bounds(&self) -> Option<Rect> {
        let node_id = self.focused_element?;
        let root = self.layout_root.as_ref()?;
        let lbox = find_box_for_node(root, node_id)?;
        let border_box = lbox.dimensions.border_box();
        let s = self.render_scale();
        Some(Rect::new(
            (border_box.x() - self.scroll_x) * s,
            (border_box.y() - self.scroll_y) * s,
            border_box.width() * s,
            border_box.height() * s,
        ))
    }

    /// Inserts `text` into the focused form control at the current caret position, with
    /// the page's `keydown`, `beforeinput`, `input` and `keyup` around it.
    pub fn insert_text(&mut self, text: &str) {
        let Some(node_id) = self.focused_element else {
            return;
        };
        self.finish_composing_text();
        self.edit_insert(node_id, text, "insertText", Some(text));
    }

    fn edit_insert(&mut self, node_id: NodeId, text: &str, input_type: &str, data: Option<&str>) {
        if !self.user_edit_begins(node_id, input_type, data) {
            self.render_guarded();
            return;
        }
        // A `beforeinput` listener may have changed the value; edit what is there now.
        let (mut curr_text, mut cursor_idx, sel) = self.get_input_state(node_id);
        let char_count = curr_text.chars().count();
        cursor_idx = cursor_idx.min(char_count);
        let byte_at = |s: &str, i: usize| s.char_indices().map(|(b, _)| b).nth(i).unwrap_or(s.len());

        // Typing over a selection replaces it.
        if let Some((a, b)) = sel.map(|(a, b)| (a.min(b).min(char_count), a.max(b).min(char_count)))
            && a < b
        {
            let (start, end) = (byte_at(&curr_text, a), byte_at(&curr_text, b));
            curr_text.replace_range(start..end, "");
            cursor_idx = a;
        }
        // `maxlength` caps what the user can type (HTML §4.10.18.3).
        let room = self
            .max_length(node_id)
            .map_or(usize::MAX, |max| max.saturating_sub(curr_text.chars().count()));
        let inserted: String = text.chars().take(room).collect();
        if inserted.is_empty() && !text.is_empty() {
            self.user_edit_done(node_id, input_type, data);
            self.render_guarded();
            return;
        }

        let byte_pos = byte_at(&curr_text, cursor_idx);
        curr_text.insert_str(byte_pos, &inserted);
        cursor_idx += inserted.chars().count();

        if let Some(ref s_dom) = self.shared_dom {
            s_dom.borrow_mut().set_control_value(node_id, &curr_text);
        }
        if let Some(ref mut dom) = self.dom {
            dom.set_control_value(node_id, &curr_text);
        }

        self.input_buffers.insert(node_id, (curr_text, cursor_idx, None));
        self.user_edit_done(node_id, input_type, data);
        self.render_guarded();
    }

    /// Deletes the character preceding the caret in the focused form control.
    pub fn delete_backward(&mut self) {
        let Some(node_id) = self.focused_element else {
            return;
        };
        self.finish_composing_text();

        let (curr_text, cursor_idx, sel) = self.get_input_state(node_id);
        let selected = sel.is_some_and(|(a, b)| a != b);
        if !selected && (cursor_idx == 0 || curr_text.is_empty()) {
            return;
        }
        if !self.user_edit_begins(node_id, "deleteContentBackward", None) {
            self.render_guarded();
            return;
        }
        // With text selected, backspace removes the selection.
        if self.delete_field_selection(node_id, "deleteContentBackward") {
            return;
        }
        let (mut curr_text, mut cursor_idx, _sel) = self.get_input_state(node_id);
        if cursor_idx == 0 || curr_text.is_empty() {
            self.user_edit_done(node_id, "deleteContentBackward", None);
            self.render_guarded();
            return;
        }

        let char_count = curr_text.chars().count();
        cursor_idx = cursor_idx.min(char_count);

        let char_to_delete = cursor_idx - 1;
        let byte_start = curr_text
            .char_indices()
            .map(|(idx, _)| idx)
            .nth(char_to_delete)
            .unwrap_or(0);
        let byte_end = curr_text
            .char_indices()
            .map(|(idx, _)| idx)
            .nth(cursor_idx)
            .unwrap_or(curr_text.len());

        curr_text.replace_range(byte_start..byte_end, "");
        cursor_idx -= 1;

        if let Some(ref s_dom) = self.shared_dom {
            s_dom.borrow_mut().set_control_value(node_id, &curr_text);
        }
        if let Some(ref mut dom) = self.dom {
            dom.set_control_value(node_id, &curr_text);
        }

        self.input_buffers.insert(node_id, (curr_text, cursor_idx, None));
        self.user_edit_done(node_id, "deleteContentBackward", None);
        self.render_guarded();
    }

    /// Sets the caret cursor position in the focused form control.
    pub fn set_cursor_index(&mut self, index: usize) {
        let Some(node_id) = self.focused_element else {
            return;
        };
        let (text, _, sel) = self.get_input_state(node_id);
        let clamped = index.min(text.chars().count());
        self.input_buffers.insert(node_id, (text, clamped, sel));
        self.render_guarded();
    }

    /// Sets the text selection range in the focused form control.
    pub fn set_selection(&mut self, start: usize, end: usize) {
        let Some(node_id) = self.focused_element else {
            return;
        };
        self.finish_composing_text();
        let (text, _, _) = self.get_input_state(node_id);
        let max_len = text.chars().count();
        let s = start.min(max_len);
        let e = end.min(max_len);
        // The caret is at the range's end (the keyboard's cursor keys move it there); an
        // empty range is only the caret.
        self.input_buffers.insert(node_id, (text, e, (s != e).then_some((s.min(e), s.max(e)))));
        self.render_guarded();
    }

    /// The character of the field `node` under the screen point's `x`, as a caret place
    /// (before the character when the point is on its left half).
    fn field_index_at(&self, node: NodeId, screen_x: f32, screen_y: f32) -> usize {
        let scale = self.render_scale();
        let (doc_x, doc_y) = (screen_x / scale + self.scroll_x, screen_y / scale + self.scroll_y);
        let (Some(root), Some(styles)) = (self.layout_root.as_ref(), self.style_tree.as_deref()) else {
            return self.get_input_state(node).0.chars().count();
        };
        let Some(lbox) = find_box_for_node(root, node) else {
            return self.get_input_state(node).0.chars().count();
        };
        let content = lbox.dimensions.content;
        let (text, font, size, spacing) = self.field_paint_text(node, styles);
        let measure = |s: &str| nirvana_font::measure_run(&font, s, size, spacing);
        // The character nearest `x` on a line (before it when `x` is on its left half).
        let index_in = |line: &str, x: f32| {
            let mut prev = 0.0;
            for (i, _) in line.chars().enumerate() {
                let next = measure(&line.chars().take(i + 1).collect::<String>());
                if x < (prev + next) / 2.0 {
                    return i;
                }
                prev = next;
            }
            line.chars().count()
        };
        let textarea = self.dom.as_ref().is_some_and(|d| d.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("textarea")));
        if !textarea {
            let scroll = if self.field_scroll.0 == Some(node) { self.field_scroll.1 } else { 0.0 };
            return index_in(&text, doc_x - content.origin.x + scroll);
        }
        // A textarea: the wrapped line under the point (as painted), then the character.
        let style = styles.get_style(node);
        let face = &font.face.font;
        let glyph_h = face.rounded_ascent(size) + face.rounded_descent(size);
        let line_h = style.map(|s| s.line_height).filter(|lh| *lh > 0.0).unwrap_or_else(|| glyph_h.max(size * 1.15));
        let lines = nirvana_gfx::builder::wrap_textarea_text(&text, content.width(), |c| {
            nirvana_font::measure_run(&font, c.encode_utf8(&mut [0u8; 4]), size, spacing)
        });
        if lines.is_empty() {
            return 0;
        }
        let (_, caret, _) = self.get_input_state(node);
        let caret_line = lines.iter().rposition(|(start, _)| *start <= caret).unwrap_or(0);
        let ta_scroll = if self.focused_element == Some(node) {
            ((caret_line as f32 + 1.0) * line_h - content.height()).max(0.0)
        } else {
            0.0
        };
        let row = (((doc_y - content.origin.y + ta_scroll) / line_h).floor().max(0.0) as usize).min(lines.len() - 1);
        let (start, line) = &lines[row];
        // A line that wrapped ends before its last space, so a tap past its end lands
        // before the break, not on the next line.
        let n = line.chars().count();
        let wrapped = lines.get(row + 1).is_some_and(|(next, _)| *next == start + n);
        let at = index_in(line, (doc_x - content.origin.x).max(0.0));
        start + if wrapped && at == n && n > 0 { n - 1 } else { at }
    }

    /// The text of `node` as painted (bullets for a password), its font, size and
    /// letter spacing.
    fn field_paint_text(
        &self,
        node: NodeId,
        style_tree: &StyleTree,
    ) -> (String, nirvana_font::ResolvedFont, f32, f32) {
        let style = style_tree.get_style(node);
        let font = style.map(|s| s.font.clone()).unwrap_or_else(nirvana_font::default_resolved);
        let size = style.map(|s| s.font_size).unwrap_or(16.0);
        let spacing = style.map(|s| s.letter_spacing).unwrap_or(0.0);
        let text = self.get_input_state(node).0;
        let text = if self.is_password_field(node) { "\u{2022}".repeat(text.chars().count()) } else { text };
        (text, font, size, spacing)
    }

    /// Keeps the focused one-line field's caret in view: returns (and remembers) how far
    /// its text is scrolled left for this frame.
    fn update_field_scroll(&mut self, root: Option<&LayoutBox>, style_tree: &StyleTree, dom: &DomTree) -> f32 {
        let one_line = |n: NodeId| {
            dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("input"))
                && !dom.get_attribute(n, "type").is_some_and(|t| {
                    matches!(t.trim().to_ascii_lowercase().as_str(), "submit" | "button" | "reset" | "image")
                })
        };
        let Some((node, lbox)) = self
            .focused_element
            .filter(|&n| one_line(n))
            .and_then(|n| root.and_then(|r| find_box_for_node(r, n)).map(|b| (n, b)))
        else {
            self.field_scroll = (None, 0.0);
            return 0.0;
        };
        let box_w = lbox.dimensions.content.width();
        let (text, font, size, spacing) = self.field_paint_text(node, style_tree);
        let caret = self.get_input_state(node).1.min(text.chars().count());
        let prefix: String = text.chars().take(caret).collect();
        let caret_x = nirvana_font::measure_run(&font, &prefix, size, spacing);
        let text_w = nirvana_font::measure_run(&font, &text, size, spacing);
        let prev = if self.field_scroll.0 == Some(node) { self.field_scroll.1 } else { 0.0 };
        let scroll = nirvana_gfx::builder::keep_caret_in_view(prev, caret_x, text_w, box_w);
        self.field_scroll = (Some(node), scroll);
        scroll
    }

    fn is_password_field(&self, node: NodeId) -> bool {
        self.dom
            .as_ref()
            .is_some_and(|d| d.get_attribute(node, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("password")))
    }

    /// The text field under a long press, focused, with the word under the finger
    /// selected (or the caret there when it is not on a word). Returns the menu spec
    /// [`Self::field_menu`] gives, or `None` when the point is not on a field that takes
    /// typing.
    pub fn field_long_press(&mut self, screen_x: f32, screen_y: f32) -> Option<String> {
        let node = self.hit_test(screen_x, screen_y)?.node_id;
        let node = self.dom.as_ref().and_then(|d| {
            std::iter::successors(Some(node), |&n| d.parent(n)).find(|&n| {
                d.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("input") || t.eq_ignore_ascii_case("textarea"))
            })
        })?;
        if !self.is_keyboard_field(node) {
            return None;
        }
        let at = self.field_index_at(node, screen_x, screen_y);
        self.focus(node, at);
        let (text, _, _) = self.get_input_state(node);
        let chars: Vec<char> = text.chars().collect();
        let word = |c: &char| is_word_char(*c);
        let on_word = !self.is_password_field(node)
            && (chars.get(at).is_some_and(word) || at > 0 && chars.get(at - 1).is_some_and(word));
        if on_word {
            let mut a = at;
            while a > 0 && word(&chars[a - 1]) {
                a -= 1;
            }
            let mut b = at;
            while b < chars.len() && word(&chars[b]) {
                b += 1;
            }
            self.select_in_field(node, a, b);
        }
        self.field_menu()
    }

    fn select_in_field(&mut self, node: NodeId, a: usize, b: usize) {
        let (text, _, _) = self.get_input_state(node);
        let n = text.chars().count();
        let (a, b) = (a.min(n), b.min(n));
        self.input_buffers.insert(node, (text, b, (a < b).then_some((a, b))));
        self.render_guarded();
    }

    /// The edit menu for the focused field, as JSON `{"box":[l,t,r,b],"selected":bool,
    /// "copy":bool}` with the field's box in screen pixels; `copy` is false for password
    /// fields, which are never copied out. `None` with no field focused.
    pub fn field_menu(&self) -> Option<String> {
        let node = self.focused_element?;
        let root = self.layout_root.as_ref()?;
        let b = find_box_for_node(root, node)?.dimensions.border_box();
        let scale = self.render_scale();
        let (l, t) = ((b.x() - self.scroll_x) * scale, (b.y() - self.scroll_y) * scale);
        let (r, btm) = (l + b.width() * scale, t + b.height() * scale);
        let selected = self.field_selection().is_some_and(|(_, a, b)| a < b);
        Some(format!(
            r#"{{"box":[{l:.0},{t:.0},{r:.0},{btm:.0}],"selected":{selected},"copy":{}}}"#,
            !self.is_password_field(node)
        ))
    }

    /// The focused field's value and its selection (`start`, `end`; equal when it is
    /// only the caret).
    pub fn field_selection(&self) -> Option<(String, usize, usize)> {
        let node = self.focused_element?;
        let (text, cursor, sel) = self.get_input_state(node);
        let n = text.chars().count();
        let (a, b) = sel.map_or((cursor.min(n), cursor.min(n)), |(a, b)| (a.min(b).min(n), a.max(b).min(n)));
        Some((text, a, b))
    }

    /// Select all in the focused field.
    pub fn field_select_all(&mut self) -> Option<String> {
        let node = self.focused_element?;
        let n = self.get_input_state(node).0.chars().count();
        self.select_in_field(node, 0, n);
        self.field_menu()
    }

    /// The selected text of the focused field, for Copy; never from a password field.
    pub fn field_selected_text(&self) -> Option<String> {
        let node = self.focused_element?;
        if self.is_password_field(node) {
            return None;
        }
        let (text, a, b) = self.field_selection()?;
        (a < b).then(|| text.chars().skip(a).take(b - a).collect())
    }

    /// Cut: the selected text leaves the field (the page sees `deleteByCut`) and is
    /// returned for the clipboard. Nothing from a password field.
    pub fn field_cut(&mut self) -> Option<String> {
        let cut = self.field_selected_text()?;
        let node = self.focused_element?;
        self.finish_composing_text();
        if !self.user_edit_begins(node, "deleteByCut", None) {
            self.render_guarded();
            return None;
        }
        self.delete_field_selection(node, "deleteByCut").then_some(cut)
    }

    /// Paste: `text` replaces the selection, or goes in at the caret (`insertFromPaste`).
    pub fn field_paste(&mut self, text: &str) {
        let Some(node) = self.focused_element else { return };
        self.finish_composing_text();
        let one_line = self.dom.as_ref().is_some_and(|d| d.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("input")));
        // A single-line field takes a pasted line break as a space, as in browsers.
        let text = if one_line { text.replace("\r\n", " ").replace(['\n', '\r'], " ") } else { text.to_string() };
        self.edit_insert(node, &text, "insertFromPaste", Some(&text));
    }

    /// Removes the selected text of `node` (after the page's `beforeinput`, which the
    /// caller ran). `false` when nothing was selected.
    fn delete_field_selection(&mut self, node: NodeId, input_type: &str) -> bool {
        let (mut text, _, sel) = self.get_input_state(node);
        let n = text.chars().count();
        let Some((a, b)) = sel.map(|(a, b)| (a.min(b).min(n), a.max(b).min(n))).filter(|(a, b)| a < b) else {
            return false;
        };
        let byte_at = |s: &str, i: usize| s.char_indices().map(|(b, _)| b).nth(i).unwrap_or(s.len());
        let (s0, s1) = (byte_at(&text, a), byte_at(&text, b));
        text.replace_range(s0..s1, "");
        self.set_edited_value(node, text, a);
        self.user_edit_done(node, input_type, None);
        self.render_guarded();
        true
    }

    fn get_input_state(&self, node_id: NodeId) -> (String, usize, Option<(usize, usize)>) {
        let live = self.dom.as_ref().and_then(|d| d.dirty_control_value(node_id));
        if let Some(state) = self.input_buffers.get(&node_id).filter(|st| live.is_none_or(|v| v == st.0)) {
            state.clone()
        } else if let Some(val) = live {
            (val.to_string(), val.chars().count(), None)
        } else if let Some(ref dom) = self.dom {
            if let Some(val) = dom.get_attribute(node_id, "value") {
                (val.to_string(), val.chars().count(), None)
            } else {
                let mut child_text = String::new();
                for child in dom.children(node_id) {
                    if dom.node_type(child) == Some(NodeType::Text)
                        && let Some(node) = dom.get_node(child)
                        && let NodeData::Text(ref t) = node.data
                    {
                        child_text.push_str(t);
                    }
                }
                let len = child_text.chars().count();
                (child_text, len, None)
            }
        } else {
            (String::new(), 0, None)
        }
    }

    fn rebuild_stylesheets(&mut self, dom: &DomTree) {
        let gate = self.current_url.as_ref().and_then(|url_str| {
            Url::parse(url_str)
                .ok()
                .map(|url| SecurityGate::new(&url, self.csp_policy.clone(), self.counters.clone()))
        });

        // `<link disabled>` (often toggled by theme switchers) keeps its sheet out.
        let disabled = disabled_stylesheet_urls(dom, self.current_url.as_deref());
        let mut sheets: Vec<StyleSheet> = if disabled.is_empty() {
            self.external_stylesheets.clone()
        } else {
            self.external_stylesheets
                .iter()
                .enumerate()
                .filter(|(i, _)| {
                    self.external_stylesheet_urls
                        .get(*i)
                        .is_none_or(|u| !disabled.contains(u))
                })
                .map(|(_, s)| s.clone())
                .collect()
        };
        self.budget.reset_stylesheet_usage(sheets.len());
        let prefix = sheets.len();
        // Document-order keys of the external sheets: the place of the `<link>` each came
        // from, matched by URL in order.
        let mut order_keys: Vec<usize> = {
            let base = self.current_url.as_deref().or(self.sheet_base_url.as_deref()).and_then(|u| Url::parse(u).ok());
            let links = stylesheet_link_order(dom, base.as_ref());
            let mut used = vec![false; links.len()];
            let mut last = 0usize;
            let kept_urls: Vec<&String> = if disabled.is_empty() {
                self.external_stylesheet_urls.iter().collect()
            } else {
                self.external_stylesheet_urls.iter().filter(|u| !disabled.contains(*u)).collect()
            };
            (0..prefix)
                .map(|i| {
                    if let Some(url) = kept_urls.get(i)
                        && let Some(j) = (0..links.len()).find(|&j| !used[j] && &links[j].0 == *url)
                    {
                        used[j] = true;
                        last = links[j].1;
                    }
                    last
                })
                .collect()
        };
        let mut inline_texts = Vec::new();
        let mut inline_rebuildable = self.csp_policy.is_none();
        let mut refused_budget = 0usize;
        for (css_text, nonce, owner, order) in discover_inline_stylesheets_ordered(dom) {
            if let Some(ref gate) = gate
                && self.csp_policy.is_some()
                && !gate.allows_inline(RequestKind::Stylesheet, nonce.as_deref())
            {
                gate.block_inline(RequestKind::Stylesheet);
                continue;
            }
            if !self.budget.allow_style_element(css_text.len()) {
                refused_budget += 1;
                continue;
            }
            let (vw, vh) = self.css_viewport();
            inline_texts.push(css_text.clone());
            let key = (vw.to_bits(), vh.to_bits(), css_text);
            let sheet = if let Some(cached) = self.inline_css_cache.get(&key) {
                cached.clone()
            } else {
                let parsed = parse_css_for_viewport(&key.2, vw, vh);
                // Sized for CSS-in-JS pages, which keep hundreds of small <style> elements.
                if self.inline_css_cache.len() < 4096 {
                    self.inline_css_cache.insert(key, parsed.clone());
                }
                parsed
            };
            let mut sheet = sheet;
            sheet.implicit_scope_root = owner;
            sheets.push(sheet);
            order_keys.push(order);
        }
        // A `<style>` before a `<link>` comes first in the cascade, as the page wrote them
        // (YouTube resets its colour tokens in a `<style>` and sets them in a later `<link>`).
        // The quick path that swaps in only the `<style>` sheets expects them after the
        // links, so it stays off when the order had to change.
        if order_author_sheets(&mut sheets, &order_keys) {
            inline_rebuildable = false;
        }
        if refused_budget > 0 {
            inline_rebuildable = false;
            self.counters.add_budget_truncations(1);
            self.last_budget_report = Some("stylesheet_bytes".to_string());
        }

        // Stylesheet count cap: author sheets beyond the count cap are dropped, the prefix
        // stays applied so the page still has a cascade.
        let limits = self.budget.limits();
        let max_sheets = limits.max_stylesheets + limits.max_style_elements;
        if sheets.len() > max_sheets {
            let dropped = sheets.len() - max_sheets;
            sheets.truncate(max_sheets);
            inline_rebuildable = false;
            self.budget.record_stylesheet_refusals(dropped);
            self.counters.add_budget_truncations(1);
            self.last_budget_report = Some("stylesheets".to_string());
        }

        let before_suffix = sheets.len();
        if let Some(ref auth) = self.author_css {
            sheets.push(auth.clone());
        }
        if let Some(cosmetic_css) = self
            .adblock
            .borrow()
            .cosmetic_stylesheet(self.current_url.as_deref())
        {
            sheets.push(parse_css(&cosmetic_css));
        }
        let suffix = sheets.len() - before_suffix;
        self.stylesheets = std::rc::Rc::new(sheets);
        self.style_flush.borrow_mut().sheets = self.stylesheets.clone();
        {
            let mut sl = self.sync_layout.borrow_mut();
            sl.sheets = self.stylesheets.clone();
            sl.sheet_layout = crate::sync_layout::SheetLayout { prefix, suffix, inline_texts, inline_rebuildable };
        }
        self.sheets_gen += 1;
        self.register_inline_data_fonts(gate.as_ref());
    }

    /// Decodes inline `data:` `@font-face` URIs directly from parsed stylesheets so
    /// embedded web fonts register cleanly even in `load_html` / offline documents.
    fn register_inline_data_fonts(&self, gate: Option<&SecurityGate>) {
        let doc_chars = self
            .dom
            .as_ref()
            .map(collect_doc_non_ascii_chars)
            .unwrap_or_default();
        let mut faces: Vec<(u8, &nirvana_css::ast::FontFaceRule)> = self
            .stylesheets
            .iter()
            .flat_map(|s| s.font_faces.iter())
            .filter_map(|ff| font_face_priority(ff, &doc_chars).map(|rank| (rank, ff)))
            .collect();
        faces.sort_by_key(|(rank, _)| *rank);

        let mut seen = HashSet::new();
        let mut registered = 0usize;
        for (_, ff) in faces {
            if registered >= 8 {
                return;
            }
            for raw_src in &ff.src_urls {
                    let trimmed = raw_src.trim();
                    if trimmed.len() < 16 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
                        continue;
                    }
                    if is_unsupported_font_format(trimmed) {
                        continue;
                    }
                    let Ok(data_url) = Url::parse(trimmed) else {
                        continue;
                    };
                    if let Some(g) = gate
                        && g.check(RequestKind::Font, &data_url).is_err()
                    {
                        continue;
                    }
                    let key = (
                        ff.family.to_ascii_lowercase(),
                        ff.weight,
                        ff.italic,
                    );
                    if !seen.insert(key) {
                        continue;
                    }
                    if let Ok(resp) = self.loader.fetch(&data_url)
                        && resp.status >= 200
                        && resp.status < 300
                        && resp.body.len() <= 2 * 1024 * 1024
                        && nirvana_font::register_web_font(
                            &ff.family,
                            ff.weight,
                            ff.italic,
                            &resp.body,
                        )
                    {
                        registered += 1;
                        break;
                    }
                    seen.remove(&(ff.family.to_ascii_lowercase(), ff.weight, ff.italic));
                }
        }
    }

    fn fetch_and_run_scripts(
        &mut self,
        shared_dom: &std::rc::Rc<std::cell::RefCell<DomTree>>,
        base_url_str: Option<&str>,
        js: &mut nirvana_js::JsRuntime,
    ) {
        if self.adblock.borrow().is_enabled() {
            let defusers = self.adblock.borrow().defuser_script();
            let _ = js.eval(defusers);
        }

        let limits = *self.budget.limits();
        let mut script_budget = ScriptBudget::new(
            limits.frame_script_deadline_ms,
            limits.frame_script_iterations,
            limits.frame_scripts,
        );

        let scripts = {
            let dom = shared_dom.borrow();
            discover_scripts(&dom)
        };
        let base_url = base_url_str.and_then(|u| Url::parse(u).ok());
        let gate = base_url
            .as_ref()
            .map(|base| SecurityGate::new(base, self.csp_policy.clone(), self.counters.clone()));

        // Inline blocks are subject to CSP too; without a policy they always run.
        let enforce_inline = gate.is_some() && self.csp_policy.is_some();

        let mut classic_scripts = Vec::new();
        let mut module_scripts = Vec::new();
        for s in scripts {
            self.executed_scripts.insert(s.node_id);
            match s.kind {
                ScriptKind::ImportMap => {
                    if let Some(ref json) = s.code {
                        js.register_import_map(json);
                    }
                }
                ScriptKind::Classic => classic_scripts.push(s),
                ScriptKind::Module => module_scripts.push(s),
            }
        }

        for s in classic_scripts {
            js.set_current_script_node(Some(s.node_id));
            if let Some(src) = s.src {
                let script_url_opt = if let Some(ref base) = base_url {
                    base.join(&src).ok()
                } else {
                    Url::parse(&src).ok()
                };
                if let Some(script_url) = script_url_opt {
                    if let Some(ref gate) = gate
                        && gate
                            .check_script(&script_url, s.nonce.as_deref(), false)
                            .is_err()
                    {
                        continue;
                    }
                    if self.adblock.borrow().should_block(
                        &script_url,
                        self.current_url.as_deref(),
                        nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT),
                    ) {
                        if let Some(stub) = blocked_script_surrogate(&script_url)
                            && let Err(err) = js.eval_budgeted(stub, &mut script_budget)
                        {
                            js.report_error(&format!("{script_url} (stand-in): {err}"));
                        }
                        continue;
                    }
                    let script_cookie = self.cookie_jar.borrow().get_cookie_header_value(&script_url, true);
                    let script_headers = self.build_request_headers(script_cookie.as_deref());
                    if let Ok(resp) = self.loader.fetch_with_headers(&script_url, &script_headers)
                        && resp.status >= 200
                        && resp.status < 300
                        && resp.body.len() <= limits.max_image_bytes
                    {
                        let script_code = resp.decoded_text();
                        if let Err(err) = js.eval_budgeted(&script_code, &mut script_budget) {
                            js.report_error(&format!("{script_url}: {err}"));
                        }
                    }
                }
            } else if let Some(code) = s.code {
                if enforce_inline
                    && let Some(ref gate) = gate
                    && !gate.allows_inline(RequestKind::Script, s.nonce.as_deref())
                {
                    gate.block_inline(RequestKind::Script);
                    continue;
                }
                if let Err(err) = js.eval_budgeted(&code, &mut script_budget) {
                    js.report_error(&format!("inline script: {err}"));
                }
            }
        }
        js.set_current_script_node(None);

        for s in module_scripts {
            if let Some(src) = s.src {
                let script_url_opt = if let Some(ref base) = base_url {
                    base.join(&src).ok()
                } else {
                    Url::parse(&src).ok()
                };
                if let Some(script_url) = script_url_opt {
                    if let Some(ref gate) = gate
                        && gate
                            .check_script(&script_url, s.nonce.as_deref(), false)
                            .is_err()
                    {
                        continue;
                    }
                    if self.adblock.borrow().should_block(
                        &script_url,
                        self.current_url.as_deref(),
                        nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT),
                    ) {
                        // The stubs are classic scripts that set globals.
                        if let Some(stub) = blocked_script_surrogate(&script_url)
                            && let Err(err) = js.eval_budgeted(stub, &mut script_budget)
                        {
                            js.report_error(&format!("{script_url} (stand-in): {err}"));
                        }
                        continue;
                    }
                    let script_cookie = self.cookie_jar.borrow().get_cookie_header_value(&script_url, true);
                    let script_headers = self.build_request_headers(script_cookie.as_deref());
                    if let Ok(resp) = self.loader.fetch_with_headers(&script_url, &script_headers)
                        && resp.status >= 200
                        && resp.status < 300
                        && resp.body.len() <= limits.max_image_bytes
                    {
                        let script_code = resp.decoded_text();
                        let script_url_s = script_url.as_str();
                        if let Err(err) = js.eval_module_budgeted(
                            &script_code,
                            Some(script_url_s.as_str()),
                            &mut script_budget,
                        ) {
                            js.report_error(&format!("{script_url}: {err}"));
                        }
                    }
                }
            } else if let Some(code) = s.code {
                if enforce_inline
                    && let Some(ref gate) = gate
                    && !gate.allows_inline(RequestKind::Script, s.nonce.as_deref())
                {
                    gate.block_inline(RequestKind::Script);
                    continue;
                }
                if let Err(err) = js.eval_module_budgeted(&code, base_url_str, &mut script_budget) {
                    js.report_error(&format!("inline module: {err}"));
                }
            }
        }

        js.dispatch_dom_content_loaded(Some(&mut script_budget));
            // The window's `load` waits for the first layout (see `fire_window_load`).
            self.window_load_pending = true;
        self.drain_dynamic_scripts_and_styles(shared_dom, base_url_str, js, &mut script_budget, None);
    }

    /// Fetches and executes `<script>` and `<link rel="stylesheet">` elements dynamically
    /// inserted by page JavaScript (e.g. YouTube/Polymer/Webpack/Lit chunk loaders),
    /// firing `load`/`error` events on each element across up to 6 waves.
    fn drain_dynamic_scripts_and_styles(
        &mut self,
        shared_dom: &std::rc::Rc<std::cell::RefCell<DomTree>>,
        base_url_str: Option<&str>,
        js: &mut nirvana_js::JsRuntime,
        script_budget: &mut ScriptBudget,
        deadline: Option<std::time::Instant>,
    ) {
        let base_url = base_url_str.and_then(|u| Url::parse(u).ok());
        let gate = base_url
            .as_ref()
            .map(|base| SecurityGate::new(base, self.csp_policy.clone(), self.counters.clone()));
        let enforce_inline = gate.is_some() && self.csp_policy.is_some();
        let (vw, vh) = self.css_viewport();
        let max_script_bytes = MAX_SCRIPT_BYTES;
        let max_css_bytes = self.budget.limits().max_stylesheet_bytes;

        let mut net_wait_deadline = std::time::Instant::now() + std::time::Duration::from_millis(3000);
        if let Some(d) = deadline {
            net_wait_deadline = net_wait_deadline.min(d);
        }
        // Set again below when a deadline cuts the waves short; the next timer tick resumes.
        self.dynamic_scripts_pending = false;
        for _wave in 0..80 {
            if script_budget.is_exhausted() {
                break;
            }
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                self.dynamic_scripts_pending = true;
                break;
            }
            if std::env::var_os("NIRVANA_PROFILE").is_some() {
                eprintln!("PROFILE wave {_wave} start");
            }
            // 1. Discover any new dynamic `<link rel="stylesheet">` elements.
            let new_links: Vec<(NodeId, String, String)> = {
                let dom = shared_dom.borrow();
                let mut found = Vec::new();
                for id in dom.nodes() {
                    if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("link"))
                        && dom
                            .get_attribute(id, "rel")
                            .is_some_and(|r| {
                                r.split_ascii_whitespace().any(|w| w.eq_ignore_ascii_case("stylesheet"))
                                    && !r.to_ascii_lowercase().contains("alternate")
                            })
                        // Same media filter as the first pass: print sheets stay out.
                        && dom.get_attribute(id, "media").is_none_or(stylesheet_media_matches)
                        && let Some(href) = dom.get_attribute(id, "href").map(str::trim).filter(|s| !s.is_empty())
                    {
                        let absolute = base_url
                            .as_ref()
                            .and_then(|b| b.join(href).ok())
                            .map(|u| u.as_str().to_string())
                            .unwrap_or_else(|| href.to_string());
                        if !self.attempted_stylesheet_urls.contains(&absolute)
                            && !self.external_stylesheet_urls.iter().any(|u| u == href || *u == absolute)
                        {
                            found.push((id, href.to_string(), absolute));
                        }
                    }
                }
                found
            };

            let mut loaded_any = false;
            for (link_id, href, absolute) in new_links {
                if !self.attempted_stylesheet_urls.insert(absolute.clone()) {
                    continue;
                }
                if href.starts_with("blob:") {
                    if let Some(raw) = js.resolve_blob_text(&href)
                        && raw.len() <= max_css_bytes
                    {
                        let mut sheet = parse_css_for_viewport(&raw, vw, vh);
                        rebase_sheet_urls(&mut sheet, base_url_str.unwrap_or(&href));
                        self.external_stylesheet_urls.push(absolute);
                        self.external_stylesheet_sources.push(raw);
                        self.external_stylesheets.push(sheet);
                        loaded_any = true;
                        dispatch_dom_node_event(js, link_id, "load");
                    } else {
                        dispatch_dom_node_event(js, link_id, "error");
                    }
                    continue;
                }
                let css_url_opt = base_url
                    .as_ref()
                    .and_then(|b| b.join(&href).ok())
                    .or_else(|| Url::parse(&href).ok());
                let Some(css_url) = css_url_opt else {
                    dispatch_dom_node_event(js, link_id, "error");
                    continue;
                };
                if let Some(ref g) = gate
                    && g.check(RequestKind::Stylesheet, &css_url).is_err()
                {
                    dispatch_dom_node_event(js, link_id, "error");
                    continue;
                }
                if self.adblock.borrow().should_block(
                    &css_url,
                    self.current_url.as_deref(),
                    nirvana_adblock::ContentType(nirvana_adblock::ContentType::STYLESHEET),
                ) {
                    dispatch_dom_node_event(js, link_id, "error");
                    continue;
                }
                let cookie = self.cookie_jar.borrow().get_cookie_header_value(&css_url, true);
                let headers = self.build_request_headers(cookie.as_deref());
                if let Ok(resp) = self.loader.fetch_fast_with_headers(&css_url, &headers)
                    && resp.status >= 200
                    && resp.status < 300
                    && resp.body.len() <= max_css_bytes
                {
                    let mut seen_imp = HashSet::new();
                    seen_imp.insert(absolute.clone());
                    let raw = resolve_css_imports(
                        &resp.decoded_text(),
                        &css_url,
                        &self.loader,
                        gate.as_ref(),
                        &self.adblock.borrow(),
                        self.current_url.as_deref(),
                        &headers,
                        max_css_bytes,
                        &mut seen_imp,
                        0,
                    );
                    let mut sheet = parse_css_for_viewport(&raw, vw, vh);
                    rebase_sheet_urls(&mut sheet, &absolute);
                    self.external_stylesheet_urls.push(absolute);
                    self.external_stylesheet_sources.push(raw);
                    self.external_stylesheets.push(sheet);
                    loaded_any = true;
                    dispatch_dom_node_event(js, link_id, "load");
                } else {
                    dispatch_dom_node_event(js, link_id, "error");
                }
            }

            let mut pending_scripts: Vec<DiscoveredScript> = {
                let dom = shared_dom.borrow();
                discover_scripts(&dom)
                    .into_iter()
                    .filter(|s| !self.executed_scripts.contains(&s.node_id))
                    .collect()
            };

            if pending_scripts.is_empty() && !loaded_any {
                // Flush short-delay post-load timers (e.g. `setTimeout(..., 1)` in `onload`) and
                // drain any in-flight `fetch`/`XMLHttpRequest` calls that may insert dynamic scripts.
                let mut wave_budget = ScriptBudget::new(
                    script_budget.remaining_ms().min(500),
                    50_000,
                    64,
                );
                let _ = js.step_timers_with_budget(16, &mut wave_budget);
                while js.pending_network() > 0 && std::time::Instant::now() < net_wait_deadline {
                    std::thread::sleep(std::time::Duration::from_millis(12));
                    let settled = js.pump_network();
                    if settled > 0 {
                        js.flush_microtasks();
                        let _ = js.step_timers_with_budget(16, &mut wave_budget);
                    }
                }
                pending_scripts = {
                    let dom = shared_dom.borrow();
                    discover_scripts(&dom)
                        .into_iter()
                        .filter(|s| !self.executed_scripts.contains(&s.node_id))
                        .collect()
                };
                if pending_scripts.is_empty() {
                    break;
                }
            }

            // Fetch external dynamic scripts in parallel for speed (resolve `blob:` in-process).
            let mut fetched_code: HashMap<usize, (String, String)> = HashMap::new();
            let mut ext_jobs: Vec<(usize, Url, Option<String>)> = Vec::new();
            for (i, s) in pending_scripts.iter().enumerate() {
                if let Some(ref src) = s.src {
                    if src.starts_with("blob:") {
                        if let Some(code) = js.resolve_blob_text(src)
                            && code.len() <= max_script_bytes
                        {
                            fetched_code.insert(i, (src.clone(), code));
                        }
                        continue;
                    }
                    let url_opt = base_url
                        .as_ref()
                        .and_then(|b| b.join(src).ok())
                        .or_else(|| Url::parse(src).ok());
                    if let Some(u) = url_opt {
                        let allowed_gate = gate
                            .as_ref()
                            .map(|g| g.check_script(&u, s.nonce.as_deref(), true).is_ok())
                            .unwrap_or(true);
                        let allowed_ab = !self.adblock.borrow().should_block(
                            &u,
                            self.current_url.as_deref(),
                            nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT),
                        );
                        if allowed_gate && allowed_ab {
                            let cookie = self.cookie_jar.borrow().get_cookie_header_value(&u, true);
                            ext_jobs.push((i, u, cookie));
                        } else if allowed_gate && let Some(stub) = blocked_script_surrogate(&u) {
                            // A blocked tracker the page waits on runs as its stub and
                            // fires `load`, so `onload` callbacks still run.
                            fetched_code.insert(i, (u.as_str(), stub.to_string()));
                        }
                    }
                }
            }

            // After first paint (a time slice is set) the app must not wait on the network
            // here: start the downloads on background threads, run what has arrived, and
            // come back for the rest on a later tick.
            let mut not_ready: HashSet<usize> = HashSet::new();
            if deadline.is_some() && self.background_images && !ext_jobs.is_empty() {
                let ua = if self.desktop_mode { DESKTOP_UA } else { MOBILE_UA };
                let dnt = self.do_not_track;
                let referer = self.current_url.clone();
                let downloads = self.script_downloads.clone();
                for (idx, u, cookie) in std::mem::take(&mut ext_jobs) {
                    let key = u.as_str().to_string();
                    let state = downloads.lock().ok().map(|m| m.get(&key).cloned());
                    match state {
                        Some(Some(Some(Some(code)))) => {
                            fetched_code.insert(idx, (key, code));
                        }
                        Some(Some(Some(None))) | None => {}
                        Some(Some(None)) => {
                            not_ready.insert(idx);
                        }
                        Some(None) => {
                            not_ready.insert(idx);
                            if let Ok(mut m) = downloads.lock() {
                                m.insert(key.clone(), None);
                            }
                            let loader = self.loader.clone();
                            let downloads = downloads.clone();
                            let referer = referer.clone();
                            let _ = std::thread::Builder::new().name("nirvana-script".into()).spawn(move || {
                                let mut headers = vec![("User-Agent", ua)];
                                if let Some(r) = referer.as_deref() {
                                    headers.push(("Referer", r));
                                }
                                if dnt {
                                    headers.push(("DNT", "1"));
                                }
                                if let Some(c) = cookie.as_deref() {
                                    headers.push(("Cookie", c));
                                }
                                let code = match loader.fetch_fast_with_headers(&u, &headers) {
                                    Ok(r) if (200..300).contains(&r.status) && r.body.len() <= max_script_bytes => {
                                        Some(r.decoded_text())
                                    }
                                    _ => None,
                                };
                                if let Ok(mut m) = downloads.lock() {
                                    m.insert(key, Some(code));
                                }
                            });
                        }
                    }
                }
            }

            if !ext_jobs.is_empty() {
                let ua = if self.desktop_mode { DESKTOP_UA } else { MOBILE_UA };
                let dnt = self.do_not_track;
                let loader = self.loader.clone();
                let doc_ref = self.current_url.clone().unwrap_or_default();
                let results: Vec<(usize, String, String)> = std::thread::scope(|scope| {
                    let handles: Vec<_> = ext_jobs
                        .iter()
                        .map(|(idx, u, cookie)| {
                            let loader_ref = &loader;
                            let doc_ref_s = doc_ref.as_str();
                            scope.spawn(move || {
                                let mut headers = vec![("User-Agent", ua)];
                                if !doc_ref_s.is_empty() {
                                    headers.push(("Referer", doc_ref_s));
                                }
                                if dnt {
                                    headers.push(("DNT", "1"));
                                }
                                if let Some(c) = cookie.as_deref() {
                                    headers.push(("Cookie", c));
                                }
                                let started = std::time::Instant::now();
                                let fetched = loader_ref.fetch_fast_with_headers(u, &headers);
                                if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                    eprintln!(
                                        "PROFILE script fetch {} ms {}: {}",
                                        started.elapsed().as_millis(),
                                        fetched.as_ref().map(|r| r.status.to_string()).unwrap_or_else(|e| e.to_string()),
                                        u
                                    );
                                }
                                match fetched {
                                    Ok(r) if r.status >= 200 && r.status < 300 && r.body.len() <= max_script_bytes => {
                                        Some((*idx, u.as_str(), r.decoded_text()))
                                    }
                                    _ => None,
                                }
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
                });
                for (idx, final_u, code) in results {
                    fetched_code.insert(idx, (final_u, code));
                }
            }

            // Give the wave a CPU-only script budget AFTER parallel network fetches finish,
            // so slow CDN downloads never starve script execution.
            let limits = *self.budget.limits();
            let mut wave_budget = ScriptBudget::new(
                limits.frame_script_deadline_ms,
                limits.frame_script_iterations,
                limits.frame_scripts,
            );
            let waiting_on_network = !not_ready.is_empty();
            let runnable = pending_scripts.len() - not_ready.len();
            for (i, s) in pending_scripts.into_iter().enumerate() {
                if not_ready.contains(&i) {
                    continue;
                }
                self.executed_scripts.insert(s.node_id);
                if wave_budget.is_exhausted() {
                    break;
                }
                match s.kind {
                    ScriptKind::ImportMap => {
                        if let Some(ref json) = s.code {
                            js.register_import_map(json);
                        }
                    }
                    ScriptKind::Classic => {
                        if s.src.is_some() {
                            if let Some((u, code)) = fetched_code.remove(&i) {
                                js.set_current_script_node(Some(s.node_id));
                                js.set_script_name(Some(&u));
                                if let Err(err) = js.eval_budgeted(&code, &mut wave_budget) {
                                    js.report_error(&format!("{u}: {err}"));
                                }
                                js.set_current_script_node(None);
                                dispatch_dom_node_event(js, s.node_id, "load");
                            } else {
                                dispatch_dom_node_event(js, s.node_id, "error");
                            }
                        } else if let Some(code) = s.code {
                            if enforce_inline
                                && let Some(ref g) = gate
                                && !g.allows_inline(RequestKind::Script, s.nonce.as_deref())
                            {
                                g.block_inline(RequestKind::Script);
                                continue;
                            }
                            js.set_current_script_node(Some(s.node_id));
                            js.set_script_name(None);
                            if let Err(err) = js.eval_budgeted(&code, &mut wave_budget) {
                                js.report_error(&format!("dynamic inline script: {err}"));
                            }
                            js.set_current_script_node(None);
                            dispatch_dom_node_event(js, s.node_id, "load");
                        }
                    }
                    ScriptKind::Module => {
                        if s.src.is_some() {
                            if let Some((u, code)) = fetched_code.remove(&i) {
                                if let Err(err) = js.eval_module_budgeted(&code, Some(&u), &mut wave_budget) {
                                    js.report_error(&format!("{u}: {err}"));
                                }
                                dispatch_dom_node_event(js, s.node_id, "load");
                            } else {
                                dispatch_dom_node_event(js, s.node_id, "error");
                            }
                        } else if let Some(code) = s.code {
                            if let Err(err) = js.eval_module_budgeted(&code, base_url_str, &mut wave_budget) {
                                js.report_error(&format!("dynamic inline module: {err}"));
                            }
                            dispatch_dom_node_event(js, s.node_id, "load");
                        }
                    }
                }
            }
            js.flush_microtasks();
            let _ = js.pump_network();
            let _ = js.step_timers_with_budget(16, &mut wave_budget);
            let _ = script_budget;
            if waiting_on_network {
                self.dynamic_scripts_pending = true;
                if runnable == 0 && !loaded_any {
                    // Nothing else to do until a download lands; a later tick resumes.
                    break;
                }
            }
        }
    }

    /// Routes page `fetch()` / XHR through the same checks as other subresources:
    /// the sandbox gate (CSP `connect-src`, mixed content) and the ad blocker.
    fn install_js_request_filter(&self, js: &mut nirvana_js::JsRuntime) {
        // matchMedia('(prefers-color-scheme: dark)') follows the same system theme as CSS.
        if nirvana_css::prefers_dark() {
            let _ = js.eval("Object.defineProperty(globalThis,'__nirvanaPrefersDark',{value:true,configurable:true})");
        }
        let adblock = self.adblock.clone();
        let csp = self.csp_policy.clone();
        let counters = self.counters.clone();
        js.set_resource_cache(self.loader.cache().clone());
        js.set_request_filter(std::rc::Rc::new(move |url: &Url, page_url: &str| {
            if let Ok(page) = Url::parse(page_url)
                && SecurityGate::new(&page, csp.clone(), counters.clone())
                    .check(RequestKind::Connect, url)
                    .is_err()
            {
                return false;
            }
            !adblock.borrow().should_block(
                url,
                Some(page_url),
                nirvana_adblock::ContentType(nirvana_adblock::ContentType::XMLHTTPREQUEST),
            )
        }));
    }

    /// Evaluates a JavaScript string in the active JS runtime context.
    pub fn evaluate_js(&mut self, script: &str) -> Result<String, String> {
        self.ensure_window_loaded();
        let Some(ref mut js) = self.js_runtime else {
            return Err("JsRuntime is not initialized".to_string());
        };
        let res = js.eval(script);
        let mutated = js.has_mutated();
        self.sync_focus_with_script();
        let animations_changed = self.css_timeline.take_dirty();
        if animations_changed {
            self.anim_epoch += 1;
            self.anim_sample_ms = self.anim_time_ms;
        }
        if mutated || animations_changed {
            self.render_guarded();
        }
        res
    }

    /// Adds a script that runs in every page loaded from now on, after the page's
    /// window and document exist and before any of the page's own scripts (Android
    /// WebView's `addDocumentStartJavaScript`). The embedder's scripts see the page's
    /// URL and can wrap or observe the page's APIs. Scripts run in the order added;
    /// one that throws is reported on the console and the rest still run.
    pub fn add_document_start_script(&mut self, source: &str) {
        self.document_start_scripts.push(source.to_string());
    }

    /// Removes every script added with `add_document_start_script`.
    pub fn clear_document_start_scripts(&mut self) {
        self.document_start_scripts.clear();
    }

    fn run_document_start_scripts(&self, js: &mut nirvana_js::JsRuntime) {
        if !self.js_enabled {
            return;
        }
        for source in &self.document_start_scripts {
            if let Err(e) = js.eval(source) {
                let _ = js.eval(&format!("console.error({})", js_string_literal(&format!("document start script: {e}"))));
            }
        }
    }

    /// Forced style and layout passes scripts ran since the last frame (see
    /// `crate::sync_layout`).
    pub fn forced_layout_passes(&self) -> u32 {
        self.sync_layout.borrow().forced_passes()
    }

    /// Forced style and layout passes scripts ran since the page loaded.
    pub fn forced_layout_total(&self) -> u64 {
        self.sync_layout.borrow().forced_total()
    }

    /// Connects the page's Web Animations API to the CSS animation timeline.
    /// Canvas pixel read-back (`getImageData`, `toDataURL`, `toBlob`) rasterises the
    /// page's recorded commands with the same renderer that paints them, against the
    /// page's decoded images.
    fn connect_canvas_backend(&self, js: &nirvana_js::JsRuntime) {
        let images = self.images.clone();
        let png_images = self.images.clone();
        let snap_images = self.images.clone();
        let put_images = self.images.clone();
        let forget_images = self.images.clone();
        js.set_canvas_backend(nirvana_js::dom::CanvasBackend {
            pixels: Box::new(move |w, h, ops| nirvana_gfx::canvas2d::canvas2d_pixels(w, h, ops, &images.borrow())),
            png: Box::new(move |w, h, ops| nirvana_gfx::canvas2d::canvas2d_png(w, h, ops, &png_images.borrow())),
            snapshot: Box::new(move |key, w, h, ops| {
                let raster = nirvana_gfx::canvas2d::rasterize_canvas2d(w, h, ops, &snap_images.borrow());
                match raster {
                    Some(img) => {
                        snap_images.borrow_mut().insert(key.to_string(), std::sync::Arc::new(img));
                        true
                    }
                    None => false,
                }
            }),
            put: Box::new(move |key, w, h, rgba| {
                if rgba.len() != w as usize * h as usize * 4 {
                    return false;
                }
                let img = nirvana_gfx::DecodedImage::new(w, h, rgba);
                put_images.borrow_mut().insert(key.to_string(), std::sync::Arc::new(img));
                true
            }),
            forget: Box::new(move |key| {
                forget_images.borrow_mut().remove(key);
            }),
        });
    }

    /// `alert` / `confirm` / `prompt` open the app's dialog and wait for the answer. After
    /// the second dialog a page's dialog offers to stop its further dialogs; once the user
    /// says so, the rest answer at once as if dismissed.
    fn connect_dialog_handler(&self, js: &nirvana_js::JsRuntime, page_url: &str) {
        use nirvana_js::dom::{DialogAnswer, DialogKind};
        let origin = Url::parse(page_url)
            .ok()
            .and_then(|u| u.host().map(str::to_string))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "This page".to_string());
        let shown = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let blocked = std::rc::Rc::new(std::cell::Cell::new(false));
        js.set_dialog_handler(std::rc::Rc::new(move |kind: DialogKind, message: &str, default: &str| {
            if blocked.get() {
                return Some(DialogAnswer { ok: false, text: String::new() });
            }
            let code = match kind {
                DialogKind::Alert => 0,
                DialogKind::Confirm => 1,
                DialogKind::Prompt => 2,
            };
            let answer = crate::js_dialog::show(code, &origin, message, default, shown.get() >= 2)?;
            shown.set(shown.get() + 1);
            if answer.block_more {
                blocked.set(true);
            }
            Some(DialogAnswer { ok: answer.ok, text: answer.text })
        }));
    }

    fn connect_animation_host(&self, js: &nirvana_js::JsRuntime, dom: &std::rc::Rc<std::cell::RefCell<DomTree>>) {
        let timeline = self.css_timeline.clone();
        {
            let mut f = self.style_flush.borrow_mut();
            f.viewport = self.css_viewport();
            f.sheets = self.stylesheets.clone();
            f.styled = None;
        }
        {
            let mut sl = self.sync_layout.borrow_mut();
            sl.reset();
            sl.viewport = self.css_viewport();
            sl.sheets = self.stylesheets.clone();
            sl.max_boxes = self.budget.limits().max_layout_boxes;
            sl.mobile_guard = (!self.desktop_mode).then_some(self.site_policy.mobile_bleed_tolerance_px);
            sl.image_dims.clear();
            sl.container_sizes = None;
            sl.scroll_timelines = None;
        }
        crate::sync_layout::connect(js, &self.sync_layout, dom, &timeline);
        let flush = self.style_flush.clone();
        let dom = std::rc::Rc::downgrade(dom);
        js.set_animation_host(std::rc::Rc::new(move |op: &str, args: &[String]| {
            // `getAnimations()` and reading an animation see the page as it is now, so
            // bring styles up to date when the page changed since the last style pass
            // (browsers flush style there too).
            if matches!(op, "list" | "get")
                && let Some(dom) = dom.upgrade()
                && let Ok(dom) = dom.try_borrow()
            {
                let mut f = flush.borrow_mut();
                let key = (dom.version(), std::rc::Rc::as_ptr(&f.sheets) as usize);
                if f.styled != Some(key) {
                    f.styled = Some(key);
                    let sheets: Vec<&StyleSheet> = f.sheets.iter().collect();
                    let now = timeline.script_call("clock", &[]).parse::<f64>().unwrap_or(0.0);
                    let _ = compute_styles_scrolled(
                        &dom,
                        &sheets,
                        f.viewport.0,
                        f.viewport.1,
                        Some(&timeline),
                        now,
                        f.container_sizes.clone(),
                        f.scroll_timelines.clone(),
                    );
                }
            }
            timeline.script_call(op, args)
        }));
    }

    #[inline]
    fn now_sched_ns(&self) -> u64 {
        self.sched_origin.elapsed().as_nanos() as u64
    }

    #[inline]
    fn now_sched_ms(&self) -> u64 {
        self.sched_origin.elapsed().as_millis() as u64
    }

    /// Computes recommended delay (ms) before the Android loop wakes again, balancing
    /// animation cadence against active touch scrolling and thermal/frame budgets.
    pub fn recommended_loop_delay_ms(&mut self) -> u64 {
        let ns = self.now_sched_ns();
        let ms = self.now_sched_ms();
        let slice = self.smooth_sched.plan_timer_tick(ns);
        let anim_poll = self.smooth_sched.plan_restyle_interval_ms(ms);
        if self.has_active_animations() {
            anim_poll.clamp(16, 250).max(slice.recommended_yield_interval_ms)
        } else {
            slice.recommended_yield_interval_ms.clamp(16, 250)
        }
    }

    /// Exports smooth-scroll & jank telemetry diagnostics as RFC-8259 JSON.
    pub fn smooth_scroll_telemetry_json(&self) -> String {
        self.smooth_sched.export_telemetry_json(self.now_sched_ns())
    }

    /// Returns a reference to the adaptive VSync/scroll/animation coordinator.
    #[inline]
    pub fn smooth_coordinator(&self) -> &crate::smooth_scroll_sched::SmoothScrollCoordinator {
        &self.smooth_sched
    }

    /// Returns a reference to the mobile video streaming resilience coordinator.
    #[inline]
    pub fn media_resilience(&self) -> &nirvana_media::streaming_resilience::StreamingSessionCoordinator {
        &self.media_resilience
    }

    /// Exports mobile video streaming health diagnostics as RFC-8259 JSON.
    pub fn streaming_health_json(&self) -> String {
        self.media_resilience.health_json()
    }

    /// Returns live image memory budget statistics (`total_decoded`, `bytes_saved`, `bombs_blocked`).
    pub fn image_memory_stats(&self) -> nirvana_gfx::safe_image_decode::ImageDecodeStatsReport {
        self.image_governor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats()
    }

    /// Exports unified runtime health telemetry (search, viewport, smoothness, media/image)
    /// as RFC-8259 JSON.
    pub fn runtime_health_json(&self) -> String {
        self.health_hub.export_json()
    }

    /// Returns a reference to the unified runtime health supervision hub.
    #[inline]
    pub fn runtime_health_hub(&self) -> &crate::runtime_health_guard::UnifiedRuntimeHealthHub {
        &self.health_hub
    }

    /// Returns the resolved adaptive site compatibility profile for the current document URL.
    #[inline]
    pub fn active_site_policy(&self) -> crate::runtime_health_guard::AdaptiveSiteFixPolicy {
        self.site_policy
    }

    /// Steps the active JS event loop timers by `delta_ms` milliseconds and fires expired timers.
    ///
    /// A frame timer budget bounds the whole tick, so a page whose `setInterval` callback
    /// loops forever still yields control back to the UI.
    pub fn step_timers(&mut self, delta_ms: u64) -> usize {
        self.ensure_window_loaded();
        self.anim_time_ms += delta_ms as f64;
        self.css_timeline.set_clock(self.anim_time_ms);
        let sched_ns = self.now_sched_ns();
        let slice = self.smooth_sched.plan_timer_tick(sched_ns);
        let mut executed = 0;
        // Images that land before the scripts start are on screen while they run (a big
        // page's scripts hold the engine for seconds), so they wait a little for those.
        let images_settled = self.images_in_flight.is_empty()
            || self.first_paint_at.is_none_or(|t| t.elapsed() >= SCRIPTS_WAIT_FOR_IMAGES);
        if !slice.defer_heavy_layout
            && images_settled
            && self.pending_page_scripts.as_ref().is_some_and(|p| {
                // Waiting here would hold the engine (and scrolling) until the downloads end.
                p.script_downloads.as_ref().is_none_or(std::thread::JoinHandle::is_finished)
            })
            && self.first_paint_at.is_none_or(|t| t.elapsed() >= FIRST_PAINT_SHOW_TIME)
        {
            // Lays out and paints again itself.
            self.run_pending_page_scripts();
            self.smooth_sched.record_script_progress(sched_ns);
            return 1;
        }
        // The page is loaded and this frame is not tight: one replaced page's realm goes.
        if !slice.defer_heavy_layout && self.pending_page_scripts.is_none() && !self.retired_js_runtimes.is_empty() {
            drop(self.retired_js_runtimes.remove(0));
        }
        let mut mutated = self.flush_scroll_work();
        if self.drain_late_web_fonts() {
            mutated = true;
        }
        let image_cap = if slice.defer_heavy_layout {
            slice.max_images_per_tick.clamp(1, 8)
        } else {
            64
        };
        if self.drain_background_images_capped(image_cap) {
            self.smooth_sched.record_image_progress(sched_ns);
            mutated = true;
        }
        if std::mem::take(&mut self.blob_images_settled) {
            mutated = true;
        }
        let limits = *self.budget.limits();
        let eff_script_deadline_ms = if slice.defer_heavy_layout {
            limits
                .frame_script_deadline_ms
                .min(slice.max_script_budget_ms.round().max(2.0) as u64)
        } else {
            limits.frame_script_deadline_ms
        };
        let anim_events = self.css_timeline.take_events();
        if let Some(mut js) = self.js_runtime.take() {
            // The slice decides whether timers start this frame; a callback that started
            // runs to completion unless it is a runaway (the frame deadline).
            let mut timer_budget = ScriptBudget::new(
                eff_script_deadline_ms,
                limits.frame_script_iterations,
                limits.frame_scripts,
            )
            .with_run_floor(limits.frame_script_deadline_ms);
            executed = js.step_timers_with_budget(delta_ms, &mut timer_budget);
            if executed > 0 {
                self.smooth_sched.record_script_progress(sched_ns);
            }
            // `animationstart` / `animationend` / `transitionend` from the last style pass.
            // They go out after this frame's timers, so an animation frame callback a
            // listener asks for runs on the next frame, as in browsers.
            for ev in anim_events {
                if ev.kind == "__finish" {
                    // An `Animation` object's finish: its `finished` promise and event.
                    let call = format!("typeof __nirvanaAnimNotify === 'function' && __nirvanaAnimNotify({:?}, 'finish')", ev.name);
                    let _ = js.eval(&call);
                } else {
                    let pseudo = match ev.target.1 {
                        1 => "::before",
                        2 => "::after",
                        3 => "::placeholder",
                        4 => "::marker",
                        _ => "",
                    };
                    let _ = js.dispatch_css_animation_event(NodeId::from_raw(ev.target.0), ev.kind, &ev.name, ev.elapsed_s, pseudo);
                }
            }
            if self.css_timeline.take_dirty() {
                self.anim_epoch += 1;
                self.anim_sample_ms = self.anim_time_ms;
                mutated = true;
            }
            if js.has_mutated() || self.dynamic_scripts_pending {
                // Waiting on a download alone changes nothing on screen: no repaint for it.
                let executed_before = self.executed_scripts.len();
                let had_mutation = js.has_mutated();
                if let Some(s_dom) = self.shared_dom.clone() {
                    let cur_url = self.current_url.clone();
                    self.drain_dynamic_scripts_and_styles(
                        &s_dom,
                        cur_url.as_deref(),
                        &mut js,
                        &mut timer_budget,
                        Some(std::time::Instant::now() + TICK_SCRIPT_SLICE),
                    );
                }
                if had_mutation || js.has_mutated() || self.executed_scripts.len() != executed_before {
                    mutated = true;
                }
            }
            if timer_budget.abort_reason().is_some() {
                self.last_budget_report = Some("script_budget".to_string());
            }
            self.js_runtime = Some(js);
        }
        if mutated {
            self.render_guarded();
            self.notify_observers_and_image_loads();
        }
        // At least 1 when the page changed, so the caller knows to present a new frame.
        executed.max(mutated as usize)
    }

    /// Once per frame: applies scrolls that scripts asked for (`window.scrollTo`,
    /// `el.scrollTop = ...`), then delivers the `scroll` events owed since the last frame
    /// and updates `IntersectionObserver`s, so lazy-loaded images and infinite lists load
    /// as the user scrolls. Returns whether the frame changed.
    /// Applies a page scroll that script asked for (`scrollTo`, `scrollBy`, `scrollIntoView`)
    /// against the current layout. Returns whether the page moved.
    /// Takes element scroll offsets a script set (`el.scrollTop = ...`) into the engine's
    /// map, queueing a `scroll` event for each element that moved. Returns whether any did.
    fn absorb_js_element_scroll(&mut self) -> bool {
        let Some(map) = self.js_runtime.as_ref().and_then(|js| js.take_element_scroll_changes()) else {
            return false;
        };
        for (id, off) in &map {
            if self.element_scroll.get(id) != Some(off) && !self.scrolled_elements.contains(id) {
                self.scrolled_elements.push(*id);
            }
        }
        self.element_scroll = map;
        true
    }

    fn apply_js_scroll_intent(&mut self) -> bool {
        let Some(intent) = self.js_runtime.as_ref().and_then(|js| js.take_pending_scroll()) else {
            return false;
        };
        let before = (self.scroll_x, self.scroll_y);
        match intent {
            nirvana_js::ScrollIntent::Coords(x, y) => self.scroll_to(x, y),
            nirvana_js::ScrollIntent::Element(nid) => {
                if let Some(ref root) = self.layout_root {
                    let clearance = crate::interaction::estimate_top_header_clearance(root);
                    if let Some(ty) = crate::interaction::compute_scroll_y_for_node(root, nid, clearance) {
                        self.scroll_to(self.scroll_x, ty);
                    }
                }
            }
        }
        // The page may have read an unclamped value: tell it where it really is.
        if let Some(ref js) = self.js_runtime {
            js.set_scroll_offset(self.scroll_x, self.scroll_y);
        }
        before != (self.scroll_x, self.scroll_y)
    }

    fn flush_scroll_work(&mut self) -> bool {
        let mut changed = false;
        if self.absorb_js_element_scroll() {
            self.render_guarded();
            changed = true;
        }
        changed |= self.apply_js_scroll_intent();
        let page = std::mem::take(&mut self.page_scrolled);
        let elements = std::mem::take(&mut self.scrolled_elements);
        let observers = std::mem::take(&mut self.observers_due);
        let resized = std::mem::take(&mut self.resize_due);
        if !self.js_enabled || (!page && elements.is_empty() && !observers && !resized) {
            return changed;
        }
        let mut mutated = false;
        if let Some(ref mut js) = self.js_runtime {
            if resized {
                let _ = js.eval(
                    "(function(){try{window.dispatchEvent(new Event('resize'));}catch(e){}\
                     try{window.visualViewport&&visualViewport.dispatchEvent(new Event('resize'));}catch(e){}})();",
                );
            }
            for id in elements {
                let _ = js.dispatch_event_non_bubbling(id, "scroll");
            }
            if page {
                let _ = js.eval(
                    "(function(){try{document.dispatchEvent(new Event('scroll',{bubbles:true}));}catch(e){}})();",
                );
            }
            let _ = js.eval("typeof __nirvanaNotifyObservers === 'function' && __nirvanaNotifyObservers();");
            js.flush_microtasks();
            mutated = js.has_mutated();
        }
        if mutated {
            if let Some(s_dom) = self.shared_dom.clone()
                && let Some(mut js) = self.js_runtime.take()
            {
                let limits = *self.budget.limits();
                let mut budget = ScriptBudget::new(
                    limits.frame_script_deadline_ms,
                    limits.frame_script_iterations,
                    limits.frame_scripts,
                );
                let cur_url = self.current_url.clone();
                self.drain_dynamic_scripts_and_styles(
                    &s_dom,
                    cur_url.as_deref(),
                    &mut js,
                    &mut budget,
                    Some(std::time::Instant::now() + TICK_SCRIPT_SLICE),
                );
                self.js_runtime = Some(js);
            }
            self.render_guarded();
            changed = true;
        }
        changed
    }

    /// Live dedicated and shared worker threads of the page's realm. They run on real
    /// time, so a host that steps the page's clock faster than real time (a test
    /// runner) paces its steps while any are alive.
    pub fn live_workers(&self) -> usize {
        self.js_runtime.as_ref().map_or(0, |js| {
            let stats = js.worker_stats();
            stats.active_dedicated + stats.active_shared
        })
    }

    /// True when page scripts have in-flight `fetch()` or `XMLHttpRequest` requests.
    pub fn has_pending_network(&self) -> bool {
        self.js_runtime
            .as_ref()
            .is_some_and(|js| js.pending_network() > 0)
    }

    /// URLs the page opened with `window.open` during a tap, for the app to open in new tabs.
    pub fn take_new_tab_requests(&self) -> Vec<String> {
        self.js_runtime.as_ref().map(|js| js.take_new_tab_requests()).unwrap_or_default()
    }

    /// Whether the screen should stay on (the page holds a screen wake lock), when that
    /// changed since the last call. A new page starts with no lock.
    pub fn take_wake_lock_change(&mut self) -> Option<bool> {
        // A navigation's new page holds no locks, so the screen may sleep again.
        let on = self.js_runtime.as_ref().is_some_and(|js| js.holds_wake_lock());
        if on == self.wake_lock_on {
            return None;
        }
        self.wake_lock_on = on;
        Some(on)
    }

    /// Whether the page called `window.close()` since the last call; the app closes the
    /// tab when a script opened it.
    pub fn take_close_request(&self) -> bool {
        self.js_runtime.as_ref().is_some_and(|js| js.take_close_request())
    }

    /// Takes a URL change the page made in place (`history.pushState` / `replaceState`, a
    /// fragment, in-page back or forward) into `current_url`, so relative URLs, cookies
    /// and fragment links resolve against it.
    fn sync_document_url(&mut self) {
        if let Some(url) = self.js_runtime.as_ref().and_then(|js| js.take_url_change()) {
            self.current_url = Some(url.clone());
            self.url_change = Some(url);
        }
    }

    /// The URL the page moved to in place since the last call, for the address bar and
    /// the tab (no load happened).
    pub fn take_url_change(&mut self) -> Option<String> {
        self.sync_document_url();
        self.url_change.take()
    }

    /// Moves `delta` entries through this document's session history (`pushState`
    /// entries and fragments), running `popstate` / `hashchange`. False when there is no
    /// such entry, so the app goes back or forward a page instead.
    pub fn history_step(&mut self, delta: i32) -> bool {
        if self.js_runtime.is_none() || delta == 0 {
            return false;
        }
        let moved = self
            .evaluate_js(&format!("typeof __nirvanaHistoryStep === 'function' && __nirvanaHistoryStep({delta})"))
            .is_ok_and(|r| r == "true");
        self.sync_document_url();
        moved
    }

    /// Whether the page called `window.print()` (after a tap) since the last call, so the
    /// app can open its print / save-as-PDF sheet.
    pub fn take_print_request(&self) -> bool {
        self.js_runtime.as_ref().is_some_and(|js| js.take_print_request())
    }

    /// Whether the page entered (true) or left (false) fullscreen since the last call, so
    /// the app can hide or show its bars.
    pub fn take_fullscreen_change(&self) -> Option<bool> {
        self.js_runtime.as_ref().and_then(|js| js.take_fullscreen_change())
    }

    /// The orientation a fullscreen page locked the screen to (`screen.orientation.lock`):
    /// `landscape`, `portrait`, `natural`, `any` (or a `-primary`/`-secondary` form), or ""
    /// to unlock.
    pub fn take_orientation_request(&self) -> Option<String> {
        self.js_runtime.as_ref().and_then(|js| js.take_orientation_request())
    }

    /// Leaves fullscreen (the user pressed Back): `fullscreenchange` fires as for
    /// `document.exitFullscreen()`. Returns whether the page was fullscreen.
    pub fn exit_fullscreen(&mut self) -> bool {
        let was = self.evaluate_js("(function () { var f = !!document.fullscreenElement; if (f) document.exitFullscreen(); return f; })()");
        let left = matches!(was.as_deref(), Ok("true"));
        if left {
            self.render_guarded();
        }
        left
    }

    /// Text the page put on the clipboard (`navigator.clipboard.writeText`, a `copy` or
    /// `cut` command) since the last call, for the app to copy to the device clipboard.
    pub fn take_clipboard_write(&self) -> Option<String> {
        self.js_runtime.as_ref().and_then(|js| js.take_clipboard_write())
    }

    /// The page's `navigator.share()` request since the last call, as JSON
    /// (`{"title","text","url"}`), for the app's share sheet.
    pub fn take_share_request(&self) -> Option<String> {
        let (title, text, url) = self.js_runtime.as_ref()?.take_share_requests().into_iter().next()?;
        let mut out = String::from("{\"title\":");
        crate::interaction::push_json_str(&mut out, &title);
        out.push_str(",\"text\":");
        crate::interaction::push_json_str(&mut out, &text);
        out.push_str(",\"url\":");
        crate::interaction::push_json_str(&mut out, &url);
        out.push('}');
        Some(out)
    }

    /// Sets a slider's value from a finger at screen x `screen_x` over its track.
    /// Returns whether the value changed.
    fn set_slider_at(&mut self, slider: NodeId, screen_x: f32) -> bool {
        let doc_x = screen_x / self.render_scale() + self.scroll_x;
        let Some(frac) = self.layout_root.as_ref().and_then(|root| find_box_for_node(root, slider)).map(|b| {
            let bb = b.dimensions.border_box();
            // The thumb's centre runs from half a thumb in from each end.
            let thumb = bb.height().min(bb.width() / 2.0);
            let span = (bb.width() - thumb).max(1.0);
            (doc_x - bb.origin.x - thumb / 2.0) / span
        }) else {
            return false;
        };
        let set = |d: &mut DomTree| {
            let v = crate::interaction::slider_value_at(d, slider, frac);
            let before = nirvana_html::sanitized_input_value(d, slider, &d.control_value(slider).unwrap_or_default());
            d.set_control_value(slider, &v);
            before != v
        };
        if let Some(ref shared) = self.shared_dom {
            let changed = set(&mut shared.borrow_mut());
            if changed {
                self.dom = Some(shared.borrow().clone());
            }
            changed
        } else if let Some(ref mut d) = self.dom {
            set(d)
        } else {
            false
        }
    }

    /// Moves the dragged slider's thumb to screen x `x`, firing `input` when it changes.
    fn slide_to(&mut self, x: f32) {
        if let Some((slider, _)) = self.slider_drag.clone() {
            self.slide_to_input(slider, x);
        }
    }

    fn slide_to_input(&mut self, slider: NodeId, x: f32) {
        if self.set_slider_at(slider, x) {
            if let Some(js) = self.js_runtime.as_mut() {
                let _ = js.dispatch_event(slider, "input");
            }
            self.render_guarded();
        }
    }

    /// The pans `touch-action` allows over `node`: what every element from it up to the
    /// root allows (CSS Pointer Events / touch-action §3).
    fn allowed_pans(&self, node: NodeId) -> u8 {
        let (Some(dom), Some(styles)) = (self.dom.as_ref(), self.style_tree.as_ref()) else {
            return nirvana_style::values::TOUCH_PAN_X | nirvana_style::values::TOUCH_PAN_Y;
        };
        let mut allowed = nirvana_style::values::TOUCH_PAN_X | nirvana_style::values::TOUCH_PAN_Y;
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let Some(s) = styles.get_style(id) {
                allowed &= s.touch_action;
            }
            cur = dom.parent(id);
        }
        allowed
    }

    fn client_and_page(&self, screen_x: f32, screen_y: f32) -> ((f32, f32), (f32, f32)) {
        let scale = self.render_scale();
        let client = (screen_x / scale, screen_y / scale);
        (client, (client.0 + self.scroll_x, client.1 + self.scroll_y))
    }

    /// A finger that went down at `(down_x, down_y)` started to drag (the app saw it move
    /// past the tap slop). The page gets `pointerdown` and `touchstart` at the down point,
    /// then the first move. Returns 0 when nothing on the page reacts (no more drag calls
    /// are needed), 1 when the page follows the drag but the app scrolls, 2 when the page
    /// takes the gesture and the app must not scroll. Taps go through [`Self::handle_click`].
    pub fn drag_start(&mut self, down_x: f32, down_y: f32, x: f32, y: f32) -> i32 {
        self.drag = None;
        self.slider_drag = None;
        let Some(target) = self.hit_node(down_x, down_y) else { return 0 };
        // A sideways drag on a slider moves its thumb (`input` on each move, `change`
        // when the finger lifts); the page does not scroll.
        if (x - down_x).abs() >= (y - down_y).abs() && self.dom.as_ref().is_some_and(|d| crate::interaction::is_enabled_range(d, target)) {
            let start = self.dom.as_ref().and_then(|d| d.control_value(target)).unwrap_or_default();
            self.slider_drag = Some((target, start));
            self.slide_to(x);
            return 2;
        }
        let listens = self.js_runtime.as_ref().is_some_and(|js| js.wants_drag_events());
        let all_pans = nirvana_style::values::TOUCH_PAN_X | nirvana_style::values::TOUCH_PAN_Y;
        // Nothing on the page reacts to a drag: the app just scrolls.
        if (!listens && self.allowed_pans(target) == all_pans) || self.js_runtime.is_none() {
            return 0;
        }
        let (client, page) = self.client_and_page(down_x, down_y);
        let (dx, dy) = (x - down_x, y - down_y);
        let pans = self.allowed_pans(target);
        let horizontal = dx.abs() > dy.abs();
        let pan_ok = if horizontal {
            pans & nirvana_style::values::TOUCH_PAN_X != 0
        } else {
            pans & nirvana_style::values::TOUCH_PAN_Y != 0
        };
        let mut page_owns = !pan_ok;
        if let Some(js) = self.js_runtime.as_mut() {
            js.begin_pointer();
            let _ = js.dispatch_pointer_event(target, "pointerdown", client, page);
            if let Ok(false) = js.dispatch_pointer_event(target, "touchstart", client, page) {
                page_owns = true;
            }
        }
        self.drag = Some(PageDrag { touch_target: target, page_owns, pointer_live: true, moved: false });
        if self.drag_move(x, y) { 2 } else { 1 }
    }

    /// The dragging finger moved to `(x, y)`: `pointermove` to the capturing or hit
    /// element, `touchmove` to the touch target. Cancelling the first `touchmove` gives
    /// the gesture to the page. Once the app scrolls instead, the page gets
    /// `pointercancel` and no more pointer events. Returns whether the page owns the
    /// gesture.
    pub fn drag_move(&mut self, x: f32, y: f32) -> bool {
        if self.slider_drag.is_some() {
            self.slide_to(x);
            return true;
        }
        let Some(mut drag) = self.drag else { return false };
        let (client, page) = self.client_and_page(x, y);
        let hit = self.hit_node(x, y);
        let Some(js) = self.js_runtime.as_mut() else { return false };
        if drag.pointer_live {
            let target = js.pointer_capture_target().or(hit).unwrap_or(drag.touch_target);
            let _ = js.dispatch_pointer_event(target, "pointermove", client, page);
        }
        if let Ok(false) = js.dispatch_pointer_event(drag.touch_target, "touchmove", client, page)
            && !drag.moved
        {
            drag.page_owns = true;
        }
        drag.moved = true;
        if !drag.page_owns && drag.pointer_live {
            // The browser scrolls: the page's pointer stream ends (Pointer Events §11).
            let target = js.pointer_capture_target().or(hit).unwrap_or(drag.touch_target);
            let _ = js.dispatch_pointer_event(target, "pointercancel", client, page);
            js.end_pointer();
            drag.pointer_live = false;
        }
        let mutated = js.has_mutated();
        self.drag = Some(drag);
        if mutated {
            self.render_guarded();
        }
        drag.page_owns
    }

    /// The dragging finger lifted at `(x, y)` (or the gesture was cancelled): `pointerup`
    /// and `touchend` (`pointercancel` and `touchcancel` when cancelled). A drag ends
    /// without a click.
    pub fn drag_end(&mut self, x: f32, y: f32, cancelled: bool) {
        if let Some((slider, start)) = self.slider_drag.take() {
            if !cancelled {
                self.slide_to_input(slider, x);
            }
            let now = self.dom.as_ref().and_then(|d| d.control_value(slider)).unwrap_or_default();
            if now != start
                && let Some(js) = self.js_runtime.as_mut()
            {
                let _ = js.dispatch_event(slider, "change");
                if js.has_mutated() {
                    self.render_guarded();
                }
            }
            return;
        }
        let Some(drag) = self.drag.take() else { return };
        let (client, page) = self.client_and_page(x, y);
        let hit = self.hit_node(x, y);
        let Some(js) = self.js_runtime.as_mut() else { return };
        if drag.pointer_live {
            let target = js.pointer_capture_target().or(hit).unwrap_or(drag.touch_target);
            let ev = if cancelled { "pointercancel" } else { "pointerup" };
            let _ = js.dispatch_pointer_event(target, ev, client, page);
            js.end_pointer();
        }
        let ev = if cancelled { "touchcancel" } else { "touchend" };
        let _ = js.dispatch_pointer_event(drag.touch_target, ev, client, page);
        // A navigation the page starts here is picked up like any script navigation
        // outside a tap.
        if js.has_mutated() {
            self.render_guarded();
        }
    }

    /// The picker for a `<select>` the user just tapped, as JSON (see
    /// [`crate::interaction::select_picker_json`]), or None. The select stays open until
    /// [`Self::choose_select_options`] or [`Self::cancel_select_picker`].
    pub fn take_select_picker(&mut self) -> Option<String> {
        let sel = self.pending_select_picker.take()?;
        let json = match self.shared_dom {
            Some(ref shared) => crate::interaction::select_picker_json(&shared.borrow(), sel),
            None => crate::interaction::select_picker_json(self.dom.as_ref()?, sel),
        };
        self.open_select_picker = Some(sel);
        Some(json)
    }

    /// The file chooser an `<input type=file>` asks for after a tap, as JSON:
    /// `{"accept":[...],"multiple":bool,"capture":"user"|"environment"|""}`, or None.
    /// The input stays waiting for [`Self::add_chosen_file`] and [`Self::finish_file_choice`].
    pub fn take_file_chooser(&mut self) -> Option<String> {
        let input = self.pending_file_chooser.take()?;
        let json = match self.shared_dom {
            Some(ref shared) => crate::interaction::file_chooser_json(&shared.borrow(), input),
            None => crate::interaction::file_chooser_json(self.dom.as_ref()?, input),
        };
        self.open_file_chooser = Some((input, Vec::new()));
        Some(json)
    }

    /// The picker a date, time or colour input asks for after a tap, as JSON (see
    /// [`crate::interaction::value_picker_json`]), or None.
    pub fn take_value_picker(&mut self) -> Option<String> {
        let input = self.pending_value_picker.take()?;
        let describe = |dom: &DomTree| {
            crate::interaction::value_picker_kind(dom, input)
                .map(|kind| (kind, crate::interaction::value_picker_json(dom, input, kind)))
        };
        let (kind, json) = match self.shared_dom {
            Some(ref shared) => describe(&shared.borrow())?,
            None => describe(self.dom.as_ref()?)?,
        };
        self.open_value_picker = Some((input, kind));
        Some(json)
    }

    /// The user's pick in the date, time or colour picker: set as the input's value
    /// (when it fits the type) with `input` and `change`. An empty string clears it.
    /// Returns whether the value changed.
    pub fn choose_picker_value(&mut self, value: &str) -> bool {
        let Some((input, kind)) = self.open_value_picker.take() else { return false };
        let new = if value.is_empty() { Some(String::new()) } else { crate::interaction::sanitize_picked_value(kind, value) };
        let Some(new) = new else { return false };
        let changed = if let Some(ref shared) = self.shared_dom {
            let mut d = shared.borrow_mut();
            let changed = d.control_value(input).unwrap_or_default() != new;
            d.set_control_value(input, &new);
            drop(d);
            self.dom = Some(shared.borrow().clone());
            changed
        } else if let Some(ref mut d) = self.dom {
            let changed = d.control_value(input).unwrap_or_default() != new;
            d.set_control_value(input, &new);
            changed
        } else {
            false
        };
        if changed {
            if let Some(js) = self.js_runtime.as_mut() {
                let _ = js.dispatch_event(input, "input");
                let _ = js.dispatch_event(input, "change");
            }
            self.render_guarded();
        }
        changed
    }

    /// Closes the date, time or colour picker without a pick.
    pub fn cancel_value_picker(&mut self) {
        self.open_value_picker = None;
    }

    /// One file the user chose in the open file chooser.
    pub fn add_chosen_file(&mut self, name: &str, mime: &str, last_modified_ms: f64, bytes: Vec<u8>) {
        if let Some((_, files)) = self.open_file_chooser.as_mut() {
            let name = name.rsplit(['/', '\\']).next().unwrap_or(name).to_string();
            files.push(std::sync::Arc::new(nirvana_dom::FileData {
                name,
                mime: mime.to_ascii_lowercase(),
                last_modified: last_modified_ms,
                bytes: std::sync::Arc::from(bytes),
            }));
        }
    }

    /// The file chooser closed: the chosen files become the input's (a single-file input
    /// keeps the first), and the page gets `input` and `change`; a cancelled chooser
    /// fires `cancel` and keeps the input as it was (HTML §4.10.5.1.18).
    pub fn finish_file_choice(&mut self, cancelled: bool) {
        let Some((input, mut files)) = self.open_file_chooser.take() else { return };
        if cancelled || files.is_empty() {
            if let Some(js) = self.js_runtime.as_mut() {
                let _ = js.dispatch_event_non_bubbling(input, "cancel");
            }
            return;
        }
        let multiple = self.dom.as_ref().is_some_and(|d| d.get_attribute(input, "multiple").is_some());
        if !multiple {
            files.truncate(1);
        }
        if let Some(ref shared) = self.shared_dom {
            shared.borrow_mut().set_input_files(input, files.clone());
            self.dom = Some(shared.borrow().clone());
        } else if let Some(ref mut dom) = self.dom {
            dom.set_input_files(input, files);
        }
        if let Some(js) = self.js_runtime.as_mut() {
            let _ = js.dispatch_event(input, "input");
            let _ = js.dispatch_event(input, "change");
        }
        self.render_guarded();
    }

    /// Closes an open picker without a pick.
    pub fn cancel_select_picker(&mut self) {
        self.open_select_picker = None;
    }

    /// Applies the user's pick (option indices in list order) to the open select, fires
    /// `input` and `change` when the selection changed, and repaints. Returns whether it
    /// changed. Does nothing when no picker is open (the page navigated meanwhile).
    pub fn choose_select_options(&mut self, chosen: &[usize]) -> bool {
        let Some(sel) = self.open_select_picker.take() else { return false };
        let changed = if let Some(ref shared) = self.shared_dom {
            let changed = crate::interaction::apply_select_choice(&mut shared.borrow_mut(), sel, chosen);
            if changed {
                self.dom = Some(shared.borrow().clone());
            }
            changed
        } else if let Some(ref mut dom) = self.dom {
            crate::interaction::apply_select_choice(dom, sel, chosen)
        } else {
            false
        };
        if changed {
            if let Some(ref mut js) = self.js_runtime {
                let _ = js.dispatch_event(sel, "input");
                let _ = js.dispatch_event(sel, "change");
            }
            self.render_guarded();
        }
        changed
    }

    /// Consumes a pending script-initiated navigation (`location.href = ...`), if any.
    pub fn take_js_navigation(&mut self) -> Option<String> {
        self.js_runtime
            .as_mut()
            .and_then(|js| js.take_pending_navigation())
    }

    /// Consumes a script navigation that the page made outside a tap (a timer, a load
    /// script, a challenge page's `location.replace`) and returns the absolute URL to
    /// open. A same-document `#fragment` scrolls instead, and `javascript:` URLs are
    /// dropped, so both return `None`.
    pub fn take_script_navigation(&mut self) -> Option<String> {
        self.sync_document_url();
        let raw = self.take_js_navigation()?;
        let trimmed = raw.trim();
        if trimmed.len() >= 11 && trimmed.as_bytes()[..11].eq_ignore_ascii_case(b"javascript:") {
            return None;
        }
        if let Some(frag) = crate::interaction::extract_same_page_fragment(trimmed, self.current_url.as_deref()) {
            let target = self.dom.as_ref().and_then(|dom| crate::interaction::find_fragment_target(dom, &frag));
            if let Some(node) = target {
                self.target_element = Some(node);
                let y = self.layout_root.as_ref().and_then(|root| {
                    let clearance = crate::interaction::estimate_top_header_clearance(root);
                    crate::interaction::compute_scroll_y_for_node(root, node, clearance)
                });
                if let Some(y) = y {
                    self.scroll_to(self.scroll_x, y);
                }
            }
            return None;
        }
        let base = self.current_url.as_deref().and_then(|cur| Url::parse(cur).ok());
        let resolved = match base {
            Some(base) => base.join(trimmed).ok()?.as_str().to_string(),
            None => Url::parse(trimmed).ok()?.as_str().to_string(),
        };
        Some(resolved)
    }

    /// Console messages of the current document (`[level] message`), oldest first.
    pub fn js_logs(&self) -> Vec<String> {
        self.js_runtime
            .as_ref()
            .map(|js| {
                js.logs()
                    .into_iter()
                    .map(|e| format!("[{:?}] {}", e.level, e.message))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Returns a reference to the active JS runtime, if available.
    pub fn js_runtime(&self) -> Option<&nirvana_js::JsRuntime> {
        self.js_runtime.as_ref()
    }

    /// Drops every `MediaSource` the current page's JS realm created. The realm id tags
    /// the sources in the process-wide store (see `nirvana_core::media_source`), so a
    /// page that built a `MediaSource` and never closed it releases its bytes when the
    /// page is navigated away from or the engine (tab) is destroyed.
    fn close_page_media_sources(&mut self) {
        if let Some(js) = self.js_runtime.as_ref() {
            let realm = js.realm_id();
            if realm != 0 {
                nirvana_core::media_source::close_owner(realm);
            }
        }
    }

    /// Stores a decoded still under both its keys and, when it is animated, records
    /// the frame sequence under the raw key so `advance_animations` can walk it.
    fn store_image_arc(
        &mut self,
        raw: &str,
        canonical: &str,
        arc: std::sync::Arc<nirvana_gfx::image::DecodedImage>,
        anim: Option<AnimatedImage>,
    ) {
        self.images.borrow_mut().insert(raw.to_string(), arc.clone());
        self.images.borrow_mut().insert(canonical.to_string(), arc);
        if let Some(anim) = anim
            && anim.frames.len() > 1
        {
            let frames: Vec<std::sync::Arc<nirvana_gfx::image::DecodedImage>> =
                anim.frames.iter().map(|f| std::sync::Arc::new(f.image.clone())).collect();
            let delays_ms: Vec<u32> = anim.frames.iter().map(|f| f.duration_ms.max(16)).collect();
            let loop_count = anim.loop_count;
            self.animated.insert(raw.to_string(), AnimatedState::from_parts(&frames, delays_ms.clone(), loop_count));
            if canonical != raw {
                self.animated.insert(canonical.to_string(), AnimatedState::from_parts(&frames, delays_ms, loop_count));
            }
        }
    }

    /// Walks every on-page animation, swapping any frame that is due into `images`.
    /// Returns `true` when at least one frame changed and the page needs a repaint.
    pub fn advance_animations(&mut self) -> bool {
        let now = std::time::Instant::now();
        let mut swaps: Vec<(String, std::sync::Arc<nirvana_gfx::image::DecodedImage>)> = Vec::new();
        for (key, st) in self.animated.iter_mut() {
            if st.finished {
                continue;
            }
            let mut swapped = false;
            while now >= st.next_swap {
                let next_idx = st.idx + 1;
                if next_idx >= st.frames.len() {
                    if st.loop_count != 0 && st.loops_done + 1 >= u32::from(st.loop_count) {
                        st.finished = true;
                        break;
                    }
                    st.loops_done += 1;
                    st.idx = 0;
                } else {
                    st.idx = next_idx;
                }
                st.next_swap += std::time::Duration::from_millis(u64::from(st.delays_ms[st.idx]));
                swapped = true;
            }
            if swapped {
                swaps.push((key.clone(), st.frames[st.idx].clone()));
            }
        }
        let changed = !swaps.is_empty();
        for (key, frame) in swaps {
            self.images.borrow_mut().insert(key, frame);
        }
        let css_due = if self.css_timeline.is_running() {
            let track = crate::smooth_scroll_sched::CssAnimationTrackSnapshot::new(
                1,
                0,
                crate::smooth_scroll_sched::AnimationPropertyMask::TRANSFORM
                    .union(crate::smooth_scroll_sched::AnimationPropertyMask::OPACITY),
                1000.0,
                self.anim_frame_cost_ms >= 8.0,
            );
            self.smooth_sched.upsert_css_animation(track);
            let anim_ms = self.anim_time_ms.max(0.0).round() as u64;
            let decision = self.smooth_sched.plan_animation_tick(anim_ms);
            decision.needs_restyle || decision.needs_repaint
        } else {
            self.smooth_sched.remove_css_animation(1);
            false
        };
        changed || css_due
    }

    /// Whether the page has an animation with frames left to show, so the caller can
    /// keep its loop fast.
    pub fn has_active_animations(&self) -> bool {
        self.animated.values().any(|st| !st.finished) || self.css_timeline.is_running()
    }

    /// Returns a mutable reference to the active JS runtime, if available.
    pub fn js_runtime_mut(&mut self) -> Option<&mut nirvana_js::JsRuntime> {
        self.js_runtime.as_mut()
    }

    /// Returns a shared reference to the sovereign CookieJar.
    pub fn cookie_jar(&self) -> std::rc::Rc<std::cell::RefCell<nirvana_net::cookie::CookieJar>> {
        self.cookie_jar.clone()
    }

    /// Returns a shared reference to the origin-partitioned Web Storage backend.
    pub fn storage_backend(
        &self,
    ) -> std::rc::Rc<std::cell::RefCell<nirvana_js::storage::StorageBackend>> {
        self.storage_backend.clone()
    }

    /// Empties all stored cookies.
    /// The `Cookie` header this browser would send with a request to `url` (for media the
    /// platform player fetches on the page's behalf).
    pub fn cookie_header(&self, url: &str) -> Option<String> {
        let url = Url::parse(url).ok()?;
        self.cookie_jar.borrow().get_cookie_header_value(&url, true).filter(|c| !c.is_empty())
    }

    pub fn clear_cookies(&mut self) {
        self.cookie_jar.borrow_mut().clear();
    }

    /// Clears all local and session Web Storage.
    pub fn clear_storage(&mut self) {
        self.storage_backend.borrow_mut().clear();
        if let (Some(hub), Some(url)) = (&self.storage_hub, self.current_url.as_deref())
            && let Ok(u) = Url::parse(url)
        {
            hub.clear_origin(&nirvana_net::security::Origin::from_url(&u).storage_key());
        }
    }

    /// The display list used for printing: the current layout painted with a viewport as
    /// tall as the whole document. The on-screen list clips to the viewport (the root
    /// scroller), which would cut everything below the first screen out of a PDF.
    pub fn print_display_list(&self) -> Option<DisplayList> {
        let screen_list = self.display_list.as_ref()?;
        let (css_w, css_h) = self.css_viewport();
        let doc_h = nirvana_pdf::compute_display_list_height_px(screen_list).max(css_h);
        match (&self.layout_root, self.style_tree.as_deref(), &self.dom) {
            (Some(root), Some(style), Some(dom)) => {
                let form_state = FormState {
                    focused_node: None,
                    inputs: self.input_buffers.clone(),
                    scroll_offsets: HashMap::new(),
                    composition: None,
                    field_scroll_x: 0.0,
                };
                let mut list = build_display_list_full_with_viewport(root, style, dom, &self.images.borrow(), &form_state, Size::new(css_w, doc_h));
                strip_viewport_clips(&mut list, css_h, doc_h);
                Some(list)
            }
            _ => Some((**screen_list).clone()),
        }
    }

    /// Prints the current page to a PDF 1.7 file (A4, the page scaled to the paper
    /// width, title and URL in the header). Text the PDF base fonts cannot show, such as
    /// Devanagari or CJK, is embedded as sharp images of the engine's own rendering.
    pub fn export_pdf(&self) -> Result<Vec<u8>, String> {
        let printed = self.print_display_list().ok_or("the page has not been rendered yet")?;
        let (css_w, _) = self.css_viewport();
        let list = &printed;
        let mut options = nirvana_pdf::PdfExportOptions::default();
        let (paper_w, _) = options.page_size.dimensions_pt(options.landscape);
        let printable = paper_w - options.margins.left_pt - options.margins.right_pt;
        options.scale = (printable / (css_w * nirvana_pdf::CSS_PX_TO_PDF_PT)).clamp(0.25, 2.0);
        options.metadata.title = self.page_title().unwrap_or("").to_string();
        options.metadata.subject = self.current_url.clone().unwrap_or_default();
        options.metadata.producer = "Nirvana".to_string();
        if let (Some(hf), Some(url)) = (options.header_footer.as_mut(), self.current_url.as_deref()) {
            // URLs are ASCII on the wire, so the PDF footer font can always show them.
            hf.footer_left = Some(url.chars().take(90).collect());
        }
        if let (Some(root), Some(dom)) = (&self.layout_root, &self.dom) {
            let base = self.current_url.as_deref().and_then(|u| Url::parse(u).ok());
            options.links = print_links(root, dom, base.as_ref());
        }
        nirvana_pdf::export_display_list_to_pdf(list, &options).map_err(|e| format!("{e:?}"))
    }

    /// Sets the IndexedDB / CacheStorage / OPFS hub the next page's scripts use.
    pub fn set_storage_hub(&mut self, hub: Option<nirvana_storage::StorageHub>) {
        self.storage_hub = hub;
    }
}

/// Turns clips that only cut the document at the bottom of the screen (the root
/// scroller, `html`/`body` with `overflow: hidden` or `height: 100%`) into clips that
/// let the whole document through, keeping every push/pop pair balanced.
fn strip_viewport_clips(list: &mut DisplayList, viewport_h: f32, document_h: f32) {
    use nirvana_gfx::display_list::DisplayCommand;
    for cmd in &mut list.commands {
        if let DisplayCommand::PushClip { rect } = cmd
            && rect.origin.y <= 0.5
            && (rect.size.height - viewport_h).abs() <= 1.0
        {
            rect.size.height = document_h + 1.0;
        }
    }
}

/// What [`NirvanaEngine::run_pending_page_scripts`] needs from a committed navigation.
#[derive(Debug)]
struct PendingPageScripts {
    /// The page's script realm; `None` until it is built after the first frame (see
    /// [`NirvanaEngine::prepare_pending_realm`]).
    js: Option<nirvana_js::JsRuntime>,
    realm: PendingRealm,
    script_downloads: Option<ScriptDownloads>,
    shared_dom: std::rc::Rc<std::cell::RefCell<DomTree>>,
    prefetched_modules: Vec<(String, String)>,
    ordered_scripts: Vec<DiscoveredScript>,
    final_url: Url,
    final_url_str: String,
    started: std::time::Instant,
}

/// What a committed page's script realm is built from.
#[derive(Debug)]
struct PendingRealm {
    origin: String,
    cross_origin_isolated: bool,
}

/// One finished background image job: the source as written in the page, and the
/// canonical URL plus decoded image when it worked.
type ImageDelivery = (String, Option<(String, Arc<nirvana_gfx::image::DecodedImage>, Option<AnimatedImage>)>);

/// How long a progressive commit's script-free frame has to reach the screen before the
/// page's scripts take the engine.
/// Longest time a page's scripts wait for its first images (see `step_timers`).
const SCRIPTS_WAIT_FOR_IMAGES: std::time::Duration = std::time::Duration::from_secs(2);

const FIRST_PAINT_SHOW_TIME: std::time::Duration = std::time::Duration::from_millis(60);

/// How long script-inserted scripts may run before a page's first paint.
const FIRST_PAINT_SCRIPT_SLICE: std::time::Duration = std::time::Duration::from_millis(700);
/// How long one timer tick may spend on them after that, so scrolling stays responsive.
const TICK_SCRIPT_SLICE: std::time::Duration = std::time::Duration::from_millis(120);

fn find_box_for_node(layout_box: &LayoutBox, target_id: NodeId) -> Option<&LayoutBox> {
    let mut stack = vec![layout_box];
    while let Some(b) = stack.pop() {
        if b.node_id() == Some(target_id) {
            return Some(b);
        }
        for child in b.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

/// Scroll geometry of box `b`, counting nested boxes that clip their own overflow only up
/// to their border box.
fn scroll_geometry_for(b: &LayoutBox, st: &StyleTree) -> nirvana_layout::scroll::ScrollGeometry {
    nirvana_layout::scroll::scroll_geometry_with(
        b,
        &|n| {
            st.get_style(n).is_some_and(|s| {
                s.overflow_x != nirvana_style::values::Overflow::Visible
                    || s.overflow_y != nirvana_style::values::Overflow::Visible
            })
        },
        &|n| st.get_style(n).map_or((0.0, 0.0), |s| (s.transform.tx, s.transform.ty)),
    )
}

/// The `<html>` element.
pub(crate) fn document_element_of(dom: &DomTree) -> Option<NodeId> {
    dom.children(dom.root_id())
        .into_iter()
        .find(|&c| dom.node_type(c) == Some(NodeType::Element))
}

/// `[client_width, client_height, scroll_width, scroll_height, clips]` for every element
/// box. Only scroll containers measure their content; other boxes report their padding
/// box. `clips` is 1 for a box that clips its overflow.
pub(crate) fn collect_js_scroll_metrics(b: &LayoutBox, st: &StyleTree, out: &mut HashMap<NodeId, [f32; 5]>) {
    let mut stack = vec![b];
    while let Some(b) = stack.pop() {
        if !matches!(b.box_type, nirvana_layout::box_type::BoxType::PseudoElement { .. })
            && let Some(id) = b.node_id()
            && let Some(s) = st.get_style(id)
        {
            let pb = b.dimensions.padding_box();
            let clips = s.overflow_x != nirvana_style::values::Overflow::Visible
                || s.overflow_y != nirvana_style::values::Overflow::Visible;
            let m = if s.is_scroll_container() {
                let g = scroll_geometry_for(b, st);
                [g.client.width(), g.client.height(), g.scroll_width, g.scroll_height, 1.0]
            } else {
                [pb.width(), pb.height(), pb.width(), pb.height(), if clips { 1.0 } else { 0.0 }]
            };
            out.entry(id).or_insert(m);
        }
        stack.extend(b.children.iter());
    }
}

/// The page's scrollable overflow (CSS Overflow 3 §2.2): how far the viewport scrolls.
///
/// * A box inside an ancestor that clips an axis (`overflow` other than `visible`) counts
///   on that axis only through the ancestor's own box: a carousel's off-screen slides or an
///   `overflow:hidden` wrapper's wide child never make the page wider.
/// * `position: fixed` boxes sit on the viewport and never extend the page.
/// * Sideways, a box reaches as far as its border box (margins are not overflow).
/// * `overflow-x` other than `visible` on `<html>`, or on `<body>` when `<html>` leaves it
///   visible, applies to the viewport (CSS Overflow 3 §3.3); `hidden` or `clip` there means
///   the page never scrolls sideways, so the width is the viewport's.
pub(crate) fn calculate_content_extent(
    root: &LayoutBox,
    st: &StyleTree,
    dom: &DomTree,
    viewport_w: f32,
) -> (f32, f32) {
    use nirvana_style::values::{Overflow, Position};
    let html = document_element_of(dom);
    let html_visible = html
        .and_then(|h| st.get_style(h))
        .is_none_or(|s| s.overflow_x == Overflow::Visible && s.overflow_y == Overflow::Visible);
    let body = html.and_then(|h| {
        dom.children(h)
            .into_iter()
            .find(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("body")))
    });
    // The element whose `overflow` belongs to the viewport rather than to its own box.
    let viewport_source = if html_visible { body } else { html };
    let locked_x = viewport_source
        .and_then(|v| st.get_style(v))
        .is_some_and(|s| matches!(s.overflow_x, Overflow::Hidden | Overflow::Clip));

    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;
    let mut stack = vec![(root, false, false)];
    while let Some((b, clip_x, clip_y)) = stack.pop() {
        let style = b.node_id().and_then(|id| st.get_style(id));
        if style.is_some_and(|s| s.position == Position::Fixed) {
            continue;
        }
        if !clip_x {
            max_x = max_x.max(b.dimensions.border_box().right());
        }
        if !clip_y {
            max_y = max_y.max(b.dimensions.margin_box().bottom());
        }
        let own = b.node_id().is_some_and(|id| Some(id) == html || Some(id) == viewport_source);
        let (cx, cy) = match style {
            Some(s) if !own => (
                clip_x || s.overflow_x != Overflow::Visible,
                clip_y || s.overflow_y != Overflow::Visible,
            ),
            _ => (clip_x, clip_y),
        };
        if cx && cy {
            continue;
        }
        for child in &b.children {
            stack.push((child, cx, cy));
        }
    }
    if locked_x {
        max_x = max_x.min(viewport_w);
    }
    (max_x, max_y)
}

fn should_skip_subtree(dom: &DomTree, node_id: NodeId) -> bool {
    dom.node_type(node_id) == Some(NodeType::Element)
        && dom.tag_name(node_id).is_some_and(|t| {
            t.eq_ignore_ascii_case("noscript")
                || (t.eq_ignore_ascii_case("template")
                    && dom.get_attribute(node_id, "shadowrootmode").is_none()
                    && dom.get_attribute(node_id, "shadowroot").is_none())
        })
}

fn discover_title(dom: &DomTree) -> Option<String> {
    let mut stack = vec![dom.root_id()];
    while let Some(node_id) = stack.pop() {
        if dom.node_type(node_id) == Some(NodeType::Element)
            && dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("title"))
        {
            let mut text = String::new();
            for child in dom.children(node_id) {
                if let Some(n) = dom.get_node(child)
                    && let NodeData::Text(ref t) = n.data
                {
                    text.push_str(t);
                }
            }
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

/// Resolves `@import` at-rules recursively up to 4 levels deep, honoring media queries,
/// CSP, and adblock, rebasing relative URLs inside fetched imports against their source URL.
#[allow(clippy::too_many_arguments)]
fn resolve_css_imports(
    raw_css: &str,
    base_url: &Url,
    loader: &ResourceLoader,
    gate: Option<&SecurityGate>,
    adblock: &nirvana_adblock::AdBlockEngine,
    doc_url: Option<&str>,
    headers: &[(&str, &str)],
    max_bytes: usize,
    seen: &mut HashSet<String>,
    depth: u8,
) -> String {
    if depth >= 4 || !raw_css.contains("@import") {
        return raw_css.to_string();
    }
    let mut out = String::with_capacity(raw_css.len());
    let mut rest = raw_css;
    while !rest.is_empty() {
        let trimmed = rest.trim_start();
        let leading = &rest[..rest.len() - trimmed.len()];
        out.push_str(leading);
        if let Some(after_comment) = trimmed.strip_prefix("/*") {
            if let Some(end) = after_comment.find("*/") {
                out.push_str(&trimmed[..2 + end + 2]);
                rest = &after_comment[end + 2..];
                continue;
            }
            out.push_str(trimmed);
            break;
        }
        let lower = trimmed.get(..16).unwrap_or(trimmed).to_ascii_lowercase();
        if lower.starts_with("@import")
            && trimmed
                .as_bytes()
                .get(7)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'"' || *b == b'\'' || *b == b'u')
        {
            let Some(semi) = find_css_statement_semicolon(trimmed) else {
                out.push_str(trimmed);
                break;
            };
            let stmt = trimmed[7..semi].trim();
            rest = &trimmed[semi + 1..];
            if let Some((imp_target, media)) = parse_css_import_stmt(stmt) {
                if !media.is_empty() && !stylesheet_media_matches(media) {
                    continue;
                }
                if let Ok(imp_url) = base_url.join(&imp_target) {
                    let abs = imp_url.as_str();
                    let allowed_gate = gate
                        .is_none_or(|g| g.check(RequestKind::Stylesheet, &imp_url).is_ok());
                    let allowed_ab = !adblock.should_block(
                        &imp_url,
                        doc_url,
                        nirvana_adblock::ContentType(nirvana_adblock::ContentType::STYLESHEET),
                    );
                    if allowed_gate
                        && allowed_ab
                        && seen.insert(abs.clone())
                        && let Ok(r) = loader.fetch_fast_with_headers(&imp_url, headers)
                        && r.status >= 200
                        && r.status < 300
                        && r.body.len() <= max_bytes
                    {
                        let landed = final_hop(&r).unwrap_or(imp_url);
                        if gate.is_none_or(|g| {
                            g.check_redirect(RequestKind::Stylesheet, base_url, &landed)
                                .is_ok()
                        }) {
                            let child = resolve_css_imports(
                                &r.decoded_text(),
                                &landed,
                                loader,
                                gate,
                                adblock,
                                doc_url,
                                headers,
                                max_bytes,
                                seen,
                                depth + 1,
                            );
                            out.push_str(&child);
                            out.push('\n');
                        }
                    }
                }
            }
            continue;
        }
        // Only leading `@import` / `@charset` / `@layer` statements precede rule blocks.
        if (lower.starts_with("@charset") || lower.starts_with("@layer"))
            && let Some(semi) = find_css_statement_semicolon(trimmed) {
                out.push_str(&trimmed[..=semi]);
                rest = &trimmed[semi + 1..];
                continue;
            }
        out.push_str(trimmed);
        break;
    }
    out
}

/// Finds the terminating `;` of a top-level CSS at-statement outside quotes, comments,
/// and `(...)` (so semicolons inside Google Fonts URLs or `data:` URIs never truncate it).
fn find_css_statement_semicolon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut paren_depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if let Some(end) = s[i + 2..].find("*/") {
                i += 2 + end + 2;
                continue;
            }
            return None;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b';' if paren_depth == 0 => return Some(i),
            b'{' if paren_depth == 0 => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

fn parse_css_import_stmt(stmt: &str) -> Option<(String, &str)> {
    let s = stmt.trim();
    if let Some(after_url) = s
        .strip_prefix("url(")
        .or_else(|| s.strip_prefix("URL("))
    {
        let close = after_url.find(')')?;
        let raw_url = after_url[..close].trim().trim_matches(['"', '\'']).trim();
        let media = after_url[close + 1..].trim();
        return (!raw_url.is_empty()).then(|| (raw_url.to_string(), media));
    }
    let quote = s.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let after = &s[1..];
    let close = after.find(quote)?;
    let raw_url = after[..close].trim();
    let media = after[close + 1..].trim();
    (!raw_url.is_empty()).then(|| (raw_url.to_string(), media))
}

fn stylesheet_media_matches(media: &str) -> bool {
    // The same Media Queries 4 evaluator as `@media`: nested `not`, `and`/`or`, and the
    // user's colour scheme (lobste.rs picks its theme with
    // `@import url(dark.css) (prefers-color-scheme: dark) and (not (prefers-contrast: more))`).
    nirvana_css::parser::media_text_matches(media)
}

/// Absolute URLs of `<link rel=stylesheet>` elements that carry `disabled`.
fn disabled_stylesheet_urls(dom: &DomTree, base: Option<&str>) -> HashSet<String> {
    let base = base.and_then(|b| Url::parse(b).ok());
    dom.nodes()
        .filter(|&id| {
            dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("link"))
                && dom.get_attribute(id, "disabled").is_some()
                && dom
                    .get_attribute(id, "rel")
                    .is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet"))
        })
        .filter_map(|id| {
            let href = dom.get_attribute(id, "href")?;
            match &base {
                Some(b) => b.join(href).ok().map(|u| u.as_str().to_string()),
                None => Url::parse(href).ok().map(|u| u.as_str().to_string()),
            }
        })
        .collect()
}

fn discover_linked_stylesheets(dom: &DomTree) -> Vec<String> {
    let mut hrefs = Vec::new();
    let mut stack = vec![dom.root_id()];
    while let Some(node_id) = stack.pop() {
        if should_skip_subtree(dom, node_id) {
            continue;
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("link")
            && let Some(rel) = dom.get_attribute(node_id, "rel")
            && rel.to_ascii_lowercase().contains("stylesheet")
            && !rel.to_ascii_lowercase().contains("alternate")
            && let Some(href) = dom.get_attribute(node_id, "href")
        {
            let media_ok = dom
                .get_attribute(node_id, "media")
                .is_none_or(stylesheet_media_matches);
            if media_ok {
                hrefs.push(href.to_string());
            }
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    hrefs
}

fn first_srcset_url(srcset: &str) -> Option<String> {
    srcset
        .split(',')
        .next()
        .and_then(|entry| entry.split_whitespace().next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn find_first_tag(dom: &DomTree, tag: &str) -> Option<nirvana_dom::NodeId> {
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom
            .tag_name(id)
            .is_some_and(|t| t.eq_ignore_ascii_case(tag))
        {
            return Some(id);
        }
        stack.extend(dom.children(id));
    }
    None
}

/// The video player embedded by an `<iframe>`, from its `src` (or the `data-src` lazy
/// loaders use).
pub fn iframe_embed(dom: &DomTree, node_id: NodeId) -> Option<nirvana_core::media_embed::MediaEmbed> {
    ["src", "data-src", "data-lazy-src"]
        .iter()
        .filter_map(|a| dom.get_attribute(node_id, a))
        .find_map(nirvana_core::media_embed::media_embed)
}

/// The address an `<img>` shows: its `src`, or for a lazily loaded picture (a blank GIF
/// placeholder, no `src`) its `data-src`, `data-original`, first `srcset` candidate or its
/// `<picture>`'s first `<source>`.
fn img_chosen_src(dom: &DomTree, node_id: NodeId) -> Option<String> {
    let raw_src = dom.get_attribute(node_id, "src").map(|s| s.trim()).unwrap_or("");
    if !raw_src.is_empty() && !raw_src.starts_with("data:image/gif") {
        Some(raw_src.to_string())
    } else {
        dom.get_attribute(node_id, "data-src")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                dom.get_attribute(node_id, "data-original")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| dom.get_attribute(node_id, "srcset").and_then(first_srcset_url))
            .or_else(|| {
                dom.get_attribute(node_id, "data-srcset")
                    .and_then(first_srcset_url)
            })
            .or_else(|| {
                // Fall back to <picture><source srcset="..."> sibling when <img> has no src
                dom.parent(node_id).and_then(|parent_id| {
                    if dom.tag_name(parent_id).is_some_and(|t| t.eq_ignore_ascii_case("picture")) {
                        dom.children(parent_id).into_iter().find_map(|sib| {
                            if dom.tag_name(sib).is_some_and(|t| t.eq_ignore_ascii_case("source")) {
                                dom.get_attribute(sib, "srcset").and_then(first_srcset_url)
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    }
                })
            })
            .or_else(|| {
                if !raw_src.is_empty() {
                    Some(raw_src.to_string())
                } else {
                    None
                }
            })
    }
}

fn discover_images(dom: &DomTree) -> Vec<(NodeId, String)> {
    let mut images = Vec::new();
    let mut stack = vec![dom.root_id()];
    while let Some(node_id) = stack.pop() {
        if should_skip_subtree(dom, node_id) {
            continue;
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("video")
            && let Some(poster) = dom.get_attribute(node_id, "poster").map(|s| s.trim()).filter(|s| !s.is_empty())
        {
            images.push((node_id, poster.to_string()));
        }
        // A video embed (YouTube, Dailymotion) is painted as a card with the video's
        // thumbnail, which the site serves at a fixed address.
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("iframe")
            && let Some(thumb) = iframe_embed(dom, node_id).and_then(|e| e.thumbnail_url)
        {
            images.push((node_id, thumb));
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("img")
        {
            let chosen = img_chosen_src(dom, node_id);
            if let Some(src) = chosen {
                images.push((node_id, src));
            }
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    // Images a script is preloading (`new Image()`, a detached `<img>` given a source).
    for id in dom.detached_images() {
        let src = dom
            .get_attribute(id, "src")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| dom.get_attribute(id, "srcset").and_then(first_srcset_url));
        if let Some(src) = src {
            images.push((id, src));
        }
    }
    images
}

/// Tag name of the nearest shadow host above `node_id`, if it sits in a shadow tree.
fn shadow_host_tag(dom: &DomTree, node_id: NodeId) -> Option<String> {
    let mut cur = dom.parent(node_id);
    while let Some(id) = cur {
        if dom.is_shadow_host(id) {
            return dom.tag_name(id).map(|t| t.to_ascii_lowercase());
        }
        cur = dom.parent(id);
    }
    None
}

/// One `<style>` element's CSS, its `nonce`, and the raw id of the element it sits in
/// (the implicit `@scope` root).
pub(crate) fn discover_inline_stylesheets(dom: &DomTree) -> Vec<(String, Option<String>, Option<u32>)> {
    discover_inline_stylesheets_ordered(dom).into_iter().map(|(t, n, o, _)| (t, n, o)).collect()
}

/// [`discover_inline_stylesheets`], with each `<style>` element's place in document order
/// (its index in a pre-order walk of the tree).
pub(crate) fn discover_inline_stylesheets_ordered(dom: &DomTree) -> Vec<(String, Option<String>, Option<u32>, usize)> {
    let mut sheets = Vec::new();
    let mut stack = vec![dom.root_id()];
    let mut order = 0usize;
    while let Some(node_id) = stack.pop() {
        order += 1;
        if should_skip_subtree(dom, node_id) {
            continue;
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("style")
            // `styleElement.disabled = true` from script (CSSOM §6.1).
            && dom.get_attribute(node_id, "nirvana-sheet-disabled").is_none()
        {
            let mut css_text = String::new();
            for child in dom.children(node_id) {
                if dom.node_type(child) == Some(NodeType::Text)
                    && let Some(node) = dom.get_node(child)
                    && let NodeData::Text(ref text) = node.data
                {
                    css_text.push_str(text);
                }
            }
            // Rules that script changed through `style.sheet` (CSSOM) replace the
            // element's own text until that text changes.
            if let Some(cssom) = dom.sheet_override(node_id, &css_text) {
                css_text = cssom.to_string();
            }
            if !css_text.trim().is_empty() {
                // A `<style>` inside a shadow root styles only that root's content.
                if let Some(host_tag) = shadow_host_tag(dom, node_id) {
                    css_text = nirvana_css::shadow::scope_shadow_css(&css_text, &host_tag);
                }
                let nonce = dom.get_attribute(node_id, "nonce").map(|s| s.to_string());
                let owner = dom.get_node(node_id).and_then(|n| n.parent).map(|p| p.raw());
                sheets.push((css_text, nonce, owner, order));
            }
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    sheets
}

/// Where each `<link rel="stylesheet">` stands in document order (the same pre-order walk as
/// [`discover_inline_stylesheets_ordered`]), by its absolute `href`.
fn stylesheet_link_order(dom: &DomTree, base: Option<&Url>) -> Vec<(String, usize)> {
    let mut links = Vec::new();
    let mut stack = vec![dom.root_id()];
    let mut order = 0usize;
    while let Some(node_id) = stack.pop() {
        order += 1;
        if should_skip_subtree(dom, node_id) {
            continue;
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("link"))
            && dom
                .get_attribute(node_id, "rel")
                .is_some_and(|r| r.split_ascii_whitespace().any(|w| w.eq_ignore_ascii_case("stylesheet")))
            && let Some(href) = dom.get_attribute(node_id, "href")
        {
            let abs = base.and_then(|b| b.join(href.trim()).ok()).map_or_else(|| href.trim().to_string(), |u| u.as_str().to_string());
            links.push((abs, order));
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    links
}

/// Puts author sheets in document order (CSS Cascade 4 §6.5: later declarations win): each
/// sheet is keyed by its element's place, and a sheet whose `<link>` was not found keeps
/// the place of the sheet before it. Returns whether any sheet moved.
fn order_author_sheets(sheets: &mut Vec<StyleSheet>, keys: &[usize]) -> bool {
    if keys.windows(2).all(|w| w[0] <= w[1]) {
        return false;
    }
    let mut paired: Vec<(usize, StyleSheet)> = keys.iter().copied().zip(sheets.drain(..)).collect();
    paired.sort_by_key(|(k, _)| *k);
    sheets.extend(paired.into_iter().map(|(_, s)| s));
    true
}

/// Largest single script or module the engine downloads and runs. Real sites ship
/// bundles past 2 MiB (GitHub's landing page bundle is 2.5 MiB and mounts the whole page),
/// so a smaller cap silently leaves those pages unhydrated.
const MAX_SCRIPT_BYTES: usize = 8 * 1024 * 1024;

/// `true` for `<script>` types that run as classic scripts (HTML §4.12.1.1).
///
/// Data blocks (`application/ld+json`, templates) are skipped, and so are ES modules: the
/// engine has no module loader yet, so it runs the `nomodule` fallback bundles instead,
/// which sites ship for browsers without module support.
fn is_classic_script(ty: Option<&str>) -> bool {
    let Some(t) = ty.map(|t| t.trim().to_ascii_lowercase()) else {
        return true;
    };
    let essence = t.split(';').next().unwrap_or("").trim();
    matches!(
        essence,
        "" | "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "text/jscript"
            | "text/x-javascript"
            | "text/livescript"
    )
}

/// Dispatches a `load` or `error` event on a specific DOM element (`<script>` or `<link>`).
fn dispatch_dom_node_event(js: &mut nirvana_js::JsRuntime, node_id: NodeId, event_type: &str) {
    let _ = js.dispatch_event_non_bubbling(node_id, event_type);
}

fn discover_scripts(dom: &DomTree) -> Vec<DiscoveredScript> {
    let mut scripts = Vec::new();
    let mut has_modules = false;
    let mut stack = vec![dom.root_id()];
    while let Some(node_id) = stack.pop() {
        if should_skip_subtree(dom, node_id) {
            continue;
        }
        if dom.node_type(node_id) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(node_id)
            && tag.eq_ignore_ascii_case("script")
            && !dom.script_already_started(node_id)
        {
            let ty = dom.get_attribute(node_id, "type").map(|s| s.trim().to_ascii_lowercase());
            let kind = match ty.as_deref() {
                Some("module") => {
                    has_modules = true;
                    Some(ScriptKind::Module)
                }
                Some("importmap") => Some(ScriptKind::ImportMap),
                _ if is_classic_script(dom.get_attribute(node_id, "type")) => {
                    Some(ScriptKind::Classic)
                }
                _ => None,
            };
            if let Some(kind) = kind {
                let src = dom
                    .get_attribute(node_id, "src")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let mut inline = String::new();
                for child in dom.children(node_id) {
                    if dom.node_type(child) == Some(NodeType::Text)
                        && let Some(node) = dom.get_node(child)
                        && let NodeData::Text(ref text) = node.data
                    {
                        inline.push_str(text);
                    }
                }
                let code = if inline.trim().is_empty() {
                    None
                } else {
                    Some(inline)
                };
                let nonce = dom.get_attribute(node_id, "nonce").map(|s| s.to_string());
                scripts.push(DiscoveredScript {
                    node_id,
                    kind,
                    src,
                    code,
                    nonce,
                });
            }
        }
        for child in dom.children(node_id).into_iter().rev() {
            stack.push(child);
        }
    }
    if has_modules {
        // Per HTML5 §4.12.1.1, browsers that execute `type="module"` skip classic `nomodule` scripts.
        scripts.retain(|s| {
            !(s.kind == ScriptKind::Classic && dom.get_attribute(s.node_id, "nomodule").is_some())
        });
    }
    scripts
}

/// Whether an element is hidden by its own markup: the `hidden` attribute, or an inline
/// `display: none` / `visibility: hidden`. A page keeps text it shows only later that way
/// (Google's search check keeps a "having trouble accessing Google" note hidden until it
/// gives up), and the app must not read such text as what the page shows.
fn is_hidden_element(dom: &DomTree, node_id: NodeId) -> bool {
    if dom.get_attribute(node_id, "hidden").is_some() {
        return true;
    }
    let Some(style) = dom.get_attribute(node_id, "style") else { return false };
    style.split(';').any(|decl| {
        let Some((name, value)) = decl.split_once(':') else { return false };
        let value = value.trim().trim_end_matches("!important").trim().to_ascii_lowercase();
        match name.trim().to_ascii_lowercase().as_str() {
            "display" => value == "none",
            "visibility" => value == "hidden",
            _ => false,
        }
    })
}

fn collect_visible_text(dom: &DomTree, node_id: NodeId, buf: &mut String, max_chars: usize) {
    if buf.len() >= max_chars {
        return;
    }
    if dom.node_type(node_id) == Some(NodeType::Element)
        && (dom.tag_name(node_id).is_some_and(|t| {
            matches!(
                t.to_ascii_lowercase().as_str(),
                "script" | "style" | "noscript" | "head" | "svg" | "template"
            )
        }) || is_hidden_element(dom, node_id))
    {
        return;
    }
    if let Some(n) = dom.get_node(node_id)
        && let NodeData::Text(ref t) = n.data
    {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            let starts_punct = trimmed
                .chars()
                .next()
                .is_some_and(|c| matches!(c, ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '%' | '\''));
            if !buf.is_empty() && !starts_punct {
                buf.push(' ');
            }
            buf.push_str(trimmed);
        }
        return;
    }
    for child in dom.children(node_id) {
        collect_visible_text(dom, child, buf, max_chars);
    }
}

fn collect_reader_blocks(dom: &DomTree, node_id: NodeId, out: &mut Vec<String>) {
    if out.len() >= 150 {
        return;
    }
    if dom.node_type(node_id) == Some(NodeType::Element)
        && let Some(tag) = dom.tag_name(node_id)
    {
        let lower = tag.to_ascii_lowercase();
        if matches!(lower.as_str(), "script" | "style" | "noscript" | "nav" | "footer" | "svg" | "aside") {
            return;
        }
        if matches!(lower.as_str(), "p" | "h1" | "h2" | "h3" | "li" | "blockquote") {
            let mut txt = String::new();
            collect_visible_text(dom, node_id, &mut txt, 2000);
            let trimmed = txt.trim();
            if trimmed.len() >= 12 {
                let tag_out = if lower == "h1" { "h2" } else if lower == "li" { "p" } else { lower.as_str() };
                out.push(format!("<{tag_out}>{}</{tag_out}>", escape_html(trimmed)));
            }
            return;
        }
    }
    for child in dom.children(node_id) {
        collect_reader_blocks(dom, child, out);
    }
}

/// A character a long press selects with its word: letters and digits of any script and
/// the marks, joiners and no-break pieces that belong to them (Devanagari vowel signs and
/// virama, zero-width joiners).
/// The proxy Android reports for the app (`https.proxyHost`, its port and the
/// `|`-separated `http.nonProxyHosts` with `*` wildcards), or `None` for a direct
/// connection (no host, or a port outside 1..=65535).
pub fn android_proxy(host: &str, port: i32, non_proxy_hosts: &str) -> Option<nirvana_net::proxy::ProxyConfig> {
    let host = host.trim();
    let port = u16::try_from(port).ok().filter(|p| *p > 0)?;
    if host.is_empty() {
        return None;
    }
    let bypass = non_proxy_hosts
        .split('|')
        .map(str::trim)
        .filter(|h| !h.is_empty())
        // Android's `*.example.com` and `example.*`-free entries map onto NO_PROXY's.
        .map(|h| h.trim_start_matches('*').to_string())
        .filter(|h| !h.is_empty() && !h.contains('*'))
        .collect();
    Some(nirvana_net::proxy::ProxyConfig { host: host.to_string(), port, authorization: None, bypass })
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '\u{200c}' | '\u{200d}' | '_')
        || matches!(c as u32, 0x0300..=0x036F | 0x0900..=0x0DFF | 0x1AB0..=0x1AFF | 0x20D0..=0x20FF) && !matches!(c, '।' | '॥')
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '’')
}

/// Makes every `src="…"` and `href="…"` in reader HTML a whole address against `base`
/// (the values are as the reader serialiser escapes them: `&amp;` and `&quot;`).
fn absolutize_reader_urls(html: &str, base: &Url) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    loop {
        let next = ["src=\"", "href=\""].iter().filter_map(|k| rest.find(k).map(|i| (i, k.len()))).min();
        let Some((at, klen)) = next else { break };
        let value_start = at + klen;
        let Some(len) = rest[value_start..].find('"') else { break };
        out.push_str(&rest[..value_start]);
        let raw = rest[value_start..value_start + len].replace("&quot;", "\"").replace("&amp;", "&");
        let whole = if raw.starts_with('#') { raw.clone() } else { base.join(raw.trim()).map(|u| u.as_str().to_string()).unwrap_or(raw.clone()) };
        out.push_str(&whole.replace('&', "&amp;").replace('"', "&quot;"));
        out.push('"');
        rest = &rest[value_start + len + 1..];
    }
    out.push_str(rest);
    out
}

/// The article's own top heading becomes a section heading: the reader page's title is
/// its one `<h1>`.
fn demote_h1(html: &str) -> String {
    html.replace("<h1>", "<h2>").replace("</h1>", "</h2>")
}

/// Removes the article's first heading when it repeats the title shown above it.
fn drop_leading_title(html: &str, title: &str) -> String {
    let Some(open) = html.find("<h2>") else { return html.to_string() };
    // Only a heading before any paragraph or picture is the article's title.
    let before = &html[..open];
    if before.contains("<p") || before.contains("<img") {
        return html.to_string();
    }
    let Some(close_rel) = html[open..].find("</h2>") else { return html.to_string() };
    let inner = &html[open + 4..open + close_rel];
    let mut text = String::new();
    let mut in_tag = false;
    for c in inner.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if norm(&text.replace("&amp;", "&")) == norm(title) {
        format!("{}{}", &html[..open], &html[open + close_rel + 5..])
    } else {
        html.to_string()
    }
}

/// An article's publication time (`2026-12-30T08:15:00Z`, `2026-12-30`) as a date people
/// read: "30 Dec 2026". Other forms are shown as written, when short.
fn reader_date(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let date = raw.get(..10).unwrap_or(raw);
    let parts: Vec<&str> = date.split('-').collect();
    if let [y, m, d] = parts[..]
        && y.len() == 4
        && let (Ok(year), Ok(month), Ok(day)) = (y.parse::<u32>(), m.parse::<usize>(), d.parse::<u32>())
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
    {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        return Some(format!("{day} {} {year}", MONTHS[month - 1]));
    }
    (!raw.is_empty() && raw.chars().count() <= 40).then(|| raw.to_string())
}

fn escape_html(input: &str) -> String {
    let mut s = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '<' => s.push_str("&lt;"),
            '>' => s.push_str("&gt;"),
            '&' => s.push_str("&amp;"),
            '"' => s.push_str("&quot;"),
            _ => s.push(c),
        }
    }
    s
}

/// The stand-in for a blocked tracker script (Google Analytics, Tag Manager, AdSense,
/// Facebook pixel and similar), so pages that call into it keep working.
fn blocked_script_surrogate(url: &Url) -> Option<&'static str> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    nirvana_adblock::script_surrogate(url.host()?, url.path())
}

/// Executes full HTTP document fetch, redirects, meta-refresh, and concurrent CSS/Image/JS prefetching
/// without holding any lock on `NirvanaEngine`.
/// With ad blocking on, a GET navigation's address loses its tracking query parameters
/// (utm_*, fbclid, gclid and the rest of the built-in list) and whatever the user's own
/// `$removeparam` rules name: before it is requested and on every redirect hop, so the
/// tracker never sees them and the address bar shows the clean URL.
struct TrackingParamStripper {
    rules: Option<nirvana_adblock::ShieldFilterEngine>,
}

impl TrackingParamStripper {
    fn for_navigation(snap: &NavSnapshot) -> Option<std::sync::Arc<Self>> {
        if !snap.adblock_enabled {
            return None;
        }
        let removeparam: Vec<&str> = snap
            .custom_ad_rules
            .iter()
            .map(String::as_str)
            .filter(|r| r.contains("removeparam") || r.contains("queryprune"))
            .collect();
        let rules = (!removeparam.is_empty()).then(|| {
            let mut rules = nirvana_adblock::ShieldFilterEngine::new();
            rules.load_filter_list(&removeparam.join("\n"));
            rules.compile();
            rules
        });
        Some(std::sync::Arc::new(Self { rules }))
    }

    fn strip(&self, url: &Url) -> Url {
        use nirvana_adblock::{ResourceTypeMask, UrlTrackerStripper};
        static BUILTIN: std::sync::OnceLock<UrlTrackerStripper> = std::sync::OnceLock::new();
        if !matches!(url.scheme(), "http" | "https") || url.query().is_none_or(str::is_empty) {
            return url.clone();
        }
        let stripper = BUILTIN.get_or_init(UrlTrackerStripper::new);
        let out = match &self.rules {
            None => stripper.strip_url(&url.as_str()),
            Some(rules) => {
                let host = url.host().unwrap_or("").to_string();
                stripper.strip_url_with_engine(&url.as_str(), &host, ResourceTypeMask(ResourceTypeMask::DOCUMENT), rules)
            }
        };
        if !out.was_modified {
            return url.clone();
        }
        Url::parse(&out.cleaned_url).unwrap_or_else(|_| url.clone())
    }

    /// The same stripping for redirects the network client follows itself.
    fn as_redirect_rewrite(self: &std::sync::Arc<Self>) -> nirvana_net::RedirectRewrite {
        let me = self.clone();
        nirvana_net::RedirectRewrite(std::sync::Arc::new(move |u: &Url| me.strip(u)))
    }
}

/// A navigation with nothing to show: `about:` pages, and a file to download.
fn empty_navigation(url: Url) -> PreparedNavigation {
    PreparedNavigation {
        final_url: url,
        dom: DomTree::new(),
        download: None,
        page_title: None,
        parse_time_ms: 0.0,
        csp_policy: None,
        cross_origin_isolated: false,
        raw_set_cookies: Vec::new(),
        external_stylesheets: Vec::new(),
        external_stylesheet_sources: Vec::new(),
        external_stylesheet_urls: Vec::new(),
        decoded_images: Vec::new(),
        animated_images: Vec::new(),
        ordered_scripts: Vec::new(),
        prefetched_modules: Vec::new(),
        loaded_web_fonts: Vec::new(),
        blocked_delta: 0,
        budget_truncations: Vec::new(),
        http_status: 0,
        load_breakdown: String::new(),
        script_downloads: None,
        late_web_fonts: None,
    }
}

pub fn fetch_navigation_offline_safe(
    url_str: &str,
    snap: &NavSnapshot,
) -> Result<PreparedNavigation, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    let nav_started = std::time::Instant::now();

    let mut effective_url_str = url_str.trim().to_string();
    if snap.https_only && effective_url_str.starts_with("http://") {
        let host_part = effective_url_str.trim_start_matches("http://");
        if !host_part.starts_with("localhost") && !host_part.starts_with("127.0.0.1") {
            effective_url_str = format!("https://{host_part}");
        }
    }

    // Host only: a full URL can carry personal data (THREAT-MODEL.md I15).
    NirvanaEngine::log_android(&format!("navigate: {}", log_host(&effective_url_str)));
    let mut url = Url::parse(&effective_url_str).map_err(|e| format!("Invalid URL: {e}"))?;
    let tracking = TrackingParamStripper::for_navigation(snap);
    let strip_get = |u: &Url, get: bool| match (&tracking, get) {
        (Some(t), true) => t.strip(u),
        _ => u.clone(),
    };
    url = strip_get(&url, snap.post.is_none());

    // Blocked-scheme list: a navigation must land on a fetchable scheme.
    if !nirvana_net::sandbox::is_navigable_scheme(url.scheme()) {
        snap.counters.add_blocked_schemes(1);
        return Err(format!("Blocked scheme: {}", url.scheme()));
    }

    if url.scheme().eq_ignore_ascii_case("about") {
        return Ok(empty_navigation(url));
    }

    let ua = if snap.desktop_mode { DESKTOP_UA } else { MOBILE_UA };

    let mut req_headers: Vec<(&str, &str)> = vec![("User-Agent", ua)];
    if snap.do_not_track {
        req_headers.push(("DNT", "1"));
    }
    if let Some(ref c) = snap.initial_cookie {
        req_headers.push(("Cookie", c.as_str()));
    }

    let mut hop_url = url.clone();
    // A POST navigation names the page's origin, which here is the target's own (the
    // engine does not track the submitting page's origin across this call).
    let origin_header = (url.scheme() == "http" || url.scheme() == "https").then(|| {
        let default_port = if url.scheme() == "https" { 443 } else { 80 };
        let port = if url.port() == default_port || url.port() == 0 { String::new() } else { format!(":{}", url.port()) };
        format!("{}://{}{}", url.scheme(), url.host().unwrap_or(""), port)
    });
    let mut resp = match (&snap.post, &origin_header) {
        (Some(post), Some(origin)) => {
            let mut h = req_headers.clone();
            h.push(("Origin", origin.as_str()));
            snap.loader.post_with_headers(&hop_url, &h, &post.content_type, &post.body)
        }
        _ => match &tracking {
            Some(t) => snap.loader.fetch_navigation_rewriting(&hop_url, &req_headers, &t.as_redirect_rewrite()),
            None => snap.loader.fetch_with_headers(&hop_url, &req_headers),
        },
    }
    .map_err(|e| format!("Network error: {e}"))?;

    let mut raw_set_cookies: Vec<(Url, String)> = Vec::new();
    for (name, val) in &resp.raw_headers {
        if name.eq_ignore_ascii_case("set-cookie") {
            // Attribute each hop's cookies to the URL that actually answered, never to the
            // final URL, so an A -> B redirect cannot plant A's cookies on B.
            raw_set_cookies.push((hop_url.clone(), val.clone()));
        }
    }

    if let Some(ref resolved) = resp.final_url
        && let Ok(parsed_final) = Url::parse(resolved)
    {
        hop_url = parsed_final;
    }
    url = hop_url.clone();

    // Manual 3xx redirect backup, with a scheme re-check on every hop.
    for _ in 0..5 {
        if resp.status >= 300 && resp.status < 400
            && let Some(loc) = resp.headers.get("location").cloned()
            && let Ok(next_url) = hop_url.join(&loc)
        {
            if !nirvana_net::sandbox::is_navigable_scheme(next_url.scheme())
                || !nirvana_net::sandbox::may_redirect(hop_url.scheme(), next_url.scheme())
            {
                snap.counters.add_blocked_schemes(1);
                break;
            }
            // 307 and 308 repeat a POST below; every other hop is a GET.
            let get = snap.post.is_none() || !matches!(resp.status, 307 | 308);
            hop_url = strip_get(&next_url, get);
            let mut next_h: Vec<(&str, &str)> = vec![("User-Agent", ua)];
            if snap.do_not_track {
                next_h.push(("DNT", "1"));
            }
            // 307 and 308 keep the method and body; the other redirects turn a POST into a GET.
            resp = match (&snap.post, resp.status) {
                (Some(post), 307 | 308) => snap.loader.post_with_headers(&hop_url, &next_h, &post.content_type, &post.body),
                _ => snap.loader.fetch_with_headers(&hop_url, &next_h),
            }
            .map_err(|e| format!("Redirect failed to {hop_url}: {e}"))?;
            for (name, val) in &resp.raw_headers {
                if name.eq_ignore_ascii_case("set-cookie") {
                    raw_set_cookies.push((hop_url.clone(), val.clone()));
                }
            }
            if let Some(ref resolved) = resp.final_url
                && let Ok(parsed_final) = Url::parse(resolved)
            {
                hop_url = parsed_final;
            }
            url = hop_url.clone();
            continue;
        }
        break;
    }

    // A file to save (an attachment, an archive, an app) is downloaded, and the current
    // page stays.
    if resp.status < 400
        && let Some(offer) = crate::document_viewer::download_offer(
            &url,
            resp.headers.get("content-type").map(String::as_str),
            resp.headers.get("content-disposition").map(String::as_str),
            resp.headers.get("content-length").and_then(|v| v.trim().parse().ok()),
            &resp.body,
        )
    {
        let mut nav = empty_navigation(url);
        nav.download = Some(offer);
        nav.http_status = resp.status;
        return Ok(nav);
    }

    // A picture, text file, PDF or video is shown in a document the browser builds for it.
    let viewer = crate::document_viewer::classify(resp.headers.get("content-type").map(String::as_str), &resp.body);
    let mut decoded = if viewer.is_some() { String::new() } else { resp.decoded_text() };

    // Follow valid <meta http-equiv="refresh"> redirects (skip JS-challenge /enablejs gates)
    for _ in 0..2 {
        if viewer.is_none()
            && let Some(refresh_target) = extract_meta_refresh_url(&decoded)
            && !refresh_target.contains("/enablejs")
            && !refresh_target.contains("httpservice/retry")
            && let Ok(next_url) = url.join(&refresh_target)
            && next_url.as_str() != url.as_str()
            && nirvana_net::sandbox::may_redirect(url.scheme(), next_url.scheme())
        {
            let next_url = strip_get(&next_url, true);
            let mut next_h: Vec<(&str, &str)> = vec![("User-Agent", ua)];
            if snap.do_not_track {
                next_h.push(("DNT", "1"));
            }
            if let Ok(next_resp) = snap.loader.fetch_with_headers(&next_url, &next_h) {
                let landed = next_resp
                    .final_url
                    .as_deref()
                    .and_then(|r| Url::parse(r).ok())
                    .unwrap_or(next_url);
                for (name, val) in &next_resp.raw_headers {
                    if name.eq_ignore_ascii_case("set-cookie") {
                        raw_set_cookies.push((landed.clone(), val.clone()));
                    }
                }
                url = landed;
                resp = next_resp;
                decoded = resp.decoded_text();
                continue;
            }
        }
        break;
    }

    let http_status = resp.status;
    let csp_policy = resp
        .headers
        .get("content-security-policy")
        .and_then(|h| nirvana_net::security::CspPolicy::parse(h));
    let cross_origin_isolated = {
        use nirvana_net::web_security::{CoepPolicy, CoopPolicy, is_cross_origin_isolated};
        let header = |name: &str| resp.headers.get(name).map(String::as_str).unwrap_or("");
        is_cross_origin_isolated(
            CoopPolicy::parse(header("cross-origin-opener-policy")),
            CoepPolicy::parse(header("cross-origin-embedder-policy")),
        )
    };

    // Bitmaps the viewer document names, placed straight in the image cache: the
    // picture itself (it was just downloaded) or the rasterized pages of a PDF.
    let mut viewer_images: Vec<(String, Arc<nirvana_gfx::image::DecodedImage>)> = Vec::new();
    let mut viewer_animation: Option<nirvana_gfx::image::AnimatedImage> = None;
    let viewer_html = match viewer {
        Some(_) if resp.status >= 400 => None,
        Some(crate::document_viewer::ViewerKind::Image) => {
            let decoded_image = (resp.body.len() <= snap.limits.max_image_bytes)
                .then(|| {
                    decode_image_safely_with_governor(
                        &resp.body,
                        &snap.image_governor,
                        snap.viewport_w.max(512.0) as u32,
                        snap.viewport_h.max(512.0) as u32,
                    )
                })
                .flatten();
            // The title gives the picture's own size, which a large picture's decode
            // (scaled down to the screen) does not keep.
            let size = nirvana_gfx::safe_image_decode::sniff_image_header(&resp.body)
                .ok()
                .map(|h| (h.oriented_width, h.oriented_height))
                .filter(|&(w, h)| w > 0 && h > 0)
                .or_else(|| decoded_image.as_ref().map(|(d, _)| (d.width, d.height)));
            if let Some((dec, anim)) = decoded_image {
                viewer_images.push((url.as_str().to_string(), Arc::new(dec)));
                viewer_animation = anim;
            }
            Some(crate::document_viewer::image_document(&url, size))
        }
        Some(crate::document_viewer::ViewerKind::Text) => Some(crate::document_viewer::text_document(
            &url,
            resp.headers.get("content-type").map(String::as_str),
            &resp.decoded_text(),
        )),
        Some(crate::document_viewer::ViewerKind::Media) => Some(crate::document_viewer::media_document(
            &url,
            resp.headers.get("content-type").map(String::as_str),
        )),
        Some(crate::document_viewer::ViewerKind::Pdf) => {
            let view = crate::document_viewer::pdf_document(&url, &resp.body, snap.viewport_w);
            viewer_images = view.page_images;
            Some(view.html)
        }
        None => None,
    };
    let viewer = if viewer_html.is_some() { viewer } else { None };

    let html: String = if let Some(doc) = viewer_html {
        doc
    } else if decoded.trim().is_empty() {
        if resp.status >= 400 {
            format!(
                "<!DOCTYPE html><html><head><meta name='viewport' content='width=device-width'></head><body style='padding:24px;'><h2>HTTP {} Error</h2><p>Unable to load {}</p></body></html>",
                resp.status, url
            )
        } else {
            // A successful empty response is a blank page in every browser (204s, empty
            // files, placeholder endpoints), not a load failure.
            String::new()
        }
    } else {
        decoded
    };

    let html_ms = nav_started.elapsed().as_millis();
    let parse_start = std::time::Instant::now();
    let parse_options = ParseOptions {
        scripting: snap.js_enabled,
        max_nodes: snap.limits.max_dom_nodes,
    };
    // A document served as XHTML is XML: `<div/>` closes itself and tables get no
    // implied `<tbody>`.
    let xhtml = viewer.is_none()
        && nirvana_html::is_xhtml(resp.headers.get("content-type").map(String::as_str), hop_url.path());
    let (mut dom, dom_truncated) = if xhtml {
        nirvana_html::parse_xhtml_document(&html, parse_options)
    } else {
        parse_html_with_options(&html, parse_options)
    };
    if dom_truncated {
        let _ = prune_dom_tree(&mut dom, snap.limits.max_dom_nodes);
    }
    // Swap lazy-load placeholders for the real image addresses before images are fetched.
    nirvana_html::hydrate_lazy_media(&mut dom);
    dom.promote_declarative_shadow_roots();
    let mut budget_truncations: Vec<&'static str> = if dom_truncated {
        vec!["dom_nodes"]
    } else {
        Vec::new()
    };
    let parse_time_ms = parse_start.elapsed().as_secs_f32() * 1000.0;
    let page_title = discover_title(&dom);

    let mut local_adblock = nirvana_adblock::AdBlockEngine::new();
    local_adblock.set_enabled(snap.adblock_enabled);
    for r in &snap.custom_ad_rules {
        local_adblock.add_rule(r);
    }

    let doc_url_str = url.as_str();
    let gate = SecurityGate::new(&url, csp_policy.clone(), snap.counters.clone());

    enum SubJob {
        Css(usize, Url),
        PreloadFont(Url),
        Image(String, String, Url),
    }

    // Speculative preload hints (`<link rel="preload" as="style|font">`) discovered from raw HTML
    // join Wave 1 so critical fonts warm the HTTP cache in parallel with CSS/scripts instead of
    // waiting behind the subresource barrier.
    let preload_hints = nirvana_html::scan_preload_hints(&html);
    for pre_href in preload_hints
        .stylesheets
        .iter()
        .chain(preload_hints.fonts.iter())
    {
        if let Ok(pre_url) = url.join(pre_href)
            && let Some(host) = pre_url.host()
        {
            nirvana_net::client::shared().prefetch_dns(host);
        }
    }
    let mut jobs: Vec<SubJob> = Vec::new();
    let mut seen_css = HashSet::new();
    let mut css_count = 0usize;
    let mut css_refused = 0usize;
    let mut css_requested: Vec<String> = Vec::new();
    for href in discover_linked_stylesheets(&dom)
        .into_iter()
        .chain(preload_hints.stylesheets)
    {
        let Ok(css_url) = url.join(&href) else { continue };
        let canonical = css_url.as_str();
        if !seen_css.insert(canonical) {
            continue;
        }
        if gate.check(RequestKind::Stylesheet, &css_url).is_err() {
            continue;
        }
        if local_adblock.should_block(
            &css_url,
            Some(&doc_url_str),
            nirvana_adblock::ContentType(nirvana_adblock::ContentType::STYLESHEET),
        ) {
            continue;
        }
        if css_count >= snap.limits.max_stylesheets {
            css_refused += 1;
            continue;
        }
        css_requested.push(css_url.as_str().to_string());
        jobs.push(SubJob::Css(css_count, css_url));
        css_count += 1;
    }
    if css_refused > 0 {
        budget_truncations.push("stylesheets");
    }

    let mut seen_pre_font = HashSet::new();
    for href in preload_hints.fonts.into_iter().take(8) {
        let Ok(font_url) = url.join(&href) else { continue };
        let canonical = font_url.as_str();
        if !seen_pre_font.insert(canonical) {
            continue;
        }
        if gate.check(RequestKind::Font, &font_url).is_err() {
            continue;
        }
        if local_adblock.should_block(
            &font_url,
            Some(&doc_url_str),
            nirvana_adblock::ContentType(nirvana_adblock::ContentType::FONT),
        ) {
            continue;
        }
        jobs.push(SubJob::PreloadFont(font_url));
    }

    let mut seen_img = HashSet::new();
    let mut img_count = 0usize;
    let mut deferred_images = 0usize;
    let mut img_refused = 0usize;
    for (_nid, src) in discover_images(&dom) {
        if !seen_img.insert(src.clone()) || viewer_images.iter().any(|(key, _)| *key == src) {
            continue;
        }
        let Ok(img_url) = url.join(&src) else { continue };
        if gate.check(RequestKind::Image, &img_url).is_err() {
            continue;
        }
        if local_adblock.should_block(
            &img_url,
            Some(&doc_url_str),
            nirvana_adblock::ContentType(nirvana_adblock::ContentType::IMAGE),
        ) {
            continue;
        }
        if img_count >= snap.limits.max_images {
            img_refused += 1;
            continue;
        }
        if snap.defer_images {
            deferred_images += 1;
            continue;
        }
        let canonical = img_url.as_str();
        jobs.push(SubJob::Image(src, canonical, img_url));
        img_count += 1;
    }
    if img_refused > 0 {
        budget_truncations.push("images");
    }

    let ordered_scripts: Vec<DiscoveredScript> = if snap.js_enabled {
        discover_scripts(&dom)
    } else {
        Vec::new()
    };
    let mut ext_script_count = 0usize;
    let mut script_jobs: Vec<(usize, Url, Option<String>)> = Vec::new();
    let mut module_jobs: Vec<Url> = Vec::new();
    if snap.js_enabled {
        for (idx, s) in ordered_scripts.iter().enumerate() {
            if s.kind == ScriptKind::ImportMap {
                continue;
            }
            let Some(ref src) = s.src else { continue };
            if ext_script_count >= snap.limits.frame_scripts as usize {
                break;
            }
            let Ok(script_url) = url.join(src) else { continue };
            if gate
                .check_script(&script_url, s.nonce.as_deref(), false)
                .is_err()
            {
                continue;
            }
            if local_adblock.should_block(
                &script_url,
                Some(&doc_url_str),
                nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT),
            ) {
                continue;
            }
            script_jobs.push((idx, script_url, s.nonce.clone()));
            ext_script_count += 1;
        }
        // Concurrently prefetch `<link rel="modulepreload" href="...">` so ES module imports
        // resolve from memory in 0 ms during JS execution.
        let mut seen_pre = HashSet::new();
        let mut pre_count = 0usize;
        for id in dom.nodes() {
            if pre_count >= 48 {
                break;
            }
            if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("link"))
                && dom.get_attribute(id, "rel").is_some_and(|r| {
                    r.split_ascii_whitespace()
                        .any(|w| w.eq_ignore_ascii_case("modulepreload"))
                })
                && let Some(href) = dom.get_attribute(id, "href").map(str::trim).filter(|s| !s.is_empty())
                && let Ok(mod_url) = url.join(href)
            {
                let canon = mod_url.as_str();
                if !seen_pre.insert(canon) {
                    continue;
                }
                if gate.check(RequestKind::Script, &mod_url).is_err() {
                    continue;
                }
                if local_adblock.should_block(
                    &mod_url,
                    Some(&doc_url_str),
                    nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT),
                ) {
                    continue;
                }
                module_jobs.push(mod_url);
                pre_count += 1;
            }
        }
    }

    let css_results: Mutex<Vec<(usize, Url, String, StyleSheet)>> = Mutex::new(Vec::new());
    let img_results: Mutex<Vec<(String, String, Arc<nirvana_gfx::image::DecodedImage>)>> =
        Mutex::new(Vec::new());
    let anim_results: Mutex<Vec<(String, String, nirvana_gfx::image::AnimatedImage)>> =
        Mutex::new(Vec::new());
    let worker_truncations: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

    let job_kinds = jobs.iter().fold((0usize, script_jobs.len() + module_jobs.len(), 0usize, 0usize), |mut k, j| {
        match j {
            SubJob::Css(..) => k.0 += 1,
            SubJob::Image(..) => k.2 += 1,
            SubJob::PreloadFont(..) => k.3 += 1,
        }
        k
    });
    // Started first so the script downloads overlap the stylesheet wave and the first paint.
    let script_downloads = (!script_jobs.is_empty() || !module_jobs.is_empty()).then(|| {
        spawn_script_downloads(
            snap.loader.clone(),
            gate.clone(),
            script_jobs,
            module_jobs,
            ua,
            doc_url_str.clone(),
            snap.do_not_track,
        )
    });
    let wave_started = std::time::Instant::now();
    let slowest: Mutex<(u128, String)> = Mutex::new((0, String::new()));
    if !jobs.is_empty() {
        let next_idx = AtomicUsize::new(0);
        let budget_start = std::time::Instant::now();
        let workers = jobs.len().min(12);
        let loader_ref = &snap.loader;
        let gate_ref = &gate;
        let limits = snap.limits;
        let dnt = snap.do_not_track;

        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    let mut headers = Vec::new();
                    headers.push(("User-Agent", ua));
                    headers.push(("Referer", doc_url_str.as_str()));
                    if dnt {
                        headers.push(("DNT", "1"));
                    }
                    loop {
                        if budget_start.elapsed().as_secs_f32() > 2.5 {
                            break;
                        }
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs.get(i) else { break };
                        let job_started = std::time::Instant::now();
                        let _slow = SlowestJob(&slowest, job_started, match job {
                            SubJob::Css(_, u) | SubJob::PreloadFont(u) | SubJob::Image(_, _, u) => u,
                        });
                        match job {
                            SubJob::PreloadFont(font_url) => {
                                // Warms the shared HTTP ResourceCache so `fetch_web_fonts_from_sheets`
                                // hits memory in 0 ms once stylesheets finish parsing.
                                let _ = loader_ref.fetch_fast_with_headers(font_url, &headers);
                            }
                            SubJob::Css(order_idx, css_url) => {
                                let t_css = std::time::Instant::now();
                                match loader_ref.fetch_fast_with_headers(css_url, &headers) {
                                    Ok(r) => {
                                        let landed = final_hop(&r).unwrap_or_else(|| css_url.clone());
                                        // Redirect origin/scheme re-check after the fetch.
                                        if gate_ref
                                            .check_redirect(RequestKind::Stylesheet, css_url, &landed)
                                            .is_err()
                                        {
                                            if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                                eprintln!("PROFILE css redirect blocked: {} -> {}", css_url.as_str(), landed.as_str());
                                            }
                                            continue;
                                        }
                                        if r.status >= 200
                                            && r.status < 300
                                            && r.body.len() <= limits.max_stylesheet_bytes
                                        {
                                            let mut seen_imp = HashSet::new();
                                            seen_imp.insert(landed.as_str().to_string());
                                            let raw_css = resolve_css_imports(
                                                &r.decoded_text(),
                                                &landed,
                                                loader_ref,
                                                Some(gate_ref),
                                                &local_adblock,
                                                Some(&doc_url_str),
                                                &headers,
                                                limits.max_stylesheet_bytes,
                                                &mut seen_imp,
                                                0,
                                            );
                                            let mut sheet = parse_css_for_viewport(
                                                &raw_css,
                                                snap.viewport_w,
                                                snap.viewport_h,
                                            );
                                            rebase_sheet_urls(&mut sheet, &landed.as_str());
                                            if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                                eprintln!(
                                                    "PROFILE css ok: {} ({} bytes, {} rules, {} ms)",
                                                    css_url.as_str(),
                                                    raw_css.len(),
                                                    sheet.rules.len(),
                                                    t_css.elapsed().as_millis()
                                                );
                                            }
                                            css_results
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .push((*order_idx, landed, raw_css, sheet));
                                        } else if r.status >= 200 && r.status < 300 {
                                            if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                                eprintln!("PROFILE css too big: {} ({} > {})", css_url.as_str(), r.body.len(), limits.max_stylesheet_bytes);
                                            }
                                            let mut t = worker_truncations.lock().unwrap_or_else(|e| e.into_inner());
                                            if !t.contains(&"stylesheet_bytes") {
                                                t.push("stylesheet_bytes");
                                            }
                                        } else if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                            eprintln!("PROFILE css status {}: {} ({} ms)", r.status, css_url.as_str(), t_css.elapsed().as_millis());
                                        }
                                    }
                                    Err(e) => {
                                        if std::env::var_os("NIRVANA_PROFILE").is_some() {
                                            eprintln!("PROFILE css fetch err ({}): {} ({} ms)", e, css_url.as_str(), t_css.elapsed().as_millis());
                                        }
                                    }
                                }
                            }
                            SubJob::Image(src, canonical, img_url) => {
                                if let Ok(r) = loader_ref.fetch_fast_with_headers(img_url, &headers) {
                                    let landed = final_hop(&r).unwrap_or_else(|| img_url.clone());
                                    let mut accepted = gate_ref
                                        .check_redirect(RequestKind::Image, img_url, &landed)
                                        .is_ok();
                                    if accepted && r.body.len() > limits.max_image_bytes {
                                        let mut t = worker_truncations.lock().unwrap_or_else(|e| e.into_inner());
                                        if !t.contains(&"image_bytes") {
                                            t.push("image_bytes");
                                        }
                                        accepted = false;
                                    }
                                    if accepted
                                        && r.status >= 200
                                        && r.status < 300
                                        && let Some((dec, anim)) = decode_image_safely_with_governor(
                                            &r.body,
                                            &snap.image_governor,
                                            snap.viewport_w.max(512.0) as u32,
                                            snap.viewport_h.max(512.0) as u32,
                                        )
                                    {
                                        img_results.lock().unwrap_or_else(|e| e.into_inner()).push((
                                            src.clone(),
                                            canonical.clone(),
                                            Arc::new(dec),
                                        ));
                                        if let Some(anim) = anim {
                                            anim_results.lock().unwrap_or_else(|e| e.into_inner()).push((src.clone(), canonical.clone(), anim));
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
    }

    budget_truncations.extend(worker_truncations.into_inner().unwrap_or_else(|e| e.into_inner()));
    let mut css_vec = css_results.into_inner().unwrap_or_else(|e| e.into_inner());
    css_vec.sort_by_key(|(idx, _, _, _)| *idx);

    let css_for_fonts: Vec<(usize, Url, &StyleSheet)> = css_vec
        .iter()
        .map(|(i, u, _, s)| (*i, u.clone(), s))
        .collect();
    let wave_ms = wave_started.elapsed().as_millis();
    let (slowest_ms, slowest_url) = slowest.into_inner().unwrap_or_else(|e| e.into_inner());
    let fonts_started = std::time::Instant::now();
    let (loaded_web_fonts, late_web_fonts) = fetch_web_fonts_from_sheets(
        &dom,
        &url,
        &css_for_fonts,
        &snap.loader,
        &gate,
        &local_adblock,
        ua,
        snap.do_not_track,
    );
    let fonts_ms = fonts_started.elapsed().as_millis();
    let mut external_stylesheet_sources = Vec::with_capacity(css_vec.len());
    let mut external_stylesheets = Vec::with_capacity(css_vec.len());
    let mut external_stylesheet_urls = Vec::with_capacity(css_vec.len());
    for (idx, _, raw, sheet) in css_vec {
        external_stylesheet_urls.push(css_requested.get(idx).cloned().unwrap_or_default());
        external_stylesheet_sources.push(raw);
        external_stylesheets.push(sheet);
    }

    Ok(PreparedNavigation {
        final_url: url,
        dom,
        download: None,
        page_title,
        parse_time_ms,
        csp_policy,
        cross_origin_isolated,
        raw_set_cookies,
        external_stylesheets,
        external_stylesheet_sources,
        external_stylesheet_urls,
        decoded_images: {
            let mut images = img_results.into_inner().unwrap_or_else(|e| e.into_inner());
            images.extend(viewer_images.iter().map(|(key, img)| (key.clone(), key.clone(), img.clone())));
            images
        },
        animated_images: {
            let mut animations = anim_results.into_inner().unwrap_or_else(|e| e.into_inner());
            if let (Some(anim), Some((key, _))) = (viewer_animation, viewer_images.first()) {
                animations.push((key.clone(), key.clone(), anim));
            }
            animations
        },
        ordered_scripts,
        prefetched_modules: Vec::new(),
        script_downloads,
        late_web_fonts,
        loaded_web_fonts,
        blocked_delta: local_adblock.blocked_count(),
        budget_truncations,
        http_status,
        load_breakdown: format!(
            "html={html_ms}ms wave={wave_ms}ms (css={} scripts={} images={} preload_fonts={}, deferred_images={deferred_images}, slowest={}ms {}) fonts={}ms",
            job_kinds.0, job_kinds.1, job_kinds.2, job_kinds.3, slowest_ms, slowest_url, fonts_ms
        ),
    })
}

/// Layout width of a page without a usable viewport tag (mobile Chromium's default).
const DEFAULT_LAYOUT_VIEWPORT_WIDTH: f32 = 980.0;

/// Layout viewport width chosen by `<meta name="viewport">` (CSS Device Adaptation /
/// mobile Chromium): `width=device-width` or an `initial-scale` alone give the device
/// width (divided by the scale) and an explicit `width=N` gives N. `None` when there is
/// no usable tag (the caller picks the default).
/// OOM-safe image decode helper backed by `nirvana_gfx::safe_image_decode`:
/// - Sniffs container headers BEFORE allocating RGBA buffers (blocks image bombs).
/// - Bounds oversized camera photos to viewport scale while keeping natural aspect ratio.
/// - Caps animated GIF/APNG/WebP total frame memory & frame rates.
/// - Repairs truncated PNG/JPEG/GIF trailers cleanly.
fn decode_image_safely_with_governor(
    bytes: &[u8],
    governor: &std::sync::Mutex<nirvana_gfx::safe_image_decode::TabImageMemoryGovernor>,
    viewport_w: u32,
    viewport_h: u32,
) -> Option<(nirvana_gfx::image::DecodedImage, Option<AnimatedImage>)> {
    use nirvana_gfx::safe_image_decode::{safe_decode_with_animation_shared, SafeDecodeError, SafeDecodeOptions};
    let mut opts = SafeDecodeOptions::default();
    opts.display.css_width = 0.0;
    opts.display.css_height = 0.0;
    opts.display.allow_upscale = false;
    opts.display.viewport_width_px = viewport_w.max(512);
    opts.display.viewport_height_px = viewport_h.max(512);
    // The governor is locked only for its bookkeeping, so the page's images decode in
    // parallel on the subresource workers instead of one at a time.
    let res = safe_decode_with_animation_shared(bytes, governor, &opts);
    match res {
        Ok(pair) => Some(pair),
        Err(SafeDecodeError::BudgetRejected { .. }) => None,
        Err(_) => decode_image_with_animation(bytes).ok(),
    }
}

/// Whether the page's `<meta name="viewport">` lets the user zoom (`user-scalable=no`
/// or `0` does not) and its `maximum-scale`, if it gives one.
fn meta_viewport_user_zoom(dom: &DomTree) -> (bool, Option<f32>) {
    let content = dom.nodes().find_map(|id| {
        (dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("meta"))
            && dom.get_attribute(id, "name").is_some_and(|n| n.trim().eq_ignore_ascii_case("viewport")))
        .then(|| dom.get_attribute(id, "content").map(str::to_string))
        .flatten()
    });
    let Some(content) = content else { return (true, None) };
    let mut scalable = true;
    let mut max = None;
    for part in content.split([',', ';']) {
        let Some((key, value)) = part.split_once('=') else { continue };
        let value = value.trim().to_ascii_lowercase();
        match key.trim().to_ascii_lowercase().as_str() {
            "user-scalable" => scalable = !matches!(value.as_str(), "no" | "0"),
            "maximum-scale" => max = value.parse::<f32>().ok().filter(|m| m.is_finite() && *m > 0.0),
            _ => {}
        }
    }
    (scalable, max)
}

/// Whether the page says it is made for phones: its `<meta name="viewport">` sets
/// `width=device-width` or an `initial-scale` of 1 or more.
fn meta_viewport_mobile_optimized(dom: &DomTree) -> bool {
    let content = dom.nodes().find_map(|id| {
        (dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("meta"))
            && dom.get_attribute(id, "name").is_some_and(|n| n.trim().eq_ignore_ascii_case("viewport")))
        .then(|| dom.get_attribute(id, "content").map(str::to_string))
        .flatten()
    });
    let Some(content) = content else { return false };
    content.split([',', ';']).any(|part| {
        let Some((key, value)) = part.split_once('=') else { return false };
        let value = value.trim().to_ascii_lowercase();
        match key.trim().to_ascii_lowercase().as_str() {
            "width" => value == "device-width",
            "initial-scale" => value.parse::<f32>().is_ok_and(|s| s >= 1.0),
            _ => false,
        }
    })
}

pub fn meta_viewport_layout_width(dom: &DomTree, device_w: f32) -> Option<f32> {
    let content = dom.nodes().find_map(|id| {
        (dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("meta"))
            && dom
                .get_attribute(id, "name")
                .is_some_and(|n| n.trim().eq_ignore_ascii_case("viewport")))
        .then(|| dom.get_attribute(id, "content").map(str::to_string))
        .flatten()
    });
    let content = content?;
    let mut width: Option<f32> = None;
    let mut initial_scale: Option<f32> = None;
    for part in content.split([',', ';']) {
        let Some((key, value)) = part.split_once('=') else { continue };
        let value = value.trim().to_ascii_lowercase();
        match key.trim().to_ascii_lowercase().as_str() {
            "width" => {
                width = match value.as_str() {
                    "device-width" => Some(device_w),
                    "device-height" => None,
                    v => v
                        .trim_end_matches("px")
                        .parse::<f32>()
                        .ok()
                        .filter(|w| w.is_finite() && *w >= 1.0)
                        .map(|w| w.min(10_000.0)),
                };
            }
            "initial-scale" => {
                initial_scale = value.parse::<f32>().ok().filter(|s| s.is_finite() && *s > 0.0);
            }
            _ => {}
        }
    }
    match (width, initial_scale) {
        (Some(w), _) => Some(w),
        (None, Some(scale)) => Some((device_w / scale.clamp(0.1, 10.0)).max(1.0)),
        (None, None) => None,
    }
}

/// Heuristic for icon fonts (Font Awesome, Material Icons, Bootstrap Icons, IcoMoon...).
fn is_icon_font_family(family: &str) -> bool {
    let f = family.to_ascii_lowercase();
    ["awesome", "icon", "glyph", "symbol", "material", "fa-", "fa ", "remix", "feather", "ionic",
     "dashicons", "genericons", "entypo", "fontello", "octicon", "lucide", "tabler", "phosphor"]
        .iter()
        .any(|k| f.contains(k))
        || f == "fa"
}

fn is_unsupported_font_format(src: &str) -> bool {
    let lower = src.trim().to_ascii_lowercase();
    if lower.starts_with("data:") {
        return lower.starts_with("data:image/svg")
            || lower.starts_with("data:application/vnd.ms-fontobject");
    }
    let path_only = lower.split(['?', '#']).next().unwrap_or("");
    path_only.ends_with(".eot") || path_only.ends_with(".svg")
}

/// Makes an external stylesheet's relative image URLs absolute against the sheet's URL.
fn rebase_sheet_urls(sheet: &mut StyleSheet, sheet_url: &str) {
    let Ok(base) = Url::parse(sheet_url) else { return };
    sheet.map_image_urls(|u| {
        let t = u.trim();
        if t.starts_with("data:") || t.starts_with('#') {
            return None;
        }
        base.join(t).ok().map(|abs| abs.as_str().to_string())
    });
}

/// Collects deduplicated non-ASCII characters present in document text nodes so
/// `@font-face` subset filtering knows whether non-Latin subsets (e.g. Cyrillic, Devanagari)
/// are actually needed by the page.
fn collect_doc_non_ascii_chars(dom: &DomTree) -> Vec<char> {
    let mut seen: HashSet<char> = HashSet::new();
    for id in dom.nodes() {
        if let Some(nirvana_dom::NodeData::Text(text)) = dom.get_node(id).map(|n| &n.data) {
            for c in text.chars() {
                if !c.is_ascii() {
                    seen.insert(c);
                    if seen.len() >= 512 {
                        return seen.into_iter().collect();
                    }
                }
            }
        }
    }
    seen.into_iter().collect()
}

/// Returns a loading priority rank for `ff` (`0` highest), or `None` if `ff` declares a
/// `unicode-range` subset that covers neither Basic Latin nor any non-ASCII glyph used on the page.
fn font_face_priority(ff: &nirvana_css::ast::FontFaceRule, doc_non_ascii: &[char]) -> Option<u8> {
    if is_icon_font_family(&ff.family) {
        return Some(0);
    }
    if ff.unicode_ranges.is_empty() || ff.covers('a' as u32) {
        return Some(1);
    }
    if ff.covers('A' as u32) || ff.covers('0' as u32) {
        return Some(2);
    }
    if doc_non_ascii.iter().any(|&c| ff.covers(c as u32)) {
        return Some(3);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn fetch_web_fonts_from_sheets(
    dom: &DomTree,
    doc_url: &Url,
    ext_css: &[(usize, Url, &StyleSheet)],
    loader: &ResourceLoader,
    gate: &SecurityGate,
    adblock: &nirvana_adblock::AdBlockEngine,
    ua: &'static str,
    dnt: bool,
) -> (Vec<WebFont>, Option<LateWebFonts>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const MAX_WEB_FONTS: usize = 12;
    const MAX_FONT_BYTES: usize = 2 * 1024 * 1024;

    let doc_url_str = doc_url.as_str();
    let inline_sheets: Vec<StyleSheet> = discover_inline_stylesheets(dom)
        .into_iter()
        .filter(|(css_text, _, _)| css_text.as_bytes().windows(10).any(|w| w.eq_ignore_ascii_case(b"@font-face")))
        .map(|(css_text, _, _)| parse_css(&css_text))
        .collect();

    let mut jobs: Vec<(String, u16, bool, Url)> = Vec::new();
    // (family, weight, italic, unicode-range)
    type FaceKey = (String, u16, bool, Vec<(u32, u32)>);
    let mut seen_faces: HashSet<FaceKey> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut aliases: Vec<(usize, String, u16, bool)> = Vec::new();

    let all_sheets = ext_css
        .iter()
        .map(|(_, base, sheet)| (base, *sheet))
        .chain(inline_sheets.iter().map(|sheet| (doc_url, sheet)));

    // Prioritize icon fonts, then faces covering Basic Latin (`unicode-range`), skipping
    // unused non-Latin subsets (Cyrillic, Greek, Vietnamese) so Google Fonts `@font-face`
    // lists do not register a Cyrillic-only subset as the primary face for Latin text.
    let doc_non_ascii = collect_doc_non_ascii_chars(dom);
    let mut faces: Vec<(u8, &Url, &nirvana_css::ast::FontFaceRule)> = all_sheets
        .flat_map(|(base, sheet)| sheet.font_faces.iter().map(move |ff| (base, ff)))
        .filter_map(|(base, ff)| font_face_priority(ff, &doc_non_ascii).map(|rank| (rank, base, ff)))
        .collect();
    // Within a rank, fetch the faces text is most likely set in first: upright before
    // italic, and regular/bold before medium/semibold before thin/black. A site that lists
    // five Sans weights and five italics before its Serif headline faces (BBC) otherwise
    // spends the whole font budget before reaching the faces its headlines use.
    let weight_rank = |w: u16| match w {
        400 | 700 => 0u8,
        500 | 600 => 1,
        _ => 2,
    };
    faces.sort_by_key(|(rank, _, ff)| (*rank, ff.italic, weight_rank(ff.weight)));

    for (_, base_url, ff) in faces {
        {
            if jobs.len() >= MAX_WEB_FONTS {
                break;
            }
            // A face's `unicode-range` subsets (Google Fonts: latin, devanagari, ...; Noto
            // Color Emoji: 11 files) are separate faces: each draws its own characters.
            let face_key = (ff.family.to_ascii_lowercase(), ff.weight, ff.italic, ff.unicode_ranges.clone());
            if seen_faces.contains(&face_key) {
                continue;
            }
            for raw_src in &ff.src_urls {
                if is_unsupported_font_format(raw_src) {
                    continue;
                }
                let Ok(font_url) = base_url.join(raw_src) else {
                    continue;
                };
                let canonical = font_url.as_str();
                if gate.check(RequestKind::Font, &font_url).is_err() {
                    continue;
                }
                if adblock.should_block(
                    &font_url,
                    Some(&doc_url_str),
                    nirvana_adblock::ContentType(nirvana_adblock::ContentType::FONT),
                ) {
                    continue;
                }
                if !seen_urls.insert(canonical) {
                    // Same file already queued under another family name (an external sheet
                    // says `ReithSerif`, the inline one `BBC Reith Serif`): download it once
                    // and register it under both names.
                    if let Some(idx) = jobs.iter().position(|j| j.3 == font_url) {
                        aliases.push((idx, ff.family.clone(), ff.weight, ff.italic));
                        seen_faces.insert(face_key);
                        break;
                    }
                    continue;
                }
                seen_faces.insert(face_key);
                jobs.push((ff.family.clone(), ff.weight, ff.italic, font_url));
                break;
            }
        }
        if jobs.len() >= MAX_WEB_FONTS {
            break;
        }
    }

    if jobs.is_empty() {
        return (Vec::new(), None);
    }

    // Downloads run on their own thread and hand each face over as it lands, so the
    // first paint waits at most `FONT_BLOCK` and later faces swap in on a later frame
    // (`font-display: swap`, which is what most sites ask for).
    // A new page: earlier block periods are over.
    nirvana_font::registry::end_font_blocks(None);
    let mut icon_families: Vec<String> = Vec::new();
    for (family, ..) in &jobs {
        if is_icon_font_family(family) && !icon_families.iter().any(|f| f.eq_ignore_ascii_case(family)) {
            icon_families.push(family.clone());
        }
    }
    let (tx, rx) = std::sync::mpsc::channel::<WebFont>();
    let loader = loader.clone();
    let gate = gate.clone();
    let referer = doc_url_str.to_string();
    let queued = jobs.len();
    std::thread::spawn(move || {
        let next_idx = AtomicUsize::new(0);
        let budget_start = std::time::Instant::now();
        let tx = Mutex::new(tx);
        std::thread::scope(|s| {
            for _ in 0..jobs.len().min(4) {
                s.spawn(|| {
                    let mut headers = vec![("User-Agent", ua), ("Referer", referer.as_str())];
                    if dnt {
                        headers.push(("DNT", "1"));
                    }
                    while budget_start.elapsed() < FONT_DOWNLOAD_BUDGET {
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        let Some((family, weight, italic, font_url)) = jobs.get(i) else {
                            break;
                        };
                        let Ok(r) = loader.fetch_fast_with_headers(font_url, &headers) else { continue };
                        let landed = final_hop(&r).unwrap_or_else(|| font_url.clone());
                        if gate.check_redirect(RequestKind::Font, font_url, &landed).is_err()
                            || !(200..300).contains(&r.status)
                            || r.body.len() > MAX_FONT_BYTES
                        {
                            continue;
                        }
                        // Parse here, on this download thread and in parallel with the
                        // other faces: registering the face in the commit then reuses it.
                        nirvana_font::warm_web_font(&r.body);
                        let tx = tx.lock().unwrap_or_else(|e| e.into_inner());
                        for (_, fam, w, it) in aliases.iter().filter(|(idx, ..)| *idx == i) {
                            let _ = tx.send((fam.clone(), *w, *it, r.body.clone()));
                        }
                        let _ = tx.send((family.clone(), *weight, *italic, r.body));
                    }
                });
            }
        });
    });

    let deadline = std::time::Instant::now() + FONT_BLOCK;
    let mut results: Vec<WebFont> = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(font) => results.push(font),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return (results, None),
        }
    }
    // An icon font still downloading: its text is the icons' names ("home", "search"), so
    // the first paint lays it out but does not draw it until the font lands (at most 3 s,
    // as Chrome does for `font-display: block`, which icon font CSS asks for).
    for family in &icon_families {
        if !results.iter().any(|(f, ..)| f.eq_ignore_ascii_case(family)) {
            nirvana_font::registry::begin_font_block(family);
        }
    }
    if std::env::var_os("NIRVANA_DEBUG_FONTS").is_some() {
        eprintln!("web fonts: {queued} queued, {} in time for the first paint", results.len());
    }
    (results, Some(rx))
}

/// Records, when dropped, how long one prefetch job took if it is the slowest so far
/// (host and file name only, for the diagnostics log).
struct SlowestJob<'a>(&'a std::sync::Mutex<(u128, String)>, std::time::Instant, &'a Url);

impl Drop for SlowestJob<'_> {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_millis();
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if ms > slot.0 {
            let file = self.2.path().rsplit('/').next().unwrap_or("");
            *slot = (ms, format!("{}/{}", self.2.host().unwrap_or(""), file.chars().take(40).collect::<String>()));
        }
    }
}

/// Downloads a page's external scripts and module preloads on a thread of their own
/// (see [`PreparedNavigation::script_downloads`]), with the same redirect and size checks
/// as every other subresource.
fn spawn_script_downloads(
    loader: ResourceLoader,
    gate: SecurityGate,
    scripts: Vec<(usize, Url, Option<String>)>,
    modules: Vec<Url>,
    ua: &'static str,
    referer: String,
    dnt: bool,
) -> ScriptDownloads {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    enum Job {
        Script(usize, Url, Option<String>),
        Module(Url),
    }
    std::thread::spawn(move || {
        let jobs: Vec<Job> = scripts
            .into_iter()
            .map(|(i, u, n)| Job::Script(i, u, n))
            .chain(modules.into_iter().map(Job::Module))
            .collect();
        let next = AtomicUsize::new(0);
        let started = std::time::Instant::now();
        let codes = Mutex::new(Vec::new());
        let preloaded = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..jobs.len().min(8) {
                s.spawn(|| {
                    let mut headers = vec![("User-Agent", ua), ("Referer", referer.as_str())];
                    if dnt {
                        headers.push(("DNT", "1"));
                    }
                    while started.elapsed() < SCRIPT_DOWNLOAD_BUDGET {
                        let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let (url, nonce) = match job {
                            Job::Script(_, u, n) => (u, n.as_deref()),
                            Job::Module(u) => (u, None),
                        };
                        let Ok(r) = loader.fetch_fast_with_headers(url, &headers) else { continue };
                        let landed = final_hop(&r).unwrap_or_else(|| url.clone());
                        let allowed = match job {
                            Job::Script(..) => gate.check_script_redirect(url, &landed, nonce, false).is_ok(),
                            Job::Module(_) => gate.check_redirect(RequestKind::Script, url, &landed).is_ok(),
                        };
                        if !allowed || !(200..300).contains(&r.status) || r.body.len() > MAX_SCRIPT_BYTES {
                            continue;
                        }
                        let code = r.decoded_text();
                        match job {
                            Job::Script(idx, ..) => codes.lock().unwrap_or_else(|e| e.into_inner()).push((*idx, code)),
                            Job::Module(u) => preloaded
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((u.as_str().to_string(), code)),
                        }
                    }
                });
            }
        });
        (
            codes.into_inner().unwrap_or_else(|e| e.into_inner()),
            preloaded.into_inner().unwrap_or_else(|e| e.into_inner()),
        )
    })
}

/// The host of `url` for logs, or `-` when it has none: paths and queries can carry
/// personal data, so logs never hold full URLs (THREAT-MODEL.md I15).
pub fn log_host(url: &str) -> String {
    Url::parse(url.trim()).ok().and_then(|u| u.host().map(str::to_string)).unwrap_or_else(|| "-".to_string())
}

/// Returns the parsed final URL of a response when the transport reports it.
fn final_hop(resp: &nirvana_net::response::Response) -> Option<Url> {
    resp.final_url.as_deref().and_then(|r| Url::parse(r).ok())
}

/// Extracts a human-readable message from a panic payload.
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic".to_string()
    }
}

fn extract_meta_refresh_url(html: &str) -> Option<String> {
    // The first 8 KiB, cut back to a character boundary: a page whose byte 8192 falls
    // inside a multi-byte character (Hindi, curly quotes, dashes) used to panic here.
    let head_slice = &html[..html.floor_char_boundary(8192)];
    let lower = head_slice.to_ascii_lowercase();
    let mut search_pos = 0usize;
    while let Some(rel) = lower[search_pos..].find("<meta") {
        let start = search_pos + rel;
        let Some(end_rel) = lower[start..].find('>') else { break };
        let tag_raw = &head_slice[start..start + end_rel + 1];
        let tag_low = &lower[start..start + end_rel + 1];
        if tag_low.contains("refresh")
            && let Some(url_idx) = tag_low.find("url=")
        {
            let after = tag_raw[url_idx + 4..].trim_start_matches(['"', '\'', ' ']);
            let end_url = after.find(['"', '\'', '>', ' ', '\r', '\n']).unwrap_or(after.len());
            let target = after[..end_url].trim().replace("&amp;", "&");
            if !target.is_empty() {
                return Some(target);
            }
        }
        search_pos = start + end_rel + 1;
    }
    None
}

/// Paints the document's selection (a script's `getSelection()` range) in the `Highlight`
/// system colour behind each piece of selected text, so `background: Highlight` on a span
/// looks the same as selecting it. A collapsed selection paints nothing.
pub(crate) fn paint_document_selection(list: &mut nirvana_gfx::display_list::DisplayList, root: &LayoutBox, dom: &DomTree) {
    use nirvana_gfx::display_list::DisplayCommand;
    let Some(range) = dom.selection() else { return };
    if range.start_container() == range.end_container() && range.start_offset() == range.end_offset() {
        return;
    }
    let text = nirvana_layout::text_geometry::TextGeometry::collect(root, dom);
    let color = nirvana_css::parser::SYSTEM_HIGHLIGHT;
    for rect in text.range_rects(dom, range) {
        insert_behind_text(list, rect, DisplayCommand::TextSelection { rect, color });
    }
}

/// Find in page's highlights: every match yellow behind its glyphs, the current one
/// orange, as in Chrome.
fn paint_find_matches(list: &mut nirvana_gfx::display_list::DisplayList, root: &LayoutBox, dom: &DomTree, query: &str, active: usize) {
    use nirvana_gfx::display_list::DisplayCommand;
    const MATCH: nirvana_core::color::Rgba = nirvana_core::color::Rgba::new(255, 235, 59, 255);
    const CURRENT: nirvana_core::color::Rgba = nirvana_core::color::Rgba::new(255, 150, 50, 255);
    let text = nirvana_layout::text_geometry::TextGeometry::collect(root, dom);
    for (i, rects) in text.find(dom, query).into_iter().enumerate() {
        let color = if i == active { CURRENT } else { MATCH };
        for rect in rects {
            insert_behind_text(list, rect, DisplayCommand::SolidColor { rect, color });
        }
    }
}

/// Puts `cmd` (a highlight over `rect`) just before the first text it overlaps: above
/// the backgrounds painted before that text, below the glyphs.
fn insert_behind_text(list: &mut nirvana_gfx::display_list::DisplayList, rect: Rect, cmd: nirvana_gfx::display_list::DisplayCommand) {
    use nirvana_gfx::display_list::DisplayCommand;
    let at = list.commands.iter().position(|c| match c {
        DisplayCommand::Text { origin, font_size, .. } => {
            // The glyphs' top can sit above the line box (a line height smaller than the
            // font), so match on their middle.
            origin.x < rect.right() && origin.y + font_size * 0.5 >= rect.y() && origin.y - font_size * 0.5 <= rect.bottom()
        }
        _ => false,
    });
    match at {
        Some(i) => list.commands.insert(i, cmd),
        None => list.push(cmd),
    }
}

/// The link areas of a laid-out page, for Save as PDF: every line of text, picture or
/// block inside an `<a href>` with a web or mail address, in document CSS px, with the
/// pieces of one link on one line joined.
pub(crate) fn print_links(root: &LayoutBox, dom: &DomTree, base: Option<&Url>) -> Vec<nirvana_pdf::PdfExportLink> {
    fn link_of(dom: &DomTree, id: NodeId, base: Option<&Url>, memo: &mut HashMap<NodeId, Option<String>>) -> Option<String> {
        if let Some(found) = memo.get(&id) {
            return found.clone();
        }
        let own = (dom.node_type(id) == Some(NodeType::Element)
            && dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("a") || t.eq_ignore_ascii_case("area")))
        .then(|| dom.get_attribute(id, "href"))
        .flatten()
        .and_then(|href| match base {
            Some(b) => b.join(href.trim()).ok(),
            None => Url::parse(href.trim()).ok(),
        })
        .filter(|u| matches!(u.scheme(), "http" | "https" | "mailto"))
        .map(|u| u.as_str());
        let found = own.or_else(|| dom.parent(id).and_then(|p| link_of(dom, p, base, memo)));
        memo.insert(id, found.clone());
        found
    }
    fn walk(
        b: &LayoutBox,
        dom: &DomTree,
        base: Option<&Url>,
        memo: &mut HashMap<NodeId, Option<String>>,
        out: &mut Vec<nirvana_pdf::PdfExportLink>,
    ) {
        let node = match b.box_type {
            nirvana_layout::box_type::BoxType::PseudoElement { host, .. } => Some(host),
            _ => b.node_id(),
        };
        if let Some(uri) = node.and_then(|id| link_of(dom, id, base, memo)) {
            let mut push = |rect: Rect| {
                if rect.size.width > 0.0 && rect.size.height > 0.0 {
                    out.push(nirvana_pdf::PdfExportLink { rect, uri: uri.clone() });
                }
            };
            if !b.text_runs.is_empty() {
                b.text_runs.iter().for_each(|run| push(run.rect));
            } else if b.children.is_empty() || matches!(b.box_type, nirvana_layout::box_type::BoxType::BlockNode(_)) {
                // A picture, a button-like leaf, or a whole block that is one link.
                push(b.dimensions.border_box());
                if !b.children.is_empty() {
                    return;
                }
            }
        }
        for c in &b.children {
            walk(c, dom, base, memo, out);
        }
    }
    let mut pieces = Vec::new();
    walk(root, dom, base, &mut HashMap::new(), &mut pieces);
    // Join the pieces of one link that sit side by side on one line.
    let mut joined: Vec<nirvana_pdf::PdfExportLink> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let r = piece.rect;
        if let Some(prev) = joined.iter_mut().rev().take(8).find(|l| {
            let p = l.rect;
            l.uri == piece.uri
                && (p.origin.y - r.origin.y).abs() < 1.0
                && (p.size.height - r.size.height).abs() < 1.0
                && r.origin.x <= p.origin.x + p.size.width + 4.0
                && p.origin.x <= r.origin.x + r.size.width + 4.0
        }) {
            let x0 = prev.rect.origin.x.min(r.origin.x);
            let x1 = (prev.rect.origin.x + prev.rect.size.width).max(r.origin.x + r.size.width);
            prev.rect = Rect::new(x0, prev.rect.origin.y, x1 - x0, prev.rect.size.height);
        } else {
            joined.push(piece);
        }
    }
    joined
}

pub(crate) fn collect_js_layout_rects(b: &LayoutBox, out: &mut HashMap<NodeId, [f32; 5]>) {
    if !matches!(b.box_type, nirvana_layout::box_type::BoxType::PseudoElement { .. })
        && let Some(id) = b.node_id()
    {
        let bb = b.dimensions.border_box();
        let is_fixed = if b.position_mode == nirvana_style::values::Position::Fixed {
            1.0
        } else {
            0.0
        };
        out.insert(id, [bb.x(), bb.y(), bb.width(), bb.height(), is_fixed]);
    }
    for c in &b.children {
        collect_js_layout_rects(c, out);
    }
}

fn format_css_rgba(c: nirvana_core::color::Rgba) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        let alpha = (c.a as f32 / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({}, {}, {}, {alpha})", c.r, c.g, c.b)
    }
}

/// A radius length as `getComputedStyle` gives it: `12px`, `50%` or a `calc()` of both.
fn format_radius_len(r: nirvana_style::values::RadiusLen) -> String {
    let px = |v: f32| format!("{}px", (v * 1000.0).round() / 1000.0);
    let pct = |v: f32| format!("{}%", (v * 1000.0).round() / 1000.0);
    if r.pct == 0.0 {
        px(r.px)
    } else if r.px == 0.0 {
        pct(r.pct)
    } else {
        format!("calc({} + {})", pct(r.pct), px(r.px))
    }
}

/// One corner's radii: one value when the two axes agree, otherwise both.
fn format_corner_radius((h, v): (nirvana_style::values::RadiusLen, nirvana_style::values::RadiusLen)) -> String {
    if h == v { format_radius_len(h) } else { format!("{} {}", format_radius_len(h), format_radius_len(v)) }
}

/// The `border-radius` shorthand, with as few values per axis as say the same.
fn format_border_radius(c: &[(nirvana_style::values::RadiusLen, nirvana_style::values::RadiusLen); 4]) -> String {
    let side = |vals: [nirvana_style::values::RadiusLen; 4]| -> String {
        let v: Vec<String> = vals.iter().map(|r| format_radius_len(*r)).collect();
        let n = if v[1] == v[3] {
            if v[0] == v[2] { if v[0] == v[1] { 1 } else { 2 } } else { 3 }
        } else {
            4
        };
        v[..n].join(" ")
    };
    let h = side([c[0].0, c[1].0, c[2].0, c[3].0]);
    let v = side([c[0].1, c[1].1, c[2].1, c[3].1]);
    if h == v { h } else { format!("{h} / {v}") }
}

fn format_css_len(l: &nirvana_style::values::Length) -> String {
    use nirvana_style::values::Length;
    match l {
        Length::Auto => "auto".to_string(),
        Length::Px(p) => format!("{p}px"),
        Length::Percent(pct) => format!("{pct}%"),
        Length::Calc(c) => format_css_calc(c),
    }
}

/// The computed value of a `calc()` length that still holds a percentage, serialized as
/// CSS Values 4 §10.12 orders it: the percentage, then the pixels (`calc(10% - 1px)`).
/// A purely linear sum without a percentage is just pixels.
fn format_css_calc(c: &nirvana_style::values::CalcLength) -> String {
    use nirvana_style::values::CalcOp;
    let num = |v: f32| {
        let r = ((v as f64) * 1000.0).round() / 1000.0;
        if r == 0.0 { "0".to_string() } else { format!("{r}") }
    };
    let term = |(px, pct): (f32, f32)| -> String {
        match (px == 0.0, pct == 0.0) {
            (_, true) => format!("{}px", num(px)),
            (true, false) => format!("{}%", num(pct)),
            (false, false) => {
                let sign = if px < 0.0 { '-' } else { '+' };
                format!("{}% {sign} {}px", num(pct), num(px.abs()))
            }
        }
    };
    let n = (c.len as usize).clamp(1, 3);
    match c.op {
        CalcOp::Linear => {
            let (px, pct) = c.args[0];
            if pct == 0.0 { format!("{}px", num(px)) } else if px == 0.0 { format!("{}%", num(pct)) } else { format!("calc({})", term(c.args[0])) }
        }
        op => {
            let name = match op {
                CalcOp::Min => "min",
                CalcOp::Max => "max",
                _ => "clamp",
            };
            let args: Vec<String> = c.args[..n].iter().map(|a| term(*a)).collect();
            if c.args[..n].iter().all(|a| a.1 == 0.0) {
                return format!("{}px", num(c.resolve(0.0)));
            }
            format!("{name}({})", args.join(", "))
        }
    }
}

/// Splits a `getComputedStyle` lookup key into its pseudo-element and property:
/// `"::before|width"` is `width` of the `::before` box, a plain name is the element's.
pub(crate) fn split_pseudo_key(prop: &str) -> (Option<nirvana_style::compute::PseudoKind>, Option<&str>, &str) {
    use nirvana_style::compute::PseudoKind;
    let Some(rest) = prop.strip_prefix("::") else { return (None, None, prop) };
    let Some((pseudo, name)) = rest.split_once('|') else { return (None, None, prop) };
    let kind = match pseudo {
        "before" => Some(PseudoKind::Before),
        "after" => Some(PseudoKind::After),
        "placeholder" => Some(PseudoKind::Placeholder),
        "marker" => Some(PseudoKind::Marker),
        _ => None,
    };
    (kind, Some(pseudo), name)
}

/// The computed value of `prop` for node `nid`, or for one of its pseudo-elements when
/// the key names one (see [`split_pseudo_key`]). `None` when the property is not
/// modelled or the pseudo-element has no style of its own.
pub(crate) fn lookup_computed_style_prop(
    style_tree: &StyleTree,
    nid: NodeId,
    prop: &str,
) -> Option<String> {
    match split_pseudo_key(prop) {
        (Some(kind), _, name) => computed_value_of(style_tree.pseudo_style(nid, kind)?, name),
        (None, Some(_), _) => None,
        (None, None, name) => computed_value_of(style_tree.get_style(nid)?, name),
    }
}

/// The computed value of one property of a computed style, as `getComputedStyle` gives it.
pub(crate) fn computed_value_of(s: &nirvana_style::values::ComputedValues, prop: &str) -> Option<String> {
    use nirvana_style::values::{Direction, Display, FloatMode, Position, TextAlign, TextOverflow, WhiteSpace};
    // Logical border sides read the physical side they map to.
    if prop.starts_with("border-inline-") || prop.starts_with("border-block-") {
        let physical = nirvana_style::compute::logical_inline_side(prop, s.direction)?;
        return computed_value_of(s, physical);
    }
    if let Some(v) = border_side_value(s, prop) {
        return Some(v);
    }
    let val = match prop {
        "display" => match s.display {
            Display::Block => "block",
            Display::Inline => "inline",
            Display::InlineBlock => "inline-block",
            Display::ListItem => "list-item",
            Display::Flex => "flex",
            Display::InlineFlex => "inline-flex",
            Display::Grid => "grid",
            Display::InlineGrid => "inline-grid",
            Display::Table => "table",
            Display::TableRowGroup => match s.table_group {
                1 => "table-header-group",
                2 => "table-footer-group",
                _ => "table-row-group",
            },
            Display::TableRow => "table-row",
            Display::TableCell => "table-cell",
            Display::Contents => "contents",
            Display::None => "none",
        }
        .to_string(),
        "position" => match s.position {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }
        .to_string(),
        "visibility" => if s.visibility_hidden { "hidden" } else { "visible" }.to_string(),
        "text-transform" => match s.text_transform {
            nirvana_style::values::TextTransform::None => "none",
            nirvana_style::values::TextTransform::Uppercase => "uppercase",
            nirvana_style::values::TextTransform::Lowercase => "lowercase",
            nirvana_style::values::TextTransform::Capitalize => "capitalize",
        }
        .to_string(),
        "list-style-type" => s.list_style_type.to_css(),
        "list-style-position" => if s.list_style_inside { "inside" } else { "outside" }.to_string(),
        "image-orientation" => if s.image_orientation_none { "none" } else { "from-image" }.to_string(),
        "list-style-image" => match s.list_style_image.as_deref() {
            Some(g) if nirvana_style::lists::is_gradient_image(g) => g.to_string(),
            Some(u) => format!("url({})", nirvana_style::lists::css_string(u)),
            None => "none".to_string(),
        },
        "counter-reset" => nirvana_style::lists::counter_ops_to_css(s.counter_reset.as_deref(), nirvana_style::lists::CounterProp::Reset),
        "counter-increment" => {
            nirvana_style::lists::counter_ops_to_css(s.counter_increment.as_deref(), nirvana_style::lists::CounterProp::Increment)
        }
        "counter-set" => nirvana_style::lists::counter_ops_to_css(s.counter_set.as_deref(), nirvana_style::lists::CounterProp::Set),
        "quotes" => nirvana_style::lists::quotes_to_css(&s.quotes),
        "content" => nirvana_style::lists::content_to_css(&s.content, s.content_none),
        "opacity" => format!("{}", s.opacity),
        "z-index" => s.z_index.map_or_else(|| "auto".to_string(), |z| z.to_string()),
        "color" => format_css_rgba(s.color),
        "background-color" => format_css_rgba(s.background_color),
        "font-size" => format!("{}px", s.font_size),
        "font-weight" => format!("{}", s.font_weight),
        "font-style" => if s.font_style_italic { "italic" } else { "normal" }.to_string(),
        "font-family" => s.font_family.join(", "),
        "line-height" => if s.line_height > nirvana_style::values::LINE_HEIGHT_ZERO * 2.0 { format!("{}px", s.line_height) } else if s.line_height > 0.0 { "0px".to_string() } else { "normal".to_string() },
        "text-align" => match s.text_align {
            TextAlign::Left => "left",
            TextAlign::Center => "center",
            TextAlign::Right => "right",
        }
        .to_string(),
        "white-space" => match s.white_space {
            WhiteSpace::Normal => "normal",
            WhiteSpace::Nowrap => "nowrap",
            WhiteSpace::Pre => "pre",
            WhiteSpace::PreWrap => "pre-wrap",
            WhiteSpace::PreLine => "pre-line",
        }
        .to_string(),
        "overflow" | "overflow-x" | "overflow-y" => {
            use nirvana_style::values::Overflow;
            let name = |o: Overflow| match o {
                Overflow::Visible => "visible",
                Overflow::Hidden => "hidden",
                Overflow::Clip => "clip",
                Overflow::Scroll => "scroll",
                Overflow::Auto => "auto",
            };
            // Computed values, with the visible/clip fix-up next to a scrolling axis.
            let (x, y) = s.used_overflow();
            match prop {
                "overflow-x" => name(x).to_string(),
                "overflow-y" => name(y).to_string(),
                _ if x == y => name(x).to_string(),
                _ => format!("{} {}", name(x), name(y)),
            }
        }
        "text-overflow" => match s.text_overflow {
            TextOverflow::Clip => "clip",
            TextOverflow::Ellipsis => "ellipsis",
        }
        .to_string(),
        "direction" => match s.direction {
            Direction::Ltr => "ltr",
            Direction::Rtl => "rtl",
        }
        .to_string(),
        "box-sizing" => if s.box_sizing_border_box { "border-box" } else { "content-box" }.to_string(),
        "float" => match s.float_mode {
            FloatMode::None => "none",
            FloatMode::Left => "left",
            FloatMode::Right => "right",
        }
        .to_string(),
        "width" => format_css_len(&s.width),
        "height" => format_css_len(&s.height),
        "min-width" => format_css_len(&s.min_width),
        "max-width" => format_css_len(&s.max_width),
        "min-height" => format_css_len(&s.min_height),
        "max-height" => format_css_len(&s.max_height),
        "margin-top" => format_css_len(&s.margin_top),
        "margin-right" => format_css_len(&s.margin_right),
        "margin-bottom" => format_css_len(&s.margin_bottom),
        "margin-left" => format_css_len(&s.margin_left),
        "padding-top" => format_css_len(&s.padding_top),
        "padding-right" => format_css_len(&s.padding_right),
        "padding-bottom" => format_css_len(&s.padding_bottom),
        "padding-left" => format_css_len(&s.padding_left),
        "top" => format_css_len(&s.top),
        "right" => format_css_len(&s.right),
        "bottom" => format_css_len(&s.bottom),
        "left" => format_css_len(&s.left),
        "border-top-width" => format!("{}px", s.border_top_width),
        "border-right-width" => format!("{}px", s.border_right_width),
        "border-bottom-width" => format!("{}px", s.border_bottom_width),
        "border-left-width" => format!("{}px", s.border_left_width),
        "border-top-left-radius" | "border-start-start-radius" => format_corner_radius(s.corner_radii[0]),
        "border-top-right-radius" | "border-start-end-radius" => format_corner_radius(s.corner_radii[1]),
        "border-bottom-right-radius" | "border-end-end-radius" => format_corner_radius(s.corner_radii[2]),
        "border-bottom-left-radius" | "border-end-start-radius" => format_corner_radius(s.corner_radii[3]),
        "border-radius" => format_border_radius(&s.corner_radii),
        "flex-direction" => if s.flex_direction_column { "column" } else { "row" }.to_string(),
        "flex-wrap" => if s.flex_wrap { "wrap" } else { "nowrap" }.to_string(),
        "flex-grow" => format!("{}", s.flex_grow),
        "flex-shrink" => format!("{}", s.flex_shrink),
        "flex-basis" => format_css_len(&s.flex_basis),
        "gap" => format!("{}px", s.gap),
        "row-gap" => format!("{}px", s.row_gap),
        "column-gap" => format!("{}px", s.column_gap),
        "transform" => format_css_transform(s),
        "transform-origin" if s.svg_inner && !s.transform_origin_set => "0px 0px".to_string(),
        "transform-origin" => format!("{} {}", format_css_len(&s.transform_origin.0), format_css_len(&s.transform_origin.1)),
        "transform-box" => match s.transform_box {
            1 => "content-box",
            3 => "fill-box",
            4 => "stroke-box",
            // SVG elements other than <svg> start at view-box.
            0 if s.svg_inner => "view-box",
            5 => "view-box",
            _ => "border-box",
        }
        .to_string(),
        "translate" => format_individual_transform(&s.indiv_translate),
        "rotate" => format_individual_transform(&s.indiv_rotate),
        "scale" => format_individual_transform(&s.indiv_scale),
        _ => {
            return nirvana_style::web_animations::timing_css(s, prop)
                .or_else(|| nirvana_style::scroll_timeline::computed_css(s, prop));
        }
    };
    Some(val)
}

/// `border-{side}-style` and `border-{side}-color` from the per-side arrays
/// (top, right, bottom, left). An unset color is `currentcolor`, which computes to `color`.
fn border_side_value(s: &nirvana_style::values::ComputedValues, prop: &str) -> Option<String> {
    let rest = prop.strip_prefix("border-")?;
    let (side, what) = rest.split_once('-')?;
    let i = match side {
        "top" => 0,
        "right" => 1,
        "bottom" => 2,
        "left" => 3,
        _ => return None,
    };
    match what {
        "style" => Some(border_style_css(s.border_styles[i]).to_string()),
        "color" => Some(format_css_rgba(s.border_colors[i].unwrap_or(s.color))),
        _ => None,
    }
}

fn border_style_css(st: nirvana_style::values::BorderStyle) -> &'static str {
    use nirvana_style::values::BorderStyle;
    match st {
        BorderStyle::None => "none",
        BorderStyle::Hidden => "hidden",
        BorderStyle::Solid => "solid",
        BorderStyle::Dashed => "dashed",
        BorderStyle::Dotted => "dotted",
        BorderStyle::Double => "double",
        BorderStyle::Groove => "groove",
        BorderStyle::Ridge => "ridge",
        BorderStyle::Inset => "inset",
        BorderStyle::Outset => "outset",
    }
}

/// The computed `transform` as browsers serialise it: `none`, `matrix(a, b, c, d, e, f)`
/// or `matrix3d(...)`. Percentages need the box size, which the style alone lacks, so
/// they count as 0 here.
fn format_css_transform(s: &nirvana_style::values::ComputedValues) -> String {
    use nirvana_style::effects as fx;
    let ops: Vec<fx::TransformOp> = if !s.transform_ops.is_empty() {
        s.transform_ops.clone()
    } else if !s.transform.is_identity() {
        let t = s.transform;
        vec![
            fx::TransformOp::Translate(nirvana_style::values::Length::Px(t.tx), nirvana_style::values::Length::Px(t.ty), 0.0),
            fx::TransformOp::Scale(t.scale_x, t.scale_y, 1.0),
        ]
    } else {
        return "none".to_string();
    };
    let m = fx::compose(&ops, 0.0, 0.0);
    let n = |v: f32| {
        let r = (v * 1e6).round() / 1e6;
        if r == 0.0 { "0".to_string() } else { format!("{r}") }
    };
    let is_2d = m[2].abs() < 1e-7
        && m[6].abs() < 1e-7
        && m[8].abs() < 1e-7
        && m[9].abs() < 1e-7
        && (m[10] - 1.0).abs() < 1e-7
        && m[11].abs() < 1e-7
        && m[12].abs() < 1e-7
        && m[13].abs() < 1e-7
        && m[14].abs() < 1e-7
        && (m[15] - 1.0).abs() < 1e-7;
    if is_2d {
        format!("matrix({}, {}, {}, {}, {}, {})", n(m[0]), n(m[4]), n(m[1]), n(m[5]), n(m[3]), n(m[7]))
    } else {
        // Column-major, as CSS lists matrix3d.
        let mut parts = Vec::with_capacity(16);
        for col in 0..4 {
            for row in 0..4 {
                parts.push(n(m[row * 4 + col]));
            }
        }
        format!("matrix3d({})", parts.join(", "))
    }
}

/// Serialises a `translate`, `rotate` or `scale` value (`none` when unset).
fn format_individual_transform(ops: &[nirvana_style::effects::TransformOp]) -> String {
    use nirvana_style::effects::TransformOp;
    let n = |v: f32| {
        let r = (v * 1e4).round() / 1e4;
        format!("{r}")
    };
    match ops.first() {
        Some(TransformOp::Translate(x, y, z)) => {
            let mut out = format_css_len(x);
            let y_zero = matches!(y, nirvana_style::values::Length::Px(v) if *v == 0.0);
            if !y_zero || *z != 0.0 {
                out.push(' ');
                out.push_str(&format_css_len(y));
            }
            if *z != 0.0 {
                out.push_str(&format!(" {}px", n(*z)));
            }
            out
        }
        Some(TransformOp::Rotate(x, y, z, a)) => {
            let deg = n(a.to_degrees());
            if *x == 0.0 && *y == 0.0 {
                format!("{deg}deg")
            } else if *y == 0.0 && *z == 0.0 {
                format!("x {deg}deg")
            } else if *x == 0.0 && *z == 0.0 {
                format!("y {deg}deg")
            } else {
                format!("{} {} {} {deg}deg", n(*x), n(*y), n(*z))
            }
        }
        Some(TransformOp::Scale(x, y, z)) => {
            if *z != 1.0 {
                format!("{} {} {}", n(*x), n(*y), n(*z))
            } else if x == y {
                n(*x)
            } else {
                format!("{} {}", n(*x), n(*y))
            }
        }
        _ => "none".to_string(),
    }
}

impl Drop for NirvanaEngine {
    fn drop(&mut self) {
        // The tab is gone: its page's MediaSource stores go with it.
        self.close_page_media_sources();
    }
}

/// `s` as a JavaScript string literal.
fn js_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod meta_refresh_tests {
    use super::extract_meta_refresh_url;

    #[test]
    fn a_multibyte_character_across_the_8k_cut_is_not_a_panic() {
        // '—' is three bytes; put it across byte 8192, as any long page in Hindi or with
        // typographic punctuation can.
        let mut html = String::from("<meta http-equiv=refresh content=\"0; url=/next\">");
        while html.len() < 8191 {
            html.push('a');
        }
        html.push('—');
        html.push_str(&"नमस्ते ".repeat(100));
        assert!(!html.is_char_boundary(8192));
        assert_eq!(extract_meta_refresh_url(&html).as_deref(), Some("/next"));
    }
}
