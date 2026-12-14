//! Integration tests for Phase 4/10 Part A:
//! - F-01 / F-02: MutationObserver & React 18 / Next.js SSR Hydration Boundaries
//! - F-02: `<img>` Load/Error/Decode Lifecycle & `<script>` Execution Ordering
//! - F-03 / F-08: HTML5 Session History & W3C Navigation API
//! - F-09: IntersectionObserver Level 2 & ResizeObserver (with loop detection)

use std::collections::{BTreeMap, HashMap};

use nirvana_js::web_observers_nav::{
    CallbackId, DecodePromiseState, DomNodeId, DomNodeRecord, DomRect, DomTreeSnapshot,
    ElementBoxMetrics, HydrationBoundaryState, HydrationBoundaryTracker, HydrationMarkerKind,
    HydrationMismatchKind, ImageCrossOrigin, ImageDecodeError, ImageDecodingMode,
    ImageFetchPriority, ImageLifecycleEvent, ImageLoadLifecycleManager, ImageLoadingMode,
    ImageReadyState, InterceptOptions, IntersectionLayoutSnapshot, IntersectionObserverEngine,
    IntersectionObserverError, IntersectionObserverInit, MutationObserverError,
    MutationObserverInit, MutationObserverRegistry, MutationRecordType, NavigateOptions,
    NavigationError, NavigationHistoryBehavior, NavigationOptions, NavigationPromiseState,
    NavigationReloadOptions, NavigationType, ResizeObserverBoxOptions, ResizeObserverEngine,
    ResizeObserverLoopError, ResizeObserverSize, RootMargin, ScriptExecutionMode, ScriptKind,
    ScriptLifecycleEvent, ScriptLoadCoordinator, ScriptRegistration, ScrollRestoration,
    SessionHistoryAndNavApi, SessionNavigationEvent, StructuredValue, WebObserversAndNavHost,
    parse_hydration_comment, parse_srcset, select_best_image_source,
};

#[test]
fn mutation_observer_options_validation_and_defaults() {
    let mut reg = MutationObserverRegistry::new();
    let obs = reg.create_observer(CallbackId::new(1));
    let target = DomNodeId::new(10);

    // Empty options -> TypeError.
    let err = reg
        .observe(obs, target, MutationObserverInit::default())
        .unwrap_err();
    assert!(matches!(err, MutationObserverError::InvalidOptions(_)));

    // attributeOldValue: true with attributes: false -> TypeError.
    let bad_attr = MutationObserverInit {
        child_list: true,
        attributes: Some(false),
        attribute_old_value: Some(true),
        ..MutationObserverInit::default()
    };
    assert!(matches!(
        reg.observe(obs, target, bad_attr),
        Err(MutationObserverError::InvalidOptions(_))
    ));

    // attributeFilter with attributes omitted implicitly enables attributes.
    let implicit_attr = MutationObserverInit {
        attribute_filter: Some(vec!["class".to_string()]),
        ..MutationObserverInit::default()
    };
    let norm = implicit_attr.validate_and_normalize().unwrap();
    assert!(norm.attributes);
    assert!(norm.attribute_filter.unwrap().contains("class"));

    // characterDataOldValue with characterData omitted implicitly enables characterData.
    let implicit_cd = MutationObserverInit {
        character_data_old_value: Some(true),
        ..MutationObserverInit::default()
    };
    let norm_cd = implicit_cd.validate_and_normalize().unwrap();
    assert!(norm_cd.character_data);
    assert!(norm_cd.character_data_old_value);
}

#[test]
fn mutation_observer_child_list_attributes_character_data_coalesced_microtask() {
    let mut reg = MutationObserverRegistry::new();
    let obs = reg.create_observer(CallbackId::new(42));
    let root = DomNodeId::new(1);
    let div = DomNodeId::new(2);
    let text = DomNodeId::new(3);
    let span = DomNodeId::new(4);

    reg.observe(obs, root, MutationObserverInit::all_subtree())
        .unwrap();

    // Multiple mutations in one JS turn coalesce into a single microtask delivery.
    reg.queue_child_list_mutation(div, &[root], vec![span], vec![], Some(text), None);
    reg.queue_attribute_mutation(div, &[root], "data-state", None, Some("idle".to_string()));
    reg.queue_character_data_mutation(text, &[div, root], "before".to_string());

    assert!(reg.has_pending_microtask());
    let batches = reg.flush_microtask_delivery();
    assert!(!reg.has_pending_microtask());
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].callback_id, CallbackId::new(42));
    assert_eq!(batches[0].records.len(), 3);

    assert_eq!(batches[0].records[0].record_type, MutationRecordType::ChildList);
    assert_eq!(batches[0].records[0].added_nodes, vec![span]);
    assert_eq!(batches[0].records[0].previous_sibling, Some(text));

    assert_eq!(batches[0].records[1].record_type, MutationRecordType::Attributes);
    assert_eq!(batches[0].records[1].attribute_name.as_deref(), Some("data-state"));
    assert_eq!(batches[0].records[1].old_value.as_deref(), Some("idle"));

    assert_eq!(
        batches[0].records[2].record_type,
        MutationRecordType::CharacterData
    );
    assert_eq!(batches[0].records[2].old_value.as_deref(), Some("before"));
}

