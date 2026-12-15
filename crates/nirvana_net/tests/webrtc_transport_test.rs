use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use nirvana_net::{
    aes128_ctr_xor, crc32_ieee, crc32c_castagnoli, demux_webrtc_packet, hmac_sha1,
    tls12_prf_sha256, tsn_ge, tsn_gt, CandidatePair, CandidateTransport,
    CandidateType, DataChannelConfig, DataChannelEvent, DataChannelMessage, DataChannelState,
    DcepChannelType, DcepMessage, DemuxPacketKind, DeterministicRng, DtlsContentType,
    DtlsFingerprint, DtlsHandshakeState, DtlsRecord, DtlsRole, DtlsSetup, DtlsTransport,
    IceAgent, IceCandidate, IceConfig, IceConnectionState, IceRole, NominationMode,
    ReplayWindow64, RtcpNack, RtcpPacket, RtcpReceiverReport, RtcpRemb, RtcpReportBlock,
    RtcpSenderReport, RtpCodecParam, RtpPacket, SctpAssociation, SctpChunk, SctpHeader,
    SctpPacket, SctpState, SdpDirection, SdpLocalCapabilities, SdpMedia, SdpMediaKind,
    SdpParser, SdpSession, SrtpProtectionProfile, SrtpSession, SsrcInfo, StunAttribute,
    StunClass, StunErrorCode, StunMessage, StunMethod, WebRtcError, WebRtcTransport,
    XorMappedAddress, DTLS_VERSION_1_0, DTLS_VERSION_1_2, PPID_BINARY_EMPTY, PPID_STRING_EMPTY,
    STUN_FINGERPRINT_XOR, STUN_HEADER_LEN, STUN_MAGIC_COOKIE,
};

fn addr_v4(a: u8, b: u8, c: u8, d: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), port)
}

fn addr_v6(segments: [u16; 8], port: u16) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(
            segments[0],
            segments[1],
            segments[2],
            segments[3],
            segments[4],
            segments[5],
            segments[6],
            segments[7],
        )),
        port,
    )
}

fn exchange_dtls_handshake(client: &mut DtlsTransport, server: &mut DtlsTransport) {
    let mut to_server: VecDeque<Vec<u8>> = client.start_handshake().unwrap().into();
    let mut to_client: VecDeque<Vec<u8>> = VecDeque::new();

    for _ in 0..32 {
        let mut progressed = false;
        while let Some(pkt) = to_server.pop_front() {
            progressed = true;
            let (out, app) = server.handle_incoming(&pkt).unwrap();
            assert!(app.is_empty());
            to_client.extend(out);
        }
        while let Some(pkt) = to_client.pop_front() {
            progressed = true;
            let (out, app) = client.handle_incoming(&pkt).unwrap();
            assert!(app.is_empty());
            to_server.extend(out);
        }
        if !progressed {
            break;
        }
    }
    assert_eq!(client.state(), DtlsHandshakeState::Established);
    assert_eq!(server.state(), DtlsHandshakeState::Established);
}

fn pump_sctp_handshake(client: &mut SctpAssociation, server: &mut SctpAssociation, now_ms: u64) {
    let mut to_server: VecDeque<Vec<u8>> = VecDeque::from([client.initiate_handshake().unwrap()]);
    let mut to_client: VecDeque<Vec<u8>> = VecDeque::new();

    for _ in 0..16 {
        let mut progressed = false;
        while let Some(pkt) = to_server.pop_front() {
            progressed = true;
            to_client.extend(server.handle_packet(&pkt, now_ms).unwrap());
        }
        while let Some(pkt) = to_client.pop_front() {
            progressed = true;
            to_server.extend(client.handle_packet(&pkt, now_ms).unwrap());
        }
        if !progressed {
            break;
        }
    }
    assert_eq!(client.state(), SctpState::Established);
    assert_eq!(server.state(), SctpState::Established);
}

fn deliver_sctp_burst(
    sender: &mut SctpAssociation,
    receiver: &mut SctpAssociation,
    initial: Vec<Vec<u8>>,
    now_ms: u64,
) {
    let mut to_recv: VecDeque<Vec<u8>> = initial.into();
    let mut to_send: VecDeque<Vec<u8>> = VecDeque::new();
    for _ in 0..32 {
        let mut progressed = false;
        while let Some(pkt) = to_recv.pop_front() {
            progressed = true;
            to_send.extend(receiver.handle_packet(&pkt, now_ms).unwrap());
        }
        while let Some(pkt) = to_send.pop_front() {
            progressed = true;
            to_recv.extend(sender.handle_packet(&pkt, now_ms).unwrap());
        }
        if !progressed {
            break;
        }
    }
}

// ============================================================================
// 1. RFC 8489 STUN Tests
// ============================================================================

