//! Video and audio embeds: recognizes the `<iframe>` players of common hosting sites
//! (YouTube, Vimeo, Dailymotion, Twitch, Streamable, Facebook, Loom, Wistia, Spotify,
//! SoundCloud, Bilibili, Rumble, TikTok) from the frame's address.
//!
//! The engine doesn't run those players' own pages inside a frame, so it paints the embed
//! as a player card (the video's thumbnail where the site serves one at a fixed address)
//! and a tap opens the video's own page, or the site's app when one is installed.

/// A recognized embed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaEmbed {
    /// Short site name shown on the card, such as "YouTube".
    pub provider: &'static str,
    /// The video's (or track's) id on that site, where it has one.
    pub id: String,
    /// The page to open for it: the site's own watch page.
    pub watch_url: String,
    /// A still image of the video at a fixed address, when the site serves one.
    pub thumbnail_url: Option<String>,
    /// True for audio players (Spotify, SoundCloud).
    pub audio: bool,
}

/// Parts of an absolute or protocol-relative http(s) address.
struct Parts<'a> {
    host: String,
    path: &'a str,
    query: &'a str,
}

fn split(src: &str) -> Option<Parts<'_>> {
    let s = src.trim();
    let rest = if let Some(r) = s.strip_prefix("//") {
        r
    } else {
        let (scheme, r) = s.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        r
    };
    let rest = rest.split('#').next().unwrap_or("");
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    // No credentials in an embed address; a `user@host` form could disguise the host.
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let after = &rest[auth_end..];
    let (path, query) = match after.split_once('?') {
        Some((p, q)) => (p, q),
        None => (after, ""),
    };
    Some(Parts { host, path: if path.is_empty() { "/" } else { path }, query })
}