#[test]
fn mutation_observer_attribute_filter_and_old_value() {
    let mut reg = MutationObserverRegistry::new();
    let obs = reg.create_observer(CallbackId::new(7));
    let target = DomNodeId::new(20);

    reg.observe(
        obs,
        target,
        MutationObserverInit::attributes(false, true, Some(vec!["class".to_string(), "aria-expanded".to_string()])),
    )
    .unwrap();

    reg.queue_attribute_mutation(target, &[], "id", None, Some("old-id".to_string()));
    reg.queue_attribute_mutation(target, &[], "class", None, Some("btn".to_string()));
    // Namespaced attributes must NOT match attributeFilter per WHATWG DOM.
    reg.queue_attribute_mutation(
        target,
        &[],
        "class",
        Some("http://www.w3.org/2000/svg"),
        Some("svg-btn".to_string()),
    );
    reg.queue_attribute_mutation(
        target,
        &[],
        "aria-expanded",
        None,
        Some("false".to_string()),
    );

    let batches = reg.flush_microtask_delivery();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].records.len(), 2);
    assert_eq!(batches[0].records[0].attribute_name.as_deref(), Some("class"));
    assert_eq!(batches[0].records[0].old_value.as_deref(), Some("btn"));
    assert_eq!(
        batches[0].records[1].attribute_name.as_deref(),
        Some("aria-expanded")
    );
}

#[test]
fn mutation_observer_take_records_and_disconnect() {
    let mut reg = MutationObserverRegistry::new();
    let obs = reg.create_observer(CallbackId::new(9));
    let target = DomNodeId::new(30);

    reg.observe(obs, target, MutationObserverInit::child_list(false))
        .unwrap();

    reg.queue_child_list_mutation(target, &[], vec![DomNodeId::new(31)], vec![], None, None);
    let taken = reg.take_records(obs);
    assert_eq!(taken.len(), 1);
    assert!(reg.take_records(obs).is_empty());

    // Subsequent microtask flush delivers nothing because queue was drained by takeRecords().
    assert!(reg.flush_microtask_delivery().is_empty());

    // Queue another mutation then disconnect() -> drops pending records and stops observing.
    reg.queue_child_list_mutation(target, &[], vec![DomNodeId::new(32)], vec![], None, None);
    reg.disconnect(obs);
    assert!(reg.flush_microtask_delivery().is_empty());

    reg.queue_child_list_mutation(target, &[], vec![DomNodeId::new(33)], vec![], None, None);
    assert!(reg.flush_microtask_delivery().is_empty());
}

#[test]
fn mutation_observer_transient_detached_subtree_observers() {
    let mut reg = MutationObserverRegistry::new();
    let obs = reg.create_observer(CallbackId::new(11));
    let root = DomNodeId::new(1);
    let container = DomNodeId::new(2);
    let detached_child = DomNodeId::new(3);

    reg.observe(obs, root, MutationObserverInit::all_subtree())
        .unwrap();

    // Removing `detached_child` from `container` attaches a transient observer on `detached_child`.
    reg.queue_child_list_mutation(container, &[root], vec![], vec![detached_child], None, None);
    assert_eq!(reg.stats().transient_registrations, 1);

    // Mutating `detached_child` while detached (no ancestors) in the SAME microtask turn still fires!
    reg.queue_attribute_mutation(detached_child, &[], "data-detached", None, None);

    let batches = reg.flush_microtask_delivery();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].records.len(), 2);
    assert_eq!(batches[0].records[1].target, detached_child);
    assert_eq!(
        batches[0].records[1].attribute_name.as_deref(),
        Some("data-detached")
    );

    // After microtask flush, transient registrations are purged per WHATWG DOM.
    assert_eq!(reg.stats().transient_registrations, 0);

    // A later mutation on the still-detached node is no longer observed.
    reg.queue_attribute_mutation(detached_child, &[], "data-later", None, None);
    assert!(reg.flush_microtask_delivery().is_empty());
}

