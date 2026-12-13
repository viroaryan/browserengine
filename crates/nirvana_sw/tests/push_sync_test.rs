//! Integration tests for `nirvana_sw::push_sync` (W3C Push API, VAPID P-256,
//! Background Sync, Periodic Background Sync, and Navigation Preload).
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use nirvana_sw::{
    DeviceEnvironment, NAVIGATION_PRELOAD_HEADER_NAME, NavigationPreloadManager,
    NavigationPreloadStatus, PeriodicSyncConfig, PeriodicSyncManager, PreloadResponse,
    PushDeliveryHeaders, PushEncryptionKeyName, PushManager, PushManagerConfig,
    PushPermissionState, PushSubscriptionOptions, PushSyncHub, PushUrgency, SwError, SyncConfig,
    SyncManager, SyncState, VapidKey, base64url_decode, base64url_encode,
    parse_and_validate_vapid_auth, validate_p256_uncompressed_point,
};

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_sw_dir(tag: &str) -> PathBuf {
    let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let p = std::env::temp_dir().join(format!("nirvana_sw_{tag}_{pid}_{n}"));
    let _ = std::fs::create_dir_all(&p);
    p
}

#[test]
fn test_vapid_p256_uncompressed_point_and_rfc8292_auth_validation() {
    // Base64URL roundtrip
    let sample = b"\x04hello-vapid-test\xff\x00\xfe";
    let enc = base64url_encode(sample);
    assert!(!enc.contains('='));
    assert_eq!(base64url_decode(&enc).unwrap(), sample);

    // NIST P-256 generator G and scalar multiples must validate as on-curve
    let g = VapidKey::p256_generator();
    assert_eq!(g.as_bytes()[0], 0x04);
    assert_eq!(VapidKey::from_base64url(&g.to_base64url()).unwrap(), g);

    let k2 = VapidKey::from_test_scalar(2);
    let k7 = VapidKey::from_test_scalar(7);
    assert_ne!(k2, k7);
    assert!(validate_p256_uncompressed_point(k2.as_bytes()).is_ok());
    assert!(validate_p256_uncompressed_point(k7.as_bytes()).is_ok());

    // Reject wrong length
    assert!(VapidKey::from_bytes(&[0x04; 33]).is_err());

    // Reject compressed SEC1 prefix 0x02 / 0x03
    let mut bad_prefix = *g.as_bytes();
    bad_prefix[0] = 0x02;
    assert!(VapidKey::from_bytes(&bad_prefix).is_err());

    // Reject off-curve point (flip 1 bit in Y)
    let mut off_curve = *g.as_bytes();
    off_curve[64] ^= 0x01;
    assert!(VapidKey::from_bytes(&off_curve).is_err());

    // Reject coordinate >= prime p (all 0xFF)
    let mut overflow_x = [0xFFu8; 65];
    overflow_x[0] = 0x04;
    assert!(VapidKey::from_bytes(&overflow_x).is_err());

    // RFC 8292 VAPID Authorization header parsing & claims validation
    let now = 1_700_000_000u64;
    let hdr_b64 = base64url_encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims_b64 = base64url_encode(
        format!(
            r#"{{"aud":"https://push.nirvana.invalid","exp":{},"sub":"mailto:ops@example.com"}}"#,
            now + 3600
        )
        .as_bytes(),
    );
    let sig_b64 = base64url_encode(&[0xABu8; 64]);
    let auth_header = format!("vapid t={hdr_b64}.{claims_b64}.{sig_b64}, k={}", k7.to_base64url());

    let parsed =
        parse_and_validate_vapid_auth(&auth_header, "https://push.nirvana.invalid", now).unwrap();
    assert_eq!(parsed.public_key, k7);
    assert_eq!(parsed.audience, "https://push.nirvana.invalid");
    assert_eq!(parsed.subject.as_deref(), Some("mailto:ops@example.com"));

    // Audience mismatch rejected
    assert!(parse_and_validate_vapid_auth(&auth_header, "https://wrong.invalid", now).is_err());
    // Expired JWT rejected
    assert!(
        parse_and_validate_vapid_auth(&auth_header, "https://push.nirvana.invalid", now + 4000)
            .is_err()
    );
}

