//! Integration tests for Phase 4/10 Part C:
//! - `F-20` Android IME Composition & Grapheme-Safe Devanagari/Emoji Deletion
//! - W3C Pointer Events Level 3 (Multi-touch, Stylus, Capture, Coalescing, Prediction, Click Synthesis)
//! - Live `NirvanaEngine` Wiring (`BfCacheStore`, `IdleCallbackScheduler`, `ImeController`, `PointerEventDispatcher`)

use nirvana_engine::ime_pointer::{
    grapheme_count, split_graphemes, spherical_to_tilt, tilt_to_spherical, Autocapitalize,
    BeforeInputRule, ClickKind, CompositionEventType, CompositionState, DomImeEvent, EnterKeyHint,
    ImeAction, ImeConfig, ImeController, InputEventType, InputMode, InputType, MouseEventType,
    PointerButton, PointerButtons, PointerCaptureError, PointerEventDispatcher, PointerEventType,
    PointerInput, PointerType, StylusGeometry, TouchAction, TouchActionDecision,
};
use nirvana_engine::NirvanaEngine;
use nirvana_gfx::retained_dl::{
    BfCacheEntry, BfCachePageSignals, BfCacheStoreOutcome, IdleTaskOptions, RectF,
    RetainedDisplayList,
};

#[test]
fn devanagari_hindi_conjuncts_and_matras_never_split_on_backspace() {
    // "नमस्ते" = न + म + स्ते (स + ् + त + े)
    let word = "नमस्ते";
    let clusters = split_graphemes(word);
    assert_eq!(clusters, vec!["न", "म", "स्ते"]);
    assert_eq!(grapheme_count(word), 3);

    // Conjunct "क्षि" = क + ् + ष + ि (single grapheme cluster)
    let conjunct = "क्षि";
    assert_eq!(split_graphemes(conjunct), vec!["क्षि"]);

    let mut ime = ImeController::new();
    ime.focus(ImeConfig::default(), "नमस्ते क्षि");
    assert_eq!(ime.text(), "नमस्ते क्षि");

    // Delete backward via delete_surrounding_text(1, 0): must remove the entire "क्षि" conjunct!
    assert!(ime.delete_surrounding_text(1, 0));
    assert_eq!(ime.text(), "नमस्ते ");

    // Delete space, then delete "स्ते" in one grapheme-safe step via code-points API.
    assert!(ime.delete_backward_grapheme());
    assert_eq!(ime.text(), "नमस्ते");
    assert!(ime.delete_surrounding_text_in_code_points(1, 0));
    assert_eq!(ime.text(), "नम");

    // Ensure no stray virama (U+094D) or matra remains.
    assert!(!ime.text().contains('\u{094D}'));
    assert!(!ime.text().contains('\u{0947}'));
}

#[test]
fn zwj_emoji_flags_and_skin_tone_modifiers_delete_atomically() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let flag_in = "🇮🇳";
    let thumbs_med = "👍🏽";
    let combined = format!("Hi {family}{flag_in}{thumbs_med}");

    assert_eq!(
        split_graphemes(&combined),
        vec!["H", "i", " ", family, flag_in, thumbs_med]
    );

    let mut ime = ImeController::new();
    ime.focus(ImeConfig::default(), &combined);

    // Backspace skin-tone emoji atomically via delete_surrounding_text(1, 0)
    assert!(ime.delete_surrounding_text(1, 0));
    assert_eq!(ime.text(), format!("Hi {family}{flag_in}"));

    // Backspace regional indicator flag atomically
    assert!(ime.delete_surrounding_text_in_code_points(1, 0));
    assert_eq!(ime.text(), format!("Hi {family}"));

    // Backspace 7-codepoint ZWJ family emoji atomically in one delete!
    assert!(ime.delete_surrounding_text(1, 0));
    assert_eq!(ime.text(), "Hi ");
    assert!(!ime.text().contains('\u{200D}'));
}