#[test]
fn react18_hydration_suspense_streaming_rc_swap_and_mismatch_detection() {
    let mut tree = DomTreeSnapshot::with_document_root(DomNodeId::new(1));
    let app = DomNodeId::new(2);
    let start_comment = DomNodeId::new(3);
    let tmpl = DomNodeId::new(4);
    let fallback_spinner = DomNodeId::new(5);
    let end_comment = DomNodeId::new(6);
    let text_sep = DomNodeId::new(7);
    let hidden_segment = DomNodeId::new(8);
    let streamed_article = DomNodeId::new(9);

    tree.insert_node(DomNodeRecord::element(app, "div"));
    tree.insert_node(DomNodeRecord::comment(start_comment, "$?"));
    let mut tmpl_rec = DomNodeRecord::element(tmpl, "template");
    tmpl_rec.attributes.insert("id".to_string(), "B:0".to_string());
    tree.insert_node(tmpl_rec);
    tree.insert_node(DomNodeRecord::element(fallback_spinner, "span"));
    tree.insert_node(DomNodeRecord::comment(end_comment, "/$"));
    tree.insert_node(DomNodeRecord::comment(text_sep, " "));
    let mut seg_rec = DomNodeRecord::element(hidden_segment, "div");
    seg_rec.attributes.insert("id".to_string(), "S:0".to_string());
    seg_rec.attributes.insert("hidden".to_string(), String::new());
    tree.insert_node(seg_rec);
    tree.insert_node(DomNodeRecord::element(streamed_article, "article"));

    tree.append_child(DomNodeId::new(1), app);
    tree.append_child(app, start_comment);
    tree.append_child(app, tmpl);
    tree.append_child(app, fallback_spinner);
    tree.append_child(app, end_comment);
    tree.append_child(app, text_sep);
    tree.append_child(DomNodeId::new(1), hidden_segment);
    tree.append_child(hidden_segment, streamed_article);

    assert_eq!(
        parse_hydration_comment("$?"),
        Some(HydrationMarkerKind::SuspensePending)
    );
    assert_eq!(
        parse_hydration_comment(" "),
        Some(HydrationMarkerKind::TextSeparator)
    );

    let mut tracker = HydrationBoundaryTracker::new();
    assert_eq!(tracker.scan_tree(&tree), 1);
    assert!(tracker.text_separator_nodes().contains(&text_sep));
    assert_eq!(
        tracker.get_boundary("B:0").unwrap().state,
        HydrationBoundaryState::PendingFallback
    );

    let mut mutations = MutationObserverRegistry::new();
    let obs = mutations.create_observer(CallbackId::new(100));
    mutations
        .observe(obs, app, MutationObserverInit::all_subtree())
        .unwrap();

    // Perform streaming `$RC("B:0", "S:0")` swap.
    let inserted = tracker
        .resolve_suspense_boundary("B:0", hidden_segment, &mut tree, &mut mutations)
        .unwrap();
    assert_eq!(inserted, vec![streamed_article]);
    assert_eq!(
        tracker.get_boundary("B:0").unwrap().state,
        HydrationBoundaryState::Hydrated
    );
    assert_eq!(
        tree.get(start_comment).unwrap().character_data.as_deref(),
        Some("$")
    );

    let batches = mutations.flush_microtask_delivery();
    assert_eq!(batches.len(), 1);
    // 2 removals (tmpl + spinner) + 1 insertion (article) + 1 characterData ("$?" -> "$").
    assert_eq!(batches[0].records.len(), 4);

    // Validate hydration mismatch detection with & without suppressHydrationWarning.
    let mut expected_attrs = BTreeMap::new();
    expected_attrs.insert("data-ts".to_string(), "2026".to_string());
    let suppressed_reports = tracker.validate_hydration_node(
        &tree,
        streamed_article,
        Some("article"),
        None,
        &expected_attrs,
        true,
    );
    assert_eq!(suppressed_reports.len(), 1);
    assert!(suppressed_reports[0].suppressed);

    let tag_mismatch = tracker.validate_hydration_node(
        &tree,
        streamed_article,
        Some("section"),
        None,
        &BTreeMap::new(),
        true,
    );
    assert_eq!(tag_mismatch.len(), 1);
    assert!(!tag_mismatch[0].suppressed);
    assert!(matches!(
        tag_mismatch[0].kind,
        HydrationMismatchKind::TagNameMismatch { .. }
    ));
}

#[test]
fn image_lifecycle_load_error_complete_natural_dimensions() {
    let mut mgr = ImageLoadLifecycleManager::new();
    let img_id = mgr.register_image(DomNodeId::new(50));
    mgr.add_onload_callback(img_id, CallbackId::new(1));
    mgr.add_onerror_callback(img_id, CallbackId::new(2));

    // Empty src -> complete == true, naturalWidth == 0.
    let initial = mgr.get(img_id).unwrap();
    assert!(initial.complete);
    assert_eq!(initial.natural_width, 0);

    // Setting src transitions complete -> false and queues fetch.
    mgr.set_src(img_id, "https://cdn.example.com/hero.webp");
    assert!(!mgr.get(img_id).unwrap().complete);
    assert!(mgr.has_load_blocking_images());

    let fetches = mgr.drain_fetch_requests();
    assert_eq!(fetches.len(), 1);
    assert_eq!(fetches[0].url, "https://cdn.example.com/hero.webp");

    // Completing fetch fires load event and sets naturalWidth/naturalHeight.
    assert!(mgr.notify_fetch_complete(
        img_id,
        fetches[0].generation,
        1920,
        1080,
        240_000,
        Some("image/webp".to_string()),
    ));
    let loaded = mgr.get(img_id).unwrap();
    assert!(loaded.complete);
    assert_eq!(loaded.ready_state, ImageReadyState::CompletelyAvailable);
    assert_eq!(loaded.natural_width, 1920);
    assert_eq!(loaded.natural_height, 1080);
    assert!(!mgr.has_load_blocking_images());

    let events = mgr.drain_events();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        ImageLifecycleEvent::Load {
            natural_width: 1920,
            natural_height: 1080,
            callbacks,
            ..
        } if callbacks == &[CallbackId::new(1)]
    ));

    // Switching to broken URL emits error event and resets natural dimensions to 0.
    mgr.set_src(img_id, "https://cdn.example.com/missing.png");
    let fetches2 = mgr.drain_fetch_requests();
    assert!(mgr.notify_fetch_error(img_id, fetches2[0].generation, "HTTP 404"));
    let broken = mgr.get(img_id).unwrap();
    assert!(broken.complete);
    assert_eq!(broken.ready_state, ImageReadyState::Broken);
    assert_eq!(broken.natural_width, 0);
    assert_eq!(broken.natural_height, 0);

    let err_events = mgr.drain_events();
    assert!(matches!(
        &err_events[0],
        ImageLifecycleEvent::Error { callbacks, .. } if callbacks == &[CallbackId::new(2)]
    ));
}

