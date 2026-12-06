//! Multi-tab session tests: isolation, eviction budget, and state survival.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::tabs::{MAX_LIVE_ENGINES, MAX_LIVE_FRAMEBUFFERS, TabId, TabManager};

const TALL_PAGE: &str = "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>Tall</title></head>\
<body><div style=\"height:6000px\">A very tall page for scrolling</div></body></html>";
const SHORT_PAGE: &str = "<!DOCTYPE html><html><head><meta name=\"viewport\" content=\"width=device-width\"><title>Short</title></head>\
<body><p>short page</p></body></html>";

fn data_url(html: &str) -> String {
    format!("data:text/html,{}", html.replace('\n', "").replace('#', "%23"))
}

fn engine(manager: &mut TabManager, id: TabId) -> &mut NirvanaEngine {
    manager
        .tab_mut(id)
        .and_then(|tab| tab.engine.as_mut())
        .expect("tab should be live")
}

fn load(manager: &mut TabManager, id: TabId, html: &str) {
    let url = data_url(html);
    let tab = manager.tab_mut(id).expect("tab exists");
    tab.engine
        .as_mut()
        .expect("tab is live")
        .navigate(&url)
        .expect("data: navigation should succeed");
    tab.commit_navigation();
}

#[test]
fn create_five_tabs_evicts_coldest_and_keeps_at_most_three_live_engines() {
    let mut manager = TabManager::new();
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(manager.create_tab(false, 320, 480));
    }

    assert_eq!(manager.len(), 5);
    assert_eq!(manager.live_engine_count(), MAX_LIVE_ENGINES);
    assert!(manager.live_engine_count() <= MAX_LIVE_ENGINES);
    assert_eq!(manager.frozen_count(), 2);
    // The two coldest tabs were frozen; the newest three keep their engines.
    assert!(manager.tab(ids[0]).unwrap().needs_restore());
    assert!(manager.tab(ids[1]).unwrap().needs_restore());
    for id in &ids[2..] {
        assert!(!manager.tab(*id).unwrap().needs_restore());
    }
    assert_eq!(manager.active_id(), Some(ids[4]));
    assert!(manager.framebuffers_held() <= MAX_LIVE_FRAMEBUFFERS);
}

#[test]
fn active_tab_is_never_evicted_by_the_budget() {
    let mut manager = TabManager::new();
    let first = manager.create_tab(false, 320, 480);
    for _ in 0..6 {
        let active = manager.create_tab(false, 320, 480);
        assert!(manager.tab(active).unwrap().is_live());
        assert!(manager.live_engine_count() <= MAX_LIVE_ENGINES);
    }
    // The first tab is the coldest tab of the whole session, so it was evicted;
    // the active tab never was.
    assert!(manager.tab(first).unwrap().needs_restore());
    assert!(manager.tab(manager.active_id().unwrap()).unwrap().is_live());
}

#[test]
fn scroll_offset_survives_a_tab_switch() {
    let mut manager = TabManager::new();
    let first = manager.create_tab(false, 400, 600);
    load(&mut manager, first, TALL_PAGE);
    engine(&mut manager, first).scroll_to(0.0, 420.0);
    let scrolled = engine(&mut manager, first).scroll_offset();
    assert!(scrolled.1 > 0.0);

    let second = manager.create_tab(false, 400, 600);
    let selection = manager.select(first);
    assert!(selection.found);
    assert!(!selection.needs_restore);

    assert_eq!(engine(&mut manager, first).scroll_offset(), scrolled);
    assert_eq!(engine(&mut manager, second).scroll_offset(), (0.0, 0.0));
}

#[test]
fn back_stack_survives_a_tab_switch() {
    let mut manager = TabManager::new();
    let first = manager.create_tab(false, 400, 600);
    load(&mut manager, first, TALL_PAGE);
    load(&mut manager, first, SHORT_PAGE);

    let tab = manager.tab(first).unwrap();
    assert_eq!(tab.history.len(), 2);
    assert!(tab.can_go_back());
    let title_before = tab.title.clone();
    let url_before = tab.url.clone();

    manager.create_tab(false, 400, 600);
    manager.select(first);

    let tab = manager.tab(first).unwrap();
    assert_eq!(tab.history.len(), 2);
    assert_eq!(tab.url, url_before);
    assert_eq!(tab.title, title_before);
    assert!(tab.can_go_back());
}

#[test]
fn history_back_and_forward_step_through_recorded_entries() {
    let mut manager = TabManager::new();
    let id = manager.create_tab(false, 400, 600);
    load(&mut manager, id, TALL_PAGE);
    let first_url = manager.tab(id).unwrap().url.clone();
    load(&mut manager, id, SHORT_PAGE);
    assert!(manager.tab(id).unwrap().can_go_back());

    assert!(manager.go_back(id));
    assert_eq!(manager.tab(id).unwrap().url, first_url);
    assert!(manager.tab(id).unwrap().can_go_forward());

    assert!(manager.go_forward(id));
    assert!(!manager.tab(id).unwrap().can_go_forward());
}