#[test]
fn test_push_manager_lifecycle_vapid_expiry_rotation_and_persistence() {
    let dir = temp_sw_dir("push_persist");
    let origin = "https://app.example";
    let scope = "https://app.example/";
    let vapid_a = VapidKey::from_test_scalar(11);
    let vapid_b = VapidKey::from_test_scalar(23);

    let mut pm = PushManager::new(PushManagerConfig {
        default_ttl_ms: Some(10_000),
        require_user_visible_only: true,
        max_silent_push_violations: 2,
        ..PushManagerConfig::default()
    });

    let opts_a = PushSubscriptionOptions {
        user_visible_only: true,
        application_server_key: Some(vapid_a.clone()),
    };

    // Permission prompt -> subscribe rejected
    assert_eq!(pm.permission_state(origin, &opts_a).unwrap(), PushPermissionState::Prompt);
    assert!(matches!(
        pm.subscribe(scope, origin, opts_a.clone(), 1_000),
        Err(SwError::SecurityError(_))
    ));

    // userVisibleOnly: false -> SecurityError
    assert!(matches!(
        pm.subscribe(
            scope,
            origin,
            PushSubscriptionOptions { user_visible_only: false, application_server_key: None },
            1_000
        ),
        Err(SwError::SecurityError(_))
    ));

    // Grant permission and subscribe
    pm.set_permission(origin, PushPermissionState::Granted);
    let sub1 = pm.subscribe(scope, origin, opts_a.clone(), 1_000).unwrap();
    assert!(sub1.endpoint.starts_with("https://push.nirvana.invalid/v1/sub/"));
    assert_eq!(sub1.expiration_time_ms, Some(11_000));
    assert!(validate_p256_uncompressed_point(sub1.get_key(PushEncryptionKeyName::P256dh)).is_ok());
    assert_eq!(sub1.get_key(PushEncryptionKeyName::Auth).len(), 16);

    // Idempotent re-subscribe with identical options returns same subscription
    let sub1_again = pm.subscribe(scope, origin, opts_a.clone(), 2_000).unwrap();
    assert_eq!(sub1_again.endpoint, sub1.endpoint);

    // Re-subscribe with different VAPID key -> InvalidStateError
    let opts_b = PushSubscriptionOptions {
        user_visible_only: true,
        application_server_key: Some(vapid_b),
    };
    assert!(matches!(
        pm.subscribe(scope, origin, opts_b, 2_000),
        Err(SwError::InvalidStateError(_))
    ));

    // Deliver push with RFC 8030 topic collapsing & VAPID check
    let hdr_b64 = base64url_encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims_b64 = base64url_encode(
        br#"{"aud":"https://push.nirvana.invalid","exp":1700003600,"sub":"https://app.example"}"#,
    );
    let sig_b64 = base64url_encode(&[0x55u8; 64]);
    let auth_str = format!("vapid t={hdr_b64}.{claims_b64}.{sig_b64}, k={}", vapid_a.to_base64url());
    let auth = parse_and_validate_vapid_auth(&auth_str, "https://push.nirvana.invalid", 1_700_000_000).unwrap();

    let delivery_hdrs = PushDeliveryHeaders { ttl_secs: 600, urgency: PushUrgency::High, topic: None }
        .with_topic("inbox-update")
        .unwrap();
    pm.deliver_push_with_headers(scope, Some(b"msg-1".to_vec()), &delivery_hdrs, Some(&auth), 3_000)
        .unwrap();
    // Second message with same topic collapses the queued first one
    pm.deliver_push_with_headers(scope, Some(b"msg-2".to_vec()), &delivery_hdrs, Some(&auth), 3_500)
        .unwrap();
    let ev = pm.pop_pending_event().unwrap();
    assert_eq!(ev.data.as_ref().unwrap().text(), "msg-2");
    assert!(pm.pop_pending_event().is_none());

    // Key rotation emits PushSubscriptionChangeEvent with fresh endpoint & p256dh
    let rotated = pm.rotate_subscription(scope, 4_000).unwrap();
    assert_ne!(
        rotated.old_subscription.as_ref().unwrap().endpoint,
        rotated.new_subscription.as_ref().unwrap().endpoint
    );
    assert_ne!(
        rotated.old_subscription.as_ref().unwrap().p256dh_key,
        rotated.new_subscription.as_ref().unwrap().p256dh_key
    );

    // Silent push violation budget revokes after 2 violations
    assert!(!pm.record_push_visibility(scope, false).unwrap());
    assert!(pm.record_push_visibility(scope, false).unwrap());
    assert!(pm.get_subscription(scope, 5_000).is_none());

    // Persistence roundtrip via PushSyncHub
    {
        let mut hub = PushSyncHub::persistent(&dir).unwrap();
        hub.push.set_permission(origin, PushPermissionState::Granted);
        hub.push.subscribe(scope, origin, opts_a.clone(), 10_000).unwrap();
        hub.save().unwrap();
    }
    {
        let mut reloaded = PushSyncHub::persistent(&dir).unwrap();
        let sub = reloaded.push.get_subscription(scope, 10_500).unwrap();
        assert_eq!(sub.options.application_server_key, Some(vapid_a));
        // Expiry pruning far in future
        assert_eq!(reloaded.push.prune_expired(u64::MAX - 1), 1);
        assert_eq!(reloaded.push.subscription_count(), 0);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_background_sync_dedup_exponential_backoff_and_last_chance() {
    let mut sm = SyncManager::new(SyncConfig {
        max_attempts: 3,
        base_backoff_ms: 1_000,
        max_backoff_ms: 10_000,
    });
    let scope = "https://sync.example/";
    let origin = "https://sync.example";

    // Register & tag deduplication
    assert!(sm.register(scope, origin, "outbox-flush", 100).unwrap());
    assert!(!sm.register(scope, origin, "outbox-flush", 150).unwrap());
    assert!(sm.register(scope, origin, "analytics", 150).unwrap());
    assert_eq!(sm.get_tags(scope), vec!["analytics".to_string(), "outbox-flush".to_string()]);

    // Offline -> nothing fires
    assert!(sm.poll_due(200, false).is_empty());

    // Online -> both fire (attempt 1, last_chance = false)
    let events = sm.poll_due(200, true);
    assert_eq!(events.len(), 2);
    assert!(!events[0].last_chance);
    assert_eq!(events[0].attempt, 1);

    // Analytics succeeds immediately
    assert!(sm.mark_succeeded(scope, "analytics"));

    // Outbox fails attempt 1 -> backoff = 1,000ms (next at 1,200)
    assert_eq!(sm.mark_failed(scope, "outbox-flush", "503", 200), Some(1_200));
    assert!(sm.poll_due(1_199, true).is_empty());

    // Attempt 2 at 1,200 -> fails -> backoff = 2,000ms (next at 3,200)
    let ev2 = sm.poll_due(1_200, true);
    assert_eq!(ev2.len(), 1);
    assert_eq!(ev2[0].attempt, 2);
    assert!(!ev2[0].last_chance);
    assert_eq!(sm.mark_failed(scope, "outbox-flush", "503", 1_200), Some(3_200));

    // Attempt 3 at 3,200 -> last_chance == true!
    let ev3 = sm.poll_due(3_200, true);
    assert_eq!(ev3.len(), 1);
    assert_eq!(ev3[0].attempt, 3);
    assert!(ev3[0].last_chance);

    // Failing final attempt returns None and transitions to Failed (no longer in active tags)
    assert_eq!(sm.mark_failed(scope, "outbox-flush", "503", 3_200), None);
    assert_eq!(sm.get_registration(scope, "outbox-flush").unwrap().state, SyncState::Failed);
    assert!(sm.get_tags(scope).is_empty());
}

#[test]
fn test_periodic_sync_min_interval_and_budget_throttling() {
    let mut psm = PeriodicSyncManager::new(PeriodicSyncConfig {
        min_platform_interval_ms: 10_000,
        min_engagement_score: 20.0,
        budget_window_ms: 100_000,
        max_fires_per_window: 2,
    });
    let scope = "https://news.example/";
    let origin = "https://news.example";

    // Low engagement rejected
    psm.set_engagement_score(origin, 5.0);
    assert!(matches!(
        psm.register(scope, origin, "feed", 1_000, 0),
        Err(SwError::SecurityError(_))
    ));

    // High engagement (>= 80 => 1x multiplier), requested 1_000 clamped to platform floor 10_000
    psm.set_engagement_score(origin, 85.0);
    let reg = psm.register(scope, origin, "feed", 1_000, 0).unwrap();
    assert_eq!(reg.effective_interval_ms, 10_000);
    assert_eq!(reg.next_fire_at_ms, 10_000);

    // Not due yet at 9_999
    assert!(psm.poll_due(9_999, true).is_empty());

    // Fire #1 at 10_000
    let f1 = psm.poll_due(10_000, true);
    assert_eq!(f1.len(), 1);
    assert_eq!(f1[0].fire_count, 1);
    assert_eq!(psm.remaining_budget(origin, 10_000), 1);

    // Fire #2 at 20_000 (exhausts 2-fire budget in 100_000ms window)
    let f2 = psm.poll_due(20_000, true);
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0].fire_count, 2);
    assert_eq!(psm.remaining_budget(origin, 20_000), 0);

    // Due at 30_000, but budget exhausted -> throttled!
    assert!(psm.poll_due(30_000, true).is_empty());

    // After budget window slides past 10_000 (at 110_001), budget opens and fires again!
    let f3 = psm.poll_due(110_001, true);
    assert_eq!(f3.len(), 1);
    assert_eq!(f3[0].fire_count, 3);

    // Unregister removes tag
    assert!(psm.unregister(scope, "feed"));
    assert!(psm.get_tags(scope).is_empty());
}