#[test]
fn image_decode_promise_resolution_rejection_and_stale_generation() {
    let mut mgr = ImageLoadLifecycleManager::new();
    let img = mgr.register_image(DomNodeId::new(60));
    mgr.configure_attributes(
        img,
        ImageDecodingMode::Async,
        ImageCrossOrigin::Anonymous,
        ImageFetchPriority::High,
    );

    // decode() on empty src rejects immediately.
    let empty_p = mgr.decode(img);
    assert_eq!(
        mgr.decode_promise_state(empty_p),
        Some(&DecodePromiseState::Rejected(ImageDecodeError::EmptySource))
    );

    // Start fetch #1 and call decode() -> Pending.
    mgr.set_src(img, "https://example.com/a.jpg");
    let req1 = mgr.drain_fetch_requests().pop().unwrap();
    let p1 = mgr.decode(img);
    assert_eq!(mgr.decode_promise_state(p1), Some(&DecodePromiseState::Pending));

    // Change src mid-flight -> p1 rejects with SourceChanged, stale req1 completion is ignored.
    mgr.set_src(img, "https://example.com/b.jpg");
    let req2 = mgr.drain_fetch_requests().pop().unwrap();
    assert_eq!(
        mgr.decode_promise_state(p1),
        Some(&DecodePromiseState::Rejected(ImageDecodeError::SourceChanged))
    );
    assert!(!mgr.notify_fetch_complete(img, req1.generation, 100, 100, 4000, None));

    // Call decode() on fetch #2 and complete it -> resolves.
    let p2 = mgr.decode(img);
    assert!(mgr.notify_fetch_complete(img, req2.generation, 640, 480, 32_000, None));
    assert_eq!(mgr.decode_promise_state(p2), Some(&DecodePromiseState::Resolved));

    // Subsequent decode() on already-loaded image resolves immediately.
    let p3 = mgr.decode(img);
    assert_eq!(mgr.decode_promise_state(p3), Some(&DecodePromiseState::Resolved));
}

#[test]
fn image_srcset_candidate_selection_and_lazy_viewport_deferral() {
    let candidates = parse_srcset("small.jpg 400w, medium.jpg 800w, large.jpg 1600w");
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[1].width_descriptor, Some(800));

    let chosen_2x = select_best_image_source(
        "fallback.jpg",
        "small.jpg 400w, medium.jpg 800w, large.jpg 1600w",
        800.0,
        2.0,
    );
    assert_eq!(chosen_2x, "large.jpg");

    // Lazy image does NOT dispatch fetch until it enters the viewport.
    let mut mgr = ImageLoadLifecycleManager::with_viewport(800.0, 2.0);
    let img = mgr.register_image(DomNodeId::new(70));
    mgr.set_loading_mode(img, ImageLoadingMode::Lazy);
    mgr.set_srcset_and_sizes(img, "a.jpg 1x, b.jpg 2x", "100vw");
    assert_eq!(mgr.get(img).unwrap().current_src, "b.jpg");
    assert!(mgr.drain_fetch_requests().is_empty());
    assert!(!mgr.has_load_blocking_images());

    // Entering viewport triggers the deferred fetch.
    mgr.set_viewport_visibility(img, true);
    let reqs = mgr.drain_fetch_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "b.jpg");
}

#[test]
fn script_coordinator_blocking_async_defer_module_and_nomodule_ordering() {
    let mut coord = ScriptLoadCoordinator::new();

    // 1. nomodule classic script is skipped.
    let nomod = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(100),
        kind: ScriptKind::Classic,
        src: Some("legacy.js".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: true,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });
    assert_eq!(coord.get(nomod).unwrap().mode, ScriptExecutionMode::Skipped);

    // 2. Parser-inserted defer script and module script.
    let defer1 = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(101),
        kind: ScriptKind::Classic,
        src: Some("defer1.js".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: true,
        is_nomodule: false,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });
    let mod1 = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(102),
        kind: ScriptKind::Module,
        src: Some("app.mjs".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });

    // 3. Async script and parser-blocking script.
    let async1 = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(103),
        kind: ScriptKind::Classic,
        src: Some("analytics.js".to_string()),
        inline_source: None,
        is_async: true,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });
    let blocking = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(104),
        kind: ScriptKind::Classic,
        src: Some("blocking.js".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });
    coord.add_onload_callback(blocking, CallbackId::new(501));

    assert!(coord.is_parser_blocked());

    // Fetch module & defer1 early — neither runs before DOM parsing completes.
    coord.notify_script_fetched(mod1, "export const x = 1;");
    coord.notify_script_fetched(defer1, "window.d1 = 1;");
    assert!(coord.next_ready_scripts().is_empty());

    // Fetch blocking script -> runs first and unblocks parser.
    coord.notify_script_fetched(blocking, "window.b = 1;");
    let ready1 = coord.next_ready_scripts();
    assert_eq!(ready1.len(), 1);
    assert_eq!(ready1[0].script_id, blocking);
    coord.mark_script_executed(blocking);
    assert!(!coord.is_parser_blocked());

    // Async script runs immediately upon fetch even before DOM parsing finishes.
    coord.notify_script_fetched(async1, "track();");
    let ready2 = coord.next_ready_scripts();
    assert_eq!(ready2.len(), 1);
    assert_eq!(ready2[0].script_id, async1);
    coord.mark_script_executed(async1);

    // Finish DOM parsing -> defer1 and mod1 execute in strict document order before DCL.
    assert!(!coord.can_fire_dom_content_loaded());
    coord.notify_dom_parsing_complete();
    let ready3 = coord.next_ready_scripts();
    assert_eq!(ready3.len(), 2);
    assert_eq!(ready3[0].script_id, defer1);
    assert_eq!(ready3[1].script_id, mod1);
    coord.mark_script_executed(defer1);
    coord.mark_script_executed(mod1);

    assert!(coord.can_fire_dom_content_loaded());
    assert_eq!(coord.executed_order(), &[blocking, async1, defer1, mod1]);

    let events = coord.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        ScriptLifecycleEvent::Load { script_id, callbacks, .. }
            if *script_id == blocking && callbacks == &[CallbackId::new(501)]
    )));
}

