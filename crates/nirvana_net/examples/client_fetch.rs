//! `cargo run -p nirvana_net --example client_fetch -- <url>...` prints status, protocol, size and
//! time for each URL using the engine's own HTTP client (`NIRVANA_HTTP1=1` forces HTTP/1.1).

use nirvana_net::client::{shared, IpFamily, Options};
use std::time::{Duration, Instant};

fn main() {
    let opts = Options {
        family: IpFamily::Ipv4Only,
        resolve_timeout: Duration::from_secs(3),
        connect_timeout: Duration::from_secs(3),
        response_timeout: Duration::from_secs(7),
        total_timeout: Duration::from_secs(15),
        body_limit: 25 << 20,
        max_redirects: 10,
        redirect_rewrite: None,
    };
    let headers = vec![("User-Agent".to_string(), "Mozilla/5.0 (Linux; Android 14) Chrome/131.0 Mobile Safari/537.36".to_string())];
    for arg in std::env::args().skip(1) {
        let Ok(url) = nirvana_url::Url::parse(&arg) else { continue };
        let t = Instant::now();
        match shared().send("GET", &url, &headers, None, &opts) {
            Ok(r) => {
                let sum: u64 = r.body.iter().map(|&b| u64::from(b)).sum();
                println!(
                    "{:<45} {} {} {:>8} bytes {:>5} ms  hdrs={:<3} sum={sum} -> {}",
                    arg,
                    r.status,
                    if r.http2 { "h2  " } else { "h1.1" },
                    r.body.len(),
                    t.elapsed().as_millis(),
                    r.headers.len(),
                    r.url
                );
            }
            Err(e) => println!("{arg:<45} ERROR {e} ({} ms)", t.elapsed().as_millis()),
        }
    }
}