#[test]
fn test_navigation_preload_and_unified_hub_scheduler() {
    let mut npm = NavigationPreloadManager::new();
    let scope = "https://shop.example/";
    let origin = "https://shop.example";
    npm.track_scope_origin(scope, origin);

    // Requires active worker
    assert!(matches!(npm.enable(scope, false), Err(SwError::InvalidStateError(_))));

    npm.enable(scope, true).unwrap();
    assert!(npm.get_state(scope).enabled);
    assert_eq!(npm.get_state(scope).header_value, "true");

    // Reject CRLF header injection
    assert!(matches!(
        npm.set_header_value(scope, "abc\r\nEvil: 1", true),
        Err(SwError::TypeError(_))
    ));

    npm.set_header_value(scope, "v2-shell-cache", true).unwrap();
    let plan = npm
        .prepare_navigation_preload(
            scope,
            "https://shop.example/product/42",
            &[
                ("Accept".into(), "text/html".into()),
                (NAVIGATION_PRELOAD_HEADER_NAME.into(), "stale".into()),
            ],
        )
        .unwrap();

    // Stale header replaced with active NavigationPreload header value
    let preload_hdrs: Vec<&str> = plan
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(NAVIGATION_PRELOAD_HEADER_NAME))
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(preload_hdrs, vec!["v2-shell-cache"]);

    // Preload handle lifecycle
    assert_eq!(plan.handle.status(), NavigationPreloadStatus::Pending);
    assert!(plan.handle.resolve(PreloadResponse {
        status: 200,
        headers: vec![("Content-Type".into(), "text/html".into())],
        body: b"<h1>Product 42</h1>".to_vec(),
    }));
    assert!(matches!(plan.handle.status(), NavigationPreloadStatus::Resolved(_)));
    // Cannot cancel after resolved
    assert!(!plan.handle.cancel());

    // Unified PushSyncHub scheduler_tick respects metered/battery-saver for periodic sync
    let mut hub = PushSyncHub::in_memory();
    hub.sync.register(scope, origin, "cart-sync", 0).unwrap();
    hub.periodic_sync.set_engagement_score(origin, 90.0);
    hub.periodic_sync.register(scope, origin, "catalog-refresh", 0, 0).unwrap();

    let far_future = 100_000_000u64;
    let tick_metered = hub.scheduler_tick(
        far_future,
        DeviceEnvironment { is_online: true, is_metered: true, low_battery_saver: false },
    );
    assert_eq!(tick_metered.sync_events.len(), 1);
    assert!(tick_metered.periodic_sync_events.is_empty(), "periodic sync deferred on metered network");

    let tick_wifi = hub.scheduler_tick(
        far_future,
        DeviceEnvironment { is_online: true, is_metered: false, low_battery_saver: false },
    );
    assert_eq!(tick_wifi.periodic_sync_events.len(), 1);

    // clear_origin wipes all 4 subsystems
    hub.clear_origin(origin);
    assert!(hub.sync.get_tags(scope).is_empty());
    assert!(hub.periodic_sync.get_tags(scope).is_empty());
}