#[test]
fn stun_encode_decode_magic_cookie_and_xor_mapped_ipv4_ipv6() {
    let mut rng = DeterministicRng::new(0x1234_5678);
    let tx_id = rng.next_transaction_id();

    let mut req = StunMessage::binding_request(tx_id);
    req.add_attribute(StunAttribute::Username("ruser:luser".into()));
    req.add_attribute(StunAttribute::Priority(0x6E00_1EFF));
    req.add_attribute(StunAttribute::IceControlling(0xDEAD_BEEF_CAFE_BABE));
    req.add_attribute(StunAttribute::UseCandidate);
    req.add_attribute(StunAttribute::Software("Nirvana-ICE/1.0".into()));

    let wire = req.encode().unwrap();
    assert!(StunMessage::is_stun_packet(&wire));
    assert_eq!(
        u32::from_be_bytes([wire[4], wire[5], wire[6], wire[7]]),
        STUN_MAGIC_COOKIE
    );
    assert_eq!(wire[0] & 0xC0, 0);

    let decoded = StunMessage::decode(&wire).unwrap();
    assert_eq!(decoded.class, StunClass::Request);
    assert_eq!(decoded.method, StunMethod::Binding);
    assert_eq!(decoded.transaction_id, tx_id);
    assert_eq!(decoded.username(), Some("ruser:luser"));
    assert_eq!(decoded.priority(), Some(0x6E00_1EFF));
    assert_eq!(decoded.ice_controlling(), Some(0xDEAD_BEEF_CAFE_BABE));
    assert!(decoded.has_use_candidate());
    assert_eq!(decoded.software(), Some("Nirvana-ICE/1.0"));

    // IPv4 XOR-MAPPED-ADDRESS
    let v4_addr = addr_v4(203, 0, 113, 42, 54321);
    let resp_v4 = StunMessage::binding_success_response(tx_id, v4_addr);
    let wire_v4 = resp_v4.encode().unwrap();
    let dec_v4 = StunMessage::decode(&wire_v4).unwrap();
    assert_eq!(dec_v4.xor_mapped_address(), Some(v4_addr));

    // Verify wire XOR obfuscation actually masked port and IPv4 address.
    let xma_raw = XorMappedAddress::new(v4_addr).encode(&tx_id);
    assert_eq!(xma_raw[1], 0x01); // IPv4 family
    assert_ne!(
        u16::from_be_bytes([xma_raw[2], xma_raw[3]]),
        v4_addr.port()
    );
    assert_eq!(
        u16::from_be_bytes([xma_raw[2], xma_raw[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16),
        v4_addr.port()
    );

    // IPv6 XOR-MAPPED-ADDRESS
    let v6_addr = addr_v6([0x2001, 0x0DB8, 0x85A3, 0, 0, 0x8A2E, 0x0370, 0x7334], 61234);
    let resp_v6 = StunMessage::binding_success_response(tx_id, v6_addr);
    let wire_v6 = resp_v6.encode().unwrap();
    let dec_v6 = StunMessage::decode(&wire_v6).unwrap();
    assert_eq!(dec_v6.xor_mapped_address(), Some(v6_addr));
}

#[test]
fn stun_hmac_sha1_message_integrity_and_crc32_fingerprint() {
    let tx_id = [0xA1; 12];
    let key = b"ice-remote-password-secret-99";

    let mut msg = StunMessage::binding_request(tx_id);
    msg.add_attribute(StunAttribute::Username("alice:bob".into()));
    msg.add_attribute(StunAttribute::IceControlled(42));
    // Pre-existing stale integrity/fingerprint must be replaced cleanly.
    msg.add_attribute(StunAttribute::MessageIntegrity([0xFF; 20]));
    msg.add_attribute(StunAttribute::Fingerprint(0x1234_5678));

    let wire = msg.encode_with_integrity(Some(key), true).unwrap();
    let decoded = StunMessage::decode_and_verify(&wire, Some(key), true).unwrap();
    assert_eq!(decoded.username(), Some("alice:bob"));
    assert_eq!(decoded.ice_controlled(), Some(42));

    // Verify FINGERPRINT value directly using CRC-32 IEEE XOR 0x5354554E.
    let fp = decoded.fingerprint().expect("fingerprint present");
    let expected_fp = crc32_ieee(&wire[..wire.len() - 8]) ^ STUN_FINGERPRINT_XOR;
    assert_eq!(fp, expected_fp);

    // Verify HMAC-SHA1 directly on the slice preceding FINGERPRINT.
    let mi_offset = wire.len() - 8 - 24;
    let mut prefix = wire[..mi_offset].to_vec();
    let adj_len = (mi_offset - STUN_HEADER_LEN + 24) as u16;
    prefix[2..4].copy_from_slice(&adj_len.to_be_bytes());
    let expected_mac = hmac_sha1(key, &prefix);
    assert_eq!(&wire[mi_offset + 4..mi_offset + 24], &expected_mac);
}

#[test]
fn stun_tamper_rejection_integrity_fingerprint_and_header() {
    let tx_id = [0x33; 12];
    let key = b"super-secret-pwd";
    let mut msg = StunMessage::binding_request(tx_id);
    msg.add_attribute(StunAttribute::Username("u1:u2".into()));
    let wire = msg.encode_with_integrity(Some(key), true).unwrap();

    // 1. Wrong integrity key rejected.
    let wrong_key_err = StunMessage::decode_and_verify(&wire, Some(b"wrong-key"), true).unwrap_err();
    assert!(matches!(wrong_key_err, WebRtcError::StunIntegrityMismatch));

    // 2. Flip bit in FINGERPRINT -> CRC-32 fingerprint rejects.
    let mut tampered_fp = wire.clone();
    let len = tampered_fp.len();
    tampered_fp[len - 1] ^= 0x01;
    let fp_err = StunMessage::decode_and_verify(&tampered_fp, Some(key), true).unwrap_err();
    assert!(matches!(fp_err, WebRtcError::StunFingerprintMismatch));

    // 3. Flip bit in USERNAME -> MESSAGE-INTEGRITY rejects before FINGERPRINT, and
    //    without integrity key FINGERPRINT still catches the tamper.
    let mut tampered_attr = wire.clone();
    tampered_attr[25] ^= 0x01;
    let attr_mi_err = StunMessage::decode_and_verify(&tampered_attr, Some(key), true).unwrap_err();
    assert!(matches!(attr_mi_err, WebRtcError::StunIntegrityMismatch));
    let attr_fp_err = StunMessage::decode_and_verify(&tampered_attr, None, true).unwrap_err();
    assert!(matches!(attr_fp_err, WebRtcError::StunFingerprintMismatch));

    // 4. Recompute valid FINGERPRINT over tampered body without fixing HMAC -> Integrity fails.
    let new_fp = crc32_ieee(&tampered_attr[..len - 8]) ^ STUN_FINGERPRINT_XOR;
    tampered_attr[len - 4..].copy_from_slice(&new_fp.to_be_bytes());
    let mi_err = StunMessage::decode_and_verify(&tampered_attr, Some(key), true).unwrap_err();
    assert!(matches!(mi_err, WebRtcError::StunIntegrityMismatch));

    // 4. Missing FINGERPRINT when required -> StunFingerprintMismatch.
    let no_fp_wire = msg.encode_with_integrity(Some(key), false).unwrap();
    let missing_fp_err =
        StunMessage::decode_and_verify(&no_fp_wire, Some(key), true).unwrap_err();
    assert!(matches!(missing_fp_err, WebRtcError::StunFingerprintMismatch));

    // 5. Missing MESSAGE-INTEGRITY when key provided -> StunIntegrityMismatch.
    let plain_wire = msg.encode_with_integrity(None, true).unwrap();
    let missing_mi_err =
        StunMessage::decode_and_verify(&plain_wire, Some(key), true).unwrap_err();
    assert!(matches!(missing_mi_err, WebRtcError::StunIntegrityMismatch));

    // 6. Corrupt magic cookie -> InvalidFraming.
    let mut bad_cookie = wire;
    bad_cookie[4] ^= 0x80;
    assert!(!StunMessage::is_stun_packet(&bad_cookie));
    assert!(matches!(
        StunMessage::decode(&bad_cookie).unwrap_err(),
        WebRtcError::InvalidFraming(_)
    ));
}

#[test]
fn stun_error_codes_and_unknown_attributes() {
    let tx_id = [0x77; 12];
    let codes = [
        StunErrorCode::bad_request(),
        StunErrorCode::unauthorized(),
        StunErrorCode::unknown_attribute(),
        StunErrorCode::stale_nonce(),
        StunErrorCode::role_conflict(),
        StunErrorCode::server_error(),
    ];
    for err in codes {
        let mut resp = StunMessage::binding_error_response(tx_id, err.clone());
        if err.code == 420 {
            resp.add_attribute(StunAttribute::UnknownAttributes(vec![0x8028, 0x0024]));
        }
        let wire = resp.encode().unwrap();
        let dec = StunMessage::decode(&wire).unwrap();
        assert_eq!(dec.class, StunClass::ErrorResponse);
        assert_eq!(dec.error_code(), Some(&err));
    }

    // Odd-length UNKNOWN-ATTRIBUTES rejected.
    let err = StunAttribute::decode(0x000A, &[0x00, 0x01, 0x02], &tx_id).unwrap_err();
    assert!(matches!(err, WebRtcError::StunInvalidAttribute(_)));
}

// ============================================================================
// 2. RFC 8445 ICE Tests
// ============================================================================

#[test]
fn ice_candidate_priority_foundation_and_sdp_roundtrip() {
    let host_prio = IceCandidate::compute_priority(
        CandidateType::Host.default_type_preference(),
        65535,
        1,
    );
    let srflx_prio = IceCandidate::compute_priority(
        CandidateType::Srflx.default_type_preference(),
        65535,
        1,
    );
    let prflx_prio = IceCandidate::compute_priority(
        CandidateType::Prflx.default_type_preference(),
        65535,
        1,
    );
    let relay_prio = IceCandidate::compute_priority(
        CandidateType::Relay.default_type_preference(),
        65535,
        1,
    );
    // RFC 8445 type prefs: host(126) > prflx(110) > srflx(100) > relay(0).
    assert!(host_prio > prflx_prio);
    assert!(prflx_prio > srflx_prio);
    assert!(srflx_prio > relay_prio);

    // Pair priority formula RFC 8445 §6.1.2.3:
    // 2^32 * min(G, D) + 2 * max(G, D) + (G > D ? 1 : 0)
    let p_gt = CandidatePair::compute_pair_priority(2_000_000_000, 1_000_000_000);
    let p_lt = CandidatePair::compute_pair_priority(1_000_000_000, 2_000_000_000);
    assert_eq!(p_gt, p_lt + 1);

    let host = IceCandidate::new_host(addr_v4(192, 168, 1, 10, 50000), 1, 65535);
    let srflx = IceCandidate::new_srflx(
        addr_v4(198, 51, 100, 7, 61000),
        addr_v4(192, 168, 1, 10, 50000),
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1)),
        1,
        65535,
    );
    assert_ne!(host.foundation, srflx.foundation);
    assert_eq!(host.transport, CandidateTransport::Udp);

    for cand in [&host, &srflx] {
        let sdp_val = cand.to_sdp_value();
        let parsed = IceCandidate::from_sdp_value(&format!("a=candidate:{sdp_val}")).unwrap();
        assert_eq!(parsed.address, cand.address);
        assert_eq!(parsed.priority, cand.priority);
        assert_eq!(parsed.candidate_type, cand.candidate_type);
        assert_eq!(parsed.related_address, cand.related_address);
        assert_eq!(parsed.foundation, cand.foundation);
    }
}

#[test]
fn ice_connectivity_checks_and_regular_nomination_end_to_end() {
    let mut cfg_a = IceConfig::new(
        IceRole::Controlling,
        "ufragA",
        "passwordAAAAAAAA",
        0xAAA0_0000_0000_0001,
    );
    cfg_a.nomination_mode = NominationMode::Regular;
    cfg_a.ta_pacing_ms = 20;

    let mut cfg_b = IceConfig::new(
        IceRole::Controlled,
        "ufragB",
        "passwordBBBBBBBB",
        0xBBB0_0000_0000_0002,
    );
    cfg_b.nomination_mode = NominationMode::Regular;
    cfg_b.ta_pacing_ms = 20;

    let mut agent_a = IceAgent::new(cfg_a);
    let mut agent_b = IceAgent::new(cfg_b);

    let cand_a1 = IceCandidate::new_host(addr_v4(10, 0, 0, 1, 5001), 1, 65535);
    let cand_a2 = IceCandidate::new_host(addr_v4(10, 0, 0, 2, 5002), 1, 32768);
    let cand_b1 = IceCandidate::new_host(addr_v4(10, 0, 1, 1, 6001), 1, 65535);

    agent_a.set_remote_credentials("ufragB", "passwordBBBBBBBB");
    agent_b.set_remote_credentials("ufragA", "passwordAAAAAAAA");

    agent_a.add_local_candidate(cand_a1.clone());
    agent_a.add_local_candidate(cand_a2.clone());
    agent_a.add_remote_candidate(cand_b1.clone());

    agent_b.add_local_candidate(cand_b1);
    agent_b.add_remote_candidate(cand_a1);
    agent_b.add_remote_candidate(cand_a2);

    assert_eq!(agent_a.state(), IceConnectionState::Checking);
    assert_eq!(agent_a.pairs().len(), 2);

    // Simulate network over time ticks.
    for tick in (0..500u64).step_by(20) {
        let out_a = agent_a.poll_outbound(tick);
        for pkt in out_a {
            let replies = agent_b
                .handle_incoming_stun(pkt.from, pkt.to, &pkt.data, tick + 5)
                .unwrap();
            for r in replies {
                let extra = agent_a
                    .handle_incoming_stun(r.from, r.to, &r.data, tick + 10)
                    .unwrap();
                assert!(extra.is_empty());
            }
        }
        let out_b = agent_b.poll_outbound(tick + 10);
        for pkt in out_b {
            let replies = agent_a
                .handle_incoming_stun(pkt.from, pkt.to, &pkt.data, tick + 15)
                .unwrap();
            for r in replies {
                let extra = agent_b
                    .handle_incoming_stun(r.from, r.to, &r.data, tick + 18)
                    .unwrap();
                assert!(extra.is_empty());
            }
        }
        if agent_a.state() == IceConnectionState::Completed
            && agent_b.state() == IceConnectionState::Completed
        {
            break;
        }
    }

    assert_eq!(agent_a.state(), IceConnectionState::Completed);
    assert_eq!(agent_b.state(), IceConnectionState::Completed);
    let sel_a = agent_a.selected_pair().unwrap();
    let sel_b = agent_b.selected_pair().unwrap();
    assert!(sel_a.nominated_confirmed);
    assert!(sel_b.nominated_confirmed);
    assert_eq!(sel_a.local.address, sel_b.remote.address);
    assert_eq!(sel_a.remote.address, sel_b.local.address);
}

