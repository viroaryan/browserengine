//! Integration tests for Phase 9/10 Part B: Android Autofill, Credential Manager /
//! WebAuthn Passkeys, Chrome Autoplay Policy & MEI, HTML User Activation,
//! Fullscreen / Orientation / Auto-PiP, Tab UX, and live `NirvanaEngine` wiring.

use nirvana_engine::autofill_media_ux::*;
use nirvana_engine::NirvanaEngine;

fn make_field(
    node_id: u64,
    form_id: Option<u64>,
    input_type: &str,
    name: &str,
    autocomplete: &str,
) -> FormFieldDescriptor {
    FormFieldDescriptor {
        node_id,
        form_id,
        tag_name: "input".to_string(),
        input_type: input_type.to_string(),
        name: name.to_string(),
        id: name.to_string(),
        autocomplete: autocomplete.to_string(),
        is_visible: true,
        bounds: FieldRect {
            x: 16.0,
            y: (node_id as f32) * 56.0,
            width: 360.0,
            height: 48.0,
        },
        ..FormFieldDescriptor::default()
    }
}

#[test]
fn test_autocomplete_token_grammar_and_android_hints() {
    let parsed = ParsedAutocomplete::parse("section-checkout shipping home tel");
    assert!(parsed.is_valid);
    assert_eq!(parsed.section.as_deref(), Some("section-checkout"));
    assert_eq!(parsed.address_kind, Some(AutocompleteAddressKind::Shipping));
    assert_eq!(parsed.contact_kind, Some(AutocompleteContactKind::Home));
    assert_eq!(parsed.token, AutocompleteToken::Tel);
    assert!(!parsed.webauthn_conditional);
    assert_eq!(parsed.token.android_autofill_hint(), Some("phoneNumber"));

    let passkey_user = ParsedAutocomplete::parse("username webauthn");
    assert!(passkey_user.is_valid);
    assert_eq!(passkey_user.token, AutocompleteToken::Username);
    assert!(passkey_user.webauthn_conditional);

    // Contact prefix on non-contact field must be rejected per WHATWG grammar.
    let invalid = ParsedAutocomplete::parse("work postal-code");
    assert!(!invalid.is_valid);

    assert_eq!(
        AutocompleteToken::OneTimeCode.android_autofill_hint(),
        Some("smsOTPCode")
    );
    assert!(AutocompleteToken::CcCsc.is_sensitive());
    assert!(AutocompleteToken::CurrentPassword.is_sensitive());
    assert!(!AutocompleteToken::Email.is_sensitive());
}

#[test]
fn test_autofill_classifier_heuristics_and_form_context() {
    let classifier = AutofillFieldClassifier::new();
    let fields = vec![
        FormFieldDescriptor {
            node_id: 1,
            form_id: Some(10),
            tag_name: "input".into(),
            input_type: "text".into(),
            name: "account_field".into(),
            is_visible: true,
            ..Default::default()
        },
        FormFieldDescriptor {
            node_id: 2,
            form_id: Some(10),
            tag_name: "input".into(),
            input_type: "password".into(),
            name: "pw1".into(),
            is_visible: true,
            ..Default::default()
        },
        FormFieldDescriptor {
            node_id: 3,
            form_id: Some(10),
            tag_name: "input".into(),
            input_type: "password".into(),
            name: "pw2".into(),
            is_visible: true,
            ..Default::default()
        },
        FormFieldDescriptor {
            node_id: 4,
            form_id: Some(11),
            tag_name: "input".into(),
            input_type: "text".into(),
            name: "card_number".into(),
            is_visible: true,
            ..Default::default()
        },
        FormFieldDescriptor {
            node_id: 5,
            form_id: Some(11),
            tag_name: "input".into(),
            input_type: "text".into(),
            name: "code".into(),
            max_length: Some(3),
            is_visible: true,
            ..Default::default()
        },
        FormFieldDescriptor {
            node_id: 6,
            form_id: Some(12),
            tag_name: "input".into(),
            input_type: "tel".into(),
            name: "sms_otp".into(),
            placeholder: "6-digit verification code".into(),
            inputmode: "numeric".into(),
            max_length: Some(6),
            is_visible: true,
            ..Default::default()
        },
    ];

    let cls = classifier.classify_form(&fields);
    assert_eq!(cls[0].token, AutocompleteToken::Username);
    assert_eq!(cls[0].source, ClassificationSource::FormContextInference);
    assert_eq!(cls[1].token, AutocompleteToken::NewPassword);
    assert_eq!(cls[2].token, AutocompleteToken::NewPassword);
    assert_eq!(cls[3].token, AutocompleteToken::CcNumber);
    assert_eq!(cls[4].token, AutocompleteToken::CcCsc);
    assert_eq!(cls[5].token, AutocompleteToken::OneTimeCode);
}

