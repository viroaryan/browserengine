//! Minimal Chrome DevTools Protocol client for capturing reference screenshots.
//!
//! Plain `--headless --window-size` cannot go below Chrome's minimum window width
//! (about 500px), so a 412px "mobile" reference would really be laid out wider. Through
//! CDP the page gets true device emulation: `Emulation.setDeviceMetricsOverride` with
//! `mobile: true` gives an exact layout viewport, meta-viewport handling and a mobile UA.
//!
//! Everything here (WebSocket framing, JSON field extraction, base64) is written for this
//! one purpose and only talks to a Chrome process on 127.0.0.1 that the harness started.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

pub struct Reference {
    child: Child,
    writer: TcpStream,
    incoming: Receiver<String>,
    next_id: u64,
    mask_seed: u32,
}

impl Reference {
    /// Starts the reference browser with remote debugging on an ephemeral port.
    pub fn launch(browser: &Path, profile: &Path) -> Result<Self, String> {
        let _ = std::fs::create_dir_all(profile);
        let port_file = profile.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let child = Command::new(browser)
            .arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--hide-scrollbars")
            .arg("--mute-audio")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--remote-debugging-port=0")
            // Plain-http test sites must load as http, like they do for Nirvana.
            .arg("--disable-features=HttpsUpgrades,HttpsFirstBalancedModeAutoEnable,HttpsFirstModeV2ForTypicallySecureUsers")
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn reference browser: {e}"))?;

        let start = Instant::now();
        let (port, path) = loop {
            if let Ok(text) = std::fs::read_to_string(&port_file) {
                let mut lines = text.lines();
                if let (Some(p), Some(path)) = (lines.next(), lines.next())
                    && let Ok(port) = p.trim().parse::<u16>()
                {
                    break (port, path.trim().to_string());
                }
            }
            if start.elapsed() > Duration::from_secs(20) {
                return Err("reference browser did not open a DevTools port".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        };

        let stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect: {e}"))?;
        let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: bmlydmFuYS1oYXJuZXNzIQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        writer.write_all(handshake.as_bytes()).map_err(|e| e.to_string())?;

        let mut reader = BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).map_err(|e| e.to_string())?;
        if !status.contains(" 101 ") {
            return Err(format!("websocket upgrade refused: {}", status.trim()));
        }
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }

        let (tx, rx) = channel();
        std::thread::spawn(move || {
            while let Ok(msg) = read_message(&mut reader) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            writer,
            incoming: rx,
            next_id: 1,
            mask_seed: 0x9E37_79B9,
        })
    }

