//! Comprehensive integration tests for Phase 7/10 Part B (`C-25..C-38`):
//! Top-Layer `<dialog>`, HTML `popover`, CSS Anchor Positioning, `<details>` Exclusive Accordion,
//! `@starting-style`, `transition-behavior: allow-discrete`, and CSS `@scope`.

use nirvana_dom::DomTree;
use nirvana_style::top_layer_ui::{
    AnchorElementSpec, AnchorFunction, AnchorName, AnchorPositionSolver, AnchorRegistry,
    AnchorSizeFunction, BackdropStyle, ColorRgba,
    CssScopeResolver, DetailsAccordionManager, DetailsContentPhase, DetailsState, DialogClosedBy,
    DialogController, DialogEvent, DialogOpenState, DiscreteFlipTiming, DiscreteTransitionPlanner,
    DomTreeHierarchy, EdgeInsets, ElementHierarchy, ElementId, FocusManager, GridTrackSpan,
    InertReason, InertSubtreeTracker, InsetValue, OverlayMode, PopoverController, PopoverMode,
    PopoverState, PopoverTriggerAction, PositionArea, PositionTryFallback, PositionTryOption,
    PositionTryOrder, PositionVisibility, PseudoClassState, Rect, SimpleElementTree, SizeValue,
    StartingStyleResolver, StyleChangeContext, StylePropertyMap, TopLayerHitResult, TopLayerKind,
    TopLayerPaintItem, TopLayerStack, TopLayerUiEngine, TopLayerUiError, TransitionBehavior,
    TransitionPropertySpec,
};

fn build_sample_dom() -> SimpleElementTree {
    let mut tree = SimpleElementTree::new();
    let root = ElementId(1);
    tree.add_root(root, "body");

    let trigger_btn = ElementId(10);
    tree.add_child(root, trigger_btn, "button");
    tree.set_focusable(trigger_btn, true);

    let bg_input = ElementId(11);
    tree.add_child(root, bg_input, "input");
    tree.set_focusable(bg_input, true);

    let dialog1 = ElementId(20);
    tree.add_child(root, dialog1, "dialog");
    tree.set_focusable(dialog1, true);
    let d1_ok = ElementId(21);
    tree.add_child(dialog1, d1_ok, "button");
    tree.set_focusable(d1_ok, true);

    let dialog2 = ElementId(30);
    tree.add_child(root, dialog2, "dialog");
    tree.set_focusable(dialog2, true);
    let d2_confirm = ElementId(31);
    tree.add_child(dialog2, d2_confirm, "button");
    tree.set_focusable(d2_confirm, true);

    tree
}

// ============================================================================
// 1. Top-Layer Stack & <dialog> Tests
// ============================================================================

#[test]
fn test_top_layer_paint_order_and_backdrop_stacking() {
    let mut stack = TopLayerStack::new();
    let d1 = ElementId(20);
    let d2 = ElementId(30);
    let pop = ElementId(40);

    stack.push(
        d1,
        TopLayerKind::ModalDialog,
        Some(BackdropStyle::default_modal_dialog()),
        OverlayMode::None,
    );
    stack.push(
        d2,
        TopLayerKind::ModalDialog,
        Some(
            BackdropStyle::default_modal_dialog()
                .with_background(ColorRgba::from_rgb_alpha(10, 20, 30, 0.5))
                .with_backdrop_filter("blur(8px)"),
        ),
        OverlayMode::None,
    );
    stack.push(pop, TopLayerKind::Popover, None, OverlayMode::None);

    // Paint order: d1::backdrop -> d1 -> d2::backdrop -> d2 -> pop
    // Every ::backdrop sits strictly above earlier layers and strictly beneath its own dialog!
    let order = stack.paint_order();
    assert_eq!(
        order,
        vec![
            TopLayerPaintItem::Backdrop(d1),
            TopLayerPaintItem::Element(d1),
            TopLayerPaintItem::Backdrop(d2),
            TopLayerPaintItem::Element(d2),
            TopLayerPaintItem::Element(pop),
        ]
    );

    stack.set_bounds(d1, Rect::new(100.0, 100.0, 300.0, 200.0));
    stack.set_bounds(d2, Rect::new(150.0, 150.0, 200.0, 120.0));
    stack.set_bounds(pop, Rect::new(200.0, 200.0, 80.0, 40.0));

    assert_eq!(stack.hit_test(220.0, 210.0), TopLayerHitResult::HitElement(pop));
    assert_eq!(stack.hit_test(160.0, 160.0), TopLayerHitResult::HitElement(d2));
    // Clicking inside d1's bounds but outside d2 hits d2's blocking ::backdrop!
    assert_eq!(stack.hit_test(110.0, 110.0), TopLayerHitResult::HitBackdrop(d2));
}