#[test]
fn test_luhn_card_validation_network_detection_and_expiry() {
    assert!(luhn_validate("4111 1111 1111 1111"));
    assert!(luhn_validate("3782-822463-10005"));
    assert!(!luhn_validate("4111 1111 1111 1112"));
    assert!(!luhn_validate("0000 0000 0000 0000"));
    assert!(!luhn_validate("12345"));

    assert_eq!(CardNetwork::detect("4111111111111111"), CardNetwork::Visa);
    assert_eq!(
        CardNetwork::detect("5500000000000004"),
        CardNetwork::Mastercard
    );
    assert_eq!(CardNetwork::detect("378282246310005"), CardNetwork::Amex);
    assert_eq!(CardNetwork::Amex.expected_csc_len(), 4);
    assert_eq!(CardNetwork::Visa.expected_csc_len(), 3);

    assert_eq!(format_card_number("378282246310005"), "3782 822463 10005");
    assert_eq!(mask_card_number("4111111111114242"), "•••• 4242");

    assert_eq!(parse_card_expiry("09/29"), Some((9, 2029)));
    assert_eq!(parse_card_expiry("2028-12"), Some((12, 2028)));
    assert_eq!(parse_card_expiry("13/28"), None);
}

#[test]
fn test_autofill_view_structure_json_and_fill_commit_flow() {
    let mut engine = AutofillEngine::new();
    engine.upsert_profile(AutofillProfile {
        id: "home".into(),
        label: "Home".into(),
        full_name: "Ada Lovelace".into(),
        email: "ada@example.com".into(),
        phone: "+1-555-0100".into(),
        street_address: "10 Downing St".into(),
        postal_code: "SW1A 2AA".into(),
        ..Default::default()
    });
    engine.upsert_login(SavedLoginProfile {
        id: "login-1".into(),
        origin: "https://accounts.example.com".into(),
        username: "ada@example.com".into(),
        password: "super-secret-password".into(),
        last_used_ms: 1_000,
    });

    let mut pw_field = make_field(2, Some(1), "password", "pass", "current-password");
    pw_field.value = "should-not-leak".into();
    let fields = vec![
        make_field(1, Some(1), "email", "user", "username webauthn"),
        pw_field,
    ];

    let tree = engine.build_view_structure("https://accounts.example.com/login", &fields, Some(1));
    let json = tree.to_android_json();
    assert!(json.contains("\"webDomain\":\"accounts.example.com\""));
    assert!(json.contains("\"webauthn\""));
    assert!(json.contains("\"isSensitive\":true"));
    assert!(!json.contains("should-not-leak"));

    // Same-origin login fill succeeds.
    engine.begin_session("https://accounts.example.com", fields.clone(), Some(1));
    let fills = engine.fill_login("login-1").expect("same-origin fill");
    assert_eq!(fills.len(), 2);
    assert_eq!(fills[0].value, "ada@example.com");
    assert_eq!(fills[1].value, "super-secret-password");

    // Cross-origin login fill must be rejected.
    engine.begin_session("https://evil.example.net", fields, Some(1));
    assert!(engine.fill_login("login-1").is_err());

    // Origin-bound WebOTP SMS parser.
    let sms = "Your verification code is 739104.\n\n@accounts.example.com #739104";
    assert_eq!(
        parse_web_otp_sms(sms, "https://accounts.example.com/2fa").as_deref(),
        Some("739104")
    );
    assert_eq!(parse_web_otp_sms(sms, "https://phishing.example.org"), None);
}