    /// Loads `url` in a fresh tab emulating a mobile device and returns a PNG of the
    /// first screen.
    pub fn capture(
        &mut self,
        url: &str,
        width: u32,
        height: u32,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        let created = self.call(None, "Target.createTarget", r#"{"url":"about:blank"}"#, deadline)?;
        let target = json_string(&created, "targetId").ok_or("no targetId")?;
        let attached = self.call(
            None,
            "Target.attachToTarget",
            &format!(r#"{{"targetId":"{target}","flatten":true}}"#),
            deadline,
        )?;
        let session = json_string(&attached, "sessionId").ok_or("no sessionId")?;
        let result = self.capture_in(&session, url, width, height, user_agent, deadline);
        let _ = self.call(
            None,
            "Target.closeTarget",
            &format!(r#"{{"targetId":"{target}"}}"#),
            Instant::now() + Duration::from_secs(5),
        );
        result
    }

    fn capture_in(
        &mut self,
        session: &str,
        url: &str,
        width: u32,
        height: u32,
        user_agent: &str,
        deadline: Instant,
    ) -> Result<Vec<u8>, String> {
        let s = Some(session);
        self.call(
            s,
            "Emulation.setDeviceMetricsOverride",
            &format!(
                r#"{{"width":{width},"height":{height},"deviceScaleFactor":1,"mobile":true,"screenWidth":{width},"screenHeight":{height}}}"#
            ),
            deadline,
        )?;
        self.call(
            s,
            "Emulation.setUserAgentOverride",
            &format!(r#"{{"userAgent":"{}"}}"#, json_escape(user_agent)),
            deadline,
        )?;
        self.call(s, "Emulation.setScrollbarsHidden", r#"{"hidden":true}"#, deadline)?;
        self.call(s, "Page.enable", "{}", deadline)?;
        let nav = self.call(
            s,
            "Page.navigate",
            &format!(r#"{{"url":"{}"}}"#, json_escape(url)),
            deadline,
        )?;
        if let Some(err) = json_string(&nav, "errorText")
            && !err.is_empty()
        {
            return Err(format!("navigation failed: {err}"));
        }
        // Wait for the load event, then give late layout (web fonts, script-driven
        // rendering) a moment to settle, as a user would see the page.
        let load_deadline = deadline.min(Instant::now() + Duration::from_secs(30));
        let _ = self.wait_event(session, "Page.loadEventFired", load_deadline);
        std::thread::sleep(Duration::from_millis(1500));
        let shot = self.call(
            s,
            "Page.captureScreenshot",
            r#"{"format":"png","captureBeyondViewport":false}"#,
            deadline,
        )?;
        let data = json_string(&shot, "data").ok_or("no screenshot data")?;
        base64_decode(&data).ok_or_else(|| "bad base64 in screenshot".to_string())
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: &str,
        deadline: Instant,
    ) -> Result<String, String> {
        let id = self.next_id;
        self.next_id += 1;
        let session_part = session
            .map(|s| format!(r#","sessionId":"{s}""#))
            .unwrap_or_default();
        let msg = format!(r#"{{"id":{id},"method":"{method}","params":{params}{session_part}}}"#);
        self.send(msg.as_bytes())?;
        let needle = format!(r#""id":{id},"#);
        let needle_end = format!(r#""id":{id}}}"#);
        loop {
            let msg = self.recv(deadline)?;
            if msg.contains(&needle) || msg.contains(&needle_end) {
                if msg.contains(r#""error":"#) && !msg.contains(r#""result":"#) {
                    return Err(format!("{method} failed: {msg}"));
                }
                return Ok(msg);
            }
        }
    }

    fn wait_event(&mut self, session: &str, event: &str, deadline: Instant) -> Result<(), String> {
        let method = format!(r#""method":"{event}""#);
        loop {
            let msg = self.recv(deadline)?;
            if msg.contains(&method) && msg.contains(session) {
                return Ok(());
            }
        }
    }

    fn recv(&mut self, deadline: Instant) -> Result<String, String> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.incoming.recv_timeout(left) {
            Ok(m) => Ok(m),
            Err(RecvTimeoutError::Timeout) => Err("timed out".into()),
            Err(RecvTimeoutError::Disconnected) => Err("reference browser disconnected".into()),
        }
    }

    /// Sends one masked text frame (clients must mask, RFC 6455 §5.3).
    fn send(&mut self, payload: &[u8]) -> Result<(), String> {
        self.mask_seed = self.mask_seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let mask = self.mask_seed.to_be_bytes();
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x81);
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.writer.write_all(&frame).map_err(|e| e.to_string())
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        let _ = self.send(br#"{"id":0,"method":"Browser.close","params":{}}"#);
        std::thread::sleep(Duration::from_millis(300));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads one complete (possibly fragmented) text message.
fn read_message(r: &mut impl Read) -> std::io::Result<String> {
    let mut message = Vec::new();
    loop {
        let mut head = [0u8; 2];
        r.read_exact(&mut head)?;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0F;
        let masked = head[1] & 0x80 != 0;
        let mut len = (head[1] & 0x7F) as u64;
        if len == 126 {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            len = u16::from_be_bytes(b) as u64;
        } else if len == 127 {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            len = u64::from_be_bytes(b);
        }
        let mut mask = [0u8; 4];
        if masked {
            r.read_exact(&mut mask)?;
        }
        if len > 256 * 1024 * 1024 {
            return Err(std::io::Error::other("frame too large"));
        }
        let mut payload = vec![0u8; len as usize];
        r.read_exact(&mut payload)?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        match opcode {
            0x8 => return Err(std::io::Error::other("closed")),
            0x9 | 0xA => continue, // ping/pong: Chrome does not ping idle clients
            _ => message.extend_from_slice(&payload),
        }
        if fin {
            return Ok(String::from_utf8_lossy(&message).into_owned());
        }
    }
}

/// Extracts the first string value of `"key":"..."` from a JSON text.
fn json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = json.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = json[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{FFFD}'));
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(acc as u8);
        }
    }
    Some(out)
}

/// The throwaway profile directory for the reference browser.
pub fn profile_dir(out: &Path) -> PathBuf {
    out.join("reference-profile")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_known_vectors() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("YWJj").unwrap(), b"abc");
    }

    #[test]
    fn json_string_unescapes() {
        let j = r#"{"id":3,"result":{"data":"a\"b\\cA"}}"#;
        assert_eq!(json_string(j, "data").unwrap(), "a\"b\\cA");
    }
}