#[test]
fn script_coordinator_ordered_dynamic_and_module_dependency_graph() {
    let mut coord = ScriptLoadCoordinator::new();

    // Two dynamic scripts with async = false must execute in insertion order even if #2 fetches first.
    let dyn1 = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(110),
        kind: ScriptKind::Classic,
        src: Some("chunk-1.js".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: false,
        integrity: None,
        nonce: None,
    });
    let dyn2 = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(111),
        kind: ScriptKind::Classic,
        src: Some("chunk-2.js".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: false,
        integrity: None,
        nonce: None,
    });

    coord.notify_script_fetched(dyn2, "run2();");
    assert!(coord.next_ready_scripts().is_empty());

    coord.notify_script_fetched(dyn1, "run1();");
    let ready = coord.next_ready_scripts();
    assert_eq!(ready.len(), 2);
    assert_eq!(ready[0].script_id, dyn1);
    assert_eq!(ready[1].script_id, dyn2);

    // Async ES module waits for its dependency graph before executing.
    let entry_mod = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(112),
        kind: ScriptKind::Module,
        src: Some("entry.mjs".to_string()),
        inline_source: None,
        is_async: true,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: true,
        integrity: None,
        nonce: None,
    });
    let dep_mod = coord.register_script(ScriptRegistration {
        node_id: DomNodeId::new(113),
        kind: ScriptKind::Module,
        src: Some("dep.mjs".to_string()),
        inline_source: None,
        is_async: false,
        is_defer: false,
        is_nomodule: false,
        parser_inserted: false,
        integrity: None,
        nonce: None,
    });
    coord.add_module_dependency(entry_mod, dep_mod);
    coord.notify_script_fetched(entry_mod, "import './dep.mjs';");
    assert!(coord.next_ready_scripts().is_empty());

    coord.notify_module_dependency_ready(dep_mod);
    let ready_mod = coord.next_ready_scripts();
    assert_eq!(ready_mod.len(), 1);
    assert_eq!(ready_mod[0].script_id, entry_mod);
}

#[test]
fn history_push_replace_state_same_origin_enforcement_and_popstate() {
    let mut nav = SessionHistoryAndNavApi::new("https://app.example.com/dashboard").unwrap();
    assert_eq!(nav.length(), 1);
    assert_eq!(nav.state(), StructuredValue::Null);

    // Cross-origin pushState MUST fail with SecurityError.
    let sec_err = nav
        .push_state(StructuredValue::Null, Some("https://evil.example.org/phish"))
        .unwrap_err();
    assert!(matches!(sec_err, NavigationError::SecurityError(_)));

    // Same-origin relative pushState succeeds.
    let s1 = StructuredValue::object([("page", StructuredValue::String("settings".to_string()))]);
    let entry1 = nav.push_state(s1.clone(), Some("/settings?tab=profile")).unwrap();
    let key1 = entry1.key.clone();
    let id1 = entry1.id.clone();
    assert_eq!(nav.length(), 2);
    assert_eq!(nav.current_url(), "https://app.example.com/settings?tab=profile");

    // replaceState preserves `key` while issuing a fresh `id`.
    let s2 = StructuredValue::object([("page", StructuredValue::String("security".to_string()))]);
    let entry1_replaced = nav.replace_state(s2.clone(), Some("/settings?tab=security")).unwrap();
    assert_eq!(entry1_replaced.key, key1);
    assert_ne!(entry1_replaced.id, id1);
    assert_eq!(nav.state(), s2);

    // history.back() emits PopState with the initial entry's state.
    let _ = nav.drain_events();
    let back_entry = nav.back().unwrap().unwrap();
    assert_eq!(back_entry.url, "https://app.example.com/dashboard");
    let events = nav.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        SessionNavigationEvent::PopState {
            from_index: 1,
            to_index: 0,
            ..
        }
    )));
}