#[test]
fn test_sha256_base64url_and_cose_key_primitives() {
    // NIST SHA-256("abc") test vector.
    let digest = sha256(b"abc");
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let sample = b"\x00\x01\x02\xfe\xffhello-passkey";
    let encoded = base64url_encode(sample);
    assert!(!encoded.contains('='));
    assert_eq!(base64url_decode(&encoded).unwrap(), sample);

    let x = [0x11u8; 32];
    let y = [0x22u8; 32];
    let cbor = encode_es256_cose_key(&x, &y);
    let (parsed, consumed) = parse_cose_public_key(&cbor).unwrap();
    assert_eq!(consumed, cbor.len());
    assert_eq!(parsed.kty, 2);
    assert_eq!(parsed.alg, CoseAlgorithm::Es256);
    assert_eq!(parsed.crv, Some(1));
    assert_eq!(parsed.x, x);
    assert_eq!(parsed.y, y);
}

#[test]
fn test_webauthn_rp_id_origin_matching_rules() {
    assert_eq!(
        verify_rp_id_for_origin("https://login.example.com", "example.com").unwrap(),
        "example.com"
    );
    assert_eq!(
        verify_rp_id_for_origin("https://example.com:8443", "example.com").unwrap(),
        "example.com"
    );
    assert_eq!(
        verify_rp_id_for_origin("http://localhost:3000", "localhost").unwrap(),
        "localhost"
    );
    // Reject non-HTTPS non-localhost.
    assert!(verify_rp_id_for_origin("http://example.com", "example.com").is_err());
    // Reject public suffix.
    assert!(verify_rp_id_for_origin("https://app.github.io", "github.io").is_err());
    assert!(verify_rp_id_for_origin("https://shop.co.uk", "co.uk").is_err());
    // Reject unrelated domain or non-dot-boundary suffix.
    assert!(verify_rp_id_for_origin("https://notexample.com", "example.com").is_err());
    assert!(verify_rp_id_for_origin("https://a.example.com", "b.example.com").is_err());
}

#[test]
fn test_webauthn_passkey_create_and_get_end_to_end() {
    let mut bridge = CredentialManagerBridge::new();
    let create_opts = PublicKeyCreationOptions {
        rp_id: "example.com".into(),
        rp_name: "Example Corp".into(),
        user_id: vec![1, 2, 3, 4, 5, 6, 7, 8],
        user_name: "ada@example.com".into(),
        user_display_name: "Ada Lovelace".into(),
        challenge: vec![0xAB; 32],
        pub_key_cred_params: vec![CoseAlgorithm::Es256, CoseAlgorithm::Rs256],
        timeout_ms: 60_000,
        exclude_credentials: Vec::new(),
        authenticator_attachment: Some(AuthenticatorAttachment::Platform),
        resident_key: ResidentKeyRequirement::Required,
        user_verification: UserVerificationRequirement::Required,
        attestation: AttestationConveyance::None,
    };

    let (create_id, create_json) = bridge
        .begin_create("https://auth.example.com", create_opts, 1_000)
        .expect("begin_create");
    assert!(create_json.contains("\"id\":\"example.com\""));
    assert!(create_json.contains("\"residentKey\":\"required\""));

    let sim_create = bridge
        .simulate_platform_create(create_id, true, true)
        .expect("simulate_platform_create");
    let passkey = bridge
        .complete_create(create_id, sim_create, 1_500)
        .expect("complete_create");
    assert_eq!(passkey.rp_id, "example.com");
    assert_eq!(passkey.algorithm, CoseAlgorithm::Es256);
    assert!(passkey.backup_eligible && passkey.backup_state);
    assert_eq!(bridge.passkeys_for_rp("example.com").len(), 1);

    // Authentication (get) ceremony with monotonic sign_count = 2.
    let get_opts = PublicKeyRequestOptions {
        rp_id: "example.com".into(),
        challenge: vec![0xCD; 32],
        timeout_ms: 60_000,
        allow_credentials: vec![passkey.credential_id.clone()],
        user_verification: UserVerificationRequirement::Required,
        mediation: MediationRequirement::Conditional,
    };
    let (get_id, get_json) = bridge
        .begin_get("https://auth.example.com", get_opts, 2_000)
        .expect("begin_get");
    assert!(get_json.contains("\"mediation\":\"conditional\""));

    let sim_get = bridge
        .simulate_platform_get(get_id, &passkey.credential_id, true, 2)
        .expect("simulate_platform_get");
    let assertion = bridge
        .complete_get(get_id, sim_get, 2_200)
        .expect("complete_get");
    assert_eq!(assertion.rp_id, "example.com");
    assert_eq!(assertion.authenticator_data.sign_count, 2);

    // Sign-count regression (cloning detection): sign_count <= 2 must fail!
    let get_opts_2 = PublicKeyRequestOptions {
        rp_id: "example.com".into(),
        challenge: vec![0xEF; 32],
        timeout_ms: 60_000,
        allow_credentials: vec![passkey.credential_id.clone()],
        user_verification: UserVerificationRequirement::Preferred,
        mediation: MediationRequirement::Optional,
    };
    let (get_id_2, _) = bridge
        .begin_get("https://auth.example.com", get_opts_2, 3_000)
        .unwrap();
    let cloned_get = bridge
        .simulate_platform_get(get_id_2, &passkey.credential_id, true, 2)
        .unwrap();
    let err = bridge.complete_get(get_id_2, cloned_get, 3_100).unwrap_err();
    assert_eq!(
        err,
        WebAuthnError::SignCountRegression {
            stored: 2,
            received: 2
        }
    );
}