#[test]
fn ime_composition_emits_ordered_dom_event_sequence() {
    let mut ime = ImeController::new();
    let cfg = ImeConfig {
        element_id: 42,
        locale_hint: Some("hi-IN".to_string()),
        ..ImeConfig::default()
    };
    ime.focus(cfg, "");

    assert!(ime.set_composing_text("na", 1));
    assert_eq!(ime.text(), "na");
    assert!(ime.composition().is_composing());

    let names_step1: Vec<&str> = ime
        .drain_events()
        .into_iter()
        .filter(|e| !matches!(e, DomImeEvent::SelectionChange(_)))
        .map(|e| e.event_name())
        .collect();
    assert_eq!(
        names_step1,
        vec!["compositionstart", "beforeinput", "compositionupdate", "input"]
    );

    // Update composition text
    assert!(ime.set_composing_text("namaste", 1));
    assert_eq!(ime.text(), "namaste");
    let names_step2: Vec<&str> = ime
        .drain_events()
        .into_iter()
        .filter(|e| !matches!(e, DomImeEvent::SelectionChange(_)))
        .map(|e| e.event_name())
        .collect();
    assert_eq!(names_step2, vec!["beforeinput", "compositionupdate", "input"]);

    // Commit final Devanagari candidate
    assert!(ime.commit_text("नमस्ते", 1));
    assert_eq!(ime.text(), "नमस्ते");
    assert_eq!(*ime.composition(), CompositionState::Idle);

    let step3 = ime.drain_events();
    let names_step3: Vec<&str> = step3
        .iter()
        .filter(|e| !matches!(e, DomImeEvent::SelectionChange(_)))
        .map(|e| e.event_name())
        .collect();
    assert_eq!(
        names_step3,
        vec!["beforeinput", "compositionupdate", "input", "compositionend"]
    );

    // Verify compositionend carries the committed text
    let comp_end = step3.iter().find_map(|e| match e {
        DomImeEvent::Composition(c) if c.kind == CompositionEventType::CompositionEnd => Some(c),
        _ => None,
    });
    assert_eq!(comp_end.map(|c| c.data.as_str()), Some("नमस्ते"));
    assert_eq!(ime.stats().compositions_started, 1);
    assert_eq!(ime.stats().compositions_committed, 1);
}

#[test]
fn cancelable_beforeinput_suppresses_mutation_and_input_event() {
    let mut ime = ImeController::new();
    ime.focus(ImeConfig::default(), "123");

    // One-shot cancellation
    ime.set_cancel_next_beforeinput(true);
    assert!(!ime.commit_text("4", 1));
    assert_eq!(ime.text(), "123");
    let events = ime.drain_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        DomImeEvent::BeforeInput(ev) => {
            assert_eq!(ev.input_type, InputEventType::InsertText);
            assert!(ev.cancelable);
            assert!(ev.default_prevented);
        }
        other => panic!("expected BeforeInput, got {other:?}"),
    }

    // Persistent DigitsOnly rule
    ime.add_beforeinput_rule(BeforeInputRule::DigitsOnly);
    assert!(!ime.commit_text("abc", 1));
    assert_eq!(ime.text(), "123");
    assert!(ime.commit_text("45", 1));
    assert_eq!(ime.text(), "12345");
    assert_eq!(ime.stats().beforeinput_cancelled, 2);
}

#[test]
fn finish_and_cancel_composing_and_utf16_selection_snapping() {
    let mut ime = ImeController::new();
    ime.focus(ImeConfig::default(), "A👍🏽B");

    // Select inside the emoji surrogate+skin-tone range; snapping must keep cluster intact.
    ime.set_selection_utf16(2, 3);
    let sel = ime.selection();
    assert_eq!(&ime.text()[sel.start..sel.end], "👍🏽");

    // Set composing region over "👍🏽" and finish composing in place.
    ime.set_composing_region(1, 5);
    assert_eq!(ime.composition().text(), Some("👍🏽"));
    assert!(ime.finish_composing_text());
    assert!(!ime.composition().is_composing());
    assert_eq!(ime.text(), "A👍🏽B");

    // Start new composition and cancel it; uncommitted text must be removed cleanly.
    ime.set_selection(ime.text().len(), ime.text().len());
    assert!(ime.set_composing_text("temp", 1));
    assert_eq!(ime.text(), "A👍🏽Btemp");
    assert!(ime.cancel_composing_text());
    assert_eq!(ime.text(), "A👍🏽B");
    assert_eq!(ime.stats().compositions_cancelled, 1);
}