#[test]
fn history_go_back_forward_hashchange_and_scroll_restoration() {
    let mut nav = SessionHistoryAndNavApi::new("https://docs.example.com/guide").unwrap();
    assert_eq!(nav.scroll_restoration(), ScrollRestoration::Auto);
    nav.set_scroll_restoration(ScrollRestoration::Manual);
    assert_eq!(nav.scroll_restoration(), ScrollRestoration::Manual);

    nav.push_state(StructuredValue::Number(1.0), Some("#section-1"))
        .unwrap();
    nav.push_state(StructuredValue::Number(2.0), Some("#section-2"))
        .unwrap();
    let _ = nav.drain_events();

    // Navigating back between #section-2 and #section-1 emits both PopState and HashChange.
    nav.go(-1).unwrap();
    let events = nav.drain_events();
    assert!(events.iter().any(|e| matches!(e, SessionNavigationEvent::PopState { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        SessionNavigationEvent::HashChange { old_url, new_url }
            if old_url.ends_with("#section-2") && new_url.ends_with("#section-1")
    )));

    // Out-of-bounds go() is a no-op returning Ok(None).
    assert!(nav.go(-99).unwrap().is_none());
    assert!(nav.go(99).unwrap().is_none());
}

#[test]
fn navigation_api_navigate_intercept_spa_transition_and_entries() {
    let mut nav = SessionHistoryAndNavApi::new("https://spa.example.com/").unwrap();
    assert!(!nav.can_go_back());
    assert!(!nav.can_go_forward());

    let mut ev = nav
        .begin_navigate(
            "/products/42",
            NavigateOptions {
                state: StructuredValue::object([("sku", StructuredValue::String("SKU-42".to_string()))]),
                info: StructuredValue::String("card-click".to_string()),
                history: NavigationHistoryBehavior::Push,
            },
        )
        .unwrap();
    assert!(ev.can_intercept);
    assert_eq!(ev.navigation_type, NavigationType::Push);

    // SPA listener intercepts the navigation with an async handler.
    ev.intercept(InterceptOptions {
        handler_id: Some(CallbackId::new(77)),
        ..InterceptOptions::default()
    })
    .unwrap();
    let res = nav.commit_navigate_event(ev);
    assert!(matches!(res.committed, NavigationPromiseState::Fulfilled(_)));
    assert_eq!(res.finished, NavigationPromiseState::Pending);
    assert!(nav.transition().is_some());
    assert!(nav.can_go_back());
    assert_eq!(nav.entries().len(), 2);
    assert_eq!(nav.current_entry().url, "https://spa.example.com/products/42");
    assert_eq!(
        nav.current_entry().get_state().get_field("sku").and_then(StructuredValue::as_str),
        Some("SKU-42")
    );

    // Completing the async intercept handler resolves `finished` and emits NavigateSuccess.
    let done = nav.complete_intercept_transition(res.transition_id, Ok(())).unwrap();
    assert!(matches!(done.finished, NavigationPromiseState::Fulfilled(_)));
    assert!(nav.transition().is_none());
    let events = nav.drain_events();
    assert!(events
        .iter()
        .any(|e| matches!(e, SessionNavigationEvent::NavigateSuccess { .. })));
}

#[test]
fn navigation_api_reload_traverse_to_can_go_back_forward_and_abort() {
    let mut nav = SessionHistoryAndNavApi::new("https://spa.example.com/home").unwrap();
    let home_key = nav.current_entry().key.clone();

    let mut ev1 = nav
        .begin_navigate("/about", NavigateOptions::default())
        .unwrap();
    ev1.intercept(InterceptOptions::default()).unwrap();
    nav.commit_navigate_event(ev1);

    let mut ev2 = nav
        .begin_navigate("/pricing", NavigateOptions::default())
        .unwrap();
    ev2.intercept(InterceptOptions::default()).unwrap();
    nav.commit_navigate_event(ev2);

    assert_eq!(nav.entries().len(), 3);
    assert!(nav.can_go_back());
    assert!(!nav.can_go_forward());

    // Traverse directly back to `/home` by its stable NavigationKey.
    let mut trav = nav
        .begin_traverse_to(&home_key, NavigationOptions::default())
        .unwrap();
    assert_eq!(trav.navigation_type, NavigationType::Traverse);
    trav.intercept(InterceptOptions::default()).unwrap();
    nav.commit_navigate_event(trav);
    assert_eq!(nav.current_entry().url, "https://spa.example.com/home");
    assert!(!nav.can_go_back());
    assert!(nav.can_go_forward());

    // Reload with updated state.
    let mut rel = nav
        .begin_reload(NavigationReloadOptions {
            state: Some(StructuredValue::Bool(true)),
            info: StructuredValue::Null,
        })
        .unwrap();
    assert_eq!(rel.navigation_type, NavigationType::Reload);
    rel.intercept(InterceptOptions::default()).unwrap();
    nav.commit_navigate_event(rel);
    assert_eq!(nav.current_entry().get_state(), StructuredValue::Bool(true));

    // preventDefault() aborts a navigation cleanly.
    let mut canceled = nav.begin_forward(NavigationOptions::default()).unwrap();
    canceled.prevent_default();
    let res = nav.commit_navigate_event(canceled);
    assert!(matches!(
        res.committed,
        NavigationPromiseState::Rejected(NavigationError::AbortError(_))
    ));
}

#[test]
fn intersection_observer_root_margin_parser_and_thresholds() {
    let m1 = RootMargin::parse("20px").unwrap();
    assert_eq!(m1.to_css_string(), "20px 20px 20px 20px");

    let m2 = RootMargin::parse("10px 25%").unwrap();
    assert_eq!(m2.to_css_string(), "10px 25% 10px 25%");

    let m3 = RootMargin::parse("-10px 5px 20%").unwrap();
    assert_eq!(m3.to_css_string(), "-10px 5px 20% 5px");

    let m4 = RootMargin::parse("1px 2px 3px 4px").unwrap();
    assert_eq!(m4.to_css_string(), "1px 2px 3px 4px");

    // Rejects invalid unit or 5 values.
    assert!(matches!(
        RootMargin::parse("10em"),
        Err(IntersectionObserverError::InvalidMargin(_))
    ));
    assert!(matches!(
        RootMargin::parse("1px 2px 3px 4px 5px"),
        Err(IntersectionObserverError::InvalidMargin(_))
    ));

    // Unsorted thresholds are sorted; out-of-range thresholds fail with RangeError.
    let mut engine = IntersectionObserverEngine::new();
    assert!(matches!(
        engine.create_observer(
            CallbackId::new(1),
            IntersectionObserverInit {
                thresholds: vec![1.5],
                ..IntersectionObserverInit::default()
            }
        ),
        Err(IntersectionObserverError::InvalidThreshold(_))
    ));

    let obs = engine
        .create_observer(
            CallbackId::new(1),
            IntersectionObserverInit {
                root_margin: "100px 0px".to_string(),
                thresholds: vec![1.0, 0.25, 0.0, 0.5],
                ..IntersectionObserverInit::default()
            },
        )
        .unwrap();
    assert_eq!(engine.thresholds(obs), Some(&[0.0, 0.25, 0.5, 1.0][..]));
    assert_eq!(
        engine.root_margin_css(obs).as_deref(),
        Some("100px 0px 100px 0px")
    );
}

#[test]
fn intersection_observer_multi_target_batch_clipping_and_take_records() {
    let mut engine = IntersectionObserverEngine::new();
    let obs = engine
        .create_observer(
            CallbackId::new(20),
            IntersectionObserverInit {
                root: None,
                root_margin: "0px".to_string(),
                thresholds: vec![0.0, 0.5, 1.0],
                ..IntersectionObserverInit::default()
            },
        )
        .unwrap();

    let t_full = DomNodeId::new(201);
    let t_half = DomNodeId::new(202);
    let t_out = DomNodeId::new(203);
    engine.observe(obs, t_full).unwrap();
    engine.observe(obs, t_half).unwrap();
    engine.observe(obs, t_out).unwrap();

    let mut layout = IntersectionLayoutSnapshot {
        viewport_rect: DomRect::new(0.0, 0.0, 1000.0, 800.0),
        ..IntersectionLayoutSnapshot::default()
    };
    layout.node_rects.insert(t_full, DomRect::new(100.0, 100.0, 200.0, 200.0));
    // Half inside viewport (y: 700..900 vs viewport bottom 800 -> 100/200 = 0.5).
    layout.node_rects.insert(t_half, DomRect::new(100.0, 700.0, 200.0, 200.0));
    layout.node_rects.insert(t_out, DomRect::new(100.0, 1200.0, 200.0, 200.0));

    engine.update_observations(16.0, &layout);
    let batches = engine.deliver_notifications();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].entries.len(), 3);

    assert!(batches[0].entries[0].is_intersecting);
    assert!((batches[0].entries[0].intersection_ratio - 1.0).abs() < 1e-6);

    assert!(batches[0].entries[1].is_intersecting);
    assert!((batches[0].entries[1].intersection_ratio - 0.5).abs() < 1e-6);

    assert!(!batches[0].entries[2].is_intersecting);
    assert_eq!(batches[0].entries[2].intersection_ratio, 0.0);

    // No change on next frame -> no notifications delivered.
    engine.update_observations(32.0, &layout);
    assert!(engine.deliver_notifications().is_empty());

    // Scroll t_out into view and read via takeRecords().
    layout.node_rects.insert(t_out, DomRect::new(100.0, 300.0, 200.0, 200.0));
    engine.update_observations(48.0, &layout);
    let taken = engine.take_records(obs);
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].target, t_out);
    assert!(taken[0].is_intersecting);
    assert!(engine.deliver_notifications().is_empty());
}

