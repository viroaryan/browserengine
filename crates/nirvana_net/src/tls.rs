//! Transport streams: plain TCP or TLS with ALPN (`h2`, `http/1.1`).
//!
//! TLS itself stays with proven libraries: rustls (WebPKI roots) on Android and Linux, and
//! the operating system's SChannel (through native-tls) on Windows.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[cfg(windows)]
type TlsStream = native_tls::TlsStream<TcpStream>;
#[cfg(not(windows))]
type TlsStream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

/// A connected socket, optionally wrapped in TLS.
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream>),
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stream::Plain(_) => "Stream::Plain",
            Stream::Tls(_) => "Stream::Tls",
        })
    }
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            #[cfg(windows)]
            Stream::Tls(s) => s.get_ref(),
            #[cfg(not(windows))]
            Stream::Tls(s) => &s.sock,
        }
    }

    pub fn set_read_timeout(&self, d: Duration) -> io::Result<()> {
        self.tcp().set_read_timeout(Some(d.max(Duration::from_millis(1))))
    }

    pub fn set_write_timeout(&self, d: Duration) -> io::Result<()> {
        self.tcp().set_write_timeout(Some(d.max(Duration::from_millis(1))))
    }

    /// Drops the transport from this side (WebSocket abort paths use it).
    pub fn shutdown(&self) {
        let _ = self.tcp().shutdown(std::net::Shutdown::Both);
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => match s.read(buf) {
                // A peer that closes without close_notify still delivered everything it sent.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// Whether a read error only means "no data yet" on a socket with a read timeout.
pub fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Performs the TLS handshake for `host` over `tcp`, offering `h2` when `offer_h2` is set.
/// Returns the stream and whether the server chose HTTP/2.
pub fn connect(host: &str, tcp: TcpStream, offer_h2: bool) -> Result<(Stream, bool), String> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    imp::connect(host, tcp, offer_h2)
}

#[cfg(windows)]
mod imp {
    use super::*;

    pub fn connect(host: &str, tcp: TcpStream, offer_h2: bool) -> Result<(Stream, bool), String> {
        let alpn: &[&str] = if offer_h2 { &["h2", "http/1.1"] } else { &["http/1.1"] };
        let connector = native_tls::TlsConnector::builder()
            .request_alpns(alpn)
            .build()
            .map_err(|e| format!("tls setup: {e}"))?;
        let stream = connector.connect(host, tcp).map_err(|e| match e {
            native_tls::HandshakeError::Failure(e) => format!("tls: {e}"),
            native_tls::HandshakeError::WouldBlock(_) => "tls: handshake timed out".to_string(),
        })?;
        let h2 = matches!(stream.negotiated_alpn(), Ok(Some(p)) if p == b"h2");
        Ok((Stream::Tls(Box::new(stream)), h2))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
    use std::sync::{Arc, OnceLock};

    fn config(offer_h2: bool) -> Result<Arc<ClientConfig>, String> {
        static H2: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
        static H1: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
        let cell = if offer_h2 { &H2 } else { &H1 };
        cell.get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            // A desktop shell's extra trust (SSL_CERT_FILE, a PEM bundle, as OpenSSL and
            // rustls tools read it) is added to the WebPKI roots, never in place of them.
            // Android sets no such variable for an app.
            if let Some(path) = std::env::var_os("SSL_CERT_FILE") {
                use rustls::pki_types::pem::PemObject;
                if let Ok(certs) = rustls::pki_types::CertificateDer::pem_file_iter(&path) {
                    let (_added, _ignored) = roots.add_parsable_certificates(certs.flatten());
                }
            }
            // rustls 0.23.48 marks the ring provider deprecated only because ring has no
            // post-quantum key exchange. ring still gives TLS 1.2/1.3 with the standard
            // suites and builds for every Android target; aws-lc-rs would add PQ but needs
            // a CMake/NASM toolchain for the NDK builds. Kept on purpose.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("tls setup: {e}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            cfg.alpn_protocols =
                if offer_h2 { vec![b"h2".to_vec(), b"http/1.1".to_vec()] } else { vec![b"http/1.1".to_vec()] };
            Ok(Arc::new(cfg))
        })
        .clone()
    }

    pub fn connect(host: &str, mut tcp: TcpStream, offer_h2: bool) -> Result<(Stream, bool), String> {
        let name = ServerName::try_from(host.to_string()).map_err(|e| format!("tls: bad server name: {e}"))?;
        let mut conn = ClientConnection::new(config(offer_h2)?, name).map_err(|e| format!("tls: {e}"))?;
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| {
                if is_timeout(&e) { "tls: handshake timed out".to_string() } else { format!("tls: {e}") }
            })?;
        }
        let h2 = conn.alpn_protocol() == Some(b"h2");
        Ok((Stream::Tls(Box::new(StreamOwned::new(conn, tcp))), h2))
    }
}