#[test]
fn ice_aggressive_nomination_and_prflx_discovery() {
    let mut cfg_a = IceConfig::new(IceRole::Controlling, "uA", "pwdAAAAAAAAAAAAA", 10);
    cfg_a.nomination_mode = NominationMode::Aggressive;
    cfg_a.ta_pacing_ms = 10;
    let mut cfg_b = IceConfig::new(IceRole::Controlled, "uB", "pwdBBBBBBBBBBBBB", 20);
    cfg_b.ta_pacing_ms = 10;

    let mut agent_a = IceAgent::new(cfg_a);
    let mut agent_b = IceAgent::new(cfg_b);

    // Agent B does NOT know Agent A's NAT-mapped address beforehand -> prflx discovery.
    let a_local = IceCandidate::new_host(addr_v4(192, 168, 0, 5, 4000), 1, 65535);
    let a_nat = addr_v4(198, 51, 100, 99, 44444);
    let b_local = IceCandidate::new_host(addr_v4(203, 0, 113, 5, 5000), 1, 65535);

    agent_a.set_remote_credentials("uB", "pwdBBBBBBBBBBBBB");
    agent_b.set_remote_credentials("uA", "pwdAAAAAAAAAAAAA");

    agent_a.add_local_candidate(a_local);
    agent_a.add_remote_candidate(b_local.clone());
    agent_b.add_local_candidate(b_local);

    let out_a = agent_a.poll_outbound(0);
    assert_eq!(out_a.len(), 1);
    let pkt = &out_a[0];
    // Simulate NAT rewriting source to `a_nat` on the wire to B.
    let replies = agent_b
        .handle_incoming_stun(a_nat, pkt.to, &pkt.data, 10)
        .unwrap();
    assert_eq!(agent_b.stats().prflx_discovered, 1);
    assert_eq!(agent_b.remote_candidates()[0].candidate_type, CandidateType::Prflx);
    assert_eq!(agent_b.remote_candidates()[0].address, a_nat);

    for r in replies {
        agent_a
            .handle_incoming_stun(r.from, r.to, &r.data, 20)
            .unwrap();
    }
    assert_eq!(agent_a.state(), IceConnectionState::Completed);
}

#[test]
fn ice_role_conflict_tie_breaking_both_controlling_and_both_controlled() {
    // Case 1: Both Controlling; A has higher tie_breaker (wins), B has lower (yields to Controlled).
    let mut cfg_a = IceConfig::new(IceRole::Controlling, "uA", "pwdAAAAAAAAAAAAA", 999);
    cfg_a.ta_pacing_ms = 5;
    let mut cfg_b = IceConfig::new(IceRole::Controlling, "uB", "pwdBBBBBBBBBBBBB", 100);
    cfg_b.ta_pacing_ms = 5;

    let mut a = IceAgent::new(cfg_a);
    let mut b = IceAgent::new(cfg_b);
    let ca = IceCandidate::new_host(addr_v4(10, 1, 1, 1, 1111), 1, 65535);
    let cb = IceCandidate::new_host(addr_v4(10, 2, 2, 2, 2222), 1, 65535);
    a.set_remote_credentials("uB", "pwdBBBBBBBBBBBBB");
    b.set_remote_credentials("uA", "pwdAAAAAAAAAAAAA");
    a.add_local_candidate(ca.clone());
    a.add_remote_candidate(cb.clone());
    b.add_local_candidate(cb);
    b.add_remote_candidate(ca);

    // B sends check as Controlling -> A sees Controlling with smaller tie-breaker -> replies 487 Role Conflict.
    let b_out = b.poll_outbound(0);
    assert_eq!(b_out.len(), 1);
    let a_replies = a
        .handle_incoming_stun(b_out[0].from, b_out[0].to, &b_out[0].data, 5)
        .unwrap();
    assert_eq!(a_replies.len(), 1);
    let err_msg = StunMessage::decode(&a_replies[0].data).unwrap();
    assert_eq!(err_msg.class, StunClass::ErrorResponse);
    assert_eq!(err_msg.error_code().unwrap().code, 487);

    // B receives 487 -> switches to Controlled and enqueues triggered check.
    b.handle_incoming_stun(a_replies[0].from, a_replies[0].to, &a_replies[0].data, 10)
        .unwrap();
    assert_eq!(a.role(), IceRole::Controlling);
    assert_eq!(b.role(), IceRole::Controlled);
    assert!(a.stats().role_conflicts >= 1);
    assert!(b.stats().role_conflicts >= 1);

    // Case 2: Both Controlled; C has larger tie-breaker so D sees smaller peer tie-breaker and switches to Controlling.
    let mut cfg_c = IceConfig::new(IceRole::Controlled, "uC", "pwdCCCCCCCCCCCCC", 50);
    cfg_c.ta_pacing_ms = 5;
    let mut cfg_d = IceConfig::new(IceRole::Controlled, "uD", "pwdDDDDDDDDDDDDD", 500);
    cfg_d.ta_pacing_ms = 5;
    let mut c = IceAgent::new(cfg_c);
    let mut d = IceAgent::new(cfg_d);
    let cc = IceCandidate::new_host(addr_v4(10, 3, 3, 3, 3333), 1, 65535);
    let cd = IceCandidate::new_host(addr_v4(10, 4, 4, 4, 4444), 1, 65535);
    c.set_remote_credentials("uD", "pwdDDDDDDDDDDDDD");
    d.set_remote_credentials("uC", "pwdCCCCCCCCCCCCC");
    c.add_local_candidate(cc.clone());
    c.add_remote_candidate(cd.clone());
    d.add_local_candidate(cd);
    d.add_remote_candidate(cc);

    let c_out = c.poll_outbound(0);
    let d_replies = d
        .handle_incoming_stun(c_out[0].from, c_out[0].to, &c_out[0].data, 5)
        .unwrap();
    // D has tie-breaker 500 >= 50 -> D switches to Controlling and sends Binding Success Response!
    assert_eq!(d.role(), IceRole::Controlling);
    let resp = StunMessage::decode(&d_replies[0].data).unwrap();
    assert_eq!(resp.class, StunClass::SuccessResponse);
}

#[test]
fn ice_consent_freshness_keepalive_and_timeout_disconnect() {
    let mut cfg_a = IceConfig::new(IceRole::Controlling, "uA", "pwdAAAAAAAAAAAAA", 10);
    cfg_a.nomination_mode = NominationMode::Aggressive;
    cfg_a.ta_pacing_ms = 10;
    cfg_a.consent_interval_ms = 1_000;
    cfg_a.consent_timeout_ms = 3_500;

    let mut cfg_b = IceConfig::new(IceRole::Controlled, "uB", "pwdBBBBBBBBBBBBB", 5);
    cfg_b.ta_pacing_ms = 10;
    cfg_b.consent_interval_ms = 1_000;
    cfg_b.consent_timeout_ms = 3_500;

    let mut a = IceAgent::new(cfg_a);
    let mut b = IceAgent::new(cfg_b);
    let ca = IceCandidate::new_host(addr_v4(10, 10, 0, 1, 5000), 1, 65535);
    let cb = IceCandidate::new_host(addr_v4(10, 10, 0, 2, 6000), 1, 65535);
    a.set_remote_credentials("uB", "pwdBBBBBBBBBBBBB");
    b.set_remote_credentials("uA", "pwdAAAAAAAAAAAAA");
    a.add_local_candidate(ca.clone());
    a.add_remote_candidate(cb.clone());
    b.add_local_candidate(cb);
    b.add_remote_candidate(ca);

    // Connect quickly.
    for t in (0..200u64).step_by(10) {
        for p in a.poll_outbound(t) {
            for r in b.handle_incoming_stun(p.from, p.to, &p.data, t + 1).unwrap() {
                a.handle_incoming_stun(r.from, r.to, &r.data, t + 2).unwrap();
            }
        }
        if a.state() == IceConnectionState::Completed {
            break;
        }
    }
    assert_eq!(a.state(), IceConnectionState::Completed);

    // Consent probe fires when interval elapses; answering keeps it Completed.
    let consent_pkts = a.poll_outbound(1_500);
    assert!(consent_pkts.iter().any(|p| p.is_consent));
    for p in consent_pkts {
        for r in b.handle_incoming_stun(p.from, p.to, &p.data, 1_505).unwrap() {
            a.handle_incoming_stun(r.from, r.to, &r.data, 1_510).unwrap();
        }
    }
    assert_eq!(a.state(), IceConnectionState::Completed);
    assert!(a.stats().consent_responses_received >= 1);

    // Silence past consent_timeout_ms (1510 + 3500 = 5010) -> Disconnected.
    let _ = a.poll_outbound(5_100);
    assert_eq!(a.state(), IceConnectionState::Disconnected);
}

// ============================================================================
// 3. RFC 8866 SDP Tests
// ============================================================================

#[test]
fn sdp_parse_canonical_serialize_and_roundtrip_crlf_lf() {
    let fp = DtlsFingerprint::from_certificate_der(b"test-der-certificate-bytes");
    let cand = IceCandidate::new_host(addr_v4(192, 0, 2, 10, 54320), 1, 65535);

    let mut audio = SdpMedia::new_rtp(
        SdpMediaKind::Audio,
        "0",
        SdpDirection::SendRecv,
        vec![RtpCodecParam::new(111, "opus", 48000, Some(2))
            .with_fmtp("minptime=10;useinbandfec=1")],
    );
    audio.ssrcs.push(SsrcInfo {
        ssrc: 0x1122_3344,
        cname: Some("nirvana-audio".into()),
        msid: Some("stream0 audio0".into()),
        mslabel: None,
        label: None,
    });
    audio.candidates.push(cand);

    let mut video = SdpMedia::new_rtp(
        SdpMediaKind::Video,
        "1",
        SdpDirection::SendOnly,
        vec![RtpCodecParam::new(96, "VP8", 90000, None)
            .with_rtcp_fb("nack")
            .with_rtcp_fb("nack pli")
            .with_rtcp_fb("goog-remb")],
    );
    video.ssrcs.push(SsrcInfo {
        ssrc: 0xAABB_CCDD,
        cname: Some("nirvana-video".into()),
        msid: Some("stream0 video0".into()),
        mslabel: None,
        label: None,
    });

    let dc = SdpMedia::new_datachannel("2", 5000, 262_144);

    let session = SdpSession {
        bundle_mids: vec!["0".into(), "1".into(), "2".into()],
        ice_ufrag: Some("ufragOffer".into()),
        ice_pwd: Some("pwdOfferLongEnough1234".into()),
        ice_options: vec!["trickle".into()],
        fingerprint: Some(fp.clone()),
        setup: Some(DtlsSetup::Actpass),
        media: vec![audio, video, dc],
        ..SdpSession::default()
    };

    let crlf_sdp = session.to_sdp_string();
    assert!(crlf_sdp.contains("\r\n"));
    assert!(crlf_sdp.contains("a=group:BUNDLE 0 1 2\r\n"));
    assert!(crlf_sdp.contains("a=rtcp-mux\r\n"));
    assert!(crlf_sdp.contains("a=ice-options:trickle\r\n"));
    assert!(crlf_sdp.contains("a=sctp-port:5000\r\n"));
    assert!(crlf_sdp.contains("a=max-message-size:262144\r\n"));

    let parsed_crlf = SdpParser::parse(&crlf_sdp).unwrap();
    let lf_sdp = crlf_sdp.replace("\r\n", "\n");
    let parsed_lf = SdpParser::parse(&lf_sdp).unwrap();
    assert_eq!(parsed_crlf, parsed_lf);
    assert_eq!(parsed_crlf.bundle_mids, vec!["0", "1", "2"]);
    assert_eq!(parsed_crlf.fingerprint.as_ref(), Some(&fp));
    assert_eq!(parsed_crlf.media.len(), 3);
    assert_eq!(parsed_crlf.media[0].ssrcs[0].ssrc, 0x1122_3344);
    assert_eq!(parsed_crlf.media[1].codecs[0].rtcp_fb.len(), 3);
    assert_eq!(parsed_crlf.media[2].sctp_port, Some(5000));
    assert_eq!(parsed_crlf.media[2].max_message_size, Some(262_144));
    assert_eq!(parsed_crlf.to_sdp_string(), crlf_sdp);
}