#[test]
fn resize_observer_box_options_content_border_device_pixel() {
    let mut engine = ResizeObserverEngine::new();
    let obs_border = engine.create_observer(CallbackId::new(30));
    let obs_dpr = engine.create_observer(CallbackId::new(31));
    let box_node = DomNodeId::new(300);

    engine.observe(obs_border, box_node, ResizeObserverBoxOptions::BorderBox);
    engine.observe(obs_dpr, box_node, ResizeObserverBoxOptions::DevicePixelContentBox);

    let mut metrics = HashMap::new();
    metrics.insert(
        box_node,
        ElementBoxMetrics::from_boxes(DomRect::new(0.0, 0.0, 200.0, 100.0), 220.0, 120.0, 2.0, 3),
    );

    let cycle1 = engine.run_resize_observation_cycle(&mut metrics, |_, _| {});
    assert_eq!(cycle1.delivered_batches.len(), 2);
    assert!(cycle1.loop_error.is_none());
    assert_eq!(
        cycle1.delivered_batches[0].entries[0].border_box_size,
        vec![ResizeObserverSize::new(220.0, 120.0)]
    );
    assert_eq!(
        cycle1.delivered_batches[1].entries[0].device_pixel_content_box_size,
        vec![ResizeObserverSize::new(400.0, 200.0)]
    );

    // Change only border-box (e.g. padding change keeping content-box identical):
    // obs_border fires, obs_dpr does NOT fire.
    metrics.insert(
        box_node,
        ElementBoxMetrics::from_boxes(DomRect::new(0.0, 0.0, 200.0, 100.0), 240.0, 140.0, 2.0, 3),
    );
    let cycle2 = engine.run_resize_observation_cycle(&mut metrics, |_, _| {});
    assert_eq!(cycle2.delivered_batches.len(), 1);
    assert_eq!(cycle2.delivered_batches[0].observer_id, obs_border);
}