#[test]
fn manifest_json_lists_tabs_with_privacy_and_activity_flags() {
    let mut manager = TabManager::new();
    let normal = manager.create_tab(false, 320, 480);
    let private = manager.create_tab(true, 320, 480);

    let json = manager.list_json();
    assert!(json.contains(&format!("\"id\":{normal}")));
    assert!(json.contains(&format!("\"id\":{private}")));
    assert!(json.contains("\"isPrivate\":true"));
    assert!(json.contains(&format!("\"active\":{private}")));
    assert!(json.contains("\"maxLive\":3"));
    // Titles and URLs are JSON-escaped.
    manager.tab_mut(private).unwrap().title = "Quote \" and \\ slash".into();
    assert!(manager.list_json().contains("Quote \\\" and \\\\ slash"));
}

#[test]
fn private_tabs_use_a_jar_isolated_from_the_shared_jar() {
    let mut manager = TabManager::new();
    let normal_a = manager.create_tab(false, 320, 480);
    let normal_b = manager.create_tab(false, 320, 480);
    let private = manager.create_tab(true, 320, 480);

    let shared_a = manager.tab(normal_a).unwrap().engine.as_ref().unwrap().cookie_jar();
    let shared_b = manager.tab(normal_b).unwrap().engine.as_ref().unwrap().cookie_jar();
    let private_jar = manager.tab(private).unwrap().engine.as_ref().unwrap().cookie_jar();

    assert!(std::rc::Rc::ptr_eq(&shared_a, &shared_b));
    assert!(!std::rc::Rc::ptr_eq(&shared_a, &private_jar));

    // A cookie written through the private jar never reaches the shared jar.
    let cookie = nirvana_net::cookie::parse_set_cookie("private=1", "example.com", "/")
        .expect("cookie parses");
    private_jar.borrow_mut().add_cookie(cookie);
    assert_eq!(private_jar.borrow().all_cookies().len(), 1);
    assert_eq!(shared_a.borrow().all_cookies().len(), 0);

    // Switching the tab to normal makes it share the session jar again.
    manager.set_private(private, false);
    assert!(!manager.tab(private).unwrap().is_private);
    manager.restore(private).unwrap();
    let reattached = manager.tab(private).unwrap().engine.as_ref().unwrap().cookie_jar();
    assert!(std::rc::Rc::ptr_eq(&shared_a, &reattached));
}

#[test]
fn set_private_on_a_loaded_tab_marks_it_for_a_restore() {
    let mut manager = TabManager::new();
    let id = manager.create_tab(false, 320, 480);
    load(&mut manager, id, SHORT_PAGE);

    assert!(manager.set_private(id, true));
    let tab = manager.tab(id).unwrap();
    assert!(tab.is_private);
    assert!(tab.needs_restore());
    assert!(!tab.is_live());
    let url = tab.url.clone();
    assert_eq!(manager.restore(id).unwrap(), Some(url));
}

#[test]
fn evicted_tab_serializes_scroll_and_restores_it_after_renavigating() {
    let mut manager = TabManager::new();
    let victim = manager.create_tab(false, 400, 600);
    load(&mut manager, victim, TALL_PAGE);
    engine(&mut manager, victim).scroll_to(0.0, 350.0);
    let saved_url = manager.tab(victim).unwrap().url.clone();

    // Three further tabs push the session past the live-engine budget.
    let _a = manager.create_tab(false, 300, 300);
    let _b = manager.create_tab(false, 300, 300);
    let _c = manager.create_tab(false, 300, 300);
    assert!(manager.tab(victim).unwrap().needs_restore());
    assert_eq!(manager.tab(victim).unwrap().saved_scroll.1, 350.0);
    assert_eq!(manager.tab(victim).unwrap().url, saved_url);

    let selection = manager.select(victim);
    assert!(selection.needs_restore);
    let url = manager.restore(victim).unwrap().expect("restore needs a re-navigation");
    assert_eq!(url, saved_url);
    assert!(manager.tab(victim).unwrap().is_live());

    let page_url = data_url(TALL_PAGE);
    engine(&mut manager, victim).navigate(&page_url).expect("re-navigation");
    manager.commit_navigation(victim);
    assert_eq!(engine(&mut manager, victim).scroll_offset().1, 350.0);
}

#[test]
fn restore_is_idempotent_for_live_tabs() {
    let mut manager = TabManager::new();
    let id = manager.create_tab(false, 320, 480);
    assert_eq!(manager.restore(id).unwrap(), None);
    assert!(manager.tab(id).unwrap().is_live());
}

