use nirvana_js::runtime::JsRuntime;

fn eval_async(rt: &mut JsRuntime, body: &str) -> String {
    let script = format!(
        r#"
        globalThis.__testOut = null;
        globalThis.__testErr = null;
        function toHex(buf) {{
            var u = new Uint8Array(buf);
            var s = '';
            for (var i = 0; i < u.length; i++) {{
                s += ('0' + u[i].toString(16)).slice(-2);
            }}
            return s;
        }}
        function fromHex(hex) {{
            var out = new Uint8Array(hex.length / 2);
            for (var i = 0; i < out.length; i++) {{
                out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
            }}
            return out;
        }}
        function utf8(str) {{
            var out = new Uint8Array(str.length);
            for (var i = 0; i < str.length; i++) out[i] = str.charCodeAt(i);
            return out;
        }}
        (async function() {{
            try {{
                globalThis.__testOut = String(await (async function() {{
                    {body}
                }})());
            }} catch (e) {{
                globalThis.__testErr = (e && e.name ? e.name + ': ' : '') + (e && e.message ? e.message : String(e));
            }}
        }})();
        "#
    );
    rt.eval(&script).unwrap_or_else(|e| panic!("eval failed: {e}"));
    rt.flush_microtasks();
    let err = rt.eval("globalThis.__testErr || ''").unwrap();
    assert!(err.is_empty(), "async JS test threw: {err}");
    rt.eval("globalThis.__testOut").unwrap()
}

