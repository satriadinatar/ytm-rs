//! Full YouTube search and video metadata lookup (`www.youtube.com/youtubei/v1/search`),
//! kept separate from YouTube Music's `WEB_REMIX` catalog so regular videos, podcasts,
//! talks, and live streams can be browsed and watched without mixing into music queues.

use std::time::Duration;

use serde_json::{Value, json};

use crate::locale::Locale;
use crate::model::{Link, Thumb, Track};

const WEB_VERSION: &str = "2.20261006.01.00";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const CONSENT: &str = "SOCS=CAISAiAD";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Live,
    Videos,
}

impl Filter {
    fn params(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            // YouTube search protobuf filter: Features -> Live.
            Self::Live => Some("EgJAAQ%3D%3D"),
            // YouTube search protobuf filter: Type -> Video.
            Self::Videos => Some("EgIQAQ%3D%3D"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtVideo {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub meta: String,
    pub duration_text: String,
    pub duration_secs: Option<u32>,
    pub is_live: bool,
    pub thumbs: Vec<Thumb>,
}

impl YtVideo {
    /// Convert into a `Track` flagged as a standalone video (never swapped for an album song).
    pub fn to_track(&self) -> Track {
        Track {
            id: self.id.clone(),
            title: self.title.clone(),
            artists: if self.channel.is_empty() {
                Vec::new()
            } else {
                vec![Link { name: self.channel.clone(), id: None }]
            },
            duration: if self.is_live { None } else { self.duration_secs },
            thumbs: self.thumbs.clone(),
            video: true,
            ..Default::default()
        }
    }
}

/// Extract a YouTube video ID from a pasted URL (`/watch?v=`, `youtu.be/`, `/live/`, `/shorts/`).
pub fn parse_video_id(input: &str) -> Option<String> {
    let raw = input.trim();
    if raw.is_empty() || raw.contains(char::is_whitespace) {
        return None;
    }
    let with_scheme = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_owned()
    } else if raw.contains("youtube.com/") || raw.contains("youtu.be/") {
        format!("https://{raw}")
    } else {
        return None;
    };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id: Option<String> = if host == "youtu.be" {
        segs.first().map(|s| (*s).to_owned())
    } else if host.ends_with("youtube.com") {
        match segs.as_slice() {
            ["watch", ..] => url.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned()),
            ["live" | "shorts" | "embed", id, ..] => Some((*id).to_owned()),
            _ => None,
        }
    } else {
        None
    };
    id.filter(|id| valid_id(id))
}

fn valid_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Search full YouTube (`www.youtube.com/youtubei/v1/search`) with optional Live / Videos filter.
pub async fn search(http: &reqwest::Client, query: &str, filter: Filter, locale: Locale) -> anyhow::Result<Vec<YtVideo>> {
    let mut body = json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": WEB_VERSION,
                "hl": locale.hl,
                "gl": locale.gl,
            }
        },
        "query": query,
    });
    if let Some(params) = filter.params() {
        body["params"] = json!(params);
    }
    let resp: Value = http
        .post("https://www.youtube.com/youtubei/v1/search?prettyPrint=false")
        .header("User-Agent", WEB_UA)
        .header("Origin", "https://www.youtube.com")
        .header("Referer", "https://www.youtube.com/")
        .header("X-YouTube-Client-Name", "1")
        .header("X-YouTube-Client-Version", WEB_VERSION)
        .header("Cookie", CONSENT)
        .timeout(Duration::from_secs(12))
        .json(&body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(parse_search(&resp))
}