#[test]
fn enter_key_single_line_action_vs_multiline_and_editor_info() {
    // Single-line search input parsed from HTML attributes
    let attrs = vec![
        ("type".to_string(), "search".to_string()),
        ("enterkeyhint".to_string(), "search".to_string()),
        ("autocapitalize".to_string(), "words".to_string()),
        ("inputmode".to_string(), "search".to_string()),
    ];
    let mut cfg = ImeConfig::from_html_attributes(7, "input", &attrs);
    cfg.in_form = true;
    assert_eq!(cfg.input_type, InputType::Search);
    assert_eq!(cfg.input_mode, InputMode::Search);
    assert_eq!(cfg.enter_key_hint, EnterKeyHint::Search);
    assert_eq!(cfg.autocapitalize, Autocapitalize::Words);

    let mut ime = ImeController::new();
    ime.focus(cfg, "nirvana");
    let info = ime.editor_info();
    assert_eq!(info.action, ImeAction::Search);
    assert_eq!(info.initial_sel_start_utf16, 7);
    assert!(!info.suppress_soft_keyboard);

    let action = ime.send_enter_key();
    assert_eq!(action, Some(ImeAction::Search));
    assert_eq!(ime.text(), "nirvana");
    let has_submit = ime.drain_events().into_iter().any(|e| {
        matches!(
            e,
            DomImeEvent::EditorAction(a) if a.action == ImeAction::Search && a.submits_form
        )
    });
    assert!(has_submit);

    // Multiline textarea inserts newline
    let ta_cfg = ImeConfig::from_html_attributes(8, "textarea", &[]);
    ime.focus(ta_cfg, "line1");
    assert_eq!(ime.send_enter_key(), None);
    assert!(ime.commit_text("line2", 1));
    assert_eq!(ime.text(), "line1\nline2");
}

#[test]
fn batch_edits_maxlength_undo_redo_and_cursor_anchor() {
    let mut ime = ImeController::new();
    let cfg = ImeConfig {
        element_id: 99,
        max_length: Some(5), // 5 UTF-16 code units
        ..ImeConfig::default()
    };
    ime.focus(cfg, "");

    ime.begin_batch_edit();
    assert!(ime.commit_text("ab", 1));
    // "👍🏽" is 4 UTF-16 code units; with "ab" (2) total would be 6 > 5, so it must NOT be split!
    assert!(ime.commit_text("👍🏽", 1));
    assert_eq!(ime.text(), "ab");
    assert!(ime.commit_text("cde", 1));
    assert_eq!(ime.text(), "abcde");
    // No selectionchange emitted while inside batch
    assert!(!ime
        .peek_events()
        .iter()
        .any(|e| matches!(e, DomImeEvent::SelectionChange(_))));
    assert!(!ime.end_batch_edit());
    // Deferred selectionchange emitted on outer end_batch_edit
    assert!(ime
        .drain_events()
        .iter()
        .any(|e| matches!(e, DomImeEvent::SelectionChange(_))));

    // Undo / Redo
    assert!(ime.can_undo());
    assert!(ime.undo());
    assert_eq!(ime.text(), "ab");
    assert!(ime.can_redo());
    assert!(ime.redo());
    assert_eq!(ime.text(), "abcde");

    // Cursor anchor info
    let anchor = ime.request_cursor_updates(120.0, 10.0, 26.0, 30.0);
    assert_eq!(anchor.selection_start_utf16, 5);
    assert_eq!(anchor.insertion_marker_x, 120.0);
}

#[test]
fn pointer_multitouch_primary_tracking_and_concurrent_pointers() {
    let mut disp = PointerEventDispatcher::new();

    let out1 = disp.dispatch_pointer_down(PointerInput::touch(10, 100, 50.0, 60.0, 10.0));
    let down1 = out1
        .pointer_events
        .iter()
        .find(|e| e.event_type == PointerEventType::PointerDown)
        .expect("pointerdown for finger 1");
    assert!(down1.is_primary);
    assert_eq!(down1.pointer_type, PointerType::Touch);
    assert_eq!(down1.buttons, PointerButtons::PRIMARY);

    // Second concurrent touch finger must be non-primary
    let out2 = disp.dispatch_pointer_down(PointerInput::touch(11, 100, 150.0, 60.0, 12.0));
    let down2 = out2
        .pointer_events
        .iter()
        .find(|e| e.event_type == PointerEventType::PointerDown)
        .expect("pointerdown for finger 2");
    assert!(!down2.is_primary);
    assert!(out2.compat_mouse_events.is_empty());
    assert_eq!(disp.active_pointer_count(), 2);
    assert_eq!(disp.active_pointer_ids(), vec![10, 11]);

    // Release finger 2 then finger 1
    let mut up2 = PointerInput::touch(11, 100, 150.0, 60.0, 25.0);
    up2.buttons = PointerButtons::NONE;
    let _ = disp.dispatch_pointer_up(up2);
    assert_eq!(disp.active_pointer_count(), 1);

    let mut up1 = PointerInput::touch(10, 100, 50.0, 60.0, 30.0);
    up1.buttons = PointerButtons::NONE;
    let _ = disp.dispatch_pointer_up(up1);
    assert_eq!(disp.active_pointer_count(), 0);
}

