//! Full YouTube browse (Home, Subscriptions, History), search, watch metadata, related
//! videos, and comments fallback via `www.youtube.com/youtubei/v1/*`, kept separate from
//! YouTube Music's `WEB_REMIX` catalog so regular videos and live streams never mix into
//! music queues.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Value, json};

use crate::locale::Locale;
use crate::model::{Link, Thumb, Track};
use crate::ytmapi::Api;

const WEB_VERSION: &str = "2.20261006.01.00";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const CONSENT: &str = "SOCS=CAISAiAD";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FeedKind {
    #[default]
    Home,
    Subscriptions,
    History,
}

impl FeedKind {
    fn browse_id(self) -> &'static str {
        match self {
            Self::Home => "FEwhat_to_watch",
            Self::Subscriptions => "FEsubscriptions",
            Self::History => "FEhistory",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtChip {
    pub title: String,
    pub continuation: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YtFeed {
    pub videos: Vec<YtVideo>,
    pub chips: Vec<YtChip>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtWatch {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: Option<String>,
    pub channel_avatar: Option<String>,
    pub subscribers: String,
    pub subscribed: Option<bool>,
    pub views: String,
    pub date: String,
    pub description: String,
    pub likes: String,
    pub related: Vec<YtVideo>,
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

/// Fetch YouTube Home (`FEwhat_to_watch`), Subscriptions (`FEsubscriptions`), or History
/// (`FEhistory`), or a chip / infinite-scroll `continuation` page.
pub async fn feed(api: &Api, kind: FeedKind, continuation: Option<&str>, auth: bool) -> anyhow::Result<YtFeed> {
    let body = match continuation {
        Some(token) => json!({ "continuation": token }),
        None => json!({ "browseId": kind.browse_id() }),
    };
    let resp = api.call_youtube("browse", body, auth).await?;
    Ok(parse_feed(&resp))
}

/// Fetch watch-page metadata (channel, subscriber count, description, views, likes) and
/// Up Next / Recommended videos from `www.youtube.com/youtubei/v1/next`.
pub async fn watch(api: &Api, video_id: &str, auth: bool) -> anyhow::Result<YtWatch> {
    let resp = api.call_youtube("next", json!({ "videoId": video_id }), auth).await?;
    Ok(parse_watch(video_id, &resp))
}

/// Fallback first page of comments from `www.youtube.com/youtubei/v1/next`, for non-music
/// YouTube videos that don't expose a Comments tab on `music.youtube.com`.
pub async fn comments_first_page(api: &Api, video_id: &str, auth: bool) -> anyhow::Result<Option<Value>> {
    let watch = api.call_youtube("next", json!({ "videoId": video_id }), auth).await?;
    let Some(token) = find_comments_token(&watch) else {
        return Ok(None);
    };
    api.call_youtube("next", json!({ "continuation": token }), auth).await.map(Some)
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

fn parse_feed(v: &Value) -> YtFeed {
    let mut chips = Vec::new();
    collect_chips(v, &mut chips);
    let mut videos = Vec::new();
    let mut seen = HashSet::new();
    collect_videos(v, &mut videos, &mut seen, 0);
    let continuation = find_feed_continuation(v);
    YtFeed { videos, chips, continuation }
}

fn collect_chips(v: &Value, out: &mut Vec<YtChip>) {
    match v {
        Value::Object(map) => {
            if let Some(bar) = map.get("feedFilterChipBarRenderer")
                && let Some(arr) = bar["contents"].as_array()
            {
                for c in arr {
                    let chip = &c["chipCloudChipRenderer"];
                    let Some(title) = read_text(&chip["text"]) else { continue };
                    let selected = chip["isSelected"].as_bool().unwrap_or(false);
                    let cont = chip["navigationEndpoint"]["continuationCommand"]["token"].as_str().map(str::to_owned);
                    out.push(YtChip { title, continuation: cont, selected });
                }
                return;
            }
            for val in map.values() {
                if !out.is_empty() {
                    return;
                }
                collect_chips(val, out);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                if !out.is_empty() {
                    return;
                }
                collect_chips(val, out);
            }
        }
        _ => {}
    }
}

fn collect_videos(v: &Value, out: &mut Vec<YtVideo>, seen: &mut HashSet<String>, depth: usize) {
    if depth > 18 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer").or_else(|| map.get("gridVideoRenderer")).or_else(|| map.get("compactVideoRenderer")) {
                if let Some(video) = parse_video_renderer(vr)
                    && seen.insert(video.id.clone())
                {
                    out.push(video);
                }
                return;
            }
            if let Some(lv) = map.get("lockupViewModel") {
                if let Some(video) = parse_lockup_view_model(lv)
                    && seen.insert(video.id.clone())
                {
                    out.push(video);
                }
                return;
            }
            // Skip chip bars and topbars when scanning for video cards.
            for (k, val) in map {
                if matches!(k.as_str(), "topbar" | "feedFilterChipBarRenderer" | "header" | "microformat") {
                    continue;
                }
                collect_videos(val, out, seen, depth + 1);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_videos(val, out, seen, depth + 1);
            }
        }
        _ => {}
    }
}

fn find_feed_continuation(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(ci) = map.get("continuationItemRenderer")
                && let Some(token) = ci["continuationEndpoint"]["continuationCommand"]["token"].as_str()
            {
                return Some(token.to_owned());
            }
            for (k, val) in map {
                if matches!(k.as_str(), "feedFilterChipBarRenderer" | "topbar" | "engagementPanels") {
                    continue;
                }
                if let Some(t) = find_feed_continuation(val) {
                    return Some(t);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().rev().find_map(find_feed_continuation),
        _ => None,
    }
}

fn find_comments_token(v: &Value) -> Option<String> {
    // 1. Classic watch page comments section (`itemSectionRenderer` with comments identifier).
    if let Some(results) = v["contents"]["twoColumnWatchNextResults"]["results"]["results"]["contents"].as_array() {
        for item in results {
            let isr = &item["itemSectionRenderer"];
            let is_comments = isr["targetId"].as_str() == Some("comments-section")
                || isr["sectionIdentifier"].as_str() == Some("comment-item-section");
            if is_comments
                && let Some(tok) = isr["contents"]
                    .as_array()
                    .and_then(|a| a.iter().find_map(|c| c["continuationItemRenderer"]["continuationEndpoint"]["continuationCommand"]["token"].as_str()))
            {
                return Some(tok.to_owned());
            }
        }
    }
    // 2. Engagement panel comments section.
    if let Some(panels) = v["engagementPanels"].as_array() {
        for panel in panels {
            let r = &panel["engagementPanelSectionListRenderer"];
            if r["panelIdentifier"].as_str() == Some("engagement-panel-comments-section")
                && let Some(tok) = find_feed_continuation(&r["content"])
            {
                return Some(tok);
            }
        }
    }
    None
}

fn parse_watch(video_id: &str, v: &Value) -> YtWatch {
    let mut title = String::new();
    let mut views = String::new();
    let mut date = String::new();
    let mut likes = String::new();
    let mut channel = String::new();
    let mut channel_id = None;
    let mut channel_avatar = None;
    let mut subscribers = String::new();
    let mut subscribed = None;
    let mut description = String::new();

    if let Some(contents) = v["contents"]["twoColumnWatchNextResults"]["results"]["results"]["contents"].as_array() {
        for item in contents {
            if let Some(p) = item.get("videoPrimaryInfoRenderer") {
                if let Some(t) = read_text(&p["title"]) {
                    title = t;
                }
                let vc = &p["viewCount"]["videoViewCountRenderer"];
                views = read_text(&vc["shortViewCount"])
                    .or_else(|| read_text(&vc["viewCount"]))
                    .unwrap_or_default();
                date = read_text(&p["relativeDateText"])
                    .or_else(|| read_text(&p["dateText"]))
                    .unwrap_or_default();
                likes = find_like_label(&p["videoActions"]).unwrap_or_default();
            }
            if let Some(s) = item.get("videoSecondaryInfoRenderer") {
                let owner = &s["owner"]["videoOwnerRenderer"];
                if let Some(name) = read_text(&owner["title"]) {
                    channel = name;
                }
                channel_id = owner["navigationEndpoint"]["browseEndpoint"]["browseId"]
                    .as_str()
                    .or_else(|| owner["title"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str())
                    .map(str::to_owned);
                channel_avatar = owner["thumbnail"]["thumbnails"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|t| t["url"].as_str())
                    .map(str::to_owned);
                subscribers = read_text(&owner["subscriberCountText"]).unwrap_or_default();
                subscribed = s["subscribeButton"]["subscribeButtonRenderer"]["subscribed"].as_bool();
                description = s["attributedDescription"]["content"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| read_text(&s["description"]))
                    .unwrap_or_default();
            }
        }
    }

    let mut related = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(video_id.to_owned());
    let secondary = &v["contents"]["twoColumnWatchNextResults"]["secondaryResults"]["secondaryResults"]["results"];
    collect_videos(secondary, &mut related, &mut seen, 0);

    YtWatch {
        video_id: video_id.to_owned(),
        title,
        channel,
        channel_id,
        channel_avatar,
        subscribers,
        subscribed,
        views,
        date,
        description,
        likes,
        related,
    }
}

fn find_like_label(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(btn) = map.get("likeButtonViewModel")
                && let Some(t) = btn["likeButtonViewModel"]["toggleButtonViewModel"]["toggleButtonViewModel"]["defaultButtonViewModel"]["buttonViewModel"]["title"].as_str()
                && !t.is_empty()
            {
                return Some(t.to_owned());
            }
            if let Some(btn) = map.get("segmentedLikeDislikeButtonRenderer")
                && let Some(t) = read_text(&btn["likeButton"]["toggleButtonRenderer"]["defaultText"])
            {
                return Some(t);
            }
            map.values().find_map(find_like_label)
        }
        Value::Array(arr) => arr.iter().find_map(find_like_label),
        _ => None,
    }
}

fn parse_search(v: &Value) -> Vec<YtVideo> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let sections = &v["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]["sectionListRenderer"]["contents"];
    collect_videos(sections, &mut out, &mut seen, 0);
    out
}

fn parse_video_renderer(vr: &Value) -> Option<YtVideo> {
    let id = vr["videoId"].as_str()?.to_owned();
    if !valid_id(&id) {
        return None;
    }
    let title = read_text(&vr["title"])?;
    let channel = read_text(&vr["ownerText"])
        .or_else(|| read_text(&vr["longBylineText"]))
        .or_else(|| read_text(&vr["shortBylineText"]))
        .unwrap_or_default();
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

/// Parse YouTube's newer `lockupViewModel` cards used in Home (`FEwhat_to_watch`) and Watch
/// page recommended lists.
fn parse_lockup_view_model(lv: &Value) -> Option<YtVideo> {
    let id = lv["contentId"].as_str()?.to_owned();
    if !valid_id(&id) {
        return None;
    }
    // Skip playlists / mixes whose contentType isn't a video.
    if let Some(ct) = lv["contentType"].as_str()
        && ct != "LOCKUP_CONTENT_TYPE_VIDEO"
    {
        return None;
    }
    let meta_vm = &lv["metadata"]["lockupMetadataViewModel"];
    let title = meta_vm["title"]["content"].as_str()?.trim().to_owned();
    if title.is_empty() {
        return None;
    }

    let mut channel = String::new();
    let mut meta_parts = Vec::new();
    if let Some(rows) = meta_vm["metadata"]["contentMetadataViewModel"]["metadataRows"].as_array() {
        for (idx, row) in rows.iter().enumerate() {
            let parts: Vec<&str> = row["metadataParts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p["text"]["content"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                continue;
            }
            if idx == 0 && channel.is_empty() {
                channel = parts.join(" · ");
            } else {
                meta_parts.extend(parts.into_iter().map(str::to_owned));
            }
        }
    }

    let thumb_vm = &lv["contentImage"]["thumbnailViewModel"];
    let mut thumbs = parse_thumbs(&thumb_vm["image"]["sources"]);
    if thumbs.is_empty() {
        thumbs.push(Thumb { url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), width: 480, height: 360 });
    }

    let mut duration_text = String::new();
    let mut is_live = false;
    if let Some(overlays) = thumb_vm["overlays"].as_array() {
        for ov in overlays {
            if let Some(badges) = ov["thumbnailBottomOverlayViewModel"]["badges"].as_array() {
                for b in badges {
                    let bv = &b["thumbnailBadgeViewModel"];
                    let style = bv["badgeStyle"].as_str().unwrap_or("");
                    let text = bv["text"].as_str().unwrap_or("").trim();
                    if style.contains("LIVE") || text.eq_ignore_ascii_case("LIVE") {
                        is_live = true;
                        duration_text = "LIVE".to_owned();
                    } else if duration_text.is_empty() && !text.is_empty() {
                        duration_text = text.to_owned();
                    }
                }
            }
            if let Some(badges) = ov["thumbnailOverlayBadgeViewModel"]["thumbnailBadges"].as_array() {
                for b in badges {
                    let bv = &b["thumbnailBadgeViewModel"];
                    let style = bv["badgeStyle"].as_str().unwrap_or("");
                    let text = bv["text"].as_str().unwrap_or("").trim();
                    if style.contains("LIVE") || text.eq_ignore_ascii_case("LIVE") {
                        is_live = true;
                        duration_text = "LIVE".to_owned();
                    } else if duration_text.is_empty() && !text.is_empty() {
                        duration_text = text.to_owned();
                    }
                }
            }
        }
    }
    let duration_secs = if is_live { None } else { parse_duration(&duration_text) };
    let meta = meta_parts.join(" · ");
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

    #[test]
    fn parses_lockup_view_model_and_home_feed_chips() {
        let sample = json!({
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "richGridRenderer": {
                                    "header": {
                                        "feedFilterChipBarRenderer": {
                                            "contents": [
                                                { "chipCloudChipRenderer": { "text": { "simpleText": "All" }, "isSelected": true } },
                                                { "chipCloudChipRenderer": { "text": { "simpleText": "Gaming" }, "isSelected": false, "navigationEndpoint": { "continuationCommand": { "token": "chip_tok_1" } } } }
                                            ]
                                        }
                                    },
                                    "contents": [
                                        {
                                            "richItemRenderer": {
                                                "content": {
                                                    "lockupViewModel": {
                                                        "contentId": "abcDEF12345",
                                                        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                                                        "metadata": {
                                                            "lockupMetadataViewModel": {
                                                                "title": { "content": "Modern Rust Architecture" },
                                                                "metadata": {
                                                                    "contentMetadataViewModel": {
                                                                        "metadataRows": [
                                                                            { "metadataParts": [{ "text": { "content": "Dev Channel" } }] },
                                                                            { "metadataParts": [{ "text": { "content": "48K views" } }, { "text": { "content": "1 day ago" } }] }
                                                                        ]
                                                                    }
                                                                }
                                                            }
                                                        },
                                                        "contentImage": {
                                                            "thumbnailViewModel": {
                                                                "image": { "sources": [{ "url": "https://i.ytimg.com/vi/abcDEF12345/hq720.jpg", "width": 720, "height": 404 }] },
                                                                "overlays": [{
                                                                    "thumbnailOverlayBadgeViewModel": {
                                                                        "thumbnailBadges": [{ "thumbnailBadgeViewModel": { "text": "18:40", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT" } }]
                                                                    }
                                                                }]
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        },
                                        {
                                            "continuationItemRenderer": {
                                                "continuationEndpoint": { "continuationCommand": { "token": "next_page_tok" } }
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let feed = parse_feed(&sample);
        assert_eq!(feed.chips.len(), 2);
        assert_eq!(feed.chips[1].title, "Gaming");
        assert_eq!(feed.chips[1].continuation.as_deref(), Some("chip_tok_1"));
        assert_eq!(feed.videos.len(), 1);
        assert_eq!(feed.videos[0].title, "Modern Rust Architecture");
        assert_eq!(feed.videos[0].channel, "Dev Channel");
        assert_eq!(feed.videos[0].meta, "48K views · 1 day ago");
        assert_eq!(feed.videos[0].duration_secs, Some(1120));
        assert_eq!(feed.continuation.as_deref(), Some("next_page_tok"));
    }

    #[test]
    fn parses_watch_metadata_related_and_comments_token() {
        let sample = json!({
            "contents": {
                "twoColumnWatchNextResults": {
                    "results": {
                        "results": {
                            "contents": [
                                {
                                    "videoPrimaryInfoRenderer": {
                                        "title": { "runs": [{ "text": "Building a Video Engine" }] },
                                        "viewCount": { "videoViewCountRenderer": { "shortViewCount": { "simpleText": "95K views" } } },
                                        "dateText": { "simpleText": "Dec 10, 2026" }
                                    }
                                },
                                {
                                    "videoSecondaryInfoRenderer": {
                                        "owner": {
                                            "videoOwnerRenderer": {
                                                "title": { "runs": [{ "text": "Rust Lab", "navigationEndpoint": { "browseEndpoint": { "browseId": "UC123456" } } }] },
                                                "subscriberCountText": { "simpleText": "210K subscribers" }
                                            }
                                        },
                                        "subscribeButton": { "subscribeButtonRenderer": { "subscribed": true } },
                                        "attributedDescription": { "content": "Full description here." }
                                    }
                                },
                                {
                                    "itemSectionRenderer": {
                                        "targetId": "comments-section",
                                        "contents": [{ "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": "comments_tok_1" } } } }]
                                    }
                                }
                            ]
                        }
                    },
                    "secondaryResults": {
                        "secondaryResults": {
                            "results": [{
                                "compactVideoRenderer": {
                                    "videoId": "xyz12345678",
                                    "title": { "simpleText": "Next Recommended Video" },
                                    "shortBylineText": { "runs": [{ "text": "Another Channel" }] },
                                    "lengthText": { "simpleText": "12:05" },
                                    "shortViewCountText": { "simpleText": "14K views" }
                                }
                            }]
                        }
                    }
                }
            }
        });
        assert_eq!(find_comments_token(&sample).as_deref(), Some("comments_tok_1"));
        let w = parse_watch("abcDEF12345", &sample);
        assert_eq!(w.title, "Building a Video Engine");
        assert_eq!(w.channel, "Rust Lab");
        assert_eq!(w.channel_id.as_deref(), Some("UC123456"));
        assert_eq!(w.subscribed, Some(true));
        assert_eq!(w.description, "Full description here.");
        assert_eq!(w.related.len(), 1);
        assert_eq!(w.related[0].id, "xyz12345678");
    }
}