#[test]
fn selecting_a_tab_releases_every_other_framebuffer() {
    let mut manager = TabManager::new();
    let mut ids = Vec::new();
    for _ in 0..4 {
        let id = manager.create_tab(false, 320, 480);
        load(&mut manager, id, SHORT_PAGE);
        manager.render_all();
        ids.push(id);
    }

    for id in &ids {
        manager.select(*id);
        if manager.tab(*id).unwrap().needs_restore() {
            manager.restore(*id).unwrap();
            manager
                .tab_mut(*id)
                .unwrap()
                .engine
                .as_mut()
                .unwrap()
                .ensure_framebuffer();
        }
        assert!(manager.framebuffers_held() <= MAX_LIVE_FRAMEBUFFERS);
        for other in &ids {
            let has_frame = manager
                .tab(*other)
                .and_then(|t| t.engine.as_ref())
                .map(NirvanaEngine::has_framebuffer)
                .unwrap_or(false);
            assert_eq!(has_frame, other == id, "only the active tab may keep a framebuffer");
        }
    }
}

#[test]
fn close_tab_selects_a_neighbour_and_updates_the_count() {
    let mut manager = TabManager::new();
    let a = manager.create_tab(false, 320, 480);
    let b = manager.create_tab(false, 320, 480);
    let c = manager.create_tab(false, 320, 480);

    assert_eq!(manager.close_tab(b), Some(c));
    assert_eq!(manager.len(), 2);
    assert_eq!(manager.active_id(), Some(c));
    assert_eq!(manager.close_tab(a), Some(c));
    assert_eq!(manager.len(), 1);
    assert_eq!(manager.close_tab(c), None);
    assert!(manager.is_empty());
}

#[test]
fn close_all_empties_the_session() {
    let mut manager = TabManager::new();
    manager.create_tab(false, 320, 480);
    manager.create_tab(true, 320, 480);
    manager.close_all();
    assert!(manager.is_empty());
    assert_eq!(manager.active_id(), None);
    assert_eq!(manager.list_json(), "{\"active\":0,\"maxLive\":3,\"tabs\":[]}");
}

#[test]
fn handle_zero_resolves_the_active_tab_and_unknown_ids_resolve_nothing() {
    let mut manager = TabManager::new();
    let first = manager.create_tab(false, 320, 480);
    let second = manager.create_tab(false, 320, 480);

    assert_eq!(manager.resolve(0).map(|t| t.id), Some(second));
    assert_eq!(manager.resolve(second).map(|t| t.id), Some(second));
    assert!(manager.resolve(9_999).is_none());
    assert!(manager.resolve_mut(9_999).is_none());

    manager.select(first);
    assert_eq!(manager.resolve(0).map(|t| t.id), Some(first));
}

#[test]
fn clear_data_clears_private_jar_without_touching_the_shared_jar() {
    let mut manager = TabManager::new();
    let shared = manager.create_tab(false, 320, 480);
    let private = manager.create_tab(true, 320, 480);
    load(&mut manager, private, SHORT_PAGE);
    let _ = engine(&mut manager, private).evaluate_js("document.cookie = 'k=v; path=/';");
    let shared_jar = manager.tab(shared).unwrap().engine.as_ref().unwrap().cookie_jar();
    let cookie = nirvana_net::cookie::parse_set_cookie("shared=1", "example.com", "/")
        .expect("cookie parses");
    shared_jar.borrow_mut().add_cookie(cookie);

    assert!(manager.clear_data(private));
    let private_jar = manager.tab(private).unwrap().engine.as_ref().unwrap().cookie_jar();
    assert_eq!(private_jar.borrow().all_cookies().len(), 0);
    assert_eq!(shared_jar.borrow().all_cookies().len(), 1);

    assert!(manager.clear_data(shared));
    assert_eq!(shared_jar.borrow().all_cookies().len(), 0);
}

#[test]
fn set_viewport_is_used_when_an_evicted_tab_is_rebuilt() {
    let mut manager = TabManager::new();
    let victim = manager.create_tab(false, 320, 480);
    manager.create_tab(false, 320, 480);
    manager.create_tab(false, 320, 480);
    manager.create_tab(false, 320, 480);
    assert!(manager.tab(victim).unwrap().needs_restore());

    manager.set_viewport(720, 1280);
    manager.restore(victim).unwrap();
    assert_eq!(
        manager.tab(victim).unwrap().engine.as_ref().unwrap().dimensions(),
        (720, 1280)
    );
}

#[test]
fn released_framebuffer_is_rebuilt_on_demand_and_keeps_scroll() {
    let mut engine = NirvanaEngine::new(200, 300);
    engine.load_html("<p>hello</p>", None);
    engine.render();
    assert!(engine.has_framebuffer());
    let scroll = engine.scroll_offset();

    engine.release_framebuffer();
    assert!(!engine.has_framebuffer());
    assert!(engine.pixels().is_empty());
    assert_eq!(engine.scroll_offset(), scroll);

    engine.ensure_framebuffer();
    assert_eq!(engine.pixels().len(), 200 * 300 * 4);
}