#[test]
fn test_modal_dialog_inert_blocking_return_value_and_focus_restoration() {
    let tree = build_sample_dom();
    let trigger = ElementId(10);
    let bg_input = ElementId(11);
    let dialog1 = ElementId(20);
    let d1_ok = ElementId(21);

    let mut stack = TopLayerStack::new();
    let inert = InertSubtreeTracker::new();
    let mut focus = FocusManager::new();
    let mut dialogs = DialogController::new();
    dialogs.register_dialog(dialog1);

    // Focus starts on trigger button before modal opens.
    assert!(focus.focus(trigger, &inert, &stack, &tree));
    assert_eq!(focus.focused(), Some(trigger));

    // Open modal dialog.
    let d1_focusables = tree.focusable_descendants(dialog1);
    dialogs
        .show_modal(dialog1, &mut stack, &inert, &mut focus, &tree, &d1_focusables)
        .expect("showModal succeeds");

    assert!(dialogs.is_modal(dialog1));
    assert!(stack.contains_active(dialog1));
    assert_eq!(focus.focused(), Some(d1_ok));

    // Background elements are inert and cannot receive keyboard focus!
    assert_eq!(
        inert.inert_reason(bg_input, &stack, &tree),
        Some(InertReason::ModalDialogAbove(dialog1))
    );
    assert!(!focus.focus(bg_input, &inert, &stack, &tree));
    assert_eq!(focus.focused(), Some(d1_ok));
    assert!(!inert.is_inert(d1_ok, &stack, &tree));

    // Close dialog with returnValue -> background un-inerts and focus restores to trigger!
    dialogs
        .close(dialog1, Some("confirmed"), false, &mut stack, &inert, &mut focus, &tree)
        .expect("close succeeds");

    assert!(!dialogs.is_open(dialog1));
    assert!(!stack.contains(dialog1));
    assert!(!inert.is_inert(bg_input, &stack, &tree));
    assert_eq!(focus.focused(), Some(trigger));
    assert_eq!(dialogs.get(dialog1).unwrap().return_value, "confirmed");

    let events = dialogs.drain_events();
    assert!(events.contains(&DialogEvent::Close {
        dialog_id: dialog1,
        return_value: "confirmed".to_string(),
    }));
}

#[test]
fn test_nested_modal_dialogs_and_layered_inertness() {
    let tree = build_sample_dom();
    let trigger = ElementId(10);
    let d1 = ElementId(20);
    let d1_ok = ElementId(21);
    let d2 = ElementId(30);
    let d2_confirm = ElementId(31);

    let mut stack = TopLayerStack::new();
    let inert = InertSubtreeTracker::new();
    let mut focus = FocusManager::new();
    let mut dialogs = DialogController::new();
    dialogs.register_dialog(d1);
    dialogs.register_dialog(d2);

    focus.focus(trigger, &inert, &stack, &tree);
    dialogs
        .show_modal(d1, &mut stack, &inert, &mut focus, &tree, &[d1_ok])
        .unwrap();
    dialogs
        .show_modal(d2, &mut stack, &inert, &mut focus, &tree, &[d2_confirm])
        .unwrap();

    // While d2 is open, d1 is inert too!
    assert!(inert.is_inert(d1_ok, &stack, &tree));
    assert!(!inert.is_inert(d2_confirm, &stack, &tree));
    assert_eq!(focus.focused(), Some(d2_confirm));

    // Closing d2 restores focus to d1_ok, while trigger remains inert because d1 is still modal!
    dialogs
        .close(d2, Some("inner-ok"), false, &mut stack, &inert, &mut focus, &tree)
        .unwrap();
    assert_eq!(focus.focused(), Some(d1_ok));
    assert!(!inert.is_inert(d1_ok, &stack, &tree));
    assert!(inert.is_inert(trigger, &stack, &tree));
}

#[test]
fn test_dialog_escape_key_cancel_event_and_closedby_any() {
    let tree = build_sample_dom();
    let d1 = ElementId(20);
    let d1_ok = ElementId(21);

    let mut stack = TopLayerStack::new();
    let inert = InertSubtreeTracker::new();
    let mut focus = FocusManager::new();
    let mut dialogs = DialogController::new();
    dialogs.register_dialog(d1);
    dialogs.set_closed_by(d1, DialogClosedBy::Any);

    dialogs
        .show_modal(d1, &mut stack, &inert, &mut focus, &tree, &[d1_ok])
        .unwrap();
    stack.set_bounds(d1, Rect::new(200.0, 200.0, 300.0, 150.0));

    // ESC with `preventDefault()` does NOT close the dialog.
    let closed_prevented = dialogs
        .handle_escape_key(false, &mut stack, &inert, &mut focus, &tree, |_| true)
        .unwrap();
    assert_eq!(closed_prevented, None);
    assert!(dialogs.is_open(d1));

    // Clicking backdrop with `closedby="any"` dismisses the dialog!
    let closed_backdrop = dialogs
        .handle_backdrop_click(10.0, 10.0, false, &mut stack, &inert, &mut focus, &tree, |_| {
            false
        })
        .unwrap();
    assert_eq!(closed_backdrop, Some(d1));
    assert!(!dialogs.is_open(d1));
}

#[test]
fn test_dialog_non_modal_and_invalid_state_guards() {
    let mut tree = build_sample_dom();
    let disconnected = ElementId(99);
    tree.add_disconnected(disconnected, "dialog");

    let d1 = ElementId(20);
    let bg = ElementId(11);
    let mut stack = TopLayerStack::new();
    let inert = InertSubtreeTracker::new();
    let mut focus = FocusManager::new();
    let mut dialogs = DialogController::new();
    dialogs.register_dialog(d1);
    dialogs.register_dialog(disconnected);

    // Disconnected dialog cannot open modally.
    assert_eq!(
        dialogs.show_modal(disconnected, &mut stack, &inert, &mut focus, &tree, &[]),
        Err(TopLayerUiError::NotConnected(disconnected))
    );

    // Non-modal `show()` opens without top-layer promotion or background inertness.
    dialogs
        .show(d1, &mut focus, &inert, &stack, &tree, &[ElementId(21)])
        .unwrap();
    assert_eq!(dialogs.get(d1).unwrap().state, DialogOpenState::OpenNonModal);
    assert!(!stack.contains(d1));
    assert!(!inert.is_inert(bg, &stack, &tree));

    // Calling `showModal()` while already open non-modally errors with DialogAlreadyOpen.
    assert_eq!(
        dialogs.show_modal(d1, &mut stack, &inert, &mut focus, &tree, &[]),
        Err(TopLayerUiError::DialogAlreadyOpen(d1))
    );
}

// ============================================================================
// 2. HTML Popover API Tests
// ============================================================================

