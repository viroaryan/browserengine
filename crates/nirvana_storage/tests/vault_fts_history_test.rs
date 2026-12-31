//! Brutal integration & stress test suite for `nirvana_storage::vault_fts_history`.
//!
//! Verifies RFC 8439 ChaCha20/Poly1305/AEAD, draft-irtf-cfrg-xchacha HChaCha20 & XChaCha20-Poly1305,
//! FIPS 180-4 SHA-256/SHA-512/SHA-1, RFC 2104 HMAC, RFC 8018 PBKDF2, RFC 7693 BLAKE2b,
//! Argon2id-style MemoryHardKdf, RFC 6238 TOTP vectors, EncryptedVault lifecycle & tamper rejection,
//! FTS5 BM25F + frecency search over 20,000+ history entries, BookmarkTree, and LWW-Element-Set CRDT
//! convergence under out-of-order concurrent merges and tombstone compaction.

use std::time::Instant;

use nirvana_storage::vault_fts_history::{
    Blake2b, BookmarkCrdtSync, BookmarkId, BookmarkNodeKind, BookmarkTree, ChaCha20,
    ChaCha20Poly1305, CryptoError, Csprng, EncryptedVault, FrecencyScorer, FtsHistoryIndex,
    FtsQuery, HChaCha20, HkdfSha256, HlcTimestamp, HmacSha256, LwwBias, LwwElementSet,
    MemoryHardKdf, MemoryHardKdfParams, OriginMatchQuality, OriginMatcher, PasskeyEntry,
    PasswordEntry, PasswordGenerator, PasswordGeneratorConfig, PasswordStrengthLevel,
    PaymentCardBrand, PaymentCardEntry, Pbkdf2Sha256, Poly1305, SecureNoteEntry, Sha256,
    SuggestionSource, SyncBookmarkRecord, SyncHistoryRecord, SyncReplicaId, TotpAlgorithm,
    TotpConfig, TotpGenerator, VaultBlob, VaultEntryKind, VaultError, VaultKdfMode, VaultPolicy,
    VaultState, VisitType, XChaCha20Poly1305, analyze_password_strength, base32_decode,
    base32_encode, constant_time_eq, luhn_validate,
};

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let clean: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    assert_eq!(clean.len() % 2, 0);
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// ----------------------------------------------------------------------------
// 1. RFC 8439 ChaCha20, Poly1305 & AEAD_CHACHA20_POLY1305 Test Vectors
// ----------------------------------------------------------------------------

#[test]
fn test_rfc8439_chacha20_block_vector() {
    // RFC 8439 Section 2.3.2
    let key: [u8; 32] = hex_to_bytes(
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
    )
    .try_into()
    .unwrap();
    let nonce: [u8; 12] = hex_to_bytes("000000090000004a00000000")
        .try_into()
        .unwrap();
    let cipher = ChaCha20::new(&key, 1, &nonce);
    let block = cipher.block(1);
    let expected = hex_to_bytes(
        "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e\
         d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e",
    );
    assert_eq!(&block[..], &expected[..]);
}

#[test]
fn test_rfc8439_poly1305_vector() {
    // RFC 8439 Section 2.5.2
    let key: [u8; 32] = hex_to_bytes(
        "85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b",
    )
    .try_into()
    .unwrap();
    let msg = b"Cryptographic Forum Research Group";
    let tag = Poly1305::mac(&key, msg);
    assert_eq!(bytes_to_hex(&tag), "a8061dc1305136c6c22b8baf0c0127a9");
    assert!(Poly1305::verify(&key, msg, &tag));
}

#[test]
fn test_rfc8439_aead_chacha20_poly1305_vector() {
    // RFC 8439 Section 2.8.2
    let key: [u8; 32] = hex_to_bytes(
        "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
    )
    .try_into()
    .unwrap();
    let nonce: [u8; 12] = hex_to_bytes("070000004041424344454647")
        .try_into()
        .unwrap();
    let aad = hex_to_bytes("50515253c0c1c2c3c4c5c6c7");
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

    let (ct, tag) = ChaCha20Poly1305::encrypt(&key, &nonce, &aad, plaintext);
    let expected_ct = hex_to_bytes(
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
         3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
         92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
         3ff4def08e4b7a9de576d26586cec64b6116",
    );
    let expected_tag = hex_to_bytes("1ae10b594f09e26a7e902ecbd0600691");
    assert_eq!(ct, expected_ct);
    assert_eq!(&tag[..], &expected_tag[..]);

    let decrypted = ChaCha20Poly1305::decrypt(&key, &nonce, &aad, &ct, &tag).unwrap();
    assert_eq!(decrypted, plaintext);
}

#[test]
fn test_hchacha20_and_xchacha20_poly1305_vectors_and_tamper() {
    // draft-irtf-cfrg-xchacha Section 2.2.1 HChaCha20 vector
    let key: [u8; 32] = hex_to_bytes(
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
    )
    .try_into()
    .unwrap();
    let nonce16: [u8; 16] = hex_to_bytes("000000090000004a0000000031415927")
        .try_into()
        .unwrap();
    let subkey = HChaCha20::derive_subkey(&key, &nonce16);
    assert_eq!(
        bytes_to_hex(&subkey),
        "82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc"
    );

    // draft-irtf-cfrg-xchacha Section A.3.1 XChaCha20-Poly1305 AEAD vector
    let aead_key: [u8; 32] = hex_to_bytes(
        "808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f",
    )
    .try_into()
    .unwrap();
    let nonce24: [u8; 24] = hex_to_bytes("404142434445464748494a4b4c4d4e4f5051525354555657")
        .try_into()
        .unwrap();
    let aad = hex_to_bytes("50515253c0c1c2c3c4c5c6c7");
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

    let (ct, tag) = XChaCha20Poly1305::encrypt(&aead_key, &nonce24, &aad, plaintext);
    let expected_ct = hex_to_bytes(
        "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb\
         731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452\
         2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9\
         21f9664c97637da9768812f615c68b13b52e",
    );
    let expected_tag = hex_to_bytes("c0875924c1c7987947deafd8780acf49");
    assert_eq!(ct, expected_ct);
    assert_eq!(&tag[..], &expected_tag[..]);

    // Verify tamper rejection: ciphertext bit flip, AAD bit flip, tag bit flip, nonce bit flip.
    let mut bad_ct = ct.clone();
    bad_ct[17] ^= 0x01;
    assert_eq!(
        XChaCha20Poly1305::decrypt(&aead_key, &nonce24, &aad, &bad_ct, &tag),
        Err(CryptoError::AuthenticationFailed)
    );

    let mut bad_aad = aad.clone();
    bad_aad[0] ^= 0x80;
    assert_eq!(
        XChaCha20Poly1305::decrypt(&aead_key, &nonce24, &bad_aad, &ct, &tag),
        Err(CryptoError::AuthenticationFailed)
    );

    let mut bad_tag = tag;
    bad_tag[15] ^= 0x04;
    assert_eq!(
        XChaCha20Poly1305::decrypt(&aead_key, &nonce24, &aad, &ct, &bad_tag),
        Err(CryptoError::AuthenticationFailed)
    );

    let mut bad_nonce = nonce24;
    bad_nonce[23] ^= 0x01;
    assert_eq!(
        XChaCha20Poly1305::decrypt(&aead_key, &bad_nonce, &aad, &ct, &tag),
        Err(CryptoError::AuthenticationFailed)
    );
}