/// Look up a single video or live stream by ID via the visionOS player endpoint.
pub async fn lookup_video(http: &reqwest::Client, video_id: &str, visitor_data: &str) -> anyhow::Result<YtVideo> {
    let resp = crate::innertube::player(http, video_id, visitor_data).await?;
    let status = resp["playabilityStatus"]["status"].as_str().unwrap_or("");
    if status != "OK" {
        let reason = resp["playabilityStatus"]["reason"].as_str().unwrap_or("video unavailable");
        anyhow::bail!("{reason}");
    }
    let details = &resp["videoDetails"];
    let title = details["title"].as_str().unwrap_or(video_id).to_owned();
    let channel = details["author"].as_str().unwrap_or_default().to_owned();
    let length_secs = details["lengthSeconds"].as_str().and_then(|s| s.parse::<u32>().ok()).filter(|&d| d > 0);
    let has_hls = resp["streamingData"]["hlsManifestUrl"].as_str().is_some();
    let has_vod_len = resp["streamingData"]["adaptiveFormats"]
        .as_array()
        .is_some_and(|a| a.iter().any(|f| f["contentLength"].as_str().is_some()));
    let is_live = details["isLive"].as_bool() == Some(true)
        || (details["isLiveContent"].as_bool() == Some(true) && has_hls && !has_vod_len);
    let mut thumbs = parse_thumbs(&details["thumbnail"]["thumbnails"]);
    if thumbs.is_empty() {
        thumbs.push(Thumb { url: format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"), width: 480, height: 360 });
    }
    let duration_text = if is_live {
        "LIVE".to_owned()
    } else {
        length_secs.map(format_duration).unwrap_or_default()
    };
    Ok(YtVideo {
        id: video_id.to_owned(),
        title,
        channel,
        meta: if is_live { "LIVE".to_owned() } else { String::new() },
        duration_text,
        duration_secs: length_secs,
        is_live,
        thumbs,
    })
}

fn parse_search(v: &Value) -> Vec<YtVideo> {
    let mut out = Vec::new();
    let Some(sections) = v["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]["sectionListRenderer"]["contents"].as_array() else {
        return out;
    };
    for sec in sections {
        let Some(items) = sec["itemSectionRenderer"]["contents"].as_array() else { continue };
        for item in items {
            let vr = if item.get("videoRenderer").is_some() {
                &item["videoRenderer"]
            } else if item["richItemRenderer"]["content"].get("videoRenderer").is_some() {
                &item["richItemRenderer"]["content"]["videoRenderer"]
            } else {
                continue;
            };
            if let Some(video) = parse_video_renderer(vr) {
                out.push(video);
            }
        }
    }
    out
}

fn parse_video_renderer(vr: &Value) -> Option<YtVideo> {
    let id = vr["videoId"].as_str()?.to_owned();
    let title = read_text(&vr["title"])?;
    let channel = read_text(&vr["ownerText"]).or_else(|| read_text(&vr["longBylineText"])).unwrap_or_default();
    let length = read_text(&vr["lengthText"]).unwrap_or_default();
    let live_badge = vr["badges"].as_array().is_some_and(|b| {
        b.iter().any(|x| {
            let r = &x["metadataBadgeRenderer"];
            r["style"].as_str().is_some_and(|s| s.contains("LIVE"))
                || r["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("LIVE"))
        })
    });
    let live_overlay = vr["thumbnailOverlays"].as_array().is_some_and(|o| {
        o.iter()
            .any(|x| x["thumbnailOverlayTimeStatusRenderer"]["style"].as_str() == Some("LIVE"))
    });
    let is_live = live_badge || live_overlay;
    // Skip upcoming premieres/scheduled streams that aren't live yet and have no length.
    let upcoming = vr["upcomingEventData"].is_object();
    if upcoming && !is_live {
        return None;
    }
    let duration_secs = if is_live { None } else { parse_duration(&length) };
    let duration_text = if is_live { "LIVE".to_owned() } else { length };

    let views = read_text(&vr["shortViewCountText"]).or_else(|| read_text(&vr["viewCountText"])).unwrap_or_default();
    let published = read_text(&vr["publishedTimeText"]).unwrap_or_default();
    let meta = match (views.is_empty(), published.is_empty()) {
        (false, false) => format!("{views} · {published}"),
        (false, true) => views,
        (true, false) => published,
        (true, true) => String::new(),
    };
    let mut thumbs = parse_thumbs(&vr["thumbnail"]["thumbnails"]);
    if thumbs.is_empty() {
        thumbs.push(Thumb { url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), width: 480, height: 360 });
    }
    Some(YtVideo { id, title, channel, meta, duration_text, duration_secs, is_live, thumbs })
}

fn read_text(v: &Value) -> Option<String> {
    if let Some(s) = v["simpleText"].as_str() {
        let s = s.trim();
        return (!s.is_empty()).then(|| s.to_owned());
    }
    let runs = v["runs"].as_array()?;
    let joined: String = runs.iter().filter_map(|r| r["text"].as_str()).collect();
    let joined = joined.trim();
    (!joined.is_empty()).then(|| joined.to_owned())
}

fn parse_thumbs(v: &Value) -> Vec<Thumb> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(Thumb {
                        url: t["url"].as_str()?.to_owned(),
                        width: t["width"].as_u64().unwrap_or(0) as u32,
                        height: t["height"].as_u64().unwrap_or(0) as u32,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_duration(s: &str) -> Option<u32> {
    let mut total = 0u32;
    let mut parts = 0;
    for part in s.trim().split(':') {
        let n: u32 = part.trim().parse().ok()?;
        total = total.checked_mul(60)?.checked_add(n)?;
        parts += 1;
    }
    (parts >= 2).then_some(total)
}

fn format_duration(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_video_and_live_urls() {
        assert_eq!(parse_video_id("https://www.youtube.com/watch?v=jfKfPfyJRdk"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://www.youtube.com/live/jfKfPfyJRdk?si=abc"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://youtu.be/jfKfPfyJRdk?t=12"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://www.youtube.com/shorts/jfKfPfyJRdk"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("lofi girl live"), None);
    }

    #[test]
    fn parses_live_and_vod_search_renderers() {
        let sample = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "itemSectionRenderer": {
                                    "contents": [
                                        {
                                            "videoRenderer": {
                                                "videoId": "jfKfPfyJRdk",
                                                "title": { "runs": [{ "text": "lofi hip hop radio" }] },
                                                "ownerText": { "runs": [{ "text": "Lofi Girl" }] },
                                                "badges": [{ "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }],
                                                "viewCountText": { "runs": [{ "text": "24K" }, { "text": " watching" }] },
                                                "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/jfKfPfyJRdk/hq720.jpg", "width": 720, "height": 404 }] }
                                            }
                                        },
                                        {
                                            "videoRenderer": {
                                                "videoId": "dQw4w9WgXcQ",
                                                "title": { "runs": [{ "text": "Rust Async Deep Dive" }] },
                                                "ownerText": { "runs": [{ "text": "Systems" }] },
                                                "lengthText": { "simpleText": "1:02:15" },
                                                "shortViewCountText": { "simpleText": "120K views" },
                                                "publishedTimeText": { "simpleText": "3 days ago" },
                                                "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hq720.jpg", "width": 720, "height": 404 }] }
                                            }
                                        }
                                    ]
                                }
                            }]
                        }
                    }
                }
            }
        });
        let videos = parse_search(&sample);
        assert_eq!(videos.len(), 2);
        assert!(videos[0].is_live);
        assert_eq!(videos[0].duration_text, "LIVE");
        assert_eq!(videos[0].duration_secs, None);
        assert_eq!(videos[0].meta, "24K watching");
        assert!(!videos[1].is_live);
        assert_eq!(videos[1].duration_secs, Some(3735));
        assert_eq!(videos[1].meta, "120K views · 3 days ago");
    }
}