#[test]
fn test_popover_auto_nested_stack_and_ancestor_light_dismiss() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let outside = ElementId(2);
    let menu_btn = ElementId(10);
    let menu_pop = ElementId(20);
    let submenu_btn = ElementId(21);
    let submenu_pop = ElementId(30);
    let submenu_item = ElementId(31);
    let unrelated_pop = ElementId(40);

    tree.add_root(body, "body");
    tree.add_child(body, outside, "div");
    tree.add_child(body, menu_btn, "button");
    tree.add_child(body, menu_pop, "div");
    tree.add_child(menu_pop, submenu_btn, "button");
    // Notice submenu_pop is a sibling in DOM, NOT a DOM child of menu_pop,
    // linked via its `invoker` (`submenu_btn` which IS inside `menu_pop`)!
    tree.add_child(body, submenu_pop, "div");
    tree.add_child(submenu_pop, submenu_item, "button");
    tree.add_child(body, unrelated_pop, "div");

    let mut stack = TopLayerStack::new();
    let focus = FocusManager::new();
    let mut popovers = PopoverController::new();
    popovers.register_popover(menu_pop, PopoverMode::Auto);
    popovers.register_popover(submenu_pop, PopoverMode::Auto);
    popovers.register_popover(unrelated_pop, PopoverMode::Auto);

    // Open menu_pop, then open submenu_pop invoked by submenu_btn inside menu_pop.
    popovers
        .show_popover(menu_pop, Some(menu_btn), &mut stack, &focus, &tree, |_| false)
        .unwrap();
    popovers
        .show_popover(submenu_pop, Some(submenu_btn), &mut stack, &focus, &tree, |_| false)
        .unwrap();

    // Both remain open in nested auto stack!
    assert_eq!(popovers.auto_stack(), &[menu_pop, submenu_pop]);

    // Clicking inside menu_pop (ancestor) dismisses submenu_pop ONLY, keeping menu_pop open!
    let dismissed = popovers.light_dismiss_click(Some(menu_pop), false, &mut stack, &tree, |_| false);
    assert_eq!(dismissed, vec![submenu_pop]);
    assert_eq!(popovers.auto_stack(), &[menu_pop]);

    // Opening an unrelated auto popover automatically closes menu_pop!
    popovers
        .show_popover(unrelated_pop, None, &mut stack, &focus, &tree, |_| false)
        .unwrap();
    assert_eq!(popovers.auto_stack(), &[unrelated_pop]);
    assert!(!popovers.is_open(menu_pop));

    // Clicking outside dismisses unrelated_pop!
    let dismissed_all =
        popovers.light_dismiss_click(Some(outside), false, &mut stack, &tree, |_| false);
    assert_eq!(dismissed_all, vec![unrelated_pop]);
    assert!(popovers.auto_stack().is_empty());
}

#[test]
fn test_popover_two_phase_drag_does_not_accidentally_dismiss() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let outside = ElementId(2);
    let pop = ElementId(20);
    let pop_text = ElementId(21);
    tree.add_root(body, "body");
    tree.add_child(body, outside, "div");
    tree.add_child(body, pop, "div");
    tree.add_child(pop, pop_text, "span");

    let mut stack = TopLayerStack::new();
    let focus = FocusManager::new();
    let mut popovers = PopoverController::new();
    popovers.register_popover(pop, PopoverMode::Auto);
    popovers
        .show_popover(pop, None, &mut stack, &focus, &tree, |_| false)
        .unwrap();

    // Drag selection starting inside popover (`pointerdown` on `pop_text`) and ending outside (`pointerup` on `outside`).
    popovers.handle_light_dismiss_pointer_down(Some(pop_text));
    let dismissed = popovers.handle_light_dismiss_pointer_up(
        Some(outside),
        false,
        &mut stack,
        &tree,
        |_| false,
    );
    assert!(dismissed.is_empty());
    assert!(popovers.is_open(pop));
}

#[test]
fn test_popover_manual_and_hint_coexistence() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let outside = ElementId(2);
    let auto_p = ElementId(10);
    let hint_p = ElementId(11);
    let manual_p = ElementId(12);
    tree.add_root(body, "body");
    tree.add_child(body, outside, "div");
    tree.add_child(body, auto_p, "div");
    tree.add_child(body, hint_p, "div");
    tree.add_child(body, manual_p, "div");

    let mut stack = TopLayerStack::new();
    let focus = FocusManager::new();
    let mut popovers = PopoverController::new();
    popovers.register_popover(auto_p, PopoverMode::Auto);
    popovers.register_popover(hint_p, PopoverMode::Hint);
    popovers.register_popover(manual_p, PopoverMode::Manual);

    // Open manual, auto, and hint popovers.
    popovers
        .show_popover(manual_p, None, &mut stack, &focus, &tree, |_| false)
        .unwrap();
    popovers
        .show_popover(auto_p, None, &mut stack, &focus, &tree, |_| false)
        .unwrap();
    // Opening a `hint` popover does NOT close the open `auto` popover!
    popovers
        .show_popover(hint_p, None, &mut stack, &focus, &tree, |_| false)
        .unwrap();

    assert!(popovers.is_open(manual_p));
    assert!(popovers.is_open(auto_p));
    assert!(popovers.is_open(hint_p));

    // Light-dismiss closes `auto` and `hint`, but NEVER `manual`!
    let dismissed =
        popovers.light_dismiss_click(Some(outside), false, &mut stack, &tree, |_| false);
    assert!(dismissed.contains(&auto_p));
    assert!(dismissed.contains(&hint_p));
    assert!(popovers.is_open(manual_p));
    assert!(!popovers.is_open(auto_p));
    assert!(!popovers.is_open(hint_p));
}