// ----------------------------------------------------------------------------
// 2. SHA-256, HMAC-SHA256, HKDF-SHA256, PBKDF2-SHA256, BLAKE2b & MemoryHardKdf
// ----------------------------------------------------------------------------

#[test]
fn test_sha256_hmac_hkdf_pbkdf2_and_blake2b_vectors() {
    // SHA-256("abc")
    assert_eq!(
        bytes_to_hex(&Sha256::digest(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    // RFC 4231 Test Case 2: HMAC-SHA256("Jefe", "what do ya want for nothing?")
    let mac = HmacSha256::mac(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        bytes_to_hex(&mac),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert!(HmacSha256::verify(b"Jefe", b"what do ya want for nothing?", &mac));

    // RFC 6070 / PBKDF2-HMAC-SHA256 test vector: password="password", salt="salt", c=1
    let dk1 = Pbkdf2Sha256::derive_32(b"password", b"salt", 1).unwrap();
    assert_eq!(
        bytes_to_hex(&dk1),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    // c = 2
    let dk2 = Pbkdf2Sha256::derive_32(b"password", b"salt", 2).unwrap();
    assert_eq!(
        bytes_to_hex(&dk2),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );

    // RFC 7693 BLAKE2b-512("abc")
    let b2 = Blake2b::hash_64(b"abc");
    assert_eq!(
        bytes_to_hex(&b2),
        "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
         7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
    );

    // HKDF-SHA256 deterministic subkey separation
    let k_a = HkdfSha256::derive_32(b"salt", b"ikm", b"context-a");
    let k_b = HkdfSha256::derive_32(b"salt", b"ikm", b"context-b");
    assert!(!constant_time_eq(&k_a, &k_b));
}

#[test]
fn test_memory_hard_kdf_determinism_and_sensitivity() {
    let params = MemoryHardKdfParams::fast_test();
    let salt = b"0123456789abcdef";
    let k1 = MemoryHardKdf::derive_32(b"correct horse battery staple", salt, b"vault", params).unwrap();
    let k2 = MemoryHardKdf::derive_32(b"correct horse battery staple", salt, b"vault", params).unwrap();
    let k_diff_pw =
        MemoryHardKdf::derive_32(b"correct horse battery staplE", salt, b"vault", params).unwrap();
    let k_diff_salt =
        MemoryHardKdf::derive_32(b"correct horse battery staple", b"fedcba9876543210", b"vault", params)
            .unwrap();
    let k_diff_ad =
        MemoryHardKdf::derive_32(b"correct horse battery staple", salt, b"other", params).unwrap();

    assert_eq!(k1, k2);
    assert_ne!(k1, k_diff_pw);
    assert_ne!(k1, k_diff_salt);
    assert_ne!(k1, k_diff_ad);
}

// ----------------------------------------------------------------------------
// 3. RFC 6238 TOTP & RFC 4226 HOTP Test Vectors + Base32 + otpauth://
// ----------------------------------------------------------------------------

#[test]
fn test_rfc6238_totp_sha1_sha256_sha512_vectors() {
    // RFC 6238 Appendix B test vectors (8 digits, period = 30s)
    let secret_sha1 = b"12345678901234567890".to_vec();
    let secret_sha256 = b"12345678901234567890123456789012".to_vec();
    let secret_sha512 =
        b"1234567890123456789012345678901234567890123456789012345678901234".to_vec();

    let cfg1 = TotpConfig::with_params(secret_sha1, TotpAlgorithm::Sha1, 8, 30).unwrap();
    let cfg256 = TotpConfig::with_params(secret_sha256, TotpAlgorithm::Sha256, 8, 30).unwrap();
    let cfg512 = TotpConfig::with_params(secret_sha512, TotpAlgorithm::Sha512, 8, 30).unwrap();

    let vectors: &[(u64, &str, &str, &str)] = &[
        (59, "94287082", "46119246", "90693936"),
        (1_111_111_109, "07081804", "68084774", "25091201"),
        (1_111_111_111, "14050471", "67062674", "99943326"),
        (1_234_567_890, "89005924", "91819424", "93441116"),
        (2_000_000_000, "69279037", "90698825", "38618901"),
        (20_000_000_000, "65353130", "77737706", "47863826"),
    ];

    for &(ts, exp1, exp256, exp512) in vectors {
        assert_eq!(TotpGenerator::generate_at(&cfg1, ts).unwrap(), exp1);
        assert_eq!(TotpGenerator::generate_at(&cfg256, ts).unwrap(), exp256);
        assert_eq!(TotpGenerator::generate_at(&cfg512, ts).unwrap(), exp512);
        assert!(TotpGenerator::verify_at(&cfg256, exp256, ts, 0).unwrap());
        // Window +/- 1 step verification
        assert!(TotpGenerator::verify_at(&cfg256, exp256, ts + 30, 1).unwrap());
        assert!(!TotpGenerator::verify_at(&cfg256, exp256, ts + 90, 1).unwrap());
    }
}

#[test]
fn test_base32_and_otpauth_uri_roundtrip() {
    let raw = b"12345678901234567890";
    let encoded = base32_encode(raw);
    assert_eq!(encoded, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    assert_eq!(base32_decode(&encoded).unwrap(), raw);

    let uri = "otpauth://totp/Nirvana%20Cloud:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Nirvana%20Cloud&algorithm=SHA1&digits=6&period=30";
    let cfg = TotpConfig::from_otpauth_uri(uri).unwrap();
    assert_eq!(cfg.issuer, "Nirvana Cloud");
    assert_eq!(cfg.account, "alice@example.com");
    assert_eq!(cfg.digits, 6);
    assert_eq!(cfg.period, 30);
    assert_eq!(TotpGenerator::generate_at(&cfg, 59).unwrap(), "287082");

    let roundtripped = TotpConfig::from_otpauth_uri(&cfg.to_otpauth_uri()).unwrap();
    assert_eq!(roundtripped.secret.as_slice(), cfg.secret.as_slice());
    assert_eq!(roundtripped.issuer, cfg.issuer);
}

// ----------------------------------------------------------------------------
// 4. EncryptedVault Lifecycle, Auto-Lock, Rate Limiting, Password Rotation, Backup & Tamper
// ----------------------------------------------------------------------------

#[test]
fn test_vault_lock_unlock_auto_lock_and_rate_limit() {
    let policy = VaultPolicy {
        auto_lock_timeout_ms: 10_000,
        kdf_mode: VaultKdfMode::Pbkdf2Sha256 { iterations: 200 },
        max_failed_unlocks: 3,
        lockout_backoff_ms: 5_000,
    };
    let mut vault = EncryptedVault::create("Master#Pass!2026", policy, 1_000).unwrap();
    assert_eq!(vault.state(), VaultState::Unlocked);

    let id = vault
        .add_credential(
            "GitHub",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://github.com/login".into(),
                username: "aryan".into(),
                password: "S3cure!GitHub#Password99".into(),
                totp_uri: Some(
                    "otpauth://totp/GitHub:aryan?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=6&period=30"
                        .into(),
                ),
                recovery_codes: vec!["ABCD-1234".into()],
                form_submit_url: None,
                notes: "Primary dev account".into(),
            }),
            vec!["dev".into(), "work".into()],
            1_000,
        )
        .unwrap();

    // TOTP generation while unlocked
    let (totp_code, rem) = vault.generate_totp_for_entry(id, 59, 2_000).unwrap();
    assert_eq!(totp_code, "287082");
    assert_eq!(rem, 1);

    // Auto-lock after 10,000 ms of inactivity (last activity was 2,000 -> locked at 12,000)
    assert!(!vault.check_auto_lock(11_999));
    assert!(vault.check_auto_lock(12_000));
    assert_eq!(vault.state(), VaultState::Locked);
    assert_eq!(vault.get_credential(id, 12_001), Err(VaultError::Locked));

    // Wrong master password triggers rate-limiting after 3 failures
    assert_eq!(
        vault.unlock("wrong1", 12_100),
        Err(VaultError::InvalidMasterPassword)
    );
    assert_eq!(
        vault.unlock("wrong2", 12_200),
        Err(VaultError::InvalidMasterPassword)
    );
    assert_eq!(
        vault.unlock("wrong3", 12_300),
        Err(VaultError::InvalidMasterPassword)
    );
    assert!(matches!(
        vault.unlock("Master#Pass!2026", 12_400),
        Err(VaultError::RateLimited { .. })
    ));

    // After backoff window expires, correct password unlocks
    vault.unlock("Master#Pass!2026", 18_000).unwrap();
    assert_eq!(vault.state(), VaultState::Unlocked);
    let cred = vault.get_credential(id, 18_001).unwrap();
    assert_eq!(cred.title, "GitHub");
}

#[test]
fn test_vault_export_import_rotation_and_tamper_rejection() {
    let policy = VaultPolicy::fast_test(60_000);
    let mut vault = EncryptedVault::create("Initial!Master#1", policy, 100).unwrap();

    let id_pw = vault
        .add_credential(
            "Bank",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://online.mybank.co.uk".into(),
                username: "alice".into(),
                password: "Strong$Bank!Password88".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec!["finance".into()],
            100,
        )
        .unwrap();

    let id_note = vault
        .add_credential(
            "SSH Recovery",
            VaultEntryKind::SecureNote(SecureNoteEntry {
                body: "Top secret recovery instructions".into(),
                custom_fields: vec![("server".into(), "prod-eu-1".into())],
            }),
            vec!["ops".into()],
            105,
        )
        .unwrap();

    // Rotate master password
    vault
        .change_master_password("Initial!Master#1", "Rotated!Master#2", 200)
        .unwrap();
    vault.lock();
    assert_eq!(
        vault.unlock("Initial!Master#1", 210),
        Err(VaultError::InvalidMasterPassword)
    );
    vault.unlock("Rotated!Master#2", 220).unwrap();

    // Export binary blob and round-trip restore
    let blob = vault.export_blob(230).unwrap();
    let bytes = blob.to_bytes();
    let parsed = VaultBlob::from_bytes(&bytes).unwrap();
    let mut restored =
        EncryptedVault::import_blob(&parsed, "Rotated!Master#2", policy, 300).unwrap();
    assert_eq!(restored.entry_count(), 2);
    assert_eq!(restored.get_credential(id_pw, 301).unwrap().title, "Bank");
    assert_eq!(
        restored.get_credential(id_note, 302).unwrap().title,
        "SSH Recovery"
    );

    // Tamper 1: flip a bit in serialized VaultBlob -> outer BLAKE2b checksum rejects it
    let mut tampered_bytes = bytes.clone();
    tampered_bytes[20] ^= 0x01;
    assert!(matches!(
        VaultBlob::from_bytes(&tampered_bytes),
        Err(VaultError::CorruptedFormat(_))
    ));

    // Tamper 2: mutate an entry's AAD-bound `updated_at_ms` directly -> AEAD rejects decryption!
    let mut bad_env = restored.encrypted_entry(id_pw).unwrap().clone();
    bad_env.updated_at_ms += 1;
    restored.upsert_encrypted_entry(bad_env);
    assert_eq!(
        restored.get_credential(id_pw, 310),
        Err(VaultError::Crypto(CryptoError::AuthenticationFailed))
    );
}

#[test]
fn test_vault_origin_etld_matching_and_passkeys() {
    let policy = VaultPolicy::fast_test(0);
    let mut vault = EncryptedVault::create("VaultKey#42", policy, 10).unwrap();

    vault
        .add_credential(
            "GitHub Main",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://github.com".into(),
                username: "dev1".into(),
                password: "p1".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec![],
            10,
        )
        .unwrap();
    vault
        .add_credential(
            "GitHub Gist",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://gist.github.com".into(),
                username: "dev_gist".into(),
                password: "p2".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec![],
            11,
        )
        .unwrap();
    vault
        .add_credential(
            "Evil Phish",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://evil-github.com".into(),
                username: "attacker".into(),
                password: "p3".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec![],
            12,
        )
        .unwrap();

    let matches = vault
        .match_for_origin("https://gist.github.com/settings", 20)
        .unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].0, OriginMatchQuality::ExactOrigin);
    assert_eq!(matches[0].1.title, "GitHub Gist");
    assert_eq!(matches[1].0, OriginMatchQuality::SameRegistrableDomain);
    assert_eq!(matches[1].1.title, "GitHub Main");

    // Multi-part public suffix safety: `a.co.uk` must NOT match `b.co.uk`
    assert_eq!(OriginMatcher::registrable_domain("shop.bbc.co.uk"), "bbc.co.uk");
    assert_eq!(
        OriginMatcher::match_origins("https://a.co.uk", "https://b.co.uk"),
        None
    );

    // WebAuthn Passkey matching & monotonic sign_count increment
    let pk_id = vault
        .add_credential(
            "GitHub Passkey",
            VaultEntryKind::Passkey(PasskeyEntry {
                rp_id: "github.com".into(),
                rp_name: "GitHub".into(),
                credential_id: vec![1, 2, 3, 4],
                user_handle: vec![9, 8, 7],
                user_name: "aryan".into(),
                user_display_name: "Aryan".into(),
                public_key_cose: vec![0xa5, 0x01, 0x02],
                private_key_pkcs8: vec![0x30, 0x41, 0x02],
                sign_count: 10,
                transports: vec!["internal".into(), "hybrid".into()],
                backup_eligible: true,
                backup_state: true,
                discoverable: true,
            }),
            vec!["passkey".into()],
            30,
        )
        .unwrap();

    let pks = vault.match_passkeys_for_host("api.github.com", 40).unwrap();
    assert_eq!(pks.len(), 1);
    assert_eq!(vault.match_passkeys_for_host("evilgithub.com", 41).unwrap().len(), 0);
    assert_eq!(vault.record_passkey_assertion(pk_id, 50).unwrap(), 11);
}

#[test]
fn test_password_generator_strength_analyzer_and_vault_audit() {
    let mut rng = Csprng::from_seed([0x42; 32]);
    let generated = PasswordGenerator::generate(&PasswordGeneratorConfig::default(), &mut rng).unwrap();
    assert_eq!(generated.len(), 20);
    let strong_report = analyze_password_strength(&generated);
    assert!(strong_report.level >= PasswordStrengthLevel::Strong);
    assert!(strong_report.entropy_bits > 80.0);

    let weak_report = analyze_password_strength("P@ssw0rd");
    assert!(weak_report.level <= PasswordStrengthLevel::Weak);
    assert!(!weak_report.breach_pattern_hits.is_empty());

    let walk_report = analyze_password_strength("qwerty123456");
    assert!(walk_report.level <= PasswordStrengthLevel::Weak);
    assert!(!walk_report.breach_pattern_hits.is_empty());

    let phrase = PasswordGenerator::generate_passphrase(5, "-", true, true, &mut rng).unwrap();
    assert_eq!(phrase.split('-').count(), 5);

    // Luhn & card brand detection
    assert!(luhn_validate("4532 0151 1283 0366"));
    assert!(!luhn_validate("4532 0151 1283 0367"));
    assert_eq!(
        PaymentCardBrand::detect("4532 0151 1283 0366"),
        PaymentCardBrand::Visa
    );

    // Vault audit detects reused password, weak password, expired card, missing TOTP
    let mut vault = EncryptedVault::create("Audit#Master!1", VaultPolicy::fast_test(0), 1).unwrap();
    for site in ["https://site-a.com", "https://site-b.com"] {
        vault
            .add_credential(
                site,
                VaultEntryKind::Password(PasswordEntry {
                    origin: site.into(),
                    username: "user".into(),
                    password: "password123".into(),
                    totp_uri: None,
                    recovery_codes: vec![],
                    form_submit_url: None,
                    notes: "".into(),
                }),
                vec![],
                2,
            )
            .unwrap();
    }
    vault
        .add_credential(
            "Old Card",
            VaultEntryKind::PaymentCard(PaymentCardEntry {
                cardholder_name: "Alice".into(),
                card_number: "4532015112830366".into(),
                exp_month: 1,
                exp_year: 2023,
                cvc: "123".into(),
                billing_address: "123 Main St".into(),
                brand: PaymentCardBrand::Visa,
                nickname: "Expired Visa".into(),
            }),
            vec![],
            3,
        )
        .unwrap();

    let audit = vault.audit_vault(2026, 12, 10).unwrap();
    assert_eq!(audit.reused_password_groups.len(), 1);
    assert_eq!(audit.weak_password_ids.len(), 2);
    assert_eq!(audit.expired_card_ids.len(), 1);
    assert_eq!(audit.missing_totp_ids.len(), 2);
    assert!(audit.health_score < 60);
}

// ----------------------------------------------------------------------------
// 5. FTS5 Full-Text Search: Boolean, Phrase, Prefix, Field Filter, NEAR & Diacritics
// ----------------------------------------------------------------------------

#[test]
fn test_fts5_boolean_phrase_prefix_near_and_diacritics() {
    let mut idx = FtsHistoryIndex::new();
    let now = 1_700_000_000_000u64;

    idx.record_visit(
        "https://docs.nirvana.dev/storage/fts5-engine",
        "Nirvana Browser Engine — FTS5 Full-Text Search Architecture",
        "Fast inverted index with BM25 ranking and Café résumé Unicode folding",
        VisitType::Typed,
        now,
    );
    idx.record_visit(
        "https://docs.nirvana.dev/crypto/xchacha20",
        "Nirvana Cryptography — XChaCha20-Poly1305 Authenticated Vault",
        "Pure Rust memory-hard key derivation and zeroize protection",
        VisitType::Link,
        now - 10_000,
    );
    idx.record_visit(
        "https://news.ycombinator.com/item?id=12345",
        "Show HN: Building a Browser Engine in Pure Rust",
        "Discussion about layout, GPU shaders, and storage engines",
        VisitType::Link,
        now - 20_000,
    );

    // Exact phrase match
    let phrase_hits = idx.search("\"browser engine\"", 10, now).unwrap();
    assert_eq!(phrase_hits.len(), 2);
    // Non-adjacent phrase must NOT match
    let bad_phrase = idx.search("\"engine browser\"", 10, now).unwrap();
    assert!(bad_phrase.is_empty());

    // Boolean AND / NOT
    let bool_hits = idx.search("nirvana AND engine NOT crypto", 10, now).unwrap();
    assert_eq!(bool_hits.len(), 1);
    assert!(bool_hits[0].url.contains("fts5-engine"));

    // Boolean OR + parentheses
    let or_hits = idx.search("(xchacha20 OR ycombinator) AND rust", 10, now).unwrap();
    assert_eq!(or_hits.len(), 2);

    // Prefix wildcard
    let prefix_hits = idx.search("xchach*", 10, now).unwrap();
    assert_eq!(prefix_hits.len(), 1);

    // Column filter (`title:` vs `url:`)
    let col_hits = idx.search("url:ycombinator", 10, now).unwrap();
    assert_eq!(col_hits.len(), 1);
    assert!(idx.search("title:ycombinator", 10, now).unwrap().is_empty());

    // Diacritic folding (`cafe` matches `Café`, `resume` matches `résumé`)
    let unicode_hits = idx.search("cafe AND resume", 10, now).unwrap();
    assert_eq!(unicode_hits.len(), 1);

    // NEAR proximity query
    let near_hits = idx.search("NEAR(inverted ranking, 4)", 10, now).unwrap();
    assert_eq!(near_hits.len(), 1);
    let too_tight = idx.search("NEAR(inverted folding, 2)", 10, now).unwrap();
    assert!(too_tight.is_empty());

    // Invalid syntax returns FtsQueryError
    assert!(FtsQuery::parse("\"unterminated phrase").is_err());
}

#[test]
fn test_frecency_decay_and_bookmark_tree_operations() {
    let mut idx = FtsHistoryIndex::new();
    let day_ms = 86_400_000u64;
    let now = 2_000_000_000_000u64;

    // Old link visit (120 days ago)
    idx.record_visit(
        "https://old-rust.example.org/guide",
        "Rust Programming Guide",
        "General reference",
        VisitType::Link,
        now - 120 * day_ms,
    );
    // Recent typed visit (1 hour ago) + bookmarked
    idx.record_visit(
        "https://rust-lang.org/learn",
        "Rust Programming Guide — Official",
        "Official Rust learning resources",
        VisitType::Typed,
        now - 3_600_000,
    );
    let dev_folder = idx
        .create_bookmark_folder(BookmarkTree::BOOKMARKS_BAR_ID, "Rust Dev", now)
        .unwrap();
    let bm_id = idx
        .add_bookmark(
            dev_folder,
            "Rust Learn",
            "https://rust-lang.org/learn",
            vec!["systems".into(), "compiler".into()],
            now,
        )
        .unwrap();

    let suggestions = idx.omnibox_autocomplete("rust", 5, now);
    assert!(!suggestions.is_empty());
    assert_eq!(suggestions[0].url, "https://rust-lang.org/learn");
    assert_eq!(suggestions[0].source, SuggestionSource::HistoryAndBookmark);
    assert_eq!(
        suggestions[0].inline_autocomplete.as_deref(),
        Some("rust-lang.org/learn")
    );

    // Verify FrecencyScorer monotonic decay
    let scorer = FrecencyScorer::default();
    assert!(scorer.recency_decay(0.5) > scorer.recency_decay(10.0));
    assert!(scorer.recency_decay(10.0) > scorer.recency_decay(60.0));
    assert!(scorer.recency_decay(60.0) > scorer.recency_decay(180.0));

    // Export Netscape HTML & delete bookmark
    let html = idx.bookmarks().export_netscape_html();
    assert!(html.contains("Rust Learn"));
    assert!(html.contains("https://rust-lang.org/learn"));
    assert_eq!(idx.delete_bookmark(bm_id), 1);
    assert!(!idx.bookmarks().is_url_bookmarked("https://rust-lang.org/learn"));
}

#[test]
fn test_fts5_stress_20000_history_entries_submillisecond_omnibox() {
    let mut idx = FtsHistoryIndex::new();
    let now = 1_750_000_000_000u64;
    let domains = [
        "github.com",
        "docs.rs",
        "crates.io",
        "developer.mozilla.org",
        "wikipedia.org",
        "stackoverflow.com",
        "arxiv.org",
        "rust-lang.org",
    ];
    let topics = [
        "graphics",
        "webgpu",
        "storage",
        "cryptography",
        "networking",
        "layout",
        "javascript",
        "wasm",
        "compiler",
        "database",
    ];

    for i in 0..20_000usize {
        let dom = domains[i % domains.len()];
        let topic = topics[(i / 7) % topics.len()];
        let url = format!("https://{dom}/{topic}/article-{i}");
        let title = format!("Deep Dive into {topic} Architecture Part {i}");
        let desc = format!("Technical benchmark and design notes for {topic} module {i}");
        let vt = if i % 50 == 0 {
            VisitType::Typed
        } else {
            VisitType::Link
        };
        idx.record_visit(&url, &title, &desc, vt, now - (i as u64) * 60_000);
    }

    // Insert a high-frecency needle entry
    for _ in 0..5 {
        idx.record_visit(
            "https://nirvana.browser/quantum-storage-engine",
            "Quantum Storage Engine — Zero-Copy B-Tree & FTS5",
            "Sub-millisecond full-text omnibox search benchmark",
            VisitType::Typed,
            now,
        );
    }

    assert_eq!(idx.stats().history_entries, 20_001);

    let t0 = Instant::now();
    let hits = idx.omnibox_autocomplete("quantum stor", 8, now);
    let elapsed = t0.elapsed();

    assert!(!hits.is_empty());
    assert_eq!(
        hits[0].url,
        "https://nirvana.browser/quantum-storage-engine"
    );
    // Generous budget in CI, typically < 1ms in release mode
    assert!(
        elapsed.as_millis() < 250,
        "omnibox autocomplete took {elapsed:?} over 20,001 entries"
    );

    // Domain deletion cleans both history store and inverted index
    let deleted = idx.delete_history_for_domain("nirvana.browser");
    assert_eq!(deleted, 1);
    assert!(idx.omnibox_autocomplete("quantum", 5, now).is_empty());
}

// ----------------------------------------------------------------------------
// 6. CRDT Sync Engine: LWW-Element-Set Convergence, Out-of-Order Merges,
//    Cycle-Breaking, Encrypted SyncDelta & Tombstone Compaction
// ----------------------------------------------------------------------------

#[test]
fn test_lww_element_set_mathematical_crdt_laws() {
    let r1 = SyncReplicaId(1);
    let r2 = SyncReplicaId(2);
    let r3 = SyncReplicaId(3);

    let mut a = LwwElementSet::new(LwwBias::RemoveWins);
    let mut b = LwwElementSet::new(LwwBias::RemoveWins);
    let mut c = LwwElementSet::new(LwwBias::RemoveWins);

    a.insert("k1", "v1-a", HlcTimestamp::new(100, 0, r1));
    a.insert("k2", "v2-a", HlcTimestamp::new(105, 0, r1));
    b.insert("k1", "v1-b", HlcTimestamp::new(100, 0, r2)); // higher replica wins tie!
    b.remove("k2", HlcTimestamp::new(110, 0, r2));
    c.insert("k3", "v3-c", HlcTimestamp::new(102, 0, r3));
    c.insert("k2", "v2-c-resurrected", HlcTimestamp::new(120, 0, r3));

    // Commutativity: A ⊔ B == B ⊔ A
    let mut ab = a.clone();
    ab.merge(&b);
    let mut ba = b.clone();
    ba.merge(&a);
    assert_eq!(ab, ba);
    assert_eq!(ab.get(&"k1"), Some(&"v1-b"));
    assert_eq!(ab.get(&"k2"), None);

    // Associativity: (A ⊔ B) ⊔ C == A ⊔ (B ⊔ C)
    let mut ab_c = ab.clone();
    ab_c.merge(&c);
    let mut bc = b.clone();
    bc.merge(&c);
    let mut a_bc = a.clone();
    a_bc.merge(&bc);
    assert_eq!(ab_c, a_bc);
    assert_eq!(ab_c.get(&"k2"), Some(&"v2-c-resurrected"));

    // Idempotence: X ⊔ X == X
    let before = ab_c.clone();
    ab_c.merge(&before);
    assert_eq!(ab_c, before);
}

#[test]
fn test_bookmark_crdt_sync_out_of_order_convergence_and_encrypted_deltas() {
    let mut laptop = BookmarkCrdtSync::new(SyncReplicaId(10));
    let mut phone = BookmarkCrdtSync::new(SyncReplicaId(20));
    let mut desktop = BookmarkCrdtSync::new(SyncReplicaId(30));

    let folder_a = BookmarkId(100);
    let folder_b = BookmarkId(101);
    let bm_1 = BookmarkId(200);
    let bm_2 = BookmarkId(201);

    // Concurrent edits across 3 offline devices
    laptop.put_bookmark(
        SyncBookmarkRecord {
            id: folder_a,
            parent_id: BookmarkTree::BOOKMARKS_BAR_ID,
            kind: BookmarkNodeKind::Folder,
            title: "Folder A".into(),
            url: None,
            tags: vec![],
            position: 0,
            created_at_ms: 1000,
            updated_at_ms: 1000,
        },
        1000,
    );
    laptop.put_bookmark(
        SyncBookmarkRecord {
            id: bm_1,
            parent_id: folder_a,
            kind: BookmarkNodeKind::Bookmark,
            title: "Rust Docs".into(),
            url: Some("https://doc.rust-lang.org".into()),
            tags: vec!["rust".into()],
            position: 0,
            created_at_ms: 1001,
            updated_at_ms: 1001,
        },
        1001,
    );
    laptop.put_history(
        SyncHistoryRecord {
            normalized_url: "https://doc.rust-lang.org".into(),
            url: "https://doc.rust-lang.org".into(),
            title: "Rust Docs".into(),
            visit_count: 5,
            last_visit_ms: 1005,
            last_visit_type: VisitType::Typed,
        },
        1005,
    );

    // Phone creates Folder B and concurrently creates bm_2
    phone.put_bookmark(
        SyncBookmarkRecord {
            id: folder_b,
            parent_id: BookmarkTree::BOOKMARKS_BAR_ID,
            kind: BookmarkNodeKind::Folder,
            title: "Folder B".into(),
            url: None,
            tags: vec![],
            position: 1,
            created_at_ms: 1002,
            updated_at_ms: 1002,
        },
        1002,
    );
    phone.put_bookmark(
        SyncBookmarkRecord {
            id: bm_2,
            parent_id: folder_b,
            kind: BookmarkNodeKind::Bookmark,
            title: "MDN Web Docs".into(),
            url: Some("https://developer.mozilla.org".into()),
            tags: vec!["web".into()],
            position: 0,
            created_at_ms: 1003,
            updated_at_ms: 1003,
        },
        1003,
    );

    // Desktop concurrently deletes bm_2 at a later timestamp
    desktop.remove_bookmark(bm_2, 1050);

    // Exchange encrypted deltas in completely different orders across the 3 devices!
    let sync_key = [0x99u8; 32];
    let mut rng = Csprng::from_seed([0x77; 32]);
    let enc_laptop = laptop.export_delta_since(0).seal_encrypted(&sync_key, &mut rng);
    let enc_phone = phone.export_delta_since(0).seal_encrypted(&sync_key, &mut rng);
    let enc_desktop = desktop.export_delta_since(0).seal_encrypted(&sync_key, &mut rng);

    // Verify wrong sync key fails authentication
    assert!(matches!(
        enc_laptop.open(&[0x11u8; 32]),
        Err(VaultError::Crypto(CryptoError::AuthenticationFailed))
    ));

    let d_laptop = enc_laptop.open(&sync_key).unwrap();
    let d_phone = enc_phone.open(&sync_key).unwrap();
    let d_desktop = enc_desktop.open(&sync_key).unwrap();

    // Laptop receives: desktop -> phone -> laptop (duplicate)
    laptop.apply_delta(&d_desktop, 1100);
    laptop.apply_delta(&d_phone, 1101);
    laptop.apply_delta(&d_laptop, 1102);

    // Phone receives: laptop -> desktop
    phone.apply_delta(&d_laptop, 1100);
    phone.apply_delta(&d_desktop, 1101);

    // Desktop receives: phone -> laptop -> phone (duplicate)
    desktop.apply_delta(&d_phone, 1100);
    desktop.apply_delta(&d_laptop, 1101);
    desktop.apply_delta(&d_phone, 1102);

    // All 3 replicas converge to the exact same live bookmarks and history!
    assert_eq!(laptop.summary().live_bookmarks, 3); // folder_a, folder_b, bm_1 (bm_2 deleted)
    assert_eq!(phone.summary().live_bookmarks, 3);
    assert_eq!(desktop.summary().live_bookmarks, 3);
    assert_eq!(laptop.bookmarks_crdt(), phone.bookmarks_crdt());
    assert_eq!(phone.bookmarks_crdt(), desktop.bookmarks_crdt());

    let tree_l = laptop.materialize_bookmark_tree();
    let tree_d = desktop.materialize_bookmark_tree();
    assert_eq!(tree_l.bookmark_count(), 1);
    assert_eq!(tree_d.bookmark_count(), 1);
    assert!(tree_l.is_url_bookmarked("https://doc.rust-lang.org"));
    assert!(!tree_l.is_url_bookmarked("https://developer.mozilla.org"));

    // Tombstone compaction reclaims bm_2's tombstone once causal watermark passes 1050
    let purged = laptop.compact_tombstones(HlcTimestamp::new(1100, 0, SyncReplicaId(99)));
    assert_eq!(purged, 1);
    assert_eq!(laptop.summary().bookmark_tombstones, 0);
}

#[test]
fn test_crdt_concurrent_folder_move_cycle_breaking() {
    let mut r1 = BookmarkCrdtSync::new(SyncReplicaId(1));
    let mut r2 = BookmarkCrdtSync::new(SyncReplicaId(2));
    let f1 = BookmarkId(50);
    let f2 = BookmarkId(51);

    // r1 moves f1 under f2; concurrently r2 moves f2 under f1 -> cycle!
    r1.put_bookmark(
        SyncBookmarkRecord {
            id: f1,
            parent_id: f2,
            kind: BookmarkNodeKind::Folder,
            title: "F1".into(),
            url: None,
            tags: vec![],
            position: 0,
            created_at_ms: 100,
            updated_at_ms: 200,
        },
        200,
    );
    r2.put_bookmark(
        SyncBookmarkRecord {
            id: f2,
            parent_id: f1,
            kind: BookmarkNodeKind::Folder,
            title: "F2".into(),
            url: None,
            tags: vec![],
            position: 0,
            created_at_ms: 100,
            updated_at_ms: 200,
        },
        200,
    );

    r1.merge_replica(&r2, 300);
    r2.merge_replica(&r1, 300);

    let t1 = r1.materialize_bookmark_tree();
    let t2 = r2.materialize_bookmark_tree();
    // Deterministic cycle-breaking: larger ID (f2) re-parented to OTHER_BOOKMARKS_ID on both devices
    assert_eq!(
        t1.get(f2).unwrap().parent_id,
        Some(BookmarkTree::OTHER_BOOKMARKS_ID)
    );
    assert_eq!(
        t2.get(f2).unwrap().parent_id,
        Some(BookmarkTree::OTHER_BOOKMARKS_ID)
    );
    assert_eq!(t1.get(f1).unwrap().parent_id, Some(f2));
}

#[test]
fn test_vault_crdt_sync_envelopes_across_devices() {
    let policy = VaultPolicy::fast_test(0);
    let mut vault_a = EncryptedVault::create("SharedMaster!99", policy, 10).unwrap();
    let id1 = vault_a
        .add_credential(
            "Cloudflare",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://dash.cloudflare.com".into(),
                username: "ops@nirvana.dev".into(),
                password: "CF!Super#Secret99".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec!["infra".into()],
            10,
        )
        .unwrap();

    // Clone vault_a via blob to device B (same master key / salt)
    let blob = vault_a.export_blob(15).unwrap();
    let mut vault_b = EncryptedVault::import_blob(&blob, "SharedMaster!99", policy, 20).unwrap();

    // Device A adds a second credential and syncs only the encrypted envelope via BookmarkCrdtSync
    let id2 = vault_a
        .add_credential(
            "Linear",
            VaultEntryKind::Password(PasswordEntry {
                origin: "https://linear.app".into(),
                username: "aryan@nirvana.dev".into(),
                password: "LN!Super#Secret77".into(),
                totp_uri: None,
                recovery_codes: vec![],
                form_submit_url: None,
                notes: "".into(),
            }),
            vec!["work".into()],
            30,
        )
        .unwrap();

    let mut sync_a = BookmarkCrdtSync::new(SyncReplicaId(1));
    let mut sync_b = BookmarkCrdtSync::new(SyncReplicaId(2));
    sync_a.put_vault_entry(vault_a.encrypted_entry(id1).unwrap().clone(), 30);
    sync_a.put_vault_entry(vault_a.encrypted_entry(id2).unwrap().clone(), 31);

    let delta = sync_a.export_delta_since(0);
    let wire = delta.to_bytes();
    let decoded = nirvana_storage::vault_fts_history::FullSyncDelta::from_bytes(&wire).unwrap();
    sync_b.apply_delta(&decoded, 40);

    for (_, env) in sync_b.vault_crdt().live_entries() {
        vault_b.upsert_encrypted_entry(env.clone());
    }

    assert_eq!(vault_b.entry_count(), 2);
    let synced_cred = vault_b.get_credential(id2, 50).unwrap();
    assert_eq!(synced_cred.title, "Linear");
}

// ----------------------------------------------------------------------------
// 7. Additional Edge-Case & Brutal Verification Tests (Tests 16..=25)
// ----------------------------------------------------------------------------

#[test]
fn test_chacha20_streaming_chunked_vs_oneshot() {
    let key = [0x5au8; 32];
    let nonce = [0xa5u8; 12];
    let mut oneshot = vec![0x33u8; 512];
    let mut chunked = oneshot.clone();

    let mut c1 = ChaCha20::new(&key, 0, &nonce);
    c1.apply_keystream(&mut oneshot);

    let mut c2 = ChaCha20::new(&key, 0, &nonce);
    c2.apply_keystream(&mut chunked[..64]);
    c2.apply_keystream(&mut chunked[64..192]);
    c2.apply_keystream(&mut chunked[192..]);

    assert_eq!(oneshot, chunked);
}

#[test]
fn test_poly1305_streaming_incremental_matches_oneshot() {
    let key = [0x17u8; 32];
    let msg = b"The quick brown fox jumps over the lazy dog and verifies 130-bit Poly1305 limbs!";
    let oneshot = Poly1305::mac(&key, msg);

    let mut p = Poly1305::new(&key);
    for chunk in msg.chunks(7) {
        p.update(chunk);
    }
    assert_eq!(p.finalize(), oneshot);
}

#[test]
fn test_blake2b_keyed_and_streaming_boundaries() {
    let key = b"super-secret-blake2b-key";
    // Test exact 128-byte block boundary (critical for BLAKE2b final-block flag)
    let data = vec![0xab; 256];
    let mut h1 = Blake2b::new_keyed(key, 32).unwrap();
    h1.update(&data);
    let d1 = h1.finalize();

    let mut h2 = Blake2b::new_keyed(key, 32).unwrap();
    for chunk in data.chunks(19) {
        h2.update(chunk);
    }
    let d2 = h2.finalize();
    assert_eq!(d1, d2);
    assert_eq!(d1.len(), 32);
}

#[test]
fn test_constant_time_eq_and_secure_bytes() {
    assert!(constant_time_eq(b"nirvana", b"nirvana"));
    assert!(!constant_time_eq(b"nirvana", b"nirvanA"));
    assert!(!constant_time_eq(b"nirvana", b"nirvan"));

    let sb = nirvana_storage::vault_fts_history::SecureBytes::new(vec![1, 2, 3, 4]);
    let dbg = format!("{sb:?}");
    assert!(dbg.contains("REDACTED"));
    assert_eq!(sb.len(), 4);
}

#[test]
fn test_vault_search_update_delete_and_payment_card_masking() {
    let mut vault = EncryptedVault::create("CardVault#1", VaultPolicy::fast_test(0), 100).unwrap();
    let card_id = vault
        .add_credential(
            "Corporate Amex",
            VaultEntryKind::PaymentCard(PaymentCardEntry {
                cardholder_name: "Aryan".into(),
                card_number: "378282246310005".into(),
                exp_month: 8,
                exp_year: 2029,
                cvc: "1234".into(),
                billing_address: "1 Infinite Loop".into(),
                brand: PaymentCardBrand::detect("378282246310005"),
                nickname: "Travel Card".into(),
            }),
            vec!["travel".into()],
            100,
        )
        .unwrap();

    let mut cred = vault.get_credential(card_id, 101).unwrap();
    if let VaultEntryKind::PaymentCard(ref c) = cred.kind {
        assert_eq!(c.brand, PaymentCardBrand::Amex);
        assert_eq!(c.masked_number(), "•••• •••• •••• 0005");
        assert!(!c.is_expired(2026, 12));
    } else {
        panic!("expected payment card");
    }

    cred.favorite = true;
    cred.title = "Primary Corporate Amex".into();
    vault.update_credential(cred, 102).unwrap();

    let hits = vault.search_credentials("travel", 103).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].revision, 2);
    assert!(hits[0].favorite);

    assert!(vault.delete_credential(card_id, 104).unwrap());
    assert_eq!(vault.entry_count(), 0);
}

