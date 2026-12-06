//! Debug tool: fetch a URL with the engine's network stack and print what came back.
//!
//! `cargo run -p nirvana_net --example fetch -- <url> [out-file]`
fn main() {
    let mut args = std::env::args().skip(1);
    let Some(url) = args.next() else {
        eprintln!("usage: fetch <url> [out-file]");
        std::process::exit(2);
    };
    let loader = nirvana_net::loader::ResourceLoader::new();
    let ua = std::env::var("NIRVANA_UA").ok();
    let parsed = nirvana_url::Url::parse(&url).expect("url");
    let headers: Vec<(&str, &str)> = ua.iter().map(|u| ("User-Agent", u.as_str())).collect();
    match loader.fetch_with_headers(&parsed, &headers) {
        Ok(resp) => {
            println!("status {}", resp.status);
            println!("final  {:?}", resp.final_url);
            println!("mime   {:?}", resp.mime_type);
            println!("bytes  {}", resp.body.len());
            for (k, v) in &resp.raw_headers {
                println!("  {k}: {v}");
            }
            if let Some(out) = args.next() {
                std::fs::write(out, &resp.body).expect("write body");
            }
        }
        Err(e) => println!("error {e}"),
    }
}