fn host_is(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// Ids appear in addresses we build, so only plain id characters pass.
fn clean_id(raw: &str, max: usize) -> Option<String> {
    let id = raw.trim();
    (!id.is_empty() && id.len() <= max && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        .then(|| id.to_string())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                        continue;
                    }
                    _ => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A start time from `start=90`, `t=90`, `t=1m30s` or `t=90s`, in whole seconds.
fn start_seconds(v: &str) -> Option<u64> {
    if let Ok(n) = v.parse::<f64>() {
        return (n.is_finite() && n > 0.0).then_some(n as u64);
    }
    let mut total = 0u64;
    let mut num = String::new();
    for c in v.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: u64 = num.parse().ok()?;
            num.clear();
            total += n * match c {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
        }
    }
    if !num.is_empty() {
        total += num.parse::<u64>().ok()?;
    }
    (total > 0).then_some(total)
}

fn segments(path: &str) -> Vec<&str> {
    path.split('/').filter(|s| !s.is_empty()).collect()
}

/// Recognizes the embed player at `src`, an iframe's address.
pub fn media_embed(src: &str) -> Option<MediaEmbed> {
    let p = split(src)?;
    let host = p.host.as_str();
    let segs = segments(p.path);
    let seg = |i: usize| segs.get(i).copied().unwrap_or("");

    // YouTube: /embed/<id>, /embed/videoseries?list=<playlist>, /embed?listType=..&list=..
    if host_is(host, "youtube.com") || host_is(host, "youtube-nocookie.com") {
        if seg(0) != "embed" {
            return None;
        }
        let list = query_param(p.query, "list").and_then(|l| clean_id(l, 64));
        let id = seg(1);
        if id.is_empty() || id == "videoseries" {
            let list = list?;
            return Some(MediaEmbed {
                provider: "YouTube",
                id: list.clone(),
                watch_url: format!("https://www.youtube.com/playlist?list={list}"),
                thumbnail_url: None,
                audio: false,
            });
        }
        let id = clean_id(id, 20)?;
        let mut watch = format!("https://www.youtube.com/watch?v={id}");
        if let Some(t) = query_param(p.query, "start").or_else(|| query_param(p.query, "t")).and_then(start_seconds) {
            watch.push_str(&format!("&t={t}s"));
        }
        if let Some(list) = list {
            watch.push_str(&format!("&list={list}"));
        }
        return Some(MediaEmbed {
            provider: "YouTube",
            thumbnail_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            id,
            watch_url: watch,
            audio: false,
        });
    }
    // Vimeo: player.vimeo.com/video/<digits>[?h=<hash>]
    if host == "player.vimeo.com" && seg(0) == "video" {
        let id = seg(1);
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) || id.len() > 15 {
            return None;
        }
        let watch = match query_param(p.query, "h").and_then(|h| clean_id(h, 32)) {
            Some(h) => format!("https://vimeo.com/{id}/{h}"),
            None => format!("https://vimeo.com/{id}"),
        };
        return Some(MediaEmbed { provider: "Vimeo", id: id.to_string(), watch_url: watch, thumbnail_url: None, audio: false });
    }
    // Dailymotion: www.dailymotion.com/embed/video/<id>, geo.dailymotion.com/player[/x].html?video=<id>
    if host_is(host, "dailymotion.com") {
        let id = if seg(0) == "embed" && seg(1) == "video" {
            clean_id(seg(2), 24)?
        } else {
            clean_id(query_param(p.query, "video")?, 24)?
        };
        return Some(MediaEmbed {
            provider: "Dailymotion",
            watch_url: format!("https://www.dailymotion.com/video/{id}"),
            thumbnail_url: Some(format!("https://www.dailymotion.com/thumbnail/video/{id}")),
            id,
            audio: false,
        });
    }
    // Twitch: player.twitch.tv/?channel=<name> | ?video=v<digits>; clips.twitch.tv/embed?clip=<slug>
    if host == "player.twitch.tv" {
        if let Some(video) = query_param(p.query, "video") {
            let digits = video.trim_start_matches('v');
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && digits.len() <= 15 {
                return Some(MediaEmbed {
                    provider: "Twitch",
                    id: digits.to_string(),
                    watch_url: format!("https://www.twitch.tv/videos/{digits}"),
                    thumbnail_url: None,
                    audio: false,
                });
            }
        }
        let channel = clean_id(query_param(p.query, "channel")?, 40)?;
        return Some(MediaEmbed {
            provider: "Twitch",
            watch_url: format!("https://www.twitch.tv/{channel}"),
            id: channel,
            thumbnail_url: None,
            audio: false,
        });
    }
    if host == "clips.twitch.tv" {
        let clip = clean_id(query_param(p.query, "clip")?, 100)?;
        return Some(MediaEmbed {
            provider: "Twitch",
            watch_url: format!("https://clips.twitch.tv/{clip}"),
            id: clip,
            thumbnail_url: None,
            audio: false,
        });
    }
    // Streamable: streamable.com/e/<id> or /o/<id>
    if host_is(host, "streamable.com") && matches!(seg(0), "e" | "o" | "s") {
        let id = clean_id(seg(1), 16)?;
        return Some(MediaEmbed {
            provider: "Streamable",
            watch_url: format!("https://streamable.com/{id}"),
            id,
            thumbnail_url: None,
            audio: false,
        });
    }
    // Facebook: www.facebook.com/plugins/video.php?href=<encoded facebook video page>
    if host_is(host, "facebook.com") && p.path.starts_with("/plugins/video.php") {
        let href = percent_decode(query_param(p.query, "href")?);
        let inner = split(&href)?;
        if !host_is(&inner.host, "facebook.com") && inner.host != "fb.watch" {
            return None;
        }
        let watch = if href.starts_with("//") { format!("https:{href}") } else { href.replacen("http://", "https://", 1) };
        return Some(MediaEmbed { provider: "Facebook", id: String::new(), watch_url: watch, thumbnail_url: None, audio: false });
    }
    // Loom: www.loom.com/embed/<id>
    if host_is(host, "loom.com") && seg(0) == "embed" {
        let id = clean_id(seg(1), 64)?;
        return Some(MediaEmbed {
            provider: "Loom",
            watch_url: format!("https://www.loom.com/share/{id}"),
            id,
            thumbnail_url: None,
            audio: false,
        });
    }
    // Wistia: fast.wistia.net/embed/iframe/<id>; the embed page is the watch page.
    if (host_is(host, "wistia.net") || host_is(host, "wistia.com")) && seg(0) == "embed" && seg(1) == "iframe" {
        let id = clean_id(seg(2), 32)?;
        return Some(MediaEmbed {
            provider: "Wistia",
            watch_url: format!("https://fast.wistia.net/embed/iframe/{id}"),
            id,
            thumbnail_url: None,
            audio: false,
        });
    }
    // Rumble: rumble.com/embed/<id>/
    if host_is(host, "rumble.com") && seg(0) == "embed" {
        let id = clean_id(seg(1), 32)?;
        return Some(MediaEmbed {
            provider: "Rumble",
            watch_url: format!("https://rumble.com/embed/{id}/"),
            id,
            thumbnail_url: None,
            audio: false,
        });
    }
    // TikTok: www.tiktok.com/embed/v2/<digits> or /embed/<digits>
    if host_is(host, "tiktok.com") && seg(0) == "embed" {
        let id = if seg(1) == "v2" { seg(2) } else { seg(1) };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) || id.len() > 25 {
            return None;
        }
        return Some(MediaEmbed {
            provider: "TikTok",
            id: id.to_string(),
            watch_url: format!("https://www.tiktok.com/embed/v2/{id}"),
            thumbnail_url: None,
            audio: false,
        });
    }
    // Bilibili: player.bilibili.com/player.html?bvid=<id>
    if host == "player.bilibili.com" {
        let id = clean_id(query_param(p.query, "bvid")?, 20)?;
        return Some(MediaEmbed {
            provider: "Bilibili",
            watch_url: format!("https://www.bilibili.com/video/{id}"),
            id,
            thumbnail_url: None,
            audio: false,
        });
    }
    // Spotify: open.spotify.com/embed/<track|album|playlist|episode|show|artist>/<id>
    if host == "open.spotify.com" && seg(0) == "embed" {
        let (kind, id) = if seg(1).starts_with("embed-") { (seg(2), seg(3)) } else { (seg(1), seg(2)) };
        if !matches!(kind, "track" | "album" | "playlist" | "episode" | "show" | "artist") {
            return None;
        }
        let id = clean_id(id, 40)?;
        return Some(MediaEmbed {
            provider: "Spotify",
            watch_url: format!("https://open.spotify.com/{kind}/{id}"),
            id,
            thumbnail_url: None,
            audio: true,
        });
    }
    // SoundCloud: w.soundcloud.com/player/?url=<encoded soundcloud address>
    if host == "w.soundcloud.com" && seg(0) == "player" {
        let url = percent_decode(query_param(p.query, "url")?);
        let inner = split(&url)?;
        if !host_is(&inner.host, "soundcloud.com") {
            return None;
        }
        let watch = if url.starts_with("//") { format!("https:{url}") } else { url.replacen("http://", "https://", 1) };
        return Some(MediaEmbed { provider: "SoundCloud", id: String::new(), watch_url: watch, thumbnail_url: None, audio: true });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_forms() {
        let e = media_embed("https://www.youtube.com/embed/dQw4w9WgXcQ?start=42&rel=0").unwrap();
        assert_eq!(e.provider, "YouTube");
        assert_eq!(e.watch_url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s");
        assert_eq!(e.thumbnail_url.as_deref(), Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"));
        let e = media_embed("//www.youtube-nocookie.com/embed/abcDEF12345").unwrap();
        assert_eq!(e.watch_url, "https://www.youtube.com/watch?v=abcDEF12345");
        let e = media_embed("https://www.youtube.com/embed/videoseries?list=PL123_abc").unwrap();
        assert_eq!(e.watch_url, "https://www.youtube.com/playlist?list=PL123_abc");
        assert!(media_embed("https://www.youtube.com/watch?v=x").is_none());
        assert!(media_embed("https://www.youtube.com/embed/bad%22id").is_none());
        assert!(media_embed("https://evil-youtube.com/embed/dQw4w9WgXcQ").is_none());
        assert!(media_embed("https://youtube.com@evil.example/embed/dQw4w9WgXcQ").is_none());
        assert_eq!(start_seconds("1m30s"), Some(90));
    }

    #[test]
    fn other_providers() {
        assert_eq!(media_embed("https://player.vimeo.com/video/76979871?h=8272103f6e").unwrap().watch_url, "https://vimeo.com/76979871/8272103f6e");
        assert_eq!(media_embed("https://www.dailymotion.com/embed/video/x8abc12").unwrap().watch_url, "https://www.dailymotion.com/video/x8abc12");
        assert_eq!(media_embed("https://geo.dailymotion.com/player/xabc.html?video=x8abc12").unwrap().id, "x8abc12");
        assert_eq!(media_embed("https://player.twitch.tv/?channel=somestreamer&parent=example.com").unwrap().watch_url, "https://www.twitch.tv/somestreamer");
        assert_eq!(media_embed("https://player.twitch.tv/?video=v123456&parent=x").unwrap().watch_url, "https://www.twitch.tv/videos/123456");
        assert_eq!(media_embed("https://streamable.com/e/abc12").unwrap().watch_url, "https://streamable.com/abc12");
        assert_eq!(
            media_embed("https://www.facebook.com/plugins/video.php?href=https%3A%2F%2Fwww.facebook.com%2Fpage%2Fvideos%2F123%2F&show_text=0").unwrap().watch_url,
            "https://www.facebook.com/page/videos/123/"
        );
        assert!(media_embed("https://www.facebook.com/plugins/video.php?href=https%3A%2F%2Fevil.example%2Fx").is_none());
        assert_eq!(media_embed("https://www.loom.com/embed/0281766fa2d04bb788eaf19e65135184").unwrap().provider, "Loom");
        let s = media_embed("https://open.spotify.com/embed/track/4uLU6hMCjMI75M1A2tKUQC?utm_source=generator").unwrap();
        assert!(s.audio);
        assert_eq!(s.watch_url, "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC");
        assert_eq!(
            media_embed("https://w.soundcloud.com/player/?url=https%3A//api.soundcloud.com/tracks/293&auto_play=false").unwrap().watch_url,
            "https://api.soundcloud.com/tracks/293"
        );
        assert_eq!(media_embed("https://player.bilibili.com/player.html?bvid=BV1xx411c7mD").unwrap().watch_url, "https://www.bilibili.com/video/BV1xx411c7mD");
        assert!(media_embed("https://example.com/embed/123").is_none());
        assert!(media_embed("javascript:alert(1)").is_none());
        assert!(media_embed("").is_none());
    }
}
