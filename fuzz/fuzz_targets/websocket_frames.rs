#![no_main]
use libfuzzer_sys::fuzz_target;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

// Frames a WebSocket server sends after a real upgrade handshake, read by the engine's
// WebSocket client over a loopback socket (fragments, control frames, close, lengths).
// One long-lived server thread answers every input, so no thread is made per input.
fuzz_target!(|data: &[u8]| {
    use nirvana_net::{WsClient, WsUrl};
    if data.len() > 65_536 {
        return;
    }
    static SERVER: OnceLock<(u16, Mutex<SyncSender<Vec<u8>>>)> = OnceLock::new();
    let (port, tx) = SERVER.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = sync_channel::<Vec<u8>>(1);
        std::thread::spawn(move || serve(&listener, &rx));
        (port, Mutex::new(tx))
    });
    if tx.lock().unwrap().send(data.to_vec()).is_err() {
        return;
    }
    let url = WsUrl { secure: false, host: "127.0.0.1".into(), port: *port, path: "/".into() };
    let t = Duration::from_secs(2);
    if let Ok((mut client, _)) = WsClient::connect(&url, &[], &[], t, t) {
        client.set_read_timeout(Duration::from_millis(50));
        for _ in 0..64 {
            if client.read_message(1 << 20).is_err() {
                break;
            }
        }
    }
});

fn serve(listener: &TcpListener, rx: &Receiver<Vec<u8>>) {
    while let Ok(data) = rx.recv() {
        let Ok((server, _)) = listener.accept() else { continue };
        answer(server, &data);
    }
}

fn answer(mut server: TcpStream, data: &[u8]) {
    let _ = server.set_read_timeout(Some(Duration::from_secs(2)));
    let mut req = Vec::new();
    let mut byte = [0u8; 1];
    while !req.ends_with(b"\r\n\r\n") && req.len() < 8192 {
        match server.read(&mut byte) {
            Ok(1) => req.push(byte[0]),
            _ => return,
        }
    }
    let req = String::from_utf8_lossy(&req);
    let key = req.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap_or("").trim();
    let reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\r\n",
        nirvana_net::ws::accept_key(key)
    );
    let _ = server.write_all(reply.as_bytes());
    let _ = server.write_all(data);
    let _ = server.shutdown(Shutdown::Write);
    // Drop the socket without waiting: the client may still be writing a pong or close.
}