#[test]
fn sdp_offer_answer_negotiation_codecs_directions_dtls_and_bundle() {
    let offer_fp = DtlsFingerprint::from_certificate_der(b"offer-cert");
    let answer_fp = DtlsFingerprint::from_certificate_der(b"answer-cert");

    let offer = SdpSession {
        bundle_mids: vec!["audio".into(), "video".into(), "data".into()],
        ice_ufrag: Some("offUfrag".into()),
        ice_pwd: Some("offPwd1234567890123456".into()),
        ice_options: vec!["trickle".into()],
        fingerprint: Some(offer_fp),
        setup: Some(DtlsSetup::Actpass),
        media: vec![
            SdpMedia::new_rtp(
                SdpMediaKind::Audio,
                "audio",
                SdpDirection::SendOnly,
                vec![
                    RtpCodecParam::new(111, "opus", 48000, Some(2)),
                    RtpCodecParam::new(0, "PCMU", 8000, None),
                ],
            ),
            SdpMedia::new_rtp(
                SdpMediaKind::Video,
                "video",
                SdpDirection::SendRecv,
                vec![RtpCodecParam::new(98, "AV1", 90000, None)],
            ),
            SdpMedia::new_datachannel("data", 5000, 65536),
        ],
        ..SdpSession::default()
    };

    // Answerer supports opus (PT 109 locally -> must adopt offer's PT 111!)
    // and only VP8 video (no AV1 -> video m-line must be rejected with port=0 and excluded from BUNDLE).
    let local = SdpLocalCapabilities {
        ice_ufrag: "ansUfrag".into(),
        ice_pwd: "ansPwd1234567890123456".into(),
        fingerprint: answer_fp.clone(),
        prefer_dtls_active: true,
        audio_codecs: vec![RtpCodecParam::new(109, "opus", 48000, Some(2))],
        video_codecs: vec![RtpCodecParam::new(96, "VP8", 90000, None)],
        audio_direction: SdpDirection::SendRecv,
        video_direction: SdpDirection::RecvOnly,
        support_datachannel: true,
        sctp_port: 5000,
        max_message_size: 131_072,
        candidates: vec![IceCandidate::new_host(addr_v4(10, 0, 0, 2, 5000), 1, 65535)],
    };

    let answer = SdpParser::create_answer(&offer, &local).unwrap();
    assert_eq!(answer.origin.session_version, offer.origin.session_version + 1);
    assert_eq!(answer.fingerprint.as_ref(), Some(&answer_fp));
    assert_eq!(answer.bundle_mids, vec!["audio", "data"]);

    let ans_audio = answer.media_by_mid("audio").unwrap();
    assert!(!ans_audio.is_rejected());
    assert_eq!(ans_audio.direction, SdpDirection::RecvOnly); // offer sendonly + local sendrecv -> recvonly
    assert_eq!(ans_audio.codecs.len(), 1);
    assert_eq!(ans_audio.codecs[0].payload_type, 111); // Offer PT preserved
    assert_eq!(ans_audio.setup, Some(DtlsSetup::Active));
    assert!(ans_audio.rtcp_mux);

    let ans_video = answer.media_by_mid("video").unwrap();
    assert!(ans_video.is_rejected());
    assert_eq!(ans_video.port, 0);

    let ans_data = answer.media_by_mid("data").unwrap();
    assert!(!ans_data.is_rejected());
    assert_eq!(ans_data.sctp_port, Some(5000));
    assert_eq!(ans_data.max_message_size, Some(65536)); // min(offer 65536, local 131072)
}

#[test]
fn sdp_ssrc_mid_trickle_ice_and_effective_fallback() {
    let sess_fp = DtlsFingerprint::from_certificate_der(b"sess-cert");
    let media_fp = DtlsFingerprint::from_certificate_der(b"media-cert");
    let mut m0 = SdpMedia::new_rtp(
        SdpMediaKind::Audio,
        "m0",
        SdpDirection::SendRecv,
        vec![RtpCodecParam::new(111, "opus", 48000, Some(2))],
    );
    m0.setup = None;
    let mut m1 = SdpMedia::new_rtp(
        SdpMediaKind::Video,
        "m1",
        SdpDirection::RecvOnly,
        vec![RtpCodecParam::new(96, "VP9", 90000, None)],
    );
    m1.ice_ufrag = Some("m1ufrag".into());
    m1.ice_pwd = Some("m1pwd123456789012345".into());
    m1.fingerprint = Some(media_fp.clone());
    m1.setup = Some(DtlsSetup::Passive);

    let s = SdpSession {
        ice_ufrag: Some("sessUfrag".into()),
        ice_pwd: Some("sessPwd1234567890123".into()),
        ice_options: vec!["trickle".into()],
        fingerprint: Some(sess_fp.clone()),
        setup: Some(DtlsSetup::Actpass),
        media: vec![m0, m1],
        ..SdpSession::default()
    };

    assert_eq!(
        s.effective_ice_credentials(0),
        Some(("sessUfrag", "sessPwd1234567890123"))
    );
    assert_eq!(
        s.effective_ice_credentials(1),
        Some(("m1ufrag", "m1pwd123456789012345"))
    );
    assert_eq!(s.effective_fingerprint(0), Some(&sess_fp));
    assert_eq!(s.effective_fingerprint(1), Some(&media_fp));
    assert_eq!(s.effective_setup(0), Some(DtlsSetup::Actpass));
    assert_eq!(s.effective_setup(1), Some(DtlsSetup::Passive));
    assert!(s.media_by_mid("m1").is_some());
    assert!(s.media_by_mid("missing").is_none());
}

#[test]
fn sdp_malformed_rejection() {
    assert!(matches!(
        SdpParser::parse("o=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n").unwrap_err(),
        WebRtcError::SdpError(_)
    ));
    assert!(matches!(
        DtlsFingerprint::from_sdp_value("sha-256 ZZ:11").unwrap_err(),
        WebRtcError::SdpError(_)
    ));
    assert!(matches!(
        SdpParser::parse("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio badport RTP/AVP 0\r\n")
            .unwrap_err(),
        WebRtcError::SdpError(_)
    ));
}

// ============================================================================
// 4. DTLS 1.2 (RFC 6347 / RFC 5764) Tests
// ============================================================================

#[test]
fn dtls_record_framing_epoch_seq_and_48bit_wrap() {
    let seq48 = 0x0000_FFFF_FFFF_FFFEu64;
    let rec = DtlsRecord::new(
        DtlsContentType::ApplicationData,
        2,
        seq48 | (0xABCD << 48), // upper 16 bits must be masked off
        b"hello-dtls".to_vec(),
    );
    assert_eq!(rec.version, DTLS_VERSION_1_2);
    assert_eq!(rec.sequence_number, seq48);
    let wire = rec.encode().unwrap();
    assert!(DtlsRecord::is_dtls_packet(&wire));

    let (dec, consumed) = DtlsRecord::decode(&wire).unwrap();
    assert_eq!(consumed, wire.len());
    assert_eq!(dec, rec);

    // DTLS 1.0 record version (used by initial ClientHello) also accepted.
    let mut v10_wire = wire.clone();
    v10_wire[1..3].copy_from_slice(&DTLS_VERSION_1_0.to_be_bytes());
    assert_eq!(DtlsRecord::decode(&v10_wire).unwrap().0.version, DTLS_VERSION_1_0);

    // Unsupported version rejected.
    let mut bad_ver = wire;
    bad_ver[1..3].copy_from_slice(&0x0303u16.to_be_bytes());
    assert!(matches!(
        DtlsRecord::decode(&bad_ver).unwrap_err(),
        WebRtcError::DtlsError(_)
    ));
}

#[test]
fn dtls_full_handshake_state_machine_and_srtp_exporter() {
    let client_cert = b"client-x509-der-blob-0001".to_vec();
    let server_cert = b"server-x509-der-blob-0002".to_vec();
    let client_fp = DtlsFingerprint::from_certificate_der(&client_cert);
    let server_fp = DtlsFingerprint::from_certificate_der(&server_cert);

    let mut client = DtlsTransport::new(DtlsRole::Client, client_cert, Some(server_fp.clone()), 11);
    let mut server = DtlsTransport::new(DtlsRole::Server, server_cert, Some(client_fp.clone()), 22);

    assert_eq!(client.state(), DtlsHandshakeState::Initial);
    assert_eq!(server.state(), DtlsHandshakeState::Initial);

    exchange_dtls_handshake(&mut client, &mut server);

    assert_eq!(client.write_epoch(), 1);
    assert_eq!(client.read_epoch(), 1);
    assert_eq!(server.write_epoch(), 1);
    assert_eq!(server.read_epoch(), 1);
    assert_eq!(client.remote_fingerprint(), Some(&server_fp));
    assert_eq!(server.remote_fingerprint(), Some(&client_fp));

    let c_keys = client.export_srtp_keys().unwrap();
    let s_keys = server.export_srtp_keys().unwrap();
    assert_eq!(c_keys, s_keys);
    assert_eq!(c_keys.profile, SrtpProtectionProfile::Aes128CmHmacSha1_80);
    assert_ne!(c_keys.client_master_key, c_keys.server_master_key);
    assert_ne!(c_keys.client_master_salt, c_keys.server_master_salt);

    // Verify exporter directly against RFC 5705/5764 PRF label.
    let dummy = tls12_prf_sha256(&[1u8; 48], b"EXTRACTOR-dtls_srtp", &[2u8; 64], 60);
    assert_eq!(dummy.len(), 60);
}