#[test]
fn test_vault_empty_master_password_and_error_cases() {
    assert!(matches!(
        EncryptedVault::create("", VaultPolicy::fast_test(0), 0),
        Err(VaultError::InvalidInput(_))
    ));
    let mut vault = EncryptedVault::create("Valid#Pass1", VaultPolicy::fast_test(0), 1).unwrap();
    let note_id = vault
        .add_credential(
            "Plain Note",
            VaultEntryKind::SecureNote(SecureNoteEntry {
                body: "hello".into(),
                custom_fields: vec![],
            }),
            vec![],
            2,
        )
        .unwrap();
    assert!(matches!(
        vault.generate_totp_for_entry(note_id, 100, 3),
        Err(VaultError::UnsupportedEntryKind(_))
    ));
    assert!(matches!(
        vault.record_passkey_assertion(note_id, 4),
        Err(VaultError::UnsupportedEntryKind(_))
    ));
}

#[test]
fn test_bookmark_tree_move_rename_and_cycle_prevention() {
    let mut tree = BookmarkTree::new();
    let f1 = tree
        .create_folder(BookmarkTree::BOOKMARKS_BAR_ID, "Engineering", 10)
        .unwrap();
    let f2 = tree.create_folder(f1, "Browser", 11).unwrap();
    let bm = tree
        .add_bookmark(f2, "Nirvana Repo", "https://github.com/nirvana/engine", vec![], 12)
        .unwrap();

    // Moving parent f1 inside its own child f2 must be rejected
    assert!(!tree.move_node(f1, f2, 13));
    // Moving bm to OTHER_BOOKMARKS_ID succeeds
    assert!(tree.move_node(bm, BookmarkTree::OTHER_BOOKMARKS_ID, 14));
    assert_eq!(tree.get(bm).unwrap().parent_id, Some(BookmarkTree::OTHER_BOOKMARKS_ID));
    assert!(tree.rename_node(bm, "Nirvana Engine Core", 15));
    assert_eq!(tree.get(bm).unwrap().title, "Nirvana Engine Core");
    // Root folders cannot be deleted
    assert!(tree.delete_node(BookmarkTree::BOOKMARKS_BAR_ID).is_empty());
}