#[test]
fn test_popover_beforetoggle_cancel_and_coalesced_toggle_events() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let btn = ElementId(2);
    let pop = ElementId(10);
    tree.add_root(body, "body");
    tree.add_child(body, btn, "button");
    tree.add_child(body, pop, "div");

    let mut stack = TopLayerStack::new();
    let focus = FocusManager::new();
    let mut popovers = PopoverController::new();
    popovers.register_popover(pop, PopoverMode::Auto);

    // Cancel opening via `beforetoggle` -> remains closed, no `toggle` event queued.
    let res = popovers.show_popover(pop, Some(btn), &mut stack, &focus, &tree, |ev| {
        assert!(ev.cancelable);
        assert_eq!(ev.old_state, PopoverState::Closed);
        assert_eq!(ev.new_state, PopoverState::Open);
        true
    });
    assert_eq!(res, Err(TopLayerUiError::CancelledByEvent(pop)));
    assert!(!popovers.is_open(pop));
    assert!(popovers.flush_toggle_events().is_empty());

    // Open and immediately close before flushing `toggle` events -> coalesced into ONE event
    // preserving original `old_state: Closed` and latest `new_state: Closed`!
    popovers
        .invoke_trigger(
            btn,
            pop,
            PopoverTriggerAction::Show,
            false,
            &mut stack,
            &focus,
            &tree,
            |_| false,
        )
        .unwrap();
    popovers
        .invoke_trigger(
            btn,
            pop,
            PopoverTriggerAction::Hide,
            false,
            &mut stack,
            &focus,
            &tree,
            |_| false,
        )
        .unwrap();

    let flushed = popovers.flush_toggle_events();
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].old_state, PopoverState::Closed);
    assert_eq!(flushed[0].new_state, PopoverState::Closed);
    assert_eq!(flushed[0].source, Some(btn));
}

// ============================================================================
// 3. CSS Anchor Positioning Tests
// ============================================================================

#[test]
fn test_anchor_function_and_anchor_size_resolution() {
    let mut registry = AnchorRegistry::new();
    let btn = ElementId(100);
    registry
        .register_named(btn, "--trigger", Rect::new(200.0, 150.0, 120.0, 40.0))
        .unwrap();

    let solver = AnchorPositionSolver::new();
    let viewport = Rect::new(0.0, 0.0, 1280.0, 800.0);

    let mut spec = AnchorElementSpec::new(ElementId(200), 100.0, 80.0);
    spec.position_anchor = Some(AnchorName::parse("--trigger").unwrap());
    spec.top = InsetValue::Anchor(AnchorFunction::parse("anchor(bottom)").unwrap());
    spec.left = InsetValue::Anchor(AnchorFunction::parse("anchor(50%)").unwrap());
    spec.width = SizeValue::AnchorSize(AnchorSizeFunction::parse("anchor-size(width)").unwrap());
    spec.height =
        SizeValue::AnchorSize(AnchorSizeFunction::parse("anchor-size(--trigger height)").unwrap());

    let solved = solver.solve(&spec, viewport, viewport, &registry);
    assert_eq!(solved.resolved_anchor, Some(btn));
    assert!((solved.rect.y - 190.0).abs() < 0.01); // anchor.bottom = 150 + 40
    assert!((solved.rect.x - 260.0).abs() < 0.01); // anchor.left + 50% width = 200 + 60
    assert!((solved.rect.width - 120.0).abs() < 0.01);
    assert!((solved.rect.height - 40.0).abs() < 0.01);
    assert!(!solved.overflows_viewport);
    assert!(solved.is_visible);
}

#[test]
fn test_position_area_3x3_grid_placement() {
    let mut registry = AnchorRegistry::new();
    let anchor_id = ElementId(10);
    registry
        .register_named(anchor_id, "--box", Rect::new(400.0, 300.0, 100.0, 50.0))
        .unwrap();

    let solver = AnchorPositionSolver::new();
    let vp = Rect::new(0.0, 0.0, 1000.0, 800.0);

    // `position-area: top` -> sits directly above anchor, horizontally centered on anchor!
    let mut spec = AnchorElementSpec::new(ElementId(11), 80.0, 40.0);
    spec.position_anchor = Some(AnchorName::parse("--box").unwrap());
    spec.position_area = Some(PositionArea::parse("top").unwrap());
    let top_res = solver.solve(&spec, vp, vp, &registry);
    assert!((top_res.rect.bottom() - 300.0).abs() < 0.01);
    assert!((top_res.rect.center_x() - 450.0).abs() < 0.01);

    // `position-area: bottom span-right` -> top edge at anchor.bottom (350), left edge at anchor.left (400)!
    spec.position_area = Some(PositionArea::parse("bottom span-right").unwrap());
    let br_res = solver.solve(&spec, vp, vp, &registry);
    assert!((br_res.rect.top() - 350.0).abs() < 0.01);
    assert!((br_res.rect.left() - 400.0).abs() < 0.01);

    // `position-area: top left` -> bottom-right corner touches anchor's top-left corner (400, 300)!
    spec.position_area = Some(PositionArea::parse("top left").unwrap());
    let tl_res = solver.solve(&spec, vp, vp, &registry);
    assert!((tl_res.rect.right() - 400.0).abs() < 0.01);
    assert!((tl_res.rect.bottom() - 300.0).abs() < 0.01);
}