#[test]
fn dtls_fingerprint_mismatch_and_replay_rejection() {
    let client_cert = b"client-cert-valid".to_vec();
    let server_cert = b"server-cert-actual".to_vec();
    let wrong_fp = DtlsFingerprint::from_certificate_der(b"server-cert-attacker");

    let mut client = DtlsTransport::new(DtlsRole::Client, client_cert, Some(wrong_fp), 33);
    let mut server = DtlsTransport::new(DtlsRole::Server, server_cert, None, 44);

    let ch1 = client.start_handshake().unwrap();
    let (hvr, _) = server.handle_incoming(&ch1[0]).unwrap();
    let (ch2, _) = client.handle_incoming(&hvr[0]).unwrap();
    let (sh_flight, _) = server.handle_incoming(&ch2[0]).unwrap();
    // Client processes ServerHello + Certificate + ServerHelloDone and catches mismatch!
    let mut mismatch_hit = false;
    for rec in sh_flight {
        if let Err(WebRtcError::DtlsError(msg)) = client.handle_incoming(&rec)
            && msg.contains("fingerprint mismatch")
        {
            mismatch_hit = true;
            break;
        }
    }
    assert!(mismatch_hit);
    assert_eq!(client.state(), DtlsHandshakeState::Failed);

    // Now test per-epoch anti-replay on an established session.
    let c_cert = b"c-ok".to_vec();
    let s_cert = b"s-ok".to_vec();
    let mut c_ok = DtlsTransport::new(
        DtlsRole::Client,
        c_cert.clone(),
        Some(DtlsFingerprint::from_certificate_der(&s_cert)),
        55,
    );
    let mut s_ok = DtlsTransport::new(
        DtlsRole::Server,
        s_cert,
        Some(DtlsFingerprint::from_certificate_der(&c_cert)),
        66,
    );
    exchange_dtls_handshake(&mut c_ok, &mut s_ok);

    let app = c_ok.wrap_application_data(b"sctp-payload-1").unwrap();
    let (_, received) = s_ok.handle_incoming(&app).unwrap();
    assert_eq!(received, vec![b"sctp-payload-1".to_vec()]);

    // Replaying the exact same epoch-1 record must fail anti-replay.
    let replay_err = s_ok.handle_incoming(&app).unwrap_err();
    assert!(matches!(replay_err, WebRtcError::SrtpReplayRejected { .. }));
}

#[test]
fn dtls_application_data_wrapping_and_fatal_alert() {
    let mut client = DtlsTransport::new(DtlsRole::Client, b"c".to_vec(), None, 77);
    let mut server = DtlsTransport::new(DtlsRole::Server, b"s".to_vec(), None, 88);

    // Wrapping or receiving ApplicationData before Established must fail.
    assert!(matches!(
        client.wrap_application_data(b"premature").unwrap_err(),
        WebRtcError::DtlsError(_)
    ));

    exchange_dtls_handshake(&mut client, &mut server);
    for i in 0..10u8 {
        let payload = vec![i; 64];
        let rec = server.wrap_application_data(&payload).unwrap();
        let (_, app) = client.handle_incoming(&rec).unwrap();
        assert_eq!(app, vec![payload]);
    }

    // Fatal DTLS alert transitions transport to Failed.
    let fatal_alert = DtlsRecord::new(DtlsContentType::Alert, 1, 99, vec![2, 40])
        .encode()
        .unwrap();
    let err = client.handle_incoming(&fatal_alert).unwrap_err();
    assert!(matches!(err, WebRtcError::DtlsError(_)));
    assert_eq!(client.state(), DtlsHandshakeState::Failed);
}

// ============================================================================
// 5. RFC 3711 SRTP / SRTCP & RTCP Tests
// ============================================================================

#[test]
fn srtp_aes128_ctr_and_hmac_sha1_80_and_32_roundtrip() {
    let master_key = [0x11u8; 16];
    let master_salt = [0x22u8; 14];

    // Cross-check low-level AES-128-CTR invertibility.
    let mut buf = b"AES-128-CTR plaintext verification".to_vec();
    let orig = buf.clone();
    aes128_ctr_xor(&master_key, &[0x33u8; 16], &mut buf);
    assert_ne!(buf, orig);
    aes128_ctr_xor(&master_key, &[0x33u8; 16], &mut buf);
    assert_eq!(buf, orig);

    for profile in [
        SrtpProtectionProfile::Aes128CmHmacSha1_80,
        SrtpProtectionProfile::Aes128CmHmacSha1_32,
    ] {
        let mut sender = SrtpSession::new(&master_key, &master_salt, profile);
        let mut receiver = SrtpSession::new(&master_key, &master_salt, profile);

        let mut rtp = RtpPacket::new(96, 1234, 90000, 0xCAFE_BABE, b"opus-frame-001".to_vec());
        rtp.marker = true;
        rtp.csrcs = vec![0x1111_2222, 0x3333_4444];
        rtp.extension = true;
        rtp.extension_profile = 0xBEDE;
        rtp.extension_data = vec![0x10, 0xAA, 0x00, 0x00];
        rtp.padding = true;
        rtp.padding_len = 4;

        let raw = rtp.encode().unwrap();
        let srtp = sender.protect_rtp(&raw).unwrap();
        assert_eq!(srtp.len(), raw.len() + profile.rtp_auth_tag_len());
        // Header remains unencrypted (first 12 bytes match).
        assert_eq!(&srtp[..12], &raw[..12]);

        // Tampering with encrypted payload fails MAC.
        let mut tampered = srtp.clone();
        tampered[28] ^= 0xFF;
        assert!(matches!(
            receiver.unprotect_rtp(&tampered).unwrap_err(),
            WebRtcError::SrtpAuthFailed
        ));

        // Tampering with RTP header (SSRC / seq) fails MAC.
        let mut tampered_hdr = srtp.clone();
        tampered_hdr[2] ^= 0x01;
        assert!(matches!(
            receiver.unprotect_rtp(&tampered_hdr).unwrap_err(),
            WebRtcError::SrtpAuthFailed
        ));

        let dec_raw = receiver.unprotect_rtp(&srtp).unwrap();
        let dec_rtp = RtpPacket::decode(&dec_raw).unwrap();
        assert_eq!(dec_rtp.payload, rtp.payload);
        assert_eq!(dec_rtp.csrcs, rtp.csrcs);
        assert_eq!(dec_rtp.extension_data, rtp.extension_data);
        assert!(dec_rtp.marker);
    }
}

#[test]
fn srtp_64_packet_anti_replay_window_and_out_of_order() {
    let mut rw = ReplayWindow64::new();
    assert!(rw.check_and_accept(100).is_ok());
    assert!(matches!(
        rw.check_and_accept(100).unwrap_err(),
        WebRtcError::SrtpReplayRejected { .. }
    ));
    // Window [37..=100] -> 37 is valid, 36 is too old (100 - 36 = 64 >= 64).
    assert!(rw.check_and_accept(37).is_ok());
    assert!(matches!(
        rw.check_and_accept(36).unwrap_err(),
        WebRtcError::SrtpReplayRejected { .. }
    ));

    // Live SrtpSession out-of-order + replay rejection.
    let key = [0x44u8; 16];
    let salt = [0x55u8; 14];
    let mut tx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);
    let mut rx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);

    let mut packets = Vec::new();
    for seq in 1..=80u16 {
        let rtp = RtpPacket::new(111, seq, u32::from(seq) * 960, 0xABCD_1234, vec![seq as u8; 20]);
        packets.push(tx.protect_rtp(&rtp.encode().unwrap()).unwrap());
    }

    // Receive seq 80 first, then seq 70 (out of order within 64 window) -> both OK.
    assert!(rx.unprotect_rtp(&packets[79]).is_ok());
    assert!(rx.unprotect_rtp(&packets[69]).is_ok());
    // Replaying seq 70 -> SrtpReplayRejected.
    assert!(matches!(
        rx.unprotect_rtp(&packets[69]).unwrap_err(),
        WebRtcError::SrtpReplayRejected { .. }
    ));
    // Receiving seq 10 (80 - 10 = 70 >= 64) -> SrtpReplayRejected.
    assert!(matches!(
        rx.unprotect_rtp(&packets[9]).unwrap_err(),
        WebRtcError::SrtpReplayRejected { .. }
    ));
    // Receiving seq 20 (80 - 20 = 60 < 64) -> OK!
    assert!(rx.unprotect_rtp(&packets[19]).is_ok());
}