#[test]
fn stylus_pressure_tilt_spherical_angles_and_twist() {
    let (alt, az) = tilt_to_spherical(30.0, 15.0);
    let (tx, ty) = spherical_to_tilt(alt, az);
    assert!((tx - 30.0).abs() < 0.05);
    assert!((ty - 15.0).abs() < 0.05);

    let mut disp = PointerEventDispatcher::new();
    let mut pen = PointerInput::pen(5, 200, 300.0, 400.0, 0.82, 25.0, -10.0, 135, 100.0);
    pen.stylus = StylusGeometry::from_tilt(25.0, -10.0, 135, 0.4);
    let out = disp.dispatch_pointer_down(pen);
    let ev = out
        .pointer_events
        .iter()
        .find(|e| e.event_type == PointerEventType::PointerDown)
        .expect("stylus pointerdown");
    assert_eq!(ev.pointer_type, PointerType::Pen);
    assert!((ev.pressure - 0.82).abs() < 1e-4);
    assert!((ev.tilt_x - 25.0).abs() < 1e-4);
    assert!((ev.tilt_y - (-10.0)).abs() < 1e-4);
    assert_eq!(ev.twist, 135);
    assert!((ev.tangential_pressure - 0.4).abs() < 1e-4);
    assert!(ev.altitude_angle > 0.0 && ev.altitude_angle < std::f32::consts::FRAC_PI_2);
}

#[test]
fn pointer_capture_got_and_lost_events_and_errors() {
    let mut disp = PointerEventDispatcher::new();

    // Unknown pointer returns NotFoundError
    assert_eq!(
        disp.set_pointer_capture(999, 50),
        Err(PointerCaptureError::NotFoundError)
    );
    // Target 0 returns InvalidTarget
    assert_eq!(
        disp.set_pointer_capture(1, 0),
        Err(PointerCaptureError::InvalidTarget)
    );

    let mut down = PointerInput::touch(1, 50, 10.0, 10.0, 0.0);
    down.touch_action = TouchAction::NONE;
    let _ = disp.dispatch_pointer_down(down);

    // Queue capture on element 50
    assert_eq!(disp.set_pointer_capture(1, 50), Ok(()));
    assert!(disp.has_pointer_capture(1, 50));

    // Next move over a different hit target (77) must process capture -> gotpointercapture on 50
    // and deliver pointermove to 50!
    let mut mv = PointerInput::touch(1, 77, 80.0, 20.0, 16.0);
    mv.touch_action = TouchAction::NONE;
    let out_mv = disp.dispatch_pointer_move(mv);
    let types: Vec<(PointerEventType, u64)> = out_mv
        .pointer_events
        .iter()
        .map(|e| (e.event_type, e.target_id))
        .collect();
    assert_eq!(
        types,
        vec![
            (PointerEventType::GotPointerCapture, 50),
            (PointerEventType::PointerMove, 50),
        ]
    );
    assert_eq!(disp.active_capture_target(1), Some(50));

    // Explicit release queues lostpointercapture on next event
    assert_eq!(disp.release_pointer_capture(1, 50), Ok(()));
    assert!(!disp.has_pointer_capture(1, 50));

    let mut up = PointerInput::touch(1, 77, 82.0, 20.0, 32.0);
    up.buttons = PointerButtons::NONE;
    let out_up = disp.dispatch_pointer_up(up);
    assert!(out_up
        .pointer_events
        .iter()
        .any(|e| e.event_type == PointerEventType::LostPointerCapture && e.target_id == 50));
    assert_eq!(disp.telemetry().total_capture_grants, 1);
    assert_eq!(disp.telemetry().total_capture_releases, 1);
}

