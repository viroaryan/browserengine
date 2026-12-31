#![no_main]
use libfuzzer_sys::fuzz_target;
use std::io::Write;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

// A whole HTTP/1.x response as a server sends it (status line, headers, chunked or
// sized body), read by the engine's real HTTP/1 client over a loopback socket.
fuzz_target!(|data: &[u8]| {
    if data.len() > 65_536 {
        return;
    }
    static LISTENER: OnceLock<TcpListener> = OnceLock::new();
    let listener = LISTENER.get_or_init(|| TcpListener::bind("127.0.0.1:0").unwrap());
    let Ok(client) = TcpStream::connect(listener.local_addr().unwrap()) else { return };
    let Ok((mut server, _)) = listener.accept() else { return };
    let _ = server.write_all(data);
    let _ = server.shutdown(Shutdown::Write);
    let mut conn = nirvana_net::h1::Conn::new(nirvana_net::tls::Stream::Plain(client));
    let deadline = Instant::now() + Duration::from_secs(2);
    for method in ["GET", "HEAD"] {
        if nirvana_net::h1::read_response(&mut conn, method, deadline, 1 << 20, deadline).is_err() {
            break;
        }
    }
});