#[test]
fn srtp_roc_rollover_across_0xffff_to_0() {
    let key = [0x66u8; 16];
    let salt = [0x77u8; 14];
    let ssrc = 0x5566_7788;

    let mut tx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);
    let mut rx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);

    // Seed near 0xFFFF rollover boundary.
    tx.set_ssrc_roc(ssrc, 0, 0xFFFB);
    rx.set_ssrc_roc(ssrc, 0, 0xFFFB);

    let seqs = [0xFFFCu16, 0xFFFD, 0xFFFE, 0xFFFF, 0x0000, 0x0001, 0x0002];
    let mut protected = Vec::new();
    for &seq in &seqs {
        let rtp = RtpPacket::new(96, seq, u32::from(seq) * 3000, ssrc, vec![(seq & 0xFF) as u8; 32]);
        protected.push((seq, tx.protect_rtp(&rtp.encode().unwrap()).unwrap()));
    }
    assert_eq!(tx.current_roc(ssrc), 1);

    // Deliver out-of-order across the rollover: 0xFFFE, 0xFFFF, 0x0001, 0xFFFD (old ROC 0!), 0x0000, 0x0002.
    let delivery_order = [2usize, 3, 5, 1, 4, 6];
    for idx in delivery_order {
        let (seq, ref srtp) = protected[idx];
        let raw = rx.unprotect_rtp(srtp).unwrap();
        let pkt = RtpPacket::decode(&raw).unwrap();
        assert_eq!(pkt.sequence_number, seq);
        assert_eq!(pkt.payload, vec![(seq & 0xFF) as u8; 32]);
    }
    assert_eq!(rx.current_roc(ssrc), 1);

    // Second rollover: ROC 1 -> ROC 2.
    tx.set_ssrc_roc(ssrc, 1, 0xFFFE);
    rx.set_ssrc_roc(ssrc, 1, 0xFFFE);
    for seq in [0xFFFFu16, 0x0000, 0x0001] {
        let rtp = RtpPacket::new(96, seq, 100, ssrc, b"roc2".to_vec());
        let srtp = tx.protect_rtp(&rtp.encode().unwrap()).unwrap();
        let dec = RtpPacket::decode(&rx.unprotect_rtp(&srtp).unwrap()).unwrap();
        assert_eq!(dec.sequence_number, seq);
        assert_eq!(dec.payload, b"roc2");
    }
    assert_eq!(tx.current_roc(ssrc), 2);
    assert_eq!(rx.current_roc(ssrc), 2);
}

#[test]
fn srtcp_protect_unprotect_replay_and_tamper() {
    let key = [0x88u8; 16];
    let salt = [0x99u8; 14];
    let mut tx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);
    let mut rx = SrtpSession::new(&key, &salt, SrtpProtectionProfile::Aes128CmHmacSha1_80);

    let sr = RtcpPacket::SenderReport(RtcpSenderReport {
        ssrc: 0x0102_0304,
        ntp_time: 0xDEAD_BEEF_1234_5678,
        rtp_time: 48000,
        packet_count: 150,
        octet_count: 180_000,
        reports: vec![],
    });
    let raw = sr.encode().unwrap();
    let srtcp = tx.protect_rtcp(&raw).unwrap();

    // E-bit (MSB of trailer index) must be set.
    let e_idx_pos = srtcp.len() - 14;
    assert_ne!(srtcp[e_idx_pos] & 0x80, 0);

    // Tamper fails MAC.
    let mut bad = srtcp.clone();
    bad[10] ^= 0x01;
    assert!(matches!(
        rx.unprotect_rtcp(&bad).unwrap_err(),
        WebRtcError::SrtpAuthFailed
    ));

    // Unprotect succeeds, then replay is rejected.
    let dec = rx.unprotect_rtcp(&srtcp).unwrap();
    assert_eq!(dec, raw);
    assert!(matches!(
        rx.unprotect_rtcp(&srtcp).unwrap_err(),
        WebRtcError::SrtpReplayRejected { .. }
    ));
}

#[test]
fn rtcp_sr_rr_nack_pli_fir_remb_compound_roundtrip() {
    let nack = RtcpNack::from_lost_sequences(0x1111, 0x2222, &[65534, 65535, 0, 2, 10, 40]);
    assert_eq!(nack.lost_sequence_numbers(), vec![65534, 65535, 0, 2, 10, 40]);

    let packets = vec![
        RtcpPacket::SenderReport(RtcpSenderReport {
            ssrc: 0x1000,
            ntp_time: 0x1122_3344_5566_7788,
            rtp_time: 90_000,
            packet_count: 420,
            octet_count: 512_000,
            reports: vec![RtcpReportBlock {
                ssrc: 0x2000,
                fraction_lost: 12,
                cumulative_lost: -5, // negative due to duplicated packets
                highest_seq: 65540,
                jitter: 34,
                last_sr: 0x3344_5566,
                delay_since_last_sr: 1024,
            }],
        }),
        RtcpPacket::ReceiverReport(RtcpReceiverReport {
            ssrc: 0x2000,
            reports: vec![RtcpReportBlock {
                ssrc: 0x1000,
                fraction_lost: 0,
                cumulative_lost: 17,
                highest_seq: 100,
                jitter: 5,
                last_sr: 0,
                delay_since_last_sr: 0,
            }],
        }),
        RtcpPacket::SourceDescription(vec![(0x1000, "nirvana@webrtc.local".into())]),
        RtcpPacket::Nack(nack),
        RtcpPacket::Pli {
            sender_ssrc: 0x2000,
            media_ssrc: 0x1000,
        },
        RtcpPacket::Fir {
            sender_ssrc: 0x2000,
            media_ssrc: 0x1000,
            requests: vec![(0x1000, 7)],
        },
        RtcpPacket::Remb(RtcpRemb {
            sender_ssrc: 0x2000,
            media_ssrc: 0,
            bitrate_bps: 2_500_000,
            ssrcs: vec![0x1000, 0x3000],
        }),
        RtcpPacket::Goodbye {
            ssrcs: vec![0x1000],
            reason: Some("done".into()),
        },
    ];

    let wire = RtcpPacket::encode_compound(&packets).unwrap();
    let decoded = RtcpPacket::decode_compound(&wire).unwrap();
    assert_eq!(decoded.len(), packets.len());
    assert_eq!(decoded[0], packets[0]);
    assert_eq!(decoded[1], packets[1]);
    assert_eq!(decoded[2], packets[2]);
    assert_eq!(decoded[3], packets[3]);
    assert_eq!(decoded[4], packets[4]);
    assert_eq!(decoded[5], packets[5]);
    assert_eq!(decoded[7], packets[7]);
    // REMB uses 6-bit exponent + 18-bit mantissa floating encoding (close approximation).
    if let RtcpPacket::Remb(r) = &decoded[6] {
        assert_eq!(r.ssrcs, vec![0x1000, 0x3000]);
        assert!((r.bitrate_bps as i64 - 2_500_000).abs() <= 16);
    } else {
        panic!("expected REMB packet");
    }
}

// ============================================================================
// 6. SCTP (RFC 4960 / 3758) & DCEP / RTCDataChannel (RFC 8832) Tests
// ============================================================================

#[test]
fn sctp_4way_handshake_and_crc32c_tamper_rejection() {
    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 101);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 202);

    let init = client.initiate_handshake().unwrap();
    assert_eq!(client.state(), SctpState::CookieWait);

    // Flip a bit in INIT -> CRC-32C checksum mismatch.
    let mut corrupt_init = init.clone();
    corrupt_init[16] ^= 0x01;
    assert!(matches!(
        SctpPacket::decode(&corrupt_init).unwrap_err(),
        WebRtcError::SctpChecksumMismatch
    ));

    // Valid CRC-32C check directly.
    let pkt = SctpPacket::decode(&init).unwrap();
    assert_eq!(pkt.header.source_port, 5000);
    let mut zeroed = init.clone();
    zeroed[8..12].copy_from_slice(&[0, 0, 0, 0]);
    assert_eq!(
        crc32c_castagnoli(&zeroed),
        u32::from_le_bytes([init[8], init[9], init[10], init[11]])
    );

    pump_sctp_handshake(&mut client, &mut server, 0);

    // Wrong verification tag rejected.
    let bad_tag_pkt = SctpPacket {
        header: SctpHeader {
            source_port: 5000,
            dest_port: 5000,
            verification_tag: 0xDEAD_BEEF,
            checksum: 0,
        },
        chunks: vec![SctpChunk::Heartbeat(vec![1, 2, 3, 4])],
    }
    .encode()
    .unwrap();
    assert!(matches!(
        server.handle_packet(&bad_tag_pkt, 10).unwrap_err(),
        WebRtcError::SctpError(_)
    ));
}

#[test]
fn sctp_dcep_open_ack_ordered_and_unordered_delivery() {
    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 11);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 22);
    pump_sctp_handshake(&mut client, &mut server, 0);

    // DCEP OPEN/ACK round-trip codec check.
    let dcep_open = DcepMessage::Open {
        channel_type: DcepChannelType::Reliable,
        priority: 256,
        reliability_param: 0,
        label: "chat".into(),
        protocol: "json".into(),
    };
    let dcep_wire = dcep_open.encode().unwrap();
    assert_eq!(DcepMessage::decode(&dcep_wire).unwrap(), dcep_open);

    // Ordered channel (client uses even stream IDs 0, 2, ...).
    let (ch_ord, open_ord) = client
        .create_data_channel(DataChannelConfig::new("ordered-ch"), 10)
        .unwrap();
    assert_eq!(ch_ord % 2, 0);
    deliver_sctp_burst(&mut client, &mut server, vec![open_ord.unwrap()], 10);

    // Unordered channel.
    let mut ucfg = DataChannelConfig::new("unordered-ch");
    ucfg.ordered = false;
    let (ch_unord, open_unord) = client.create_data_channel(ucfg, 15).unwrap();
    deliver_sctp_burst(&mut client, &mut server, vec![open_unord.unwrap()], 15);

    assert_eq!(
        client.data_channel(ch_ord).unwrap().state,
        DataChannelState::Open
    );
    assert_eq!(
        server.data_channel(ch_ord).unwrap().state,
        DataChannelState::Open
    );
    assert!(client
        .drain_events()
        .contains(&DataChannelEvent::Open(ch_ord)));
    assert!(server
        .drain_events()
        .contains(&DataChannelEvent::Open(ch_unord)));

    // Ordered delivery under out-of-order arrival: send m0, m1, m2; deliver m2, m1, THEN m0.
    let p0 = client.send_text(ch_ord, "msg-0", 20).unwrap();
    let p1 = client.send_text(ch_ord, "msg-1", 21).unwrap();
    let p2 = client.send_text(ch_ord, "msg-2", 22).unwrap();

    // Deliver p2 and p1 first -> server must buffer them and emit NO message events yet!
    let sack2 = server.handle_packet(&p2, 23).unwrap();
    let sack1 = server.handle_packet(&p1, 24).unwrap();
    assert!(server.drain_events().is_empty());

    // Now deliver p0 -> server releases msg-0, msg-1, msg-2 in exact SSN order!
    let sack0 = server.handle_packet(&p0, 25).unwrap();
    let ord_events = server.drain_events();
    assert_eq!(
        ord_events,
        vec![
            DataChannelEvent::Message {
                channel_id: ch_ord,
                message: DataChannelMessage::Text("msg-0".into()),
            },
            DataChannelEvent::Message {
                channel_id: ch_ord,
                message: DataChannelMessage::Text("msg-1".into()),
            },
            DataChannelEvent::Message {
                channel_id: ch_ord,
                message: DataChannelMessage::Text("msg-2".into()),
            },
        ]
    );
    for s in [sack2, sack1, sack0].into_iter().flatten() {
        client.handle_packet(&s, 26).unwrap();
    }
    assert_eq!(client.in_flight_count(), 0);

    // Unordered delivery delivers immediately out-of-order + empty string/binary PPIDs.
    let u0 = client.send_text(ch_unord, "", 30).unwrap();
    let u1 = client.send_binary(ch_unord, &[], 31).unwrap();
    let u2 = client.send_binary(ch_unord, b"\xDE\xAD\xBE\xEF", 32).unwrap();
    assert_eq!(
        SctpPacket::decode(&u0).unwrap().chunks[0],
        match &SctpPacket::decode(&u0).unwrap().chunks[0] {
            c @ SctpChunk::Data { ppid, .. } => {
                assert_eq!(*ppid, PPID_STRING_EMPTY);
                c.clone()
            }
            _ => unreachable!(),
        }
    );
    assert!(matches!(
        SctpPacket::decode(&u1).unwrap().chunks[0],
        SctpChunk::Data {
            ppid: PPID_BINARY_EMPTY,
            ..
        }
    ));

    server.handle_packet(&u2, 33).unwrap();
    server.handle_packet(&u0, 34).unwrap();
    server.handle_packet(&u1, 35).unwrap();
    let u_events = server.drain_events();
    assert_eq!(
        u_events,
        vec![
            DataChannelEvent::Message {
                channel_id: ch_unord,
                message: DataChannelMessage::Binary(b"\xDE\xAD\xBE\xEF".to_vec()),
            },
            DataChannelEvent::Message {
                channel_id: ch_unord,
                message: DataChannelMessage::Text(String::new()),
            },
            DataChannelEvent::Message {
                channel_id: ch_unord,
                message: DataChannelMessage::Binary(Vec::new()),
            },
        ]
    );
}