#[test]
fn nist_sha_1_256_384_512_vectors() {
    let mut rt = JsRuntime::new();

    // FIPS 180-4 "abc" test vectors
    let out = eval_async(
        &mut rt,
        r#"
        var abc = utf8('abc');
        var h1 = toHex(await crypto.subtle.digest('SHA-1', abc));
        var h256 = toHex(await crypto.subtle.digest({ name: 'SHA-256' }, abc));
        var h384 = toHex(await crypto.subtle.digest('SHA-384', abc));
        var h512 = toHex(await crypto.subtle.digest('SHA-512', abc));
        var empty256 = toHex(await crypto.subtle.digest('SHA-256', new Uint8Array(0)));
        return [h1, h256, h384, h512, empty256].join('|');
        "#,
    );
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts[0], "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        parts[1],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        parts[2],
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    assert_eq!(
        parts[3],
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        parts[4],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn rfc4231_hmac_sha256_sign_and_verify() {
    let mut rt = JsRuntime::new();

    // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
    let out = eval_async(
        &mut rt,
        r#"
        var key = await crypto.subtle.importKey(
            'raw',
            utf8('Jefe'),
            { name: 'HMAC', hash: 'SHA-256' },
            false,
            ['sign', 'verify']
        );
        var data = utf8('what do ya want for nothing?');
        var sig = await crypto.subtle.sign('HMAC', key, data);
        var ok = await crypto.subtle.verify('HMAC', key, sig, data);
        var tampered = new Uint8Array(sig.slice(0));
        tampered[0] ^= 0x01;
        var bad = await crypto.subtle.verify('HMAC', key, tampered, data);
        return toHex(sig) + '|' + ok + '|' + bad;
        "#,
    );
    assert_eq!(
        out,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843|true|false"
    );
}

#[test]
fn rfc7914_pbkdf2_hmac_sha256_and_derive_key() {
    let mut rt = JsRuntime::new();

    // PBKDF2-HMAC-SHA256("password", "salt", c=1, dkLen=32) =
    // 120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b
    // PBKDF2-HMAC-SHA256("password", "salt", c=2, dkLen=32) =
    // ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43
    let out = eval_async(
        &mut rt,
        r#"
        var base = await crypto.subtle.importKey(
            'raw',
            utf8('password'),
            'PBKDF2',
            false,
            ['deriveBits', 'deriveKey']
        );
        var bits1 = await crypto.subtle.deriveBits(
            { name: 'PBKDF2', hash: 'SHA-256', salt: utf8('salt'), iterations: 1 },
            base,
            256
        );
        var bits2 = await crypto.subtle.deriveBits(
            { name: 'PBKDF2', hash: 'SHA-256', salt: utf8('salt'), iterations: 2 },
            base,
            256
        );
        var aesKey = await crypto.subtle.deriveKey(
            { name: 'PBKDF2', hash: 'SHA-256', salt: utf8('salt'), iterations: 2 },
            base,
            { name: 'AES-GCM', length: 256 },
            true,
            ['encrypt', 'decrypt']
        );
        var rawAes = await crypto.subtle.exportKey('raw', aesKey);
        return [toHex(bits1), toHex(bits2), toHex(rawAes)].join('|');
        "#,
    );
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(
        parts[0],
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        parts[1],
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(parts[2], parts[1]);
}

#[test]
fn rfc5869_hkdf_sha256_test_case_1() {
    let mut rt = JsRuntime::new();

    // RFC 5869 Appendix A.1 (Test Case 1)
    let out = eval_async(
        &mut rt,
        r#"
        var ikm = fromHex('0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b');
        var salt = fromHex('000102030405060708090a0b0c');
        var info = fromHex('f0f1f2f3f4f5f6f7f8f9');
        var base = await crypto.subtle.importKey('raw', ikm, 'HKDF', false, ['deriveBits']);
        var okm = await crypto.subtle.deriveBits(
            { name: 'HKDF', hash: 'SHA-256', salt: salt, info: info },
            base,
            42 * 8
        );
        return toHex(okm);
        "#,
    );
    assert_eq!(
        out,
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
    );
}

#[test]
fn nist_aes_256_gcm_encrypt_decrypt_and_tamper_reject() {
    let mut rt = JsRuntime::new();

    // NIST SP 800-38D AES-256-GCM Test Case 16 (256-bit key, 96-bit IV, 60-byte PT, 20-byte AAD)
    let out = eval_async(
        &mut rt,
        r#"
        var keyBytes = fromHex('feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308');
        var iv = fromHex('cafebabefacedbaddecaf888');
        var pt = fromHex('d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39');
        var aad = fromHex('feedfacedeadbeeffeedfacedeadbeefabaddad2');

        var key = await crypto.subtle.importKey('raw', keyBytes, { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
        var ctWithTag = await crypto.subtle.encrypt(
            { name: 'AES-GCM', iv: iv, additionalData: aad, tagLength: 128 },
            key,
            pt
        );
        var decrypted = await crypto.subtle.decrypt(
            { name: 'AES-GCM', iv: iv, additionalData: aad, tagLength: 128 },
            key,
            ctWithTag
        );

        // Tamper 1 bit in ciphertext -> must reject!
        var tampered = new Uint8Array(ctWithTag.slice(0));
        tampered[0] ^= 0x80;
        var ctRejected = false;
        try {
            await crypto.subtle.decrypt({ name: 'AES-GCM', iv: iv, additionalData: aad }, key, tampered);
        } catch (e) {
            ctRejected = true;
        }

        // Wrong AAD -> must reject!
        var aadRejected = false;
        try {
            await crypto.subtle.decrypt({ name: 'AES-GCM', iv: iv, additionalData: utf8('wrong') }, key, ctWithTag);
        } catch (e) {
            aadRejected = true;
        }

        return [toHex(ctWithTag), toHex(decrypted) === toHex(pt), ctRejected, aadRejected].join('|');
        "#,
    );
    let parts: Vec<&str> = out.split('|').collect();
    // Expected NIST SP 800-38D Test Case 16 ciphertext + 128-bit tag:
    let expected_ct = "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662";
    let expected_tag = "76fc6ece0f4e1768cddf8853bb2d551b";
    assert_eq!(parts[0], format!("{expected_ct}{expected_tag}"));
    assert_eq!(parts[1], "true");
    assert_eq!(parts[2], "true");
    assert_eq!(parts[3], "true");
}

#[test]
fn nist_aes_cbc_and_aes_ctr_vectors() {
    let mut rt = JsRuntime::new();

    // NIST SP 800-38A F.2.1 AES-128-CBC + F.5.1 AES-128-CTR
    let out = eval_async(
        &mut rt,
        r#"
        var cbcKeyBytes = fromHex('2b7e151628aed2a6abf7158809cf4f3c');
        var cbcIv = fromHex('000102030405060708090a0b0c0d0e0f');
        var cbcPt = fromHex('6bc1bee22e409f96e93d7e117393172a');
        var cbcKey = await crypto.subtle.importKey('raw', cbcKeyBytes, 'AES-CBC', false, ['encrypt', 'decrypt']);
        var cbcCt = await crypto.subtle.encrypt({ name: 'AES-CBC', iv: cbcIv }, cbcKey, cbcPt);
        var cbcDec = await crypto.subtle.decrypt({ name: 'AES-CBC', iv: cbcIv }, cbcKey, cbcCt);

        // First block of cbcCt must match NIST F.2.1: 7649abac8119b246cee98e9b12e9197d
        var cbcBlock0 = toHex(cbcCt).slice(0, 32);

        var ctrKeyBytes = fromHex('2b7e151628aed2a6abf7158809cf4f3c');
        var ctrCounter = fromHex('f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff');
        var ctrPt = fromHex('6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51');
        var ctrKey = await crypto.subtle.importKey('raw', ctrKeyBytes, 'AES-CTR', false, ['encrypt', 'decrypt']);
        var ctrCt = await crypto.subtle.encrypt({ name: 'AES-CTR', counter: ctrCounter, length: 64 }, ctrKey, ctrPt);
        var ctrDec = await crypto.subtle.decrypt({ name: 'AES-CTR', counter: ctrCounter, length: 64 }, ctrKey, ctrCt);

        return [
            cbcBlock0,
            toHex(cbcDec) === toHex(cbcPt),
            toHex(ctrCt),
            toHex(ctrDec) === toHex(ctrPt)
        ].join('|');
        "#,
    );
    let parts: Vec<&str> = out.split('|').collect();
    assert_eq!(parts[0], "7649abac8119b246cee98e9b12e9197d");
    assert_eq!(parts[1], "true");
    assert_eq!(
        parts[2],
        "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff"
    );
    assert_eq!(parts[3], "true");
}

#[test]
fn generate_key_jwk_roundtrip_and_random_uuid() {
    let mut rt = JsRuntime::new();
    let out = eval_async(
        &mut rt,
        r#"
        var k = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, true, ['encrypt', 'decrypt']);
        var jwk = await crypto.subtle.exportKey('jwk', k);
        var k2 = await crypto.subtle.importKey('jwk', jwk, { name: 'AES-GCM' }, true, ['encrypt', 'decrypt']);
        var iv = new Uint8Array(12);
        crypto.getRandomValues(iv);
        var ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv: iv }, k, utf8('nirvana-crypto'));
        var pt = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: iv }, k2, ct);

        // Non-extractable key must reject exportKey
        var nonExt = await crypto.subtle.generateKey({ name: 'AES-GCM', length: 128 }, false, ['encrypt']);
        var rejected = false;
        try {
            await crypto.subtle.exportKey('raw', nonExt);
        } catch (e) {
            rejected = true;
        }

        var u1 = crypto.randomUUID();
        var u2 = crypto.randomUUID();
        var uuidRe = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
        return [
            jwk.kty,
            jwk.alg,
            toHex(pt) === toHex(utf8('nirvana-crypto')),
            rejected,
            uuidRe.test(u1) && uuidRe.test(u2) && u1 !== u2
        ].join('|');
        "#,
    );
    assert_eq!(out, "oct|A256GCM|true|true|true");
}