#[test]
fn test_position_try_fallbacks_flip_block_inline_start_and_named() {
    let mut registry = AnchorRegistry::new();
    let vp = Rect::new(0.0, 0.0, 800.0, 600.0);

    // Anchor near the bottom edge (y = 540..580) -> `bottom` overflows viewport, `flip-block` flips to `top`!
    let bottom_anchor = ElementId(1);
    registry
        .register_named(bottom_anchor, "--near-bottom", Rect::new(300.0, 540.0, 100.0, 40.0))
        .unwrap();

    let mut solver = AnchorPositionSolver::new();
    let mut spec = AnchorElementSpec::new(ElementId(2), 120.0, 100.0);
    spec.position_anchor = Some(AnchorName::parse("--near-bottom").unwrap());
    spec.position_area = Some(PositionArea::BOTTOM);
    spec.try_fallbacks = PositionTryFallback::parse_list("flip-block, flip-inline, flip-start").unwrap();

    let flipped_block = solver.solve(&spec, vp, vp, &registry);
    assert_eq!(flipped_block.applied_fallback, Some(PositionTryFallback::FlipBlock));
    assert!(!flipped_block.overflows_viewport);
    assert!((flipped_block.rect.bottom() - 540.0).abs() < 0.01);

    // Anchor near the right edge (x = 740..790) -> `right` overflows, `flip-inline` flips to `left`!
    let right_anchor = ElementId(3);
    registry
        .register_named(right_anchor, "--near-right", Rect::new(740.0, 250.0, 50.0, 40.0))
        .unwrap();
    let mut spec_r = AnchorElementSpec::new(ElementId(4), 120.0, 60.0);
    spec_r.position_anchor = Some(AnchorName::parse("--near-right").unwrap());
    spec_r.position_area = Some(PositionArea::RIGHT);
    spec_r.try_fallbacks = vec![PositionTryFallback::FlipBlock, PositionTryFallback::FlipInline];

    let flipped_inline = solver.solve(&spec_r, vp, vp, &registry);
    assert_eq!(flipped_inline.applied_fallback, Some(PositionTryFallback::FlipInline));
    assert!(!flipped_inline.overflows_viewport);
    assert!((flipped_inline.rect.right() - 740.0).abs() < 0.01);

    // Named `@position-try --compact` fallback when even flip-block doesn't fit.
    solver.register_try_option(PositionTryOption {
        name: "--compact".to_string(),
        position_area: Some(PositionArea::new(GridTrackSpan::Start, GridTrackSpan::Center)),
        height: Some(SizeValue::Length(50.0)),
        margin: Some(EdgeInsets::uniform(4.0)),
        ..PositionTryOption::default()
    });
    let tight_vp = Rect::new(0.0, 0.0, 800.0, 120.0);
    registry.update_rect(bottom_anchor, Rect::new(300.0, 60.0, 100.0, 40.0));
    let mut spec_named = AnchorElementSpec::new(ElementId(5), 120.0, 80.0);
    spec_named.position_anchor = Some(AnchorName::parse("--near-bottom").unwrap());
    spec_named.position_area = Some(PositionArea::BOTTOM);
    spec_named.try_fallbacks = vec![
        PositionTryFallback::FlipBlock,
        PositionTryFallback::NamedOption("--compact".to_string()),
    ];
    let named_res = solver.solve(&spec_named, tight_vp, tight_vp, &registry);
    assert_eq!(
        named_res.applied_fallback,
        Some(PositionTryFallback::NamedOption("--compact".to_string()))
    );
    assert!(!named_res.overflows_viewport);
    assert!((named_res.rect.height - 50.0).abs() < 0.01);
}

#[test]
fn test_anchor_try_order_visibility_and_scope_isolation() {
    let mut registry = AnchorRegistry::new();
    let vp = Rect::new(0.0, 0.0, 800.0, 600.0);

    // Anchor at y = 100..140: top region has 100px height, bottom region has 460px height.
    let anchor = ElementId(1);
    registry
        .register_named(anchor, "--card", Rect::new(200.0, 100.0, 100.0, 40.0))
        .unwrap();

    let solver = AnchorPositionSolver::new();
    let mut spec = AnchorElementSpec::new(ElementId(2), 100.0, 60.0);
    spec.position_anchor = Some(AnchorName::parse("--card").unwrap());
    spec.position_area = Some(PositionArea::TOP);
    spec.try_fallbacks = vec![PositionTryFallback::FlipBlock];
    spec.try_order = PositionTryOrder::MostHeight;

    // Even though `top` fits (60px <= 100px), `most-height` chooses `bottom` (460px > 100px)!
    let res = solver.solve(&spec, vp, vp, &registry);
    assert_eq!(res.applied_fallback, Some(PositionTryFallback::FlipBlock));
    assert!((res.rect.top() - 140.0).abs() < 0.01);

    // `position-visibility: anchors-visible` hides element when anchor scrolls out of viewport.
    registry.update_rect(anchor, Rect::new(200.0, -200.0, 100.0, 40.0));
    spec.visibility = PositionVisibility::AnchorsVisible;
    let hidden_res = solver.solve(&spec, vp, vp, &registry);
    assert!(!hidden_res.is_visible);

    // `anchor-scope` isolates anchors with identical names across sibling components.
    let scope_a = ElementId(50);
    let scope_b = ElementId(60);
    let a1 = ElementId(51);
    let a2 = ElementId(61);
    registry
        .register_named(a1, "--shared", Rect::new(10.0, 10.0, 50.0, 20.0))
        .unwrap()
        .scope_root = Some(scope_a);
    registry
        .register_named(a2, "--shared", Rect::new(400.0, 10.0, 50.0, 20.0))
        .unwrap()
        .scope_root = Some(scope_b);
    let shared_name = AnchorName::parse("--shared").unwrap();
    assert_eq!(
        registry.resolve_by_name(&shared_name, Some(scope_a)).unwrap().element_id,
        a1
    );
    assert_eq!(
        registry.resolve_by_name(&shared_name, Some(scope_b)).unwrap().element_id,
        a2
    );
}

// ============================================================================
// 4. <details> / <summary> Exclusive Accordion Tests
// ============================================================================