#[test]
fn test_webauthn_security_rejections() {
    let mut bridge = CredentialManagerBridge::new();
    let opts = PublicKeyCreationOptions {
        rp_id: "example.com".into(),
        rp_name: "Example".into(),
        user_id: vec![9; 16],
        user_name: "bob".into(),
        user_display_name: "Bob".into(),
        challenge: vec![0x55; 32],
        pub_key_cred_params: vec![CoseAlgorithm::Es256],
        timeout_ms: 20_000,
        exclude_credentials: Vec::new(),
        authenticator_attachment: None,
        resident_key: ResidentKeyRequirement::Preferred,
        user_verification: UserVerificationRequirement::Required,
        attestation: AttestationConveyance::None,
    };
    let (cid, _) = bridge
        .begin_create("https://example.com", opts, 1_000)
        .unwrap();

    // Missing UV flag when UserVerificationRequirement::Required must fail.
    let no_uv = bridge.simulate_platform_create(cid, false, false).unwrap();
    let err = bridge.complete_create(cid, no_uv, 1_500).unwrap_err();
    assert_eq!(err, WebAuthnError::UserVerificationRequired);
}

#[test]
fn test_chrome_mei_scoring_and_hysteresis() {
    let mut mei = MediaEngagementIndex::new(MediaEngagementConfig::android_default());
    let origin = "https://video.example.com";

    // 5 visits with 2 significant playbacks => 2/5 = 0.40 >= 0.30 => high engagement!
    for i in 0..5u64 {
        mei.record_visit(origin, (i + 1) * 10_000);
        if i < 2 {
            let counted = mei.record_playback(
                origin,
                PlaybackObservation {
                    duration_ms: 10_000,
                    muted: false,
                    volume: 1.0,
                    video_width_px: 640,
                    video_height_px: 360,
                    audio_only: false,
                    in_background: false,
                    timestamp_ms: (i + 1) * 10_000 + 8_000,
                },
            );
            assert!(counted);
            // Second playback in the same visit must not double-count.
            let dup = mei.record_playback(
                origin,
                PlaybackObservation {
                    duration_ms: 12_000,
                    muted: false,
                    volume: 1.0,
                    video_width_px: 640,
                    video_height_px: 360,
                    audio_only: false,
                    in_background: false,
                    timestamp_ms: (i + 1) * 10_000 + 25_000,
                },
            );
            assert!(!dup);
        }
    }
    assert!(mei.is_high_engagement(origin));

    // Add 3 more non-media visits => 2/8 = 0.25 (between 0.20 and 0.30): hysteresis keeps it HIGH.
    for i in 5..8u64 {
        mei.record_visit(origin, (i + 1) * 10_000);
    }
    assert!(mei.is_high_engagement(origin));

    // Add 3 more non-media visits => 2/11 = 0.1818 < 0.20: drops back to LOW.
    for i in 8..11u64 {
        mei.record_visit(origin, (i + 1) * 10_000);
    }
    assert!(!mei.is_high_engagement(origin));
}