#[test]
fn sctp_tsn_sack_and_wraparound_arithmetic() {
    assert!(tsn_gt(0, u32::MAX));
    assert!(tsn_gt(5, u32::MAX - 10));
    assert!(!tsn_gt(u32::MAX, 0));
    assert!(tsn_ge(0, 0));
    assert!(tsn_ge(0, u32::MAX));

    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 300);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 400);
    client.set_rto_ms(50);
    pump_sctp_handshake(&mut client, &mut server, 0);

    let (ch, open_pkt) = client
        .create_data_channel(DataChannelConfig::new("reliable"), 10)
        .unwrap();
    deliver_sctp_burst(&mut client, &mut server, vec![open_pkt.unwrap()], 10);

    let p0 = client.send_text(ch, "pkt0", 20).unwrap();
    let p1 = client.send_text(ch, "pkt1-dropped", 21).unwrap();
    let p2 = client.send_text(ch, "pkt2", 22).unwrap();
    assert_eq!(client.in_flight_count(), 3);

    // Drop p1; deliver p0 and p2 -> SACK has gap ack block for p2.
    let mut sacks = server.handle_packet(&p0, 23).unwrap();
    sacks.extend(server.handle_packet(&p2, 24).unwrap());
    let last_sack = SctpPacket::decode(sacks.last().unwrap()).unwrap();
    if let SctpChunk::Sack { gap_ack_blocks, .. } = &last_sack.chunks[0] {
        assert_eq!(gap_ack_blocks, &vec![(2, 2)]);
    } else {
        panic!("expected SACK chunk");
    }

    for s in sacks {
        client.handle_packet(&s, 25).unwrap();
    }
    // Only p1 remains unacked!
    assert_eq!(client.in_flight_count(), 1);

    // Advance past RTO -> poll_timers retransmits ONLY p1!
    let rexmits = client.poll_timers(100).unwrap();
    assert_eq!(rexmits.len(), 1);
    assert_eq!(
        SctpPacket::decode(&rexmits[0]).unwrap().chunks,
        SctpPacket::decode(&p1).unwrap().chunks
    );
    deliver_sctp_burst(&mut client, &mut server, rexmits, 105);
    assert_eq!(client.in_flight_count(), 0);
}

#[test]
fn sctp_pr_max_retransmits_abandonment_and_forward_tsn() {
    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 500);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 600);
    client.set_rto_ms(40);
    pump_sctp_handshake(&mut client, &mut server, 0);

    let mut cfg = DataChannelConfig::new("pr-rexmit");
    cfg.max_retransmits = Some(2);
    let (ch, open_pkt) = client.create_data_channel(cfg, 10).unwrap();
    deliver_sctp_burst(&mut client, &mut server, vec![open_pkt.unwrap()], 10);
    client.drain_events();
    server.drain_events();

    // Send m0 (will be dropped forever) and m1 (arrives out-of-order on ordered channel).
    let _m0_dropped = client.send_text(ch, "lost-forever", 20).unwrap();
    let m1 = client.send_text(ch, "after-gap", 21).unwrap();

    // Deliver m1 -> server buffers it waiting for m0's SSN.
    let s1 = server.handle_packet(&m1, 25).unwrap();
    for s in s1 {
        client.handle_packet(&s, 30).unwrap();
    }
    assert!(server.drain_events().is_empty());

    // Advance timers: rto=40 -> rexmit 1 at 60 (next 60+80=140) -> rexmit 2 at 140 (next 140+160=300) -> abandon at 300!
    let r1 = client.poll_timers(60).unwrap();
    assert_eq!(r1.len(), 1); // rexmit 1 (dropped)
    let r2 = client.poll_timers(140).unwrap();
    assert_eq!(r2.len(), 1); // rexmit 2 (dropped)
    let r3 = client.poll_timers(300).unwrap();
    assert_eq!(r3.len(), 1); // FORWARD-TSN!

    let fwd_pkt = SctpPacket::decode(&r3[0]).unwrap();
    assert!(matches!(fwd_pkt.chunks[0], SctpChunk::ForwardTsn { .. }));
    assert_eq!(client.in_flight_count(), 0);
    assert_eq!(client.buffered_amount(ch), 0);

    // Deliver FORWARD-TSN to server -> server advances past lost m0 and immediately delivers m1!
    deliver_sctp_burst(&mut client, &mut server, r3, 305);
    assert_eq!(
        server.drain_events(),
        vec![DataChannelEvent::Message {
            channel_id: ch,
            message: DataChannelMessage::Text("after-gap".into()),
        }]
    );
}

#[test]
fn sctp_pr_max_packet_lifetime_abandonment() {
    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 700);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 800);
    client.set_rto_ms(200);
    pump_sctp_handshake(&mut client, &mut server, 0);

    let mut cfg = DataChannelConfig::new("pr-timed");
    cfg.max_packet_life_time_ms = Some(150);
    let (ch, open_pkt) = client.create_data_channel(cfg, 10).unwrap();
    deliver_sctp_burst(&mut client, &mut server, vec![open_pkt.unwrap()], 10);
    server.drain_events();

    let _m0_dropped = client.send_text(ch, "expired-msg", 100).unwrap();
    let m1 = client.send_text(ch, "fresh-msg", 101).unwrap();
    let s1 = server.handle_packet(&m1, 105).unwrap();
    for s in s1 {
        client.handle_packet(&s, 110).unwrap();
    }
    assert!(server.drain_events().is_empty());

    // Mutually exclusive check on DataChannelConfig.
    let mut invalid_cfg = DataChannelConfig::new("invalid");
    invalid_cfg.max_retransmits = Some(1);
    invalid_cfg.max_packet_life_time_ms = Some(100);
    assert!(matches!(
        invalid_cfg.to_dcep_params().unwrap_err(),
        WebRtcError::DataChannelError(_)
    ));

    // At t=250 (100 + 150), m0 expires before RTO even fires and emits FORWARD-TSN!
    let out = client.poll_timers(250).unwrap();
    assert_eq!(out.len(), 1);
    assert!(matches!(
        SctpPacket::decode(&out[0]).unwrap().chunks[0],
        SctpChunk::ForwardTsn { .. }
    ));

    deliver_sctp_burst(&mut client, &mut server, out, 255);
    assert_eq!(
        server.drain_events(),
        vec![DataChannelEvent::Message {
            channel_id: ch,
            message: DataChannelMessage::Text("fresh-msg".into()),
        }]
    );
}

#[test]
fn datachannel_buffered_amount_and_low_threshold_events() {
    let mut client = SctpAssociation::new(5000, 5000, DtlsRole::Client, 900);
    let mut server = SctpAssociation::new(5000, 5000, DtlsRole::Server, 901);
    pump_sctp_handshake(&mut client, &mut server, 0);

    let mut cfg = DataChannelConfig::new("bulk");
    cfg.buffered_amount_low_threshold = 50;
    let (ch, open_pkt) = client.create_data_channel(cfg, 10).unwrap();
    deliver_sctp_burst(&mut client, &mut server, vec![open_pkt.unwrap()], 10);
    client.drain_events();

    let p1 = client.send_binary(ch, &[1u8; 60], 20).unwrap();
    let p2 = client.send_binary(ch, &[2u8; 40], 21).unwrap();
    assert_eq!(client.buffered_amount(ch), 100);

    // Ack p1 (60 bytes) -> buffered_amount drops from 100 (> 50) to 40 (<= 50) -> fires BufferedAmountLow!
    let sack1 = server.handle_packet(&p1, 22).unwrap();
    for s in sack1 {
        client.handle_packet(&s, 23).unwrap();
    }
    assert_eq!(client.buffered_amount(ch), 40);
    assert_eq!(
        client.drain_events(),
        vec![DataChannelEvent::BufferedAmountLow(ch)]
    );

    // Raise threshold above remaining 40 and ack p2 -> drops to 0.
    client.set_buffered_amount_low_threshold(ch, 10).unwrap();
    let sack2 = server.handle_packet(&p2, 24).unwrap();
    for s in sack2 {
        client.handle_packet(&s, 25).unwrap();
    }
    assert_eq!(client.buffered_amount(ch), 0);
    assert_eq!(
        client.drain_events(),
        vec![DataChannelEvent::BufferedAmountLow(ch)]
    );

    client.close_data_channel(ch).unwrap();
    assert_eq!(
        client.data_channel(ch).unwrap().state,
        DataChannelState::Closed
    );
}