#[test]
fn test_details_exclusive_accordion_mutual_exclusion_and_groups() {
    let mut mgr = DetailsAccordionManager::new();
    let d1 = ElementId(1);
    let s1 = ElementId(101);
    let d2 = ElementId(2);
    let s2 = ElementId(102);
    let d3 = ElementId(3);
    let other_group = ElementId(4);

    mgr.register_details(DetailsState::new(d1, Some("faq".into()), true).with_summary(s1));
    mgr.register_details(DetailsState::new(d2, Some("faq".into()), false).with_summary(s2));
    mgr.register_details(DetailsState::new(d3, Some("faq".into()), false));
    mgr.register_details(DetailsState::new(other_group, Some("settings".into()), true));

    assert_eq!(mgr.open_member_in_group("faq"), Some(d1));
    assert!(mgr.get(other_group).unwrap().open);

    // Clicking s2 opens d2 and automatically closes d1 (mutual exclusion!), leaving `settings` untouched.
    assert!(mgr.click_summary(s2).unwrap());
    assert!(mgr.get(d2).unwrap().open);
    assert!(!mgr.get(d1).unwrap().open);
    assert!(mgr.get(other_group).unwrap().open);
    assert_eq!(mgr.open_member_in_group("faq"), Some(d2));

    let events = mgr.flush_toggle_events();
    assert_eq!(events.len(), 2);
    assert!(events.iter().any(|e| e.details_id == d1 && e.closed_by_group_exclusivity));
    assert!(events.iter().any(|e| e.details_id == d2 && e.new_open));
}

#[test]
fn test_details_content_allow_discrete_and_interpolate_size_transitions() {
    let mut mgr = DetailsAccordionManager::new();
    let d1 = ElementId(1);
    mgr.register_details(
        DetailsState::new(d1, Some("acc".into()), false)
            .with_intrinsic_block_size(200.0)
            .with_transition(400.0, true, true),
    );

    // Closed: `content-visibility: hidden`, block-size 0.
    let closed_style = mgr.details_content_style(d1).unwrap();
    assert_eq!(closed_style.content_visibility, "hidden");
    assert_eq!(closed_style.block_size_px, Some(0.0));

    // Open -> Entering: `content-visibility` flips immediately to `"visible"` at 0%!
    mgr.set_open(d1, true).unwrap();
    let at_start = mgr.details_content_style(d1).unwrap();
    assert_eq!(at_start.phase, DetailsContentPhase::Entering);
    assert_eq!(at_start.content_visibility, "visible");

    // Halfway through entry (200ms / 400ms): interpolated height = 100px, rotation = 45deg.
    mgr.advance_transitions(200.0);
    let mid_entry = mgr.details_content_style(d1).unwrap();
    assert!((mid_entry.block_size_px.unwrap() - 100.0).abs() < 0.01);
    assert!((mid_entry.marker_rotation_deg - 45.0).abs() < 0.01);

    // Complete entry.
    mgr.advance_transitions(200.0);
    assert_eq!(mgr.details_content_style(d1).unwrap().phase, DetailsContentPhase::Visible);

    // Close -> Exiting: with `allow-discrete`, `content-visibility` stays `"visible"` until 100%!
    mgr.set_open(d1, false).unwrap();
    mgr.advance_transitions(300.0); // 75% done
    let late_exit = mgr.details_content_style(d1).unwrap();
    assert_eq!(late_exit.phase, DetailsContentPhase::Exiting);
    assert_eq!(late_exit.content_visibility, "visible");
    assert!((late_exit.block_size_px.unwrap() - 50.0).abs() < 0.01);

    mgr.advance_transitions(100.0); // 100% done
    let done_exit = mgr.details_content_style(d1).unwrap();
    assert_eq!(done_exit.phase, DetailsContentPhase::Hidden);
    assert_eq!(done_exit.content_visibility, "hidden");
}

// ============================================================================
// 5. @starting-style, allow-discrete, and @scope Tests
// ============================================================================

#[test]
fn test_starting_style_resolution_for_entry_vs_already_rendered() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let dlg = ElementId(2);
    tree.add_root(body, "body");
    tree.add_child(body, dlg, "dialog");
    tree.set_attr(dlg, "open", "");

    let mut resolver = StartingStyleResolver::new();
    let added = resolver
        .parse_block(
            r#"
            @starting-style {
                dialog[open] {
                    opacity: 0;
                    transform: translateY(24px);
                }
            }
            "#,
        )
        .unwrap();
    assert_eq!(added, 1);

    let after = StylePropertyMap::new()
        .with("display", "block")
        .with("overlay", "auto")
        .with("opacity", "1")
        .with("transform", "translateY(0px)");

    // Case 1: Newly entered top layer -> @starting-style applies!
    let entry_ctx = StyleChangeContext {
        had_no_before_change_style: true,
        newly_entered_top_layer: true,
        previous_style: Some(
            StylePropertyMap::new()
                .with("display", "none")
                .with("overlay", "none"),
        ),
        after_change_style: after.clone(),
        pseudo_state: PseudoClassState {
            open: true,
            modal: true,
            ..PseudoClassState::default()
        },
        for_backdrop: false,
    };
    let res = resolver.resolve(dlg, &entry_ctx, &tree);
    assert!(res.used_starting_style);
    assert_eq!(res.before_change_style.get("opacity"), Some("0"));
    assert_eq!(
        res.before_change_style.get("transform"),
        Some("translateY(24px)")
    );
    assert!(res.transitioning_properties.contains(&"opacity".to_string()));
    assert!(res.transitioning_properties.contains(&"display".to_string()));

    // Case 2: Already visible element changing opacity -> @starting-style MUST NOT apply!
    let update_ctx = StyleChangeContext {
        had_no_before_change_style: false,
        newly_entered_top_layer: false,
        previous_style: Some(
            StylePropertyMap::new()
                .with("display", "block")
                .with("opacity", "0.8"),
        ),
        after_change_style: after,
        pseudo_state: PseudoClassState {
            open: true,
            ..PseudoClassState::default()
        },
        for_backdrop: false,
    };
    let res2 = resolver.resolve(dlg, &update_ctx, &tree);
    assert!(!res2.used_starting_style);
    assert_eq!(res2.before_change_style.get("opacity"), Some("0.8"));
}