#[test]
fn test_chrome_autoplay_policy_decision_matrix() {
    let mut policy = AutoplayPolicyEngine::new();
    let origin = "https://stream.example.com";

    // Muted video is allowed without activation.
    let d1 = policy.evaluate(&AutoplayRequest::foreground(origin, true, false, 1_000), false);
    assert!(d1.allowed);
    assert_eq!(d1.reason, AutoplayDecisionReason::AllowedMutedOrSilent);

    // Unmuted video is blocked without activation or MEI.
    let d2 = policy.evaluate(&AutoplayRequest::foreground(origin, false, false, 1_000), false);
    assert!(!d2.allowed);
    assert_eq!(
        d2.reason,
        AutoplayDecisionReason::BlockedRequiresUserActivation
    );

    // Unmuted video is allowed once sticky user activation is present.
    let d3 = policy.evaluate(&AutoplayRequest::foreground(origin, false, false, 1_000), true);
    assert!(d3.allowed);
    assert_eq!(d3.reason, AutoplayDecisionReason::AllowedUserActivation);

    // Background tab blocks unmuted autoplay even with sticky activation.
    let mut bg = AutoplayRequest::foreground(origin, false, false, 1_000);
    bg.in_background = true;
    let d4 = policy.evaluate(&bg, true);
    assert!(!d4.allowed);
    assert_eq!(d4.reason, AutoplayDecisionReason::BlockedBackgroundTab);

    // Preloaded high-MEI origin allows unmuted foreground autoplay without activation.
    policy.mei.add_preloaded_origin(origin);
    let d5 = policy.evaluate(&AutoplayRequest::foreground(origin, false, false, 1_000), false);
    assert!(d5.allowed);
    assert_eq!(
        d5.reason,
        AutoplayDecisionReason::AllowedHighMediaEngagement
    );

    // Explicit site block overrides everything, including muted.
    policy.set_site_setting(origin, AutoplaySiteSetting::Block);
    let d6 = policy.evaluate(&AutoplayRequest::foreground(origin, true, false, 1_000), true);
    assert!(!d6.allowed);
    assert_eq!(d6.reason, AutoplayDecisionReason::BlockedSiteSetting);
}

#[test]
fn test_html_user_activation_sticky_transient_and_consumption() {
    let mut tracker = UserActivationTracker::new();
    tracker.register_child_frame(42, UserActivationTracker::MAIN_FRAME_ID);

    // Non-triggering events do not activate.
    assert!(!tracker.notify_activation(42, ActivationTrigger::Scroll, 1_000));
    assert!(!tracker.notify_activation(42, ActivationTrigger::KeyDownEscape, 1_000));
    assert!(!tracker.is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));

    // Clicking inside child frame 42 activates both child 42 and main frame 0.
    assert!(tracker.notify_activation(42, ActivationTrigger::Click, 2_000));
    assert!(tracker.is_sticky_active(42));
    assert!(tracker.is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));
    assert!(tracker.is_transient_active(UserActivationTracker::MAIN_FRAME_ID, 6_999));
    // Expires at exactly +5,000 ms.
    assert!(!tracker.is_transient_active(UserActivationTracker::MAIN_FRAME_ID, 7_000));
    // Sticky activation persists after transient expiry.
    assert!(tracker.is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));

    // Re-activate and consume transient activation once.
    tracker.notify_activation(UserActivationTracker::MAIN_FRAME_ID, ActivationTrigger::TouchEnd, 10_000);
    assert!(tracker.consume_transient_activation(UserActivationTracker::MAIN_FRAME_ID, 10_500));
    // Second consumption from same gesture fails.
    assert!(!tracker.consume_transient_activation(UserActivationTracker::MAIN_FRAME_ID, 10_600));
    assert!(tracker.is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));

    // Navigation resets both sticky and transient.
    tracker.reset_for_navigation();
    assert!(!tracker.is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));
}