// ============================================================================
// 7. Demux & Unified End-to-End WebRtcTransport Stress Tests
// ============================================================================

#[test]
fn webrtc_demux_rfc7983_and_rfc5761_classification() {
    let stun = StunMessage::binding_request([0x42; 12]).encode().unwrap();
    assert_eq!(demux_webrtc_packet(&stun), DemuxPacketKind::Stun);

    let dtls = DtlsRecord::new(DtlsContentType::Handshake, 0, 0, vec![1, 2, 3])
        .encode()
        .unwrap();
    assert_eq!(demux_webrtc_packet(&dtls), DemuxPacketKind::Dtls);

    let rtp = RtpPacket::new(96, 1, 1000, 0x1234, vec![0xAA; 16])
        .encode()
        .unwrap();
    assert_eq!(demux_webrtc_packet(&rtp), DemuxPacketKind::Rtp);

    let rtcp = RtcpPacket::Pli {
        sender_ssrc: 1,
        media_ssrc: 2,
    }
    .encode()
    .unwrap();
    assert_eq!(demux_webrtc_packet(&rtcp), DemuxPacketKind::Rtcp);

    assert_eq!(demux_webrtc_packet(&[255, 0, 1]), DemuxPacketKind::Unknown);
    assert_eq!(demux_webrtc_packet(&[]), DemuxPacketKind::Unknown);
}

#[test]
fn webrtc_transport_end_to_end_stress_ice_dtls_srtp_sctp() {
    let cert_a = b"peer-a-der-cert-2026".to_vec();
    let cert_b = b"peer-b-der-cert-2026".to_vec();
    let fp_a = DtlsFingerprint::from_certificate_der(&cert_a);
    let fp_b = DtlsFingerprint::from_certificate_der(&cert_b);

    let mut ice_cfg_a = IceConfig::new(IceRole::Controlling, "uA", "pwdAAAAAAAAAAAAA", 100);
    ice_cfg_a.ta_pacing_ms = 10;
    let mut ice_cfg_b = IceConfig::new(IceRole::Controlled, "uB", "pwdBBBBBBBBBBBBB", 50);
    ice_cfg_b.ta_pacing_ms = 10;

    let mut peer_a = WebRtcTransport::new(
        ice_cfg_a,
        DtlsRole::Client,
        cert_a,
        Some(fp_b),
        5000,
        0xAAAA,
    );
    let mut peer_b = WebRtcTransport::new(
        ice_cfg_b,
        DtlsRole::Server,
        cert_b,
        Some(fp_a),
        5000,
        0xBBBB,
    );

    // 1. ICE connectivity + nomination.
    let ca = IceCandidate::new_host(addr_v4(10, 50, 0, 1, 50000), 1, 65535);
    let cb = IceCandidate::new_host(addr_v4(10, 50, 0, 2, 50001), 1, 65535);
    peer_a.ice.set_remote_credentials("uB", "pwdBBBBBBBBBBBBB");
    peer_b.ice.set_remote_credentials("uA", "pwdAAAAAAAAAAAAA");
    peer_a.ice.add_local_candidate(ca.clone());
    peer_a.ice.add_remote_candidate(cb.clone());
    peer_b.ice.add_local_candidate(cb);
    peer_b.ice.add_remote_candidate(ca);

    for t in (0..300u64).step_by(10) {
        for pkt in peer_a.ice.poll_outbound(t) {
            assert_eq!(demux_webrtc_packet(&pkt.data), DemuxPacketKind::Stun);
            for r in peer_b
                .ice
                .handle_incoming_stun(pkt.from, pkt.to, &pkt.data, t + 1)
                .unwrap()
            {
                peer_a
                    .ice
                    .handle_incoming_stun(r.from, r.to, &r.data, t + 2)
                    .unwrap();
            }
        }
        if peer_a.ice.state() == IceConnectionState::Completed
            && peer_b.ice.state() == IceConnectionState::Completed
        {
            break;
        }
    }
    assert_eq!(peer_a.ice.state(), IceConnectionState::Completed);

    // 2. DTLS handshake + SRTP export.
    exchange_dtls_handshake(&mut peer_a.dtls, &mut peer_b.dtls);
    peer_a.initialize_srtp_from_dtls().unwrap();
    peer_b.initialize_srtp_from_dtls().unwrap();

    // 3. Stress 200 RTP packets across seq wrap (0xFF9C..0x10064) + compound RTCP over SRTP/SRTCP.
    let ssrc = 0x7788_99AA;
    peer_a.srtp_send.as_mut().unwrap().set_ssrc_roc(ssrc, 0, 0xFF9B);
    peer_b.srtp_recv.as_mut().unwrap().set_ssrc_roc(ssrc, 0, 0xFF9B);

    for i in 0..200u16 {
        let seq = 0xFF9Cu16.wrapping_add(i);
        let rtp = RtpPacket::new(
            111,
            seq,
            u32::from(i) * 960,
            ssrc,
            format!("audio-frame-{i}").into_bytes(),
        );
        let srtp_wire = peer_a.send_rtp(&rtp).unwrap();
        assert_eq!(demux_webrtc_packet(&srtp_wire), DemuxPacketKind::Rtp);
        let dec = peer_b.recv_rtp(&srtp_wire).unwrap();
        assert_eq!(dec.sequence_number, seq);
        assert_eq!(dec.payload, rtp.payload);
    }
    assert_eq!(peer_b.srtp_recv.as_ref().unwrap().current_roc(ssrc), 1);

    let rtcp_wire = peer_b
        .send_rtcp(&[
            RtcpPacket::ReceiverReport(RtcpReceiverReport {
                ssrc: 0x1111_2222,
                reports: vec![],
            }),
            RtcpPacket::Remb(RtcpRemb {
                sender_ssrc: 0x1111_2222,
                media_ssrc: ssrc,
                bitrate_bps: 1_500_000,
                ssrcs: vec![ssrc],
            }),
        ])
        .unwrap();
    assert_eq!(demux_webrtc_packet(&rtcp_wire), DemuxPacketKind::Rtcp);
    let rtcp_dec = peer_a.recv_rtcp(&rtcp_wire).unwrap();
    assert_eq!(rtcp_dec.len(), 2);

    // 4. SCTP over DTLS with 2 channels & 100 messages under simulated loss + retransmission.
    pump_sctp_handshake(&mut peer_a.sctp, &mut peer_b.sctp, 0);
    peer_a.sctp.set_rto_ms(25);
    let (ch, open_pkt) = peer_a
        .sctp
        .create_data_channel(DataChannelConfig::new("stress"), 10)
        .unwrap();
    let wrapped_open = peer_a.dtls.wrap_application_data(&open_pkt.unwrap()).unwrap();
    assert_eq!(demux_webrtc_packet(&wrapped_open), DemuxPacketKind::Dtls);
    let (_, app_open) = peer_b.dtls.handle_incoming(&wrapped_open).unwrap();
    let acks = peer_b.sctp.handle_packet(&app_open[0], 10).unwrap();
    for ack in acks {
        let w = peer_b.dtls.wrap_application_data(&ack).unwrap();
        let (_, app) = peer_a.dtls.handle_incoming(&w).unwrap();
        peer_a.sctp.handle_packet(&app[0], 12).unwrap();
    }
    peer_a.sctp.drain_events();
    peer_b.sctp.drain_events();

    let mut received_texts = Vec::new();
    let mut now_ms = 20u64;
    for idx in 0..100usize {
        let sctp_pkt = peer_a
            .sctp
            .send_text(ch, &format!("stress-msg-{idx}"), now_ms)
            .unwrap();
        // Drop every 10th packet on initial send to force RTO retransmission.
        if idx % 10 != 0 {
            let dtls_pkt = peer_a.dtls.wrap_application_data(&sctp_pkt).unwrap();
            let (_, app) = peer_b.dtls.handle_incoming(&dtls_pkt).unwrap();
            let replies = peer_b.sctp.handle_packet(&app[0], now_ms + 1).unwrap();
            for r in replies {
                let wr = peer_b.dtls.wrap_application_data(&r).unwrap();
                let (_, ar) = peer_a.dtls.handle_incoming(&wr).unwrap();
                peer_a.sctp.handle_packet(&ar[0], now_ms + 2).unwrap();
            }
        }
        now_ms += 5;
    }

    // Pump timers until all dropped packets are retransmitted and acknowledged.
    for _ in 0..20 {
        now_ms += 40;
        let rexmits = peer_a.sctp.poll_timers(now_ms).unwrap();
        if rexmits.is_empty() && peer_a.sctp.in_flight_count() == 0 {
            break;
        }
        for pkt in rexmits {
            let dtls_pkt = peer_a.dtls.wrap_application_data(&pkt).unwrap();
            let (_, app) = peer_b.dtls.handle_incoming(&dtls_pkt).unwrap();
            let replies = peer_b.sctp.handle_packet(&app[0], now_ms + 1).unwrap();
            for r in replies {
                let wr = peer_b.dtls.wrap_application_data(&r).unwrap();
                let (_, ar) = peer_a.dtls.handle_incoming(&wr).unwrap();
                peer_a.sctp.handle_packet(&ar[0], now_ms + 2).unwrap();
            }
        }
    }

    for ev in peer_b.sctp.drain_events() {
        if let DataChannelEvent::Message {
            channel_id,
            message: DataChannelMessage::Text(txt),
        } = ev
        {
            assert_eq!(channel_id, ch);
            received_texts.push(txt);
        }
    }
    assert_eq!(received_texts.len(), 100);
    for (idx, txt) in received_texts.iter().enumerate() {
        assert_eq!(txt, &format!("stress-msg-{idx}"));
    }
    assert_eq!(peer_a.sctp.in_flight_count(), 0);
    assert_eq!(peer_a.sctp.buffered_amount(ch), 0);
}