#[test]
fn resize_observer_depth_tracking_and_loop_error_detection() {
    let mut engine = ResizeObserverEngine::new();
    let obs = engine.create_observer(CallbackId::new(40));
    let shallow_parent = DomNodeId::new(400);
    let deep_child = DomNodeId::new(401);

    engine.observe(obs, shallow_parent, ResizeObserverBoxOptions::ContentBox);
    engine.observe(obs, deep_child, ResizeObserverBoxOptions::ContentBox);

    let mut metrics = HashMap::new();
    metrics.insert(
        shallow_parent,
        ElementBoxMetrics::from_boxes(DomRect::new(0.0, 0.0, 500.0, 500.0), 500.0, 500.0, 1.0, 2),
    );
    metrics.insert(
        deep_child,
        ElementBoxMetrics::from_boxes(DomRect::new(0.0, 0.0, 100.0, 100.0), 100.0, 100.0, 1.0, 5),
    );

    // First frame: callback resizes `deep_child` (depth 5 > shallowest delivered depth 2) -> valid!
    let mut resized_child_once = false;
    let valid_cycle = engine.run_resize_observation_cycle(&mut metrics, |_, map| {
        if !resized_child_once {
            resized_child_once = true;
            map.insert(
                deep_child,
                ElementBoxMetrics::from_boxes(
                    DomRect::new(0.0, 0.0, 150.0, 150.0),
                    150.0,
                    150.0,
                    1.0,
                    5,
                ),
            );
        }
    });
    assert_eq!(valid_cycle.iterations, 2);
    assert!(valid_cycle.loop_error.is_none());

    // Second frame: resize `deep_child`, and inside callback mutate `shallow_parent` (depth 2 <= 5)
    // -> MUST trigger W3C ResizeObserver loop error!
    metrics.insert(
        deep_child,
        ElementBoxMetrics::from_boxes(DomRect::new(0.0, 0.0, 180.0, 180.0), 180.0, 180.0, 1.0, 5),
    );
    let loop_cycle = engine.run_resize_observation_cycle(&mut metrics, |_, map| {
        map.insert(
            shallow_parent,
            ElementBoxMetrics::from_boxes(
                DomRect::new(0.0, 0.0, 520.0, 520.0),
                520.0,
                520.0,
                1.0,
                2,
            ),
        );
    });
    let err = loop_cycle.loop_error.expect("expected ResizeObserver loop error");
    assert_eq!(err.message, ResizeObserverLoopError::STANDARD_MESSAGE);
    assert_eq!(err.skipped_observations, 1);
    assert_eq!(err.depth_limit, 5);
}

#[test]
fn unified_host_animation_frame_lazy_image_trigger_and_load_gates() {
    let mut host = WebObserversAndNavHost::new("https://shop.example.com/", 1280.0, 2.0).unwrap();

    // Register a lazy <img> and observe it with IntersectionObserver.
    let img_node = DomNodeId::new(900);
    let img_id = host.images.register_image(img_node);
    host.images.set_loading_mode(img_id, ImageLoadingMode::Lazy);
    host.images.set_src(img_id, "https://shop.example.com/product.avif");
    assert!(host.images.drain_fetch_requests().is_empty());

    let io = host
        .intersection
        .create_observer(CallbackId::new(90), IntersectionObserverInit::default())
        .unwrap();
    host.intersection.observe(io, img_node).unwrap();

    let mut layout = IntersectionLayoutSnapshot {
        viewport_rect: DomRect::new(0.0, 0.0, 1280.0, 720.0),
        ..IntersectionLayoutSnapshot::default()
    };
    layout.node_rects.insert(img_node, DomRect::new(50.0, 400.0, 300.0, 200.0));
    let mut resize_metrics = HashMap::new();

    // Frame step detects intersection and automatically dispatches the lazy image fetch!
    let step = host.run_animation_frame_step(16.0, &mut resize_metrics, &layout, |_, _| {});
    assert_eq!(step.lazy_images_triggered, vec![img_id]);
    assert_eq!(host.images.drain_fetch_requests().len(), 1);

    // Document readiness gates coordinate scripts + eager images.
    assert!(!host.is_dom_content_loaded_ready());
    host.scripts.notify_dom_parsing_complete();
    assert!(host.is_dom_content_loaded_ready());
    assert!(host.is_window_load_ready());
}
