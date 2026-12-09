//! End-to-end WebSocket tests against a real loopback server: handshake, masked echo,
//! and the close handshake, all over our own RFC 6455 client.

use nirvana_net::ws::{parse_ws_url, Incoming, WsClient, WsError, MAX_WS_MESSAGE};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// A minimal RFC 6455 server: completes the upgrade, echoes one masked client text
/// frame back unmasked, then closes with code 1000. Returns its port.
fn spawn_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::Builder::new()
        .name("ws-test-server".into())
        .spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = match sock.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let Some(key) = head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| v.trim().to_string())
            }) else {
                return;
            };
            let accept = nirvana_net::ws::accept_key(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                 Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            if sock.write_all(resp.as_bytes()).is_err() {
                return;
            }
            // One masked client text frame: 2-byte header, 4-byte mask, payload.
            let mut hdr = [0u8; 2];
            if sock.read_exact(&mut hdr).is_err() {
                return;
            }
            assert_eq!(hdr[0] & 0x0F, 1, "expected a text frame");
            assert_eq!(hdr[0] & 0x80, 0x80, "frame must be final");
            assert_eq!(hdr[1] & 0x80, 0x80, "client frames must be masked");
            let len = (hdr[1] & 0x7F) as usize;
            let mut mask = [0u8; 4];
            if sock.read_exact(&mut mask).is_err() {
                return;
            }
            let mut payload = vec![0u8; len];
            if sock.read_exact(&mut payload).is_err() {
                return;
            }
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            // Echo it back unmasked (server frames are never masked), then close 1000.
            let mut reply = vec![0x81, len as u8];
            reply.extend_from_slice(&payload);
            let _ = sock.write_all(&reply);
            let _ = sock.write_all(&[0x88, 0x02, 0x03, 0xE8]);
            let _ = sock.flush();
            // Give the client a moment to read, then drain its close reply.
            std::thread::sleep(Duration::from_millis(100));
            let _ = sock.read(&mut chunk);
        })
        .unwrap();
    port
}

fn poll(client: &mut WsClient, want: impl Fn(&Result<Incoming, WsError>) -> bool) -> Result<Incoming, WsError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let r = client.read_message(MAX_WS_MESSAGE);
        if want(&r) {
            return r;
        }
        match &r {
            Err(WsError::WouldBlock) if Instant::now() < deadline => continue,
            Err(WsError::WouldBlock) => panic!("timed out waiting for a message"),
            _ => return r,
        }
    }
}

#[test]
fn handshake_echo_and_clean_close() {
    let port = spawn_echo_server();
    let url = parse_ws_url(&format!("ws://127.0.0.1:{port}/echo")).unwrap();
    let (mut client, proto) = WsClient::connect(&url, &["chat".to_string()], &[], Duration::from_secs(5), Duration::from_secs(5))
        .expect("the upgrade handshake must succeed");
    assert_eq!(proto, None, "the test server selects no subprotocol");

    client.send_text("hello nirvana").unwrap();
    let msg = poll(&mut client, |r| matches!(r, Ok(_))).expect("echo");
    assert_eq!(msg, Incoming::Text("hello nirvana".into()));

    // The server initiates the close; our client confirms and reports it as clean.
    match poll(&mut client, |r| matches!(r, Err(WsError::Closed(..)))) {
        Err(WsError::Closed(code, reason, clean)) => {
            assert_eq!(code, 1000);
            assert!(reason.is_empty());
            assert!(clean, "a server-initiated close with a reply is clean");
        }
        other => panic!("expected a close, got {other:?}"),
    }
}

#[test]
fn bad_handshake_is_refused() {
    // A plain HTTP server answers 404 to the upgrade: the client must fail, not hang.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::Builder::new().spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf);
        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    }).unwrap();

    let url = parse_ws_url(&format!("ws://127.0.0.1:{port}/nope")).unwrap();
    let err = match WsClient::connect(&url, &[], &[], Duration::from_secs(5), Duration::from_secs(5)) {
        Err(e) => e,
        Ok(_) => panic!("a 404 must refuse the upgrade"),
    };
    assert!(err.contains("404"), "error should carry the status: {err}");
}