#[test]
fn test_discrete_transition_planner_display_and_overlay_flip_timing() {
    let planner = DiscreteTransitionPlanner::new();
    let specs = planner
        .parse_transition_shorthand(
            "opacity 300ms linear, display 300ms allow-discrete, overlay 300ms allow-discrete",
        )
        .unwrap();
    assert_eq!(specs.len(), 3);
    assert_eq!(specs[1].behavior, TransitionBehavior::AllowDiscrete);

    let el = ElementId(55);

    // Entry: `display: none -> block`, `overlay: none -> auto`, `opacity: 0 -> 1`.
    let before_entry = StylePropertyMap::new()
        .with("display", "none")
        .with("overlay", "none")
        .with("opacity", "0");
    let after_entry = StylePropertyMap::new()
        .with("display", "block")
        .with("overlay", "auto")
        .with("opacity", "1");
    let entry_trs = planner.plan(el, &before_entry, &after_entry, &specs);
    let disp_entry = entry_trs.iter().find(|t| t.property == "display").unwrap();
    let ov_entry = entry_trs.iter().find(|t| t.property == "overlay").unwrap();
    assert_eq!(disp_entry.flip_timing, DiscreteFlipTiming::AtEntryZeroPercent);
    assert_eq!(ov_entry.flip_timing, DiscreteFlipTiming::AtEntryZeroPercent);
    // At t = 1ms (0.3%), both display and overlay have ALREADY flipped to `"block"` / `"auto"`!
    assert_eq!(planner.sample(disp_entry, 1.0).value, "block");
    assert_eq!(planner.sample(ov_entry, 1.0).value, "auto");

    // Exit: `display: block -> none`, `overlay: auto -> none`, `opacity: 1 -> 0`.
    let exit_trs = planner.plan(el, &after_entry, &before_entry, &specs);
    let disp_exit = exit_trs.iter().find(|t| t.property == "display").unwrap();
    let ov_exit = exit_trs.iter().find(|t| t.property == "overlay").unwrap();
    assert_eq!(disp_exit.flip_timing, DiscreteFlipTiming::AtExitHundredPercent);
    assert_eq!(ov_exit.flip_timing, DiscreteFlipTiming::AtExitHundredPercent);

    // At t = 290ms (96.7%), display is STILL `"block"` and overlay STILL `"auto"` (retaining top layer)!
    assert_eq!(planner.sample(disp_exit, 290.0).value, "block");
    assert_eq!(planner.sample(ov_exit, 290.0).value, "auto");
    assert!(planner.retains_in_top_layer(&exit_trs, 290.0));

    // At t = 300ms (100%), both flip to `"none"` and top-layer retention ends!
    assert_eq!(planner.sample(disp_exit, 300.0).value, "none");
    assert_eq!(planner.sample(ov_exit, 300.0).value, "none");
    assert!(!planner.retains_in_top_layer(&exit_trs, 300.0));

    // Without `allow-discrete` (`normal`), `display` and `overlay` do NOT schedule transitions!
    let normal_specs = vec![TransitionPropertySpec::new(
        "all",
        300.0,
        TransitionBehavior::Normal,
    )];
    let normal_trs = planner.plan(el, &after_entry, &before_entry, &normal_specs);
    assert!(normal_trs.iter().all(|t| t.property == "opacity"));
}

#[test]
fn test_css_scope_donut_matching_and_scope_pseudo() {
    let mut tree = SimpleElementTree::new();
    let body = ElementId(1);
    let card = ElementId(2);
    let card_title = ElementId(3);
    let card_p = ElementId(4);
    let nested_slot = ElementId(5);
    let slot_p = ElementId(6);

    tree.add_root(body, "body");
    tree.add_child(body, card, "section");
    tree.add_class(card, "card");
    tree.add_child(card, card_title, "h2");
    tree.add_child(card, card_p, "p");
    tree.add_child(card, nested_slot, "div");
    tree.add_class(nested_slot, "media-slot");
    tree.add_child(nested_slot, slot_p, "p");

    let mut resolver = CssScopeResolver::new();
    resolver
        .parse_stylesheet(
            r#"
            @scope (.card) to (.media-slot) {
                :scope { border-color: blue; }
                :scope > h2 { font-weight: 700; }
                p { color: navy; }
            }
            "#,
            None,
        )
        .unwrap();

    // `:scope` matches the `.card` root itself!
    let card_style = resolver.compute_style_map(card, &tree, PseudoClassState::default());
    assert_eq!(card_style.get("border-color"), Some("blue"));

    // Direct child `h2` matches `:scope > h2`.
    let title_style = resolver.compute_style_map(card_title, &tree, PseudoClassState::default());
    assert_eq!(title_style.get("font-weight"), Some("700"));

    // `p` inside `.card` (outside `.media-slot`) matches!
    let p_style = resolver.compute_style_map(card_p, &tree, PseudoClassState::default());
    assert_eq!(p_style.get("color"), Some("navy"));

    // `p` inside `.media-slot` (inside the donut hole!) is EXCLUDED!
    let slot_p_style = resolver.compute_style_map(slot_p, &tree, PseudoClassState::default());
    assert_eq!(slot_p_style.get("color"), None);
}