#[test]
fn test_fts5_history_range_deletion_and_empty_omnibox_frecency() {
    let mut idx = FtsHistoryIndex::new();
    idx.record_visit("https://a.example", "Alpha", "desc", VisitType::Link, 1_000);
    idx.record_visit("https://b.example", "Beta", "desc", VisitType::Typed, 2_000);
    idx.record_visit("https://c.example", "Gamma", "desc", VisitType::Link, 3_000);

    // Empty omnibox returns top frecency items (Typed Beta ranks first)
    let top = idx.omnibox_autocomplete("", 3, 3_500);
    assert_eq!(top.len(), 3);
    assert_eq!(top[0].url, "https://b.example");

    // Delete [1_500, 2_500] removes only Beta
    assert_eq!(idx.delete_history_range(1_500, 2_500), 1);
    assert_eq!(idx.stats().history_entries, 2);
    assert!(idx.search("beta", 5, 4_000).unwrap().is_empty());
}

#[test]
fn test_fts5_stemming_and_stop_word_tokenizer_config() {
    let tok_cfg = nirvana_storage::vault_fts_history::TokenizerConfig {
        fold_diacritics: true,
        enable_stemming: true,
        filter_stop_words: true,
        min_token_len: 2,
        max_token_len: 32,
    };
    let mut idx = FtsHistoryIndex::with_config(
        tok_cfg,
        Default::default(),
        Default::default(),
    );
    idx.record_visit(
        "https://example.org/running-engines",
        "Running Storage Engines",
        "Benchmarking indexing performance",
        VisitType::Link,
        1_000,
    );
    // Stemmed query "engine" matches "Engines", "benchmark" matches "Benchmarking"
    let hits = idx.search("engine AND benchmark", 5, 2_000).unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn test_crdt_safe_compaction_watermark_and_lww_register() {
    let mut r1 = BookmarkCrdtSync::new(SyncReplicaId(1));
    let mut r2 = BookmarkCrdtSync::new(SyncReplicaId(2));

    let t1 = r1.remove_history("https://stale.example/page", 500);
    let _t2 = r2.put_history(
        SyncHistoryRecord {
            normalized_url: "https://fresh.example/page".into(),
            url: "https://fresh.example/page".into(),
            title: "Fresh".into(),
            visit_count: 1,
            last_visit_ms: 600,
            last_visit_type: VisitType::Link,
        },
        600,
    );

    r1.merge_replica(&r2, 700);
    r2.merge_replica(&r1, 700);

    let safe_wm = r1.safe_compaction_watermark().unwrap();
    assert!(safe_wm >= t1);
    assert_eq!(r1.compact_tombstones(safe_wm), 1);
    assert_eq!(r1.summary().history_tombstones, 0);

    // LwwRegister convergence
    let mut reg_a = nirvana_storage::vault_fts_history::LwwRegister::new("old", HlcTimestamp::new(10, 0, SyncReplicaId(1)));
    let reg_b = nirvana_storage::vault_fts_history::LwwRegister::new("new", HlcTimestamp::new(10, 0, SyncReplicaId(2)));
    reg_a.merge(reg_b);
    assert_eq!(*reg_a.get(), "new");
}

#[test]
fn csprng_from_entropy_uses_fresh_os_randomness() {
    use nirvana_storage::vault_fts_history::Csprng;
    // Two generators made back to back must not share a stream (the old seed came from the
    // clock and process id, so two vaults created in the same instant got the same keys).
    let mut a = Csprng::try_from_entropy().expect("OS randomness");
    let mut b = Csprng::from_entropy();
    let (mut x, mut y) = ([0u8; 32], [0u8; 32]);
    a.fill_bytes(&mut x);
    b.fill_bytes(&mut y);
    assert_ne!(x, y);
    assert_ne!(x, [0u8; 32]);
}