#[test]
fn high_frequency_move_coalescing_and_predicted_events() {
    let mut disp = PointerEventDispatcher::new();
    disp.set_prediction_config(2, 8.333);

    let mut down = PointerInput::pen(3, 500, 0.0, 0.0, 0.5, 0.0, 0.0, 0, 0.0);
    down.touch_action = TouchAction::NONE;
    let _ = disp.dispatch_pointer_down(down);

    // Queue 4 high-frequency 240Hz samples (every ~4ms) moving steadily right at 5 px/ms
    for i in 1..=4 {
        let t = i as f64 * 4.0;
        let x = i as f32 * 20.0;
        let sample = PointerInput::pen(3, 500, x, 0.0, 0.6, 0.0, 0.0, 0, t);
        let _ = disp.queue_raw_move(sample);
    }
    assert_eq!(disp.pending_coalesced_pointers(), 1);

    let flushed = disp.flush_frame();
    assert_eq!(disp.pending_coalesced_pointers(), 0);
    assert_eq!(flushed.pointer_events.len(), 1);

    let mv = &flushed.pointer_events[0];
    assert_eq!(mv.event_type, PointerEventType::PointerMove);
    assert_eq!(mv.get_coalesced_events().len(), 4);
    assert_eq!(mv.get_coalesced_events()[0].x, 20.0);
    assert_eq!(mv.get_coalesced_events()[3].x, 80.0);

    // Predicted events should extrapolate ahead beyond x=80.0
    let preds = mv.get_predicted_events();
    assert_eq!(preds.len(), 2);
    assert!(preds[0].x > 80.0);
    assert!(preds[1].x > preds[0].x);
    assert!(preds[0].timestamp_ms > 16.0);
    assert!(preds[1].confidence < preds[0].confidence);
}

#[test]
fn boundary_transitions_and_compat_mouse_suppression() {
    let mut disp = PointerEventDispatcher::new();

    let mut down = PointerInput::mouse(20, 10.0, 10.0, PointerButton::Primary, PointerButtons::PRIMARY, 10.0);
    down.target_chain = vec![1, 10, 20];
    let out_down = disp.dispatch_pointer_down(down);
    assert!(out_down
        .pointer_events
        .iter()
        .any(|e| e.event_type == PointerEventType::PointerOver && e.target_id == 20));
    assert_eq!(out_down.compat_mouse_events.len(), 1);
    assert_eq!(out_down.compat_mouse_events[0].event_type, MouseEventType::MouseDown);

    // Prevent default on pointerdown -> subsequent mousemove / mouseup must be suppressed!
    disp.prevent_default_on_pointerdown(1);
    let mut mv = PointerInput::mouse(30, 50.0, 50.0, PointerButton::None, PointerButtons::PRIMARY, 20.0);
    mv.target_chain = vec![1, 30];
    let out_mv = disp.dispatch_pointer_move(mv);
    assert!(out_mv.compat_mouse_events.is_empty());
    // Exited 20 and 10, entered 30 (common ancestor 1 stays entered)
    let leave_targets: Vec<u64> = out_mv
        .pointer_events
        .iter()
        .filter(|e| e.event_type == PointerEventType::PointerLeave)
        .map(|e| e.target_id)
        .collect();
    assert_eq!(leave_targets, vec![20, 10]);
    let enter_targets: Vec<u64> = out_mv
        .pointer_events
        .iter()
        .filter(|e| e.event_type == PointerEventType::PointerEnter)
        .map(|e| e.target_id)
        .collect();
    assert_eq!(enter_targets, vec![30]);
}

#[test]
fn touch_action_compositor_takeover_emits_pointercancel() {
    let mut disp = PointerEventDispatcher::new();

    // Element allows vertical pan (`PAN_Y`)
    let mut down = PointerInput::touch(2, 88, 100.0, 100.0, 0.0);
    down.touch_action = TouchAction::PAN_Y;
    let _ = disp.dispatch_pointer_down(down);

    // Vertical drag beyond pan slop -> compositor claims gesture and emits pointercancel
    let mut drag = PointerInput::touch(2, 88, 100.0, 125.0, 16.0);
    drag.touch_action = TouchAction::PAN_Y;
    let out = disp.dispatch_pointer_move(drag);
    assert_eq!(
        out.touch_action_decision,
        Some(TouchActionDecision::CompositorClaimed { pointer_id: 2 })
    );
    assert!(out
        .pointer_events
        .iter()
        .any(|e| e.event_type == PointerEventType::PointerCancel));
    assert_eq!(disp.telemetry().total_compositor_cancels, 1);
}