#[test]
fn test_css_scope_proximity_tie_breaking_beats_source_order() {
    let mut tree = SimpleElementTree::new();
    let outer_light = ElementId(1);
    let inner_dark = ElementId(2);
    let inner_p = ElementId(3);

    tree.add_root(outer_light, "div");
    tree.add_class(outer_light, "light-theme");
    tree.add_child(outer_light, inner_dark, "div");
    tree.add_class(inner_dark, "dark-theme");
    tree.add_child(inner_dark, inner_p, "p");

    // Notice `.light-theme` appears LATER in source order than `.dark-theme`,
    // and both rules have identical specificity (`p` = (0,0,1)).
    // Per CSS Cascade Level 6, `.dark-theme` has proximity 1 vs `.light-theme` proximity 2,
    // so `.dark-theme` MUST WIN!
    let mut resolver = CssScopeResolver::new();
    resolver
        .parse_stylesheet(
            r#"
            @scope (.dark-theme) {
                p { color: white; }
            }
            @scope (.light-theme) {
                p { color: black; }
            }
            "#,
            None,
        )
        .unwrap();

    let winners = resolver.resolve_properties(inner_p, &tree, PseudoClassState::default());
    let color = winners.get("color").expect("color resolved");
    assert_eq!(color.value, "white");
    assert_eq!(color.scope_proximity, 1);
    assert_eq!(color.scope_root, Some(inner_dark));
}

#[test]
fn test_css_scope_implicit_owner_and_nested_scopes() {
    let mut tree = SimpleElementTree::new();
    let page = ElementId(1);
    let widget = ElementId(2);
    let inner_panel = ElementId(3);
    let panel_span = ElementId(4);
    let outside_span = ElementId(5);

    tree.add_root(page, "main");
    tree.add_child(page, widget, "div");
    tree.add_child(widget, inner_panel, "section");
    tree.add_class(inner_panel, "panel");
    tree.add_child(inner_panel, panel_span, "span");
    tree.add_child(page, outside_span, "span");

    // Implicit `@scope` owned by `widget`, containing a nested `@scope (.panel)`.
    let mut resolver = CssScopeResolver::new();
    resolver
        .parse_stylesheet(
            r#"
            @scope {
                span { font-size: 14px; }
                @scope (.panel) {
                    span { color: teal; }
                }
            }
            "#,
            Some(widget),
        )
        .unwrap();

    let inside = resolver.compute_style_map(panel_span, &tree, PseudoClassState::default());
    assert_eq!(inside.get("font-size"), Some("14px"));
    assert_eq!(inside.get("color"), Some("teal"));

    let outside = resolver.compute_style_map(outside_span, &tree, PseudoClassState::default());
    assert!(outside.is_empty());
}

// ============================================================================
// 6. Unified TopLayerUiEngine & Live DomTree Integration Tests
// ============================================================================

#[test]
fn test_unified_engine_overlay_auto_exit_retention_lifecycle() {
    let mut tree = build_sample_dom();
    let d1 = ElementId(20);
    let d1_ok = ElementId(21);
    tree.set_attr(d1, "open", "");

    let mut engine = TopLayerUiEngine::new();
    engine.dialogs.register_dialog(d1);
    engine.dialogs.set_overlay_mode(d1, OverlayMode::Auto);
    engine
        .starting_styles
        .parse_block(
            r#"
            @starting-style {
                dialog[open] { opacity: 0; }
            }
            "#,
        )
        .unwrap();

    let specs = engine
        .transition_planner
        .parse_transition_shorthand(
            "opacity 200ms linear, display 200ms allow-discrete, overlay 200ms allow-discrete",
        )
        .unwrap();

    let open_style = StylePropertyMap::new()
        .with("display", "block")
        .with("overlay", "auto")
        .with("opacity", "1");
    let closed_style = StylePropertyMap::new()
        .with("display", "none")
        .with("overlay", "none")
        .with("opacity", "0");

    // Open modal dialog -> entry transitions scheduled.
    let entry_trs = engine
        .open_modal_dialog_with_transitions(d1, open_style.clone(), &specs, &tree, &[d1_ok])
        .unwrap();
    assert!(entry_trs.iter().any(|t| t.property == "opacity"));
    assert!(engine.top_layer.contains_active(d1));

    // Close modal dialog -> `overlay: auto` retains it in top layer during exit animation!
    engine
        .close_modal_dialog_with_transitions(
            d1,
            Some("bye"),
            &open_style,
            &closed_style,
            &specs,
            &tree,
        )
        .unwrap();
    assert!(!engine.dialogs.is_open(d1));
    assert!(engine.top_layer.contains(d1)); // still physically in top layer!
    assert!(!engine.top_layer.contains_active(d1)); // marked pending_removal

    // Mid-exit (100ms): still retained in top layer!
    let finalized_mid = engine.tick(100.0);
    assert!(finalized_mid.is_empty());
    assert!(engine.top_layer.contains(d1));

    // Exit completes (200ms total): finalized and evicted from top layer!
    let finalized_end = engine.tick(100.0);
    assert_eq!(finalized_end, vec![d1]);
    assert!(!engine.top_layer.contains(d1));
}

#[test]
fn test_dom_tree_hierarchy_adapter_with_real_nirvana_dom() {
    let mut dom = DomTree::new();
    let doc = dom.root_id();
    let html = dom.create_element("html");
    let body = dom.create_element("body");
    let card = dom.create_element("div");
    dom.set_attribute(card, "class", "card").unwrap();
    let p = dom.create_element("p");
    dom.append_child(doc, html).unwrap();
    dom.append_child(html, body).unwrap();
    dom.append_child(body, card).unwrap();
    dom.append_child(card, p).unwrap();

    let hierarchy = DomTreeHierarchy::new(&dom);
    let card_id = ElementId::from_dom_id(card);
    let p_id = ElementId::from_dom_id(p);

    assert_eq!(hierarchy.parent(p_id), Some(card_id));
    assert!(hierarchy.has_class(card_id, "card"));
    assert_eq!(hierarchy.tag_name(p_id), Some("p"));

    let mut scope_resolver = CssScopeResolver::new();
    scope_resolver
        .parse_stylesheet("@scope (.card) { p { color: green; } }", None)
        .unwrap();
    let computed = scope_resolver.compute_style_map(p_id, &hierarchy, PseudoClassState::default());
    assert_eq!(computed.get("color"), Some("green"));
}