#[test]
fn test_fullscreen_orientation_lock_and_auto_pip() {
    let mut ctrl = FullscreenOrientationController::new();

    // Orientation lock requires fullscreen by default.
    assert_eq!(
        ctrl.lock_orientation(OrientationLockType::Landscape),
        Err(FullscreenOrientationError::FullscreenRequiredForOrientationLock)
    );

    // Entering fullscreen requires transient activation.
    assert_eq!(
        ctrl.request_fullscreen(99, FullscreenNavigationUi::Hide, false, 1_000),
        Err(FullscreenOrientationError::TransientActivationRequired)
    );

    let bar_policy = ctrl
        .request_fullscreen(99, FullscreenNavigationUi::Hide, true, 1_000)
        .expect("enter fullscreen");
    assert!(bar_policy.hide_status_bar && bar_policy.hide_navigation_bar && bar_policy.immersive_sticky);

    let android_orient = ctrl
        .lock_orientation(OrientationLockType::Landscape)
        .expect("lock landscape");
    assert_eq!(android_orient, 6); // ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE

    // Exiting fullscreen automatically unlocks orientation.
    let normal_policy = ctrl.exit_fullscreen().expect("exit fullscreen");
    assert!(!normal_policy.hide_status_bar);
    assert_eq!(ctrl.active_orientation_lock(), None);
    assert_eq!(ctrl.effective_android_orientation(), -1);

    // Auto-PiP on app backgrounding with ultrawide video clamped to 239:100.
    ctrl.update_active_video(Some(ActiveVideoPlayback {
        node_id: 500,
        is_playing: true,
        has_video_track: true,
        is_muted: false,
        video_width: 3840,
        video_height: 1000, // 3.84:1 -> clamped to 239:100
        disable_picture_in_picture: false,
        source_rect: FieldRect {
            x: 0.0,
            y: 100.0,
            width: 412.0,
            height: 232.0,
        },
    }));

    match ctrl.on_app_backgrounded() {
        PipLifecycleAction::EnterPip(params) => {
            assert_eq!(params.video_node_id, 500);
            assert_eq!((params.aspect_ratio_num, params.aspect_ratio_den), (239, 100));
            assert!(params.to_android_json().contains("\"aspectRatioNum\":239"));
        }
        other => panic!("expected EnterPip, got {other:?}"),
    }
    assert_eq!(ctrl.pip_state(), PipState::Active);

    // Foregrounding restores inline playback.
    assert_eq!(
        ctrl.on_app_foregrounded(),
        PipLifecycleAction::ExitPipRestoreInline { video_node_id: 500 }
    );
    assert_eq!(ctrl.pip_state(), PipState::Inactive);
}

#[test]
fn test_safe_area_insets_and_viewport_fit() {
    let insets = SafeAreaInsets {
        density: 3.0,
        cutout_top_px: 120.0,
        status_bar_top_px: 90.0,
        nav_bar_bottom_px: 72.0,
        ime_bottom_px: 900.0,
        ..SafeAreaInsets::default()
    };

    // viewport-fit=auto -> zero CSS safe area insets.
    assert_eq!(
        insets.effective_css_insets(ViewportFit::Auto),
        CssSafeAreaInsets::default()
    );

    // viewport-fit=cover -> cutout_top (120/3 = 40 CSS px), nav_bar_bottom (72/3 = 24 CSS px).
    let css = insets.effective_css_insets(ViewportFit::Cover);
    assert!((css.top - 40.0).abs() < 0.01);
    assert!((css.bottom - 24.0).abs() < 0.01);
    assert!(insets.is_ime_visible());
    assert!((insets.visible_viewport_height_css(2400.0) - 500.0).abs() < 0.01);
    assert!(insets
        .to_css_env_declarations(ViewportFit::Cover)
        .contains("--safe-area-inset-top:40.00px"));
}

#[test]
fn test_tab_groups_undo_close_and_share_sheet() {
    let mut ux = TabUxCoordinator::new();
    let g1 = ux
        .tab_groups
        .create_group("Research", TabGroupColor::Blue, &[1, 2], 1_000);
    let g2 = ux
        .tab_groups
        .create_group("Shopping", TabGroupColor::Green, &[3], 1_100);
    assert_eq!(ux.tab_groups.groups().len(), 2);

    // Move tab 2 from g1 to g2.
    assert!(ux.tab_groups.add_tab_to_group(g2, 2));
    assert_eq!(ux.tab_groups.group_for_tab(2).unwrap().id, g2);

    // Closing last tab in g1 auto-prunes g1 and pushes to undo stack.
    ux.tab_groups
        .record_closed_tab(1, "https://rust-lang.org", "Rust", 2_000);
    assert_eq!(ux.tab_groups.groups().len(), 1);
    let closed = ux.tab_groups.pop_last_closed_tab().unwrap();
    assert_eq!(closed.tab_id, 1);
    assert_eq!(closed.group_id, Some(g1));

    // Web Share Level 2 validation & security blocklist.
    let unsafe_share = ShareData {
        title: Some("App".into()),
        files: vec![ShareFile {
            file_name: "payload.apk".into(),
            mime_type: "application/vnd.android.package-archive".into(),
            size_bytes: 1024,
            content_uri: "content://nirvana/payload.apk".into(),
        }],
        ..Default::default()
    };
    assert!(!ux.share_sheet.can_share(&unsafe_share));

    let safe_share = ShareData {
        title: Some("Nirvana".into()),
        text: Some("Check out this page".into()),
        url: Some("https://example.com/article".into()),
        files: Vec::new(),
    };
    assert!(ux.share_sheet.can_share(&safe_share));
    let payload = ux.share_sheet.request_share(&safe_share, true).unwrap();
    assert_eq!(payload.action, "android.intent.action.SEND");
    assert!(payload.to_android_json().contains("https://example.com/article"));
    assert!(ux.share_sheet.complete_share(payload.share_id, true));
}