#[test]
fn fast_300ms_free_tap_double_tap_and_long_press_synthesis() {
    let mut disp = PointerEventDispatcher::new();

    // First tap -> instant click with 0.0ms synthesis delay!
    let _ = disp.dispatch_pointer_down(PointerInput::touch(1, 300, 40.0, 40.0, 100.0));
    let mut up1 = PointerInput::touch(1, 300, 42.0, 41.0, 140.0);
    up1.buttons = PointerButtons::NONE;
    let out1 = disp.dispatch_pointer_up(up1);
    assert_eq!(out1.click_results.len(), 1);
    assert_eq!(out1.click_results[0].kind, ClickKind::Click);
    assert_eq!(out1.click_results[0].synthesis_delay_ms, 0.0);
    assert_eq!(out1.click_results[0].detail, 1);

    // Second tap within 300ms -> click (detail=2) + dblclick
    let _ = disp.dispatch_pointer_down(PointerInput::touch(2, 300, 41.0, 40.0, 220.0));
    let mut up2 = PointerInput::touch(2, 300, 41.0, 40.0, 260.0);
    up2.buttons = PointerButtons::NONE;
    let out2 = disp.dispatch_pointer_up(up2);
    assert_eq!(out2.click_results.len(), 2);
    assert_eq!(out2.click_results[0].kind, ClickKind::Click);
    assert_eq!(out2.click_results[1].kind, ClickKind::DoubleClick);
    assert_eq!(out2.click_results[1].synthesis_delay_ms, 0.0);

    // Long press (hold >= 500ms) -> ClickKind::LongPress + contextmenu
    let _ = disp.dispatch_pointer_down(PointerInput::touch(3, 300, 41.0, 40.0, 1000.0));
    let lp_out = disp.advance_time(1520.0);
    assert_eq!(lp_out.click_results.len(), 1);
    assert_eq!(lp_out.click_results[0].kind, ClickKind::LongPress);
    assert!(lp_out
        .compat_mouse_events
        .iter()
        .any(|e| e.event_type == MouseEventType::ContextMenu));
}

#[test]
fn live_engine_wiring_ime_and_pointer_dispatcher() {
    let mut engine = NirvanaEngine::new(412, 915);
    engine.ime_controller_mut().focus(ImeConfig::default(), "");

    assert!(engine.ime_set_composing_text("bha"));
    assert!(engine.ime_controller().composition().is_composing());
    assert!(engine.ime_commit_text("भारत"));
    assert_eq!(engine.ime_controller().text(), "भारत");
    assert!(!engine.ime_controller().composition().is_composing());

    // Live PointerEventDispatcher wired on NirvanaEngine
    let out_down = engine
        .pointer_dispatcher_mut()
        .dispatch_pointer_down(PointerInput::touch(1, 55, 200.0, 300.0, 50.0));
    assert!(out_down
        .pointer_events
        .iter()
        .any(|e| e.event_type == PointerEventType::PointerDown));
    assert_eq!(engine.pointer_dispatcher().active_pointer_count(), 1);

    let mut up = PointerInput::touch(1, 55, 200.0, 300.0, 90.0);
    up.buttons = PointerButtons::NONE;
    let out_up = engine.pointer_dispatcher_mut().dispatch_pointer_up(up);
    assert_eq!(out_up.click_results.len(), 1);
    assert_eq!(out_up.click_results[0].kind, ClickKind::Click);
    assert_eq!(engine.pointer_dispatcher().active_pointer_count(), 0);
}

#[test]
fn live_engine_wiring_bfcache_and_idle_callback_scheduler() {
    let mut engine = NirvanaEngine::new(412, 915);

    // 1. Store and restore a page snapshot through engine.bfcache_mut()
    let dl = RetainedDisplayList::new();
    let entry = BfCacheEntry::capture(
        101,
        "https://example.org/article",
        "Article",
        0.0,
        240.0,
        1.0,
        RectF::new(0.0, 0.0, 412.0, 915.0),
        &dl,
        1024,
        1000.0,
    );
    let outcome = engine
        .bfcache_mut()
        .store(entry, &BfCachePageSignals::default(), 1000.0);
    assert!(matches!(outcome, BfCacheStoreOutcome::Stored { .. }));
    assert_eq!(engine.bfcache().len(), 1);

    let restored = engine
        .bfcache_mut()
        .restore_by_navigation_id(101, 1500.0)
        .expect("page should restore from engine BFCache");
    assert_eq!(restored.entry.url, "https://example.org/article");
    assert!((restored.entry.scroll_y - 240.0).abs() < 1e-4);

    // 2. Schedule and poll an idle task through engine.idle_scheduler_mut()
    let handle = engine
        .idle_scheduler_mut()
        .schedule_task(100.0, IdleTaskOptions::default());
    let polled = engine
        .idle_scheduler_mut()
        .poll_next_task(102.0, 116.6)
        .expect("idle task should run inside VSync slack");
    assert_eq!(polled.0, handle);
    assert!(!polled.2.did_timeout());
    assert!(polled.2.time_remaining() > 0.0);
}