#[test]
fn test_pull_to_refresh_and_toolbar_collapse() {
    let mut ptr = PullToRefreshController::new(100.0, 220.0);
    assert_eq!(ptr.state, PullToRefreshState::Idle);
    for _ in 0..5 {
        ptr.on_overscroll_delta(40.0, true);
    }
    assert_eq!(ptr.state, PullToRefreshState::Armed);
    assert!(ptr.on_release());
    assert_eq!(ptr.state, PullToRefreshState::Refreshing);
    ptr.finish_refresh();
    assert_eq!(ptr.state, PullToRefreshState::Idle);

    let mut tb = ToolbarCollapseController::new(56.0);
    tb.on_scroll_delta(40.0, 200.0);
    assert_eq!(tb.on_scroll_end(), 56.0);
    assert_eq!(tb.visibility_ratio(), 0.0);
    tb.pinned_visible = true;
    assert_eq!(tb.on_scroll_delta(20.0, 300.0), 0.0);
    assert_eq!(tb.visibility_ratio(), 1.0);
}

#[test]
fn test_hub_cross_subsystem_coordination() {
    let mut hub = AutofillMediaUxHub::new();
    hub.on_navigation_committed("https://media.example.com", 1_000);

    // Without activation, fullscreen & web share are rejected.
    assert!(hub
        .request_fullscreen(10, FullscreenNavigationUi::Auto, 1_100)
        .is_err());
    assert!(hub
        .request_web_share(
            &ShareData {
                url: Some("https://media.example.com".into()),
                ..Default::default()
            },
            1_100,
        )
        .is_err());

    // Single click grants transient activation: fullscreen consumes it, so share right after fails!
    assert!(hub.notify_user_activation(
        UserActivationTracker::MAIN_FRAME_ID,
        ActivationTrigger::Click,
        2_000,
    ));
    assert!(hub
        .request_fullscreen(10, FullscreenNavigationUi::Hide, 2_100)
        .is_ok());
    assert!(hub
        .request_web_share(
            &ShareData {
                url: Some("https://media.example.com".into()),
                ..Default::default()
            },
            2_150,
        )
        .is_err());

    // Navigation resets fullscreen and user activation.
    hub.on_navigation_committed("https://other.example.org", 5_000);
    assert!(!hub.fullscreen.is_fullscreen());
    assert!(!hub
        .activation
        .is_sticky_active(UserActivationTracker::MAIN_FRAME_ID));

    let status_json = hub.snapshot_status_json(5_100);
    assert!(status_json.contains("\"origin\":\"https://other.example.org\""));
    assert!(status_json.contains("\"isFullscreen\":false"));
}

#[test]
fn test_nirvana_engine_live_wiring_autofill_media_ux() {
    let mut engine = NirvanaEngine::new(412, 915);
    let origin = "https://video.nirvana.test";

    // Before user activation: muted allowed, unmuted blocked.
    assert!(engine.check_autoplay_allowed(origin, true, false, false, 1_000));
    assert!(!engine.check_autoplay_allowed(origin, false, false, false, 1_000));

    // Trigger user activation via engine API: unmuted foreground now allowed, background still blocked.
    assert!(engine.notify_user_activation(2_000));
    assert!(engine.check_autoplay_allowed(origin, false, false, false, 2_100));
    assert!(!engine.check_autoplay_allowed(origin, false, false, true, 2_100));

    // Mutate hub through engine accessor and verify snapshot.
    engine.autofill_media_ux_mut().tab_ux.set_viewport_fit(ViewportFit::Cover);
    engine.autofill_media_ux_mut().tab_ux.update_safe_area(SafeAreaInsets {
        density: 2.0,
        cutout_top_px: 64.0,
        ..SafeAreaInsets::default()
    });
    let css = engine.autofill_media_ux().tab_ux.effective_css_safe_area();
    assert!((css.top - 32.0).abs() < 0.01);
}

#[test]
fn test_autofill_payment_card_fill_and_expired_rejection() {
    let mut engine = AutofillEngine::new();
    let valid_card = PaymentCardProfile::new(
        "card-1",
        "Grace Hopper",
        "4111 1111 1111 1111",
        12,
        2029,
        "123",
    )
    .expect("valid visa card");
    engine.upsert_card(valid_card);

    let fields = vec![
        make_field(10, Some(1), "text", "cc_name", "cc-name"),
        make_field(11, Some(1), "text", "cc_num", "cc-number"),
        make_field(12, Some(1), "text", "cc_exp", "cc-exp"),
        make_field(13, Some(1), "text", "cc_csc", "cc-csc"),
    ];
    engine.begin_session("https://shop.example.com", fields, Some(11));

    // Filling when card is valid succeeds.
    let fills = engine.fill_payment_card("card-1", 2026, 12).expect("fill card");
    assert_eq!(fills.len(), 4);
    assert_eq!(fills[0].value, "Grace Hopper");
    assert_eq!(fills[1].value, "4111 1111 1111 1111");
    assert_eq!(fills[2].value, "12/29");
    assert_eq!(fills[3].value, "123");

    // Filling when card is expired (year 2030) is rejected.
    assert!(engine.fill_payment_card("card-1", 2030, 1).is_err());
}

#[test]
fn test_autofill_commit_save_candidates_detection() {
    let mut engine = AutofillEngine::new();
    let mut f_user = make_field(1, Some(1), "email", "email", "email");
    f_user.value = "newuser@example.com".into();
    let mut f_pass = make_field(2, Some(1), "password", "pw", "new-password");
    f_pass.value = "CorrectHorseBatteryStaple!".into();
    let mut f_cc = make_field(3, Some(1), "text", "cc", "cc-number");
    f_cc.value = "4111111111111111".into();
    let mut f_exp = make_field(4, Some(1), "text", "exp", "cc-exp");
    f_exp.value = "08/29".into();

    let candidates = engine.commit_form_submission(
        "https://checkout.example.com",
        &[f_user, f_pass, f_cc, f_exp],
    );
    assert_eq!(candidates.len(), 2);
    assert!(matches!(
        &candidates[0],
        AutofillSaveCandidate::Login { username, .. } if username == "newuser@example.com"
    ));
    assert!(matches!(
        &candidates[1],
        AutofillSaveCandidate::PaymentCard { exp_month: 8, exp_year: 2029, .. }
    ));
}

#[test]
fn test_pip_remote_actions_and_disable_pip_attribute() {
    let mut ctrl = FullscreenOrientationController::new();
    ctrl.update_active_video(Some(ActiveVideoPlayback {
        node_id: 77,
        is_playing: true,
        has_video_track: true,
        is_muted: false,
        video_width: 1280,
        video_height: 720,
        disable_picture_in_picture: true,
        source_rect: FieldRect::default(),
    }));
    // disablePictureInPicture blocks both auto-PiP and manual PiP.
    assert_eq!(ctrl.on_app_backgrounded(), PipLifecycleAction::None);
    assert!(ctrl.request_manual_pip(true).is_err());

    // Enable PiP and test manual entry + remote actions.
    ctrl.update_active_video(Some(ActiveVideoPlayback {
        node_id: 77,
        is_playing: true,
        has_video_track: true,
        is_muted: false,
        video_width: 1280,
        video_height: 720,
        disable_picture_in_picture: false,
        source_rect: FieldRect::default(),
    }));
    let params = ctrl.request_manual_pip(true).expect("manual pip");
    assert_eq!((params.aspect_ratio_num, params.aspect_ratio_den), (16, 9));
    assert!(ctrl.handle_pip_remote_action(PipRemoteAction::Pause));
    assert!(ctrl.handle_pip_remote_action(PipRemoteAction::Mute));
    assert!(ctrl.handle_pip_remote_action(PipRemoteAction::Close));
    assert_eq!(ctrl.pip_state(), PipState::Dismissed);
}
