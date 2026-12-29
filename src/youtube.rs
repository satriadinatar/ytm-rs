//! Full YouTube browse (Home, Subscriptions, History, Watch Later, Liked Videos), search
//! (with filters, sort, channels, playlists, and pagination), channel pages, playlist pages,
//! watch metadata, related videos, and comments fallback via `www.youtube.com/youtubei/v1/*`,
//! kept separate from YouTube Music's `WEB_REMIX` catalog so regular videos and live streams
//! never mix into music queues.

use std::collections::HashSet;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::model::{Link, Thumb, Track};
use crate::ytmapi::Api;

pub const WEB_VERSION: &str = "2.20261006.01.00";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Filter {
    #[default]
    All,
    Videos,
    Live,
    Channels,
    Playlists,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortBy {
    #[default]
    Relevance,
    Date,
    Views,
    Rating,
}

/// Encode YouTube's `search` protobuf `params` (`sp`) for any `Filter` + `SortBy` pair.
fn search_params(filter: Filter, sort: SortBy) -> Option<String> {
    let mut bytes = Vec::with_capacity(8);
    let sort_code: Option<u8> = match sort {
        SortBy::Relevance => None,
        SortBy::Rating => Some(1),
        SortBy::Date => Some(2),
        SortBy::Views => Some(3),
    };
    if let Some(code) = sort_code {
        // Field 1 (varint): sort order.
        bytes.push(0x08);
        bytes.push(code);
    }
    let filter_sub: &[u8] = match filter {
        Filter::All => &[],
        Filter::Videos => &[0x10, 0x01],    // type = video
        Filter::Channels => &[0x10, 0x02],  // type = channel
        Filter::Playlists => &[0x10, 0x03], // type = playlist
        Filter::Live => &[0x40, 0x01],      // features.live = true
    };
    if !filter_sub.is_empty() {
        // Field 2 (length-delimited): filter message.
        bytes.push(0x12);
        bytes.push(filter_sub.len() as u8);
        bytes.extend_from_slice(filter_sub);
    }
    (!bytes.is_empty()).then(|| base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FeedKind {
    #[default]
    Home,
    Subscriptions,
    History,
    WatchLater,
    Liked,
}

impl FeedKind {
    fn browse_id(self) -> &'static str {
        match self {
            Self::Home => "FEwhat_to_watch",
            Self::Subscriptions => "FEsubscriptions",
            Self::History => "FEhistory",
            Self::WatchLater => "VLWL",
            Self::Liked => "VLLL",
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
pub struct YtChannelCard {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub subscribers: String,
    pub description: String,
    pub avatar: Option<String>,
    pub subscribed: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtPlaylistCard {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: Option<String>,
    pub video_count: String,
    pub thumbs: Vec<Thumb>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YtSearchResult {
    pub videos: Vec<YtVideo>,
    pub channels: Vec<YtChannelCard>,
    pub playlists: Vec<YtPlaylistCard>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtChannelTab {
    pub title: String,
    pub params: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YtChannelPage {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub subscribers: String,
    pub video_count: String,
    pub description: String,
    pub avatar: Option<String>,
    pub banner: Option<String>,
    pub subscribed: Option<bool>,
    pub tabs: Vec<YtChannelTab>,
    pub videos: Vec<YtVideo>,
    pub playlists: Vec<YtPlaylistCard>,
    pub continuation: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct YtPlaylistPage {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: Option<String>,
    pub subtitle: String,
    pub description: String,
    pub thumbs: Vec<Thumb>,
    pub videos: Vec<YtVideo>,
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
    pub related_continuation: Option<String>,
    pub related_chips: Vec<YtChip>,
    /// Live chat continuation token for active live streams (`None` if disabled or VOD).
    pub live_chat_continuation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtChatMessage {
    pub id: String,
    pub author: String,
    pub text: String,
    pub avatar: Option<String>,
    pub is_owner: bool,
    pub is_mod: bool,
    pub paid: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct YtLiveChat {
    pub messages: Vec<YtChatMessage>,
    pub continuation: Option<String>,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct YtVideo {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: Option<String>,
    pub channel_avatar: Option<String>,
    pub meta: String,
    pub duration_text: String,
    pub duration_secs: Option<u32>,
    pub is_live: bool,
    /// Watched progress (`0.0..=1.0`) when YouTube reports resume playback progress.
    pub percent_watched: Option<f32>,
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
                vec![Link { name: self.channel.clone(), id: self.channel_id.clone() }]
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

/// Extract a YouTube playlist or Mix ID from a pasted URL
/// (`youtube.com/playlist?list=...`, `youtube.com/watch?v=...&list=...`, or `youtu.be/...?list=...`).
pub fn parse_playlist_id(input: &str) -> Option<String> {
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
    if !host.ends_with("youtube.com") && host != "youtu.be" {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let allowed = host == "youtu.be" || matches!(segs.as_slice(), ["playlist"] | ["watch", ..]);
    if !allowed {
        return None;
    }
    url.query_pairs()
        .find(|(k, _)| k == "list")
        .map(|(_, v)| v.into_owned())
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

/// True for auto-generated YouTube Mix / Radio playlist IDs (`RD...`).
pub fn is_mix_id(playlist_id: &str) -> bool {
    playlist_id.starts_with("RD") || playlist_id.starts_with("VLRD")
}

/// Derive a seed video ID when a Mix ID embeds one (`RD<id>` or `RDAMVM<id>`).
fn mix_seed_video_id(playlist_id: &str) -> Option<&str> {
    let raw = playlist_id.strip_prefix("VL").unwrap_or(playlist_id);
    if let Some(rest) = raw.strip_prefix("RDAMVM")
        && valid_id(rest)
    {
        return Some(rest);
    }
    if let Some(rest) = raw.strip_prefix("RD")
        && valid_id(rest)
    {
        return Some(rest);
    }
    None
}

fn valid_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Fetch YouTube Home (`FEwhat_to_watch`), Subscriptions (`FEsubscriptions`), History
/// (`FEhistory`), Watch Later (`VLWL`), or Liked Videos (`VLLL`), or a chip / scroll
/// `continuation` page.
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

/// Fetch the next page (or a filtered chip view) of Up Next / Recommended videos.
pub async fn related_more(api: &Api, continuation: &str, auth: bool) -> anyhow::Result<(Vec<YtVideo>, Option<String>)> {
    let resp = api.call_youtube("next", json!({ "continuation": continuation }), auth).await?;
    let mut videos = Vec::new();
    let mut seen = HashSet::new();
    collect_videos(&resp, &mut videos, &mut seen, 0);
    let next = find_feed_continuation(&resp);
    Ok((videos, next))
}

/// Fetch a YouTube Channel page (header + Videos / Live / Playlists tabs + items).
pub async fn channel(
    api: &Api,
    channel_id: &str,
    params: Option<&str>,
    continuation: Option<&str>,
    auth: bool,
) -> anyhow::Result<YtChannelPage> {
    let body = match continuation {
        Some(token) => json!({ "continuation": token }),
        None => {
            let mut b = json!({ "browseId": channel_id });
            if let Some(p) = params.filter(|p| !p.is_empty()) {
                b["params"] = json!(p);
            }
            b
        }
    };
    let resp = api.call_youtube("browse", body, auth).await?;
    Ok(parse_channel(channel_id, &resp))
}

/// Fetch a YouTube Playlist or Mix page (header + videos + pagination).
/// Auto-generated Mixes (`RD...`) are fetched via `youtubei/v1/next` because
/// `browse("VLRD...")` returns an empty page on YouTube Web.
pub async fn playlist(api: &Api, playlist_id: &str, continuation: Option<&str>, auth: bool) -> anyhow::Result<YtPlaylistPage> {
    let raw_id = playlist_id.strip_prefix("VL").unwrap_or(playlist_id);
    if let Some(token) = continuation {
        let resp = api.call_youtube("browse", json!({ "continuation": token }), auth).await?;
        return Ok(parse_playlist(raw_id, &resp));
    }

    let browse_id = format!("VL{raw_id}");
    if is_mix_id(raw_id) {
        let mut body = json!({ "playlistId": raw_id });
        if let Some(seed) = mix_seed_video_id(raw_id) {
            body["videoId"] = json!(seed);
        }
        if let Ok(resp) = api.call_youtube("next", body, auth).await {
            let page = parse_playlist_panel(raw_id, &resp);
            if !page.videos.is_empty() || !page.title.is_empty() {
                return Ok(page);
            }
        }
        // Fallback to browse in case this RDCLAK/etc. ID is a browsable playlist.
        let resp = api.call_youtube("browse", json!({ "browseId": browse_id }), auth).await?;
        let page = parse_playlist(raw_id, &resp);
        anyhow::ensure!(!page.videos.is_empty() || !page.title.is_empty(), "mix playlist {raw_id} returned no items");
        return Ok(page);
    }

    let resp = api.call_youtube("browse", json!({ "browseId": browse_id }), auth).await?;
    let page = parse_playlist(raw_id, &resp);
    if page.videos.is_empty() && page.title.is_empty() {
        let mut body = json!({ "playlistId": raw_id });
        if let Some(seed) = mix_seed_video_id(raw_id) {
            body["videoId"] = json!(seed);
        }
        if let Ok(next_resp) = api.call_youtube("next", body, auth).await {
            let panel = parse_playlist_panel(raw_id, &next_resp);
            if !panel.videos.is_empty() || !panel.title.is_empty() {
                return Ok(panel);
            }
        }
    }
    Ok(page)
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

/// Search full YouTube (`www.youtube.com/youtubei/v1/search`) with filter, sort, and paging.
pub async fn search_page(
    api: &Api,
    query: &str,
    filter: Filter,
    sort: SortBy,
    continuation: Option<&str>,
    auth: bool,
) -> anyhow::Result<YtSearchResult> {
    let body = match continuation {
        Some(token) => json!({ "continuation": token }),
        None => {
            let mut b = json!({ "query": query });
            if let Some(sp) = search_params(filter, sort) {
                b["params"] = json!(sp);
            }
            b
        }
    };
    let resp = api.call_youtube("search", body, auth).await?;
    Ok(parse_search_page(&resp))
}

/// Fetch the latest batch of YouTube Live Chat messages for an active livestream.
pub async fn live_chat(api: &Api, continuation: &str, auth: bool) -> anyhow::Result<YtLiveChat> {
    let resp = api
        .call_youtube("live_chat/get_live_chat", json!({ "continuation": continuation }), auth)
        .await?;
    Ok(parse_live_chat(&resp))
}

fn find_live_chat_continuation(v: &Value) -> Option<String> {
    let conts = v["contents"]["twoColumnWatchNextResults"]["conversationBar"]["liveChatRenderer"]["continuations"].as_array()?;
    conts.iter().find_map(|c| {
        c["reloadContinuationData"]["continuation"]
            .as_str()
            .or_else(|| c["invalidationContinuationData"]["continuation"].as_str())
            .or_else(|| c["timedContinuationData"]["continuation"].as_str())
            .map(str::to_owned)
    })
}

fn parse_live_chat(v: &Value) -> YtLiveChat {
    let cont = &v["continuationContents"]["liveChatContinuation"];
    let mut messages = Vec::new();
    if let Some(actions) = cont["actions"].as_array() {
        for act in actions {
            let item = &act["addChatItemAction"]["item"];
            if let Some(m) = item.get("liveChatTextMessageRenderer").or_else(|| item.get("liveChatPaidMessageRenderer"))
                && let Some(msg) = parse_chat_message(m, item.get("liveChatPaidMessageRenderer").is_some())
            {
                messages.push(msg);
            }
        }
    }
    let mut continuation = None;
    let mut timeout_ms = 4000u64;
    if let Some(conts) = cont["continuations"].as_array() {
        for c in conts {
            if let Some(d) = c.get("invalidationContinuationData") {
                continuation = d["continuation"].as_str().map(str::to_owned);
                timeout_ms = d["timeoutMs"].as_u64().unwrap_or(4000);
                break;
            }
            if let Some(d) = c.get("timedContinuationData") {
                continuation = d["continuation"].as_str().map(str::to_owned);
                timeout_ms = d["timeoutMs"].as_u64().unwrap_or(4000);
                break;
            }
            if let Some(d) = c.get("reloadContinuationData") {
                continuation = d["continuation"].as_str().map(str::to_owned);
                break;
            }
        }
    }
    YtLiveChat {
        messages,
        continuation,
        timeout_ms: timeout_ms.clamp(2000, 15000),
    }
}

fn parse_chat_message(m: &Value, is_paid: bool) -> Option<YtChatMessage> {
    let author = read_text(&m["authorName"]).unwrap_or_default();
    let mut text = String::new();
    if let Some(runs) = m["message"]["runs"].as_array() {
        for r in runs {
            if let Some(t) = r["text"].as_str() {
                text.push_str(t);
            } else if let Some(emoji) = r.get("emoji") {
                let is_custom = emoji["isCustomEmoji"].as_bool().unwrap_or(false);
                if !is_custom
                    && let Some(id) = emoji["emojiId"].as_str()
                    && !id.is_empty()
                {
                    text.push_str(id);
                } else if let Some(sc) = emoji["shortcuts"][0].as_str() {
                    if !text.is_empty() && !text.ends_with(' ') {
                        text.push(' ');
                    }
                    text.push_str(sc);
                    text.push(' ');
                }
            }
        }
    }
    let text = text.trim().to_owned();
    let paid = if is_paid { read_text(&m["purchaseAmountText"]) } else { None };
    if author.is_empty() || (text.is_empty() && paid.is_none()) {
        return None;
    }
    let id = m["id"].as_str().unwrap_or_default().to_owned();
    let avatar = m["authorPhoto"]["thumbnails"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|t| t["url"].as_str())
        .map(normalize_thumb_url);
    let mut is_owner = false;
    let mut is_mod = false;
    if let Some(badges) = m["authorBadges"].as_array() {
        for b in badges {
            let icon_t = b["liveChatAuthorBadgeRenderer"]["icon"]["iconType"].as_str().unwrap_or("");
            if icon_t == "OWNER" {
                is_owner = true;
            } else if icon_t == "MODERATOR" {
                is_mod = true;
            }
        }
    }
    Some(YtChatMessage { id, author, text, avatar, is_owner, is_mod, paid })
}

/// Fetch the watch page's available caption/subtitle tracks from the player endpoint.
pub async fn caption_tracks(http: &reqwest::Client, video_id: &str, visitor_data: &str) -> anyhow::Result<Vec<YtCaptionTrack>> {
    let resp = crate::innertube::player(http, video_id, visitor_data).await?;
    Ok(parse_caption_tracks(&resp))
}

/// Download and parse a YouTube subtitle track (prefers `fmt=json3`, falls back to XML).
pub async fn caption_cues(http: &reqwest::Client, base_url: &str) -> anyhow::Result<Vec<YtCue>> {
    let mut url = reqwest::Url::parse(base_url)?;
    let has_fmt = url.query_pairs().any(|(k, _)| k == "fmt");
    if !has_fmt {
        url.query_pairs_mut().append_pair("fmt", "json3");
    }
    let text = http
        .get(url)
        .header("User-Agent", crate::innertube::UA)
        .timeout(std::time::Duration::from_secs(12))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        Ok(parse_caption_json3(trimmed))
    } else if trimmed.starts_with('<') {
        Ok(parse_caption_xml(trimmed))
    } else {
        Ok(Vec::new())
    }
}

/// Binary-search the active subtitle text for playback position `pos_ms`.
pub fn active_cue(cues: &[YtCue], pos_ms: u64) -> Option<&str> {
    if cues.is_empty() {
        return None;
    }
    let idx = cues.partition_point(|c| c.start_ms <= pos_ms);
    if idx == 0 {
        return None;
    }
    // Check the latest cue that started at or before `pos_ms` (and a couple before in case
    // of slightly overlapping auto-captions).
    for i in (idx.saturating_sub(3)..idx).rev() {
        let c = &cues[i];
        if pos_ms >= c.start_ms && pos_ms < c.end_ms && !c.text.is_empty() {
            return Some(&c.text);
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtCaptionTrack {
    pub code: String,
    pub name: String,
    pub base_url: String,
    pub is_auto: bool,
}

impl YtCaptionTrack {
    pub fn key(&self) -> String {
        if self.is_auto {
            format!("{}:asr", self.code)
        } else {
            self.code.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtCue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

fn parse_caption_tracks(resp: &Value) -> Vec<YtCaptionTrack> {
    let Some(arr) = resp["captions"]["playerCaptionsTracklistRenderer"]["captionTracks"].as_array() else {
        return Vec::new();
    };
    let mut tracks: Vec<YtCaptionTrack> = arr
        .iter()
        .filter_map(|t| {
            let base_url = t["baseUrl"].as_str()?.trim();
            let code = t["languageCode"].as_str()?.trim();
            if base_url.is_empty() || code.is_empty() {
                return None;
            }
            let name = read_text(&t["name"]).unwrap_or_else(|| code.to_owned());
            let is_auto = t["kind"].as_str() == Some("asr");
            Some(YtCaptionTrack {
                code: code.to_owned(),
                name,
                base_url: normalize_thumb_url(base_url),
                is_auto,
            })
        })
        .collect();
    // Put human-authored captions before auto-generated (`asr`) ones.
    tracks.sort_by_key(|t| (t.is_auto, t.name.to_ascii_lowercase()));
    tracks
}

fn parse_caption_json3(raw: &str) -> Vec<YtCue> {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(events) = v["events"].as_array() else {
        return Vec::new();
    };
    let mut cues: Vec<YtCue> = Vec::new();
    for ev in events {
        let Some(segs) = ev["segs"].as_array() else { continue };
        let Some(start_ms) = ev["tStartMs"].as_u64() else { continue };
        let dur_ms = ev["dDurationMs"].as_u64().unwrap_or(2500);
        let mut text = String::new();
        for seg in segs {
            if let Some(s) = seg["utf8"].as_str() {
                text.push_str(s);
            }
        }
        let cleaned = clean_caption_text(&text);
        if cleaned.is_empty() {
            continue;
        }
        let end_ms = start_ms.saturating_add(dur_ms.max(400));
        cues.push(YtCue { start_ms, end_ms, text: cleaned });
    }
    clamp_overlapping_cues(&mut cues);
    cues
}

fn parse_caption_xml(raw: &str) -> Vec<YtCue> {
    let Ok(doc) = roxmltree::Document::parse(raw) else {
        return Vec::new();
    };
    let mut cues: Vec<YtCue> = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element() && matches!(n.tag_name().name(), "text" | "p")) {
        let (start_ms, dur_ms) = if node.tag_name().name() == "p" {
            let s = node.attribute("t").and_then(|v| v.parse::<u64>().ok());
            let d = node.attribute("d").and_then(|v| v.parse::<u64>().ok()).unwrap_or(2500);
            (s, d)
        } else {
            let s = node.attribute("start").and_then(|v| v.parse::<f64>().ok()).map(|f| (f * 1000.0).round() as u64);
            let d = node.attribute("dur").and_then(|v| v.parse::<f64>().ok()).map(|f| (f * 1000.0).round() as u64).unwrap_or(2500);
            (s, d)
        };
        let Some(start_ms) = start_ms else { continue };
        let mut raw_text = String::new();
        for child in node.descendants().filter(|n| n.is_text()) {
            if let Some(t) = child.text() {
                raw_text.push_str(t);
            }
        }
        let cleaned = clean_caption_text(&decode_xml_entities(&raw_text));
        if cleaned.is_empty() {
            continue;
        }
        let end_ms = start_ms.saturating_add(dur_ms.max(400));
        cues.push(YtCue { start_ms, end_ms, text: cleaned });
    }
    clamp_overlapping_cues(&mut cues);
    cues
}

fn clamp_overlapping_cues(cues: &mut [YtCue]) {
    cues.sort_by_key(|c| c.start_ms);
    for i in 1..cues.len() {
        let next_start = cues[i].start_ms;
        let prev = &mut cues[i - 1];
        if prev.end_ms > next_start && next_start > prev.start_ms {
            prev.end_ms = next_start;
        }
    }
}

fn clean_caption_text(s: &str) -> String {
    let mut out_lines = Vec::new();
    for line in s.lines() {
        let normalized: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !normalized.is_empty() {
            out_lines.push(normalized);
        }
    }
    out_lines.join("\n")
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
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
    let channel_id = details["channelId"].as_str().map(str::to_owned);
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
        channel_id,
        channel_avatar: None,
        meta: if is_live { "LIVE".to_owned() } else { String::new() },
        duration_text,
        duration_secs: length_secs,
        is_live,
        percent_watched: None,
        thumbs,
    })
}

fn parse_feed(v: &Value) -> YtFeed {
    let mut chips = Vec::new();
    collect_chips(v, &mut chips);
    let mut videos = Vec::new();
    let mut seen = HashSet::new();
    // Continuation responses (chips & scroll paging) put items inside `onResponseReceivedActions`.
    if let Some(actions) = v["onResponseReceivedActions"].as_array() {
        for act in actions {
            if let Some(items) = act["reloadContinuationItemsCommand"]["continuationItems"].as_array() {
                for item in items {
                    collect_videos(item, &mut videos, &mut seen, 0);
                }
            }
            if let Some(items) = act["appendContinuationItemsAction"]["continuationItems"].as_array() {
                for item in items {
                    collect_videos(item, &mut videos, &mut seen, 0);
                }
            }
        }
    }
    if videos.is_empty() {
        collect_videos(v, &mut videos, &mut seen, 0);
    }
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
    if depth > 20 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(vr) = map
                .get("videoRenderer")
                .or_else(|| map.get("gridVideoRenderer"))
                .or_else(|| map.get("compactVideoRenderer"))
                .or_else(|| map.get("playlistVideoRenderer"))
            {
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
            // Skip non-card chrome when scanning for video items.
            for (k, val) in map {
                if matches!(k.as_str(), "topbar" | "feedFilterChipBarRenderer" | "header" | "microformat" | "engagementPanels" | "chipCloudRenderer") {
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

fn collect_channels(v: &Value, out: &mut Vec<YtChannelCard>, seen: &mut HashSet<String>, depth: usize) {
    if depth > 18 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(cr) = map.get("channelRenderer") {
                if let Some(ch) = parse_channel_renderer(cr)
                    && seen.insert(ch.id.clone())
                {
                    out.push(ch);
                }
                return;
            }
            for (k, val) in map {
                if matches!(k.as_str(), "topbar" | "header" | "microformat" | "engagementPanels") {
                    continue;
                }
                collect_channels(val, out, seen, depth + 1);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_channels(val, out, seen, depth + 1);
            }
        }
        _ => {}
    }
}

fn collect_playlists(v: &Value, out: &mut Vec<YtPlaylistCard>, seen: &mut HashSet<String>, depth: usize) {
    if depth > 20 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(pr) = map
                .get("playlistRenderer")
                .or_else(|| map.get("gridPlaylistRenderer"))
                .or_else(|| map.get("radioRenderer"))
            {
                if let Some(pl) = parse_playlist_renderer(pr)
                    && seen.insert(pl.id.clone())
                {
                    out.push(pl);
                }
                return;
            }
            if let Some(lv) = map.get("lockupViewModel") {
                if let Some(pl) = parse_lockup_playlist(lv)
                    && seen.insert(pl.id.clone())
                {
                    out.push(pl);
                }
                return;
            }
            for (k, val) in map {
                if matches!(k.as_str(), "topbar" | "header" | "microformat" | "engagementPanels") {
                    continue;
                }
                collect_playlists(val, out, seen, depth + 1);
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_playlists(val, out, seen, depth + 1);
            }
        }
        _ => {}
    }
}

fn last_continuation_in_items(items: &[Value]) -> Option<String> {
    items.iter().rev().find_map(|item| {
        item["continuationItemRenderer"]["continuationEndpoint"]["continuationCommand"]["token"]
            .as_str()
            .or_else(|| item["continuationItemRenderer"]["continuationEndpoint"]["commandExecutorCommand"]["commands"].as_array().and_then(|arr| {
                arr.iter().find_map(|c| c["continuationCommand"]["token"].as_str())
            }))
            .map(str::to_owned)
    })
}

/// Find the feed/list pagination continuation token from the authoritative container
/// (`onResponseReceivedActions`, `richGridRenderer`, `sectionListRenderer`,
/// `playlistVideoListRenderer`, or `secondaryResults`), avoiding stray tokens from comments
/// or sidebars.
fn find_feed_continuation(v: &Value) -> Option<String> {
    // 1. Continuation responses (infinite scroll / chip reload).
    if let Some(actions) = v["onResponseReceivedActions"].as_array() {
        for act in actions.iter().rev() {
            if let Some(items) = act["appendContinuationItemsAction"]["continuationItems"].as_array()
                && let Some(tok) = last_continuation_in_items(items)
            {
                return Some(tok);
            }
            if let Some(items) = act["reloadContinuationItemsCommand"]["continuationItems"].as_array()
                && let Some(tok) = last_continuation_in_items(items)
            {
                return Some(tok);
            }
        }
    }
    if let Some(endpoints) = v["onResponseReceivedEndpoints"].as_array() {
        for ep in endpoints.iter().rev() {
            if let Some(items) = ep["appendContinuationItemsAction"]["continuationItems"].as_array()
                && let Some(tok) = last_continuation_in_items(items)
            {
                return Some(tok);
            }
        }
    }
    // 2. Initial browse tabs (`richGridRenderer`, `sectionListRenderer`, `playlistVideoListRenderer`).
    if let Some(tabs) = v["contents"]["twoColumnBrowseResultsRenderer"]["tabs"].as_array() {
        for tab in tabs {
            let r = &tab["tabRenderer"];
            if r["selected"].as_bool() == Some(false) {
                continue;
            }
            if let Some(tok) = r["content"]["richGridRenderer"]["contents"].as_array().and_then(|a| last_continuation_in_items(a)) {
                return Some(tok);
            }
            if let Some(sections) = r["content"]["sectionListRenderer"]["contents"].as_array() {
                if let Some(tok) = last_continuation_in_items(sections) {
                    return Some(tok);
                }
                for sec in sections.iter().rev() {
                    if let Some(tok) = sec["itemSectionRenderer"]["contents"].as_array().and_then(|a| {
                        a.iter().find_map(|i| i["playlistVideoListRenderer"]["contents"].as_array().and_then(|c| last_continuation_in_items(c)))
                    }) {
                        return Some(tok);
                    }
                    if let Some(tok) = sec["itemSectionRenderer"]["contents"].as_array().and_then(|a| last_continuation_in_items(a)) {
                        return Some(tok);
                    }
                }
            }
        }
    }
    // 3. Search results pagination.
    if let Some(sections) = v["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]["sectionListRenderer"]["contents"].as_array()
        && let Some(tok) = last_continuation_in_items(sections)
    {
        return Some(tok);
    }
    // 4. Watch page Up Next pagination.
    if let Some(results) = v["contents"]["twoColumnWatchNextResults"]["secondaryResults"]["secondaryResults"]["results"].as_array()
        && let Some(tok) = last_continuation_in_items(results)
    {
        return Some(tok);
    }
    None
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
                && let Some(tok) = find_first_continuation(&r["content"])
            {
                return Some(tok);
            }
        }
    }
    None
}

fn find_first_continuation(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(tok) = map.get("continuationItemRenderer").and_then(|c| c["continuationEndpoint"]["continuationCommand"]["token"].as_str()) {
                return Some(tok.to_owned());
            }
            map.values().find_map(find_first_continuation)
        }
        Value::Array(arr) => arr.iter().find_map(find_first_continuation),
        _ => None,
    }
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

    let secondary = &v["contents"]["twoColumnWatchNextResults"]["secondaryResults"]["secondaryResults"]["results"];
    let mut related_chips = Vec::new();
    collect_chips(secondary, &mut related_chips);

    let mut related = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(video_id.to_owned());
    collect_videos(secondary, &mut related, &mut seen, 0);
    let related_continuation = secondary.as_array().and_then(|a| last_continuation_in_items(a));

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
        related_continuation,
        related_chips,
        live_chat_continuation: find_live_chat_continuation(v),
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

fn parse_search_page(v: &Value) -> YtSearchResult {
    let mut videos = Vec::new();
    let mut channels = Vec::new();
    let mut playlists = Vec::new();
    let mut seen_v = HashSet::new();
    let mut seen_c = HashSet::new();
    let mut seen_p = HashSet::new();

    if let Some(cmds) = v["onResponseReceivedCommands"].as_array() {
        for cmd in cmds {
            if let Some(items) = cmd["appendContinuationItemsAction"]["continuationItems"].as_array() {
                for item in items {
                    collect_videos(item, &mut videos, &mut seen_v, 0);
                    collect_channels(item, &mut channels, &mut seen_c, 0);
                    collect_playlists(item, &mut playlists, &mut seen_p, 0);
                }
            }
        }
    }
    let sections = &v["contents"]["twoColumnSearchResultsRenderer"]["primaryContents"]["sectionListRenderer"]["contents"];
    if !sections.is_null() {
        collect_videos(sections, &mut videos, &mut seen_v, 0);
        collect_channels(sections, &mut channels, &mut seen_c, 0);
        collect_playlists(sections, &mut playlists, &mut seen_p, 0);
    }
    let continuation = find_feed_continuation(v).or_else(|| {
        v["onResponseReceivedCommands"]
            .as_array()
            .and_then(|cmds| cmds.iter().rev().find_map(|c| c["appendContinuationItemsAction"]["continuationItems"].as_array().and_then(|a| last_continuation_in_items(a))))
    });
    YtSearchResult { videos, channels, playlists, continuation }
}

fn parse_channel(fallback_id: &str, v: &Value) -> YtChannelPage {
    let mut page = YtChannelPage { id: fallback_id.to_owned(), ..Default::default() };

    // New header (`pageHeaderRenderer`) and classic header (`c4TabbedHeaderRenderer`).
    let header = &v["header"];
    if let Some(ph) = header.get("pageHeaderRenderer") {
        let vm = &ph["content"]["pageHeaderViewModel"];
        page.name = ph["pageTitle"].as_str().or_else(|| vm["title"]["dynamicTextViewModel"]["text"]["content"].as_str()).unwrap_or_default().to_owned();
        page.avatar = vm["image"]["decoratedAvatarViewModel"]["avatar"]["avatarViewModel"]["image"]["sources"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|t| t["url"].as_str())
            .map(str::to_owned);
        page.banner = vm["banner"]["imageBannerViewModel"]["image"]["sources"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|t| t["url"].as_str())
            .map(str::to_owned);
        if let Some(rows) = vm["metadata"]["contentMetadataViewModel"]["metadataRows"].as_array() {
            for row in rows {
                for p in row["metadataParts"].as_array().into_iter().flatten() {
                    if let Some(s) = p["text"]["content"].as_str() {
                        let s = s.trim();
                        if s.starts_with('@') && page.handle.is_empty() {
                            page.handle = s.to_owned();
                        } else if s.to_ascii_lowercase().contains("subscriber") && page.subscribers.is_empty() {
                            page.subscribers = s.to_owned();
                        } else if s.to_ascii_lowercase().contains("video") && page.video_count.is_empty() {
                            page.video_count = s.to_owned();
                        }
                    }
                }
            }
        }
        page.description = vm["description"]["descriptionPreviewViewModel"]["description"]["content"].as_str().unwrap_or_default().to_owned();
    } else if let Some(c4) = header.get("c4TabbedHeaderRenderer") {
        page.name = c4["title"].as_str().unwrap_or_default().to_owned();
        page.handle = read_text(&c4["channelHandleText"]).unwrap_or_default();
        page.subscribers = read_text(&c4["subscriberCountText"]).unwrap_or_default();
        page.video_count = read_text(&c4["videosCountText"]).unwrap_or_default();
        page.avatar = c4["avatar"]["thumbnails"].as_array().and_then(|a| a.last()).and_then(|t| t["url"].as_str()).map(str::to_owned);
        page.banner = c4["banner"]["thumbnails"].as_array().and_then(|a| a.last()).and_then(|t| t["url"].as_str()).map(str::to_owned);
        page.subscribed = c4["subscribeButton"]["subscribeButtonRenderer"]["subscribed"].as_bool();
    }

    if let Some(meta) = v.get("metadata").and_then(|m| m.get("channelMetadataRenderer")) {
        if page.name.is_empty() {
            page.name = meta["title"].as_str().unwrap_or_default().to_owned();
        }
        if page.description.is_empty() {
            page.description = meta["description"].as_str().unwrap_or_default().to_owned();
        }
        if let Some(ext) = meta["externalId"].as_str() {
            page.id = ext.to_owned();
        }
        if page.avatar.is_none() {
            page.avatar = meta["avatar"]["thumbnails"].as_array().and_then(|a| a.last()).and_then(|t| t["url"].as_str()).map(str::to_owned);
        }
    }

    // Channel tabs (keep Videos, Live/Streams, Playlists, Home).
    if let Some(tabs) = v["contents"]["twoColumnBrowseResultsRenderer"]["tabs"].as_array() {
        for tab in tabs {
            let r = &tab["tabRenderer"];
            let Some(title) = r["title"].as_str() else { continue };
            let low = title.to_ascii_lowercase();
            if matches!(low.as_str(), "home" | "videos" | "live" | "streams" | "playlists" | "shorts") {
                let params = r["endpoint"]["browseEndpoint"]["params"].as_str().map(str::to_owned);
                let selected = r["selected"].as_bool().unwrap_or(false);
                page.tabs.push(YtChannelTab { title: title.to_owned(), params, selected });
            }
        }
    }

    let mut seen_v = HashSet::new();
    let mut seen_p = HashSet::new();
    if let Some(actions) = v["onResponseReceivedActions"].as_array() {
        for act in actions {
            if let Some(items) = act["appendContinuationItemsAction"]["continuationItems"].as_array() {
                for item in items {
                    collect_videos(item, &mut page.videos, &mut seen_v, 0);
                    collect_playlists(item, &mut page.playlists, &mut seen_p, 0);
                }
            }
        }
    }
    if page.videos.is_empty() && page.playlists.is_empty() {
        collect_videos(v, &mut page.videos, &mut seen_v, 0);
        collect_playlists(v, &mut page.playlists, &mut seen_p, 0);
    }
    page.continuation = find_feed_continuation(v);
    page
}

fn parse_playlist(fallback_id: &str, v: &Value) -> YtPlaylistPage {
    let mut page = YtPlaylistPage { id: fallback_id.to_owned(), ..Default::default() };
    let header = &v["header"];
    if let Some(ph) = header.get("pageHeaderRenderer") {
        let vm = &ph["content"]["pageHeaderViewModel"];
        page.title = ph["pageTitle"].as_str().or_else(|| vm["title"]["dynamicTextViewModel"]["text"]["content"].as_str()).unwrap_or_default().to_owned();
        if let Some(rows) = vm["metadata"]["contentMetadataViewModel"]["metadataRows"].as_array() {
            let mut parts_all = Vec::new();
            for row in rows {
                for p in row["metadataParts"].as_array().into_iter().flatten() {
                    if let Some(s) = p["text"]["content"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        if page.channel.is_empty() {
                            page.channel = s.to_owned();
                        } else {
                            parts_all.push(s.to_owned());
                        }
                    }
                }
            }
            page.subtitle = parts_all.join(" · ");
        }
        page.thumbs = parse_thumbs(&vm["heroImage"]["contentPreviewImageViewModel"]["image"]["sources"]);
    } else if let Some(plh) = header.get("playlistHeaderRenderer") {
        page.title = read_text(&plh["title"]).unwrap_or_default();
        page.channel = read_text(&plh["ownerText"]).unwrap_or_default();
        page.channel_id = plh["ownerEndpoint"]["browseEndpoint"]["browseId"].as_str().map(str::to_owned);
        page.description = read_text(&plh["descriptionText"]).unwrap_or_default();
        let num = read_text(&plh["numVideosText"]).unwrap_or_default();
        let views = read_text(&plh["viewCountText"]).unwrap_or_default();
        page.subtitle = [num, views].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        page.thumbs = parse_thumbs(&plh["playlistHeaderBanner"]["heroPlaylistThumbnailRenderer"]["thumbnail"]["thumbnails"]);
    }

    if let Some(meta) = v.get("metadata").and_then(|m| m.get("playlistMetadataRenderer"))
        && page.title.is_empty()
    {
        page.title = meta["title"].as_str().unwrap_or_default().to_owned();
    }
    if page.title.is_empty()
        && let Some(items) = v["sidebar"]["playlistSidebarRenderer"]["items"].as_array()
    {
        for item in items {
            if let Some(info) = item.get("playlistSidebarPrimaryInfoRenderer") {
                if page.title.is_empty() {
                    page.title = read_text(&info["title"]).unwrap_or_default();
                }
                if page.thumbs.is_empty() {
                    page.thumbs = parse_thumbs(&info["thumbnailRenderer"]["playlistVideoThumbnailRenderer"]["thumbnail"]["thumbnails"]);
                }
                if page.subtitle.is_empty()
                    && let Some(stats) = info["stats"].as_array()
                {
                    page.subtitle = stats
                        .iter()
                        .filter_map(read_text)
                        .collect::<Vec<_>>()
                        .join(" · ");
                }
            }
        }
    }

    let mut seen = HashSet::new();
    if let Some(actions) = v["onResponseReceivedActions"].as_array() {
        for act in actions {
            if let Some(items) = act["appendContinuationItemsAction"]["continuationItems"].as_array() {
                for item in items {
                    collect_videos(item, &mut page.videos, &mut seen, 0);
                }
            }
        }
    }
    if page.videos.is_empty() {
        collect_videos(v, &mut page.videos, &mut seen, 0);
    }
    if page.thumbs.is_empty()
        && let Some(first) = page.videos.first()
    {
        page.thumbs.clone_from(&first.thumbs);
    }
    page.continuation = find_feed_continuation(v);
    page
}

/// Parse a YouTube Mix / Radio queue returned by `youtubei/v1/next` (`playlistPanelRenderer`).
fn parse_playlist_panel(fallback_id: &str, v: &Value) -> YtPlaylistPage {
    let mut page = YtPlaylistPage { id: fallback_id.to_owned(), ..Default::default() };
    let panel = &v["contents"]["twoColumnWatchNextResults"]["playlist"]["playlist"];
    if panel.is_null() {
        return page;
    }
    page.title = panel["title"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| read_text(&panel["title"]))
        .or_else(|| panel["titleText"].as_str().map(str::to_owned))
        .or_else(|| read_text(&panel["titleText"]))
        .unwrap_or_default();
    page.channel = read_text(&panel["longBylineText"])
        .or_else(|| read_text(&panel["shortBylineText"]))
        .unwrap_or_default();
    let count = panel["totalVideos"].as_u64().or_else(|| panel["numVideosText"].as_u64());
    if let Some(s) = read_text(&panel["numVideosText"]) {
        page.subtitle = s;
    } else if let Some(n) = count {
        page.subtitle = format!("{n} videos");
    } else if panel["isInfinite"].as_bool() == Some(true) || is_mix_id(fallback_id) {
        page.subtitle = "Mix".to_owned();
    }

    let mut seen = HashSet::new();
    if let Some(items) = panel["contents"].as_array() {
        for item in items {
            let pvr = item
                .get("playlistPanelVideoRenderer")
                .or_else(|| item["playlistPanelVideoWrapperRenderer"]["primaryRenderer"].get("playlistPanelVideoRenderer"));
            if let Some(vr) = pvr
                && let Some(vid) = parse_playlist_panel_video(vr)
                && seen.insert(vid.id.clone())
            {
                page.videos.push(vid);
            }
        }
    }
    if page.thumbs.is_empty()
        && let Some(first) = page.videos.first()
    {
        page.thumbs.clone_from(&first.thumbs);
    }
    if page.subtitle.is_empty() && !page.videos.is_empty() {
        page.subtitle = format!("{} videos", page.videos.len());
    }
    page
}

fn parse_playlist_panel_video(vr: &Value) -> Option<YtVideo> {
    let id = vr["videoId"]
        .as_str()
        .or_else(|| vr["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str())?
        .to_owned();
    if !valid_id(&id) {
        return None;
    }
    let title = read_text(&vr["title"])?;
    let byline = if !vr["shortBylineText"].is_null() {
        &vr["shortBylineText"]
    } else {
        &vr["longBylineText"]
    };
    let channel = read_text(byline).unwrap_or_default();
    let channel_id = byline["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"]
        .as_str()
        .map(str::to_owned);
    let length = read_text(&vr["lengthText"]).unwrap_or_default();
    let is_live = vr["badges"].as_array().is_some_and(|b| {
        b.iter().any(|x| {
            let r = &x["metadataBadgeRenderer"];
            r["style"].as_str().is_some_and(|s| s.contains("LIVE"))
                || r["label"].as_str().is_some_and(|l| l.eq_ignore_ascii_case("LIVE"))
        })
    });
    let duration_secs = if is_live { None } else { parse_duration(&length) };
    let duration_text = if is_live { "LIVE".to_owned() } else { length };
    let mut thumbs = parse_thumbs(&vr["thumbnail"]["thumbnails"]);
    if thumbs.is_empty() {
        thumbs.push(Thumb { url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), width: 480, height: 360 });
    }
    Some(YtVideo {
        id,
        title,
        channel,
        channel_id,
        channel_avatar: None,
        meta: if is_live { "LIVE".to_owned() } else { String::new() },
        duration_text,
        duration_secs,
        is_live,
        percent_watched: None,
        thumbs,
    })
}

fn parse_channel_renderer(cr: &Value) -> Option<YtChannelCard> {
    let id = cr["channelId"].as_str()?.to_owned();
    if id.is_empty() {
        return None;
    }
    let name = read_text(&cr["title"])?;
    let sub_text = read_text(&cr["subscriberCountText"]).unwrap_or_default();
    let video_count = read_text(&cr["videoCountText"]).unwrap_or_default();
    let (handle, subscribers) = if sub_text.starts_with('@') {
        (sub_text, video_count)
    } else {
        (String::new(), [sub_text, video_count].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "))
    };
    let description = read_text(&cr["descriptionSnippet"]).unwrap_or_default();
    let avatar = cr["thumbnail"]["thumbnails"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|t| t["url"].as_str())
        .map(normalize_thumb_url);
    let subscribed = cr["subscriptionButton"]["subscribed"].as_bool();
    Some(YtChannelCard { id, name, handle, subscribers, description, avatar, subscribed })
}

fn parse_playlist_renderer(pr: &Value) -> Option<YtPlaylistCard> {
    let id = pr["playlistId"].as_str()?.to_owned();
    if id.is_empty() {
        return None;
    }
    let title = read_text(&pr["title"])?;
    let channel = read_text(&pr["shortBylineText"]).or_else(|| read_text(&pr["longBylineText"])).unwrap_or_default();
    let channel_id = pr["shortBylineText"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"]
        .as_str()
        .or_else(|| pr["longBylineText"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str())
        .map(str::to_owned);
    let video_count = read_text(&pr["videoCountShortText"])
        .or_else(|| read_text(&pr["videoCountText"]))
        .unwrap_or_default();
    let mut thumbs = parse_thumbs(&pr["thumbnails"][0]["thumbnails"]);
    if thumbs.is_empty() {
        thumbs = parse_thumbs(&pr["thumbnail"]["thumbnails"]);
    }
    Some(YtPlaylistCard { id, title, channel, channel_id, video_count, thumbs })
}

fn parse_lockup_playlist(lv: &Value) -> Option<YtPlaylistCard> {
    let ct = lv["contentType"].as_str()?;
    if !matches!(ct, "LOCKUP_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_MIX") {
        return None;
    }
    let id = lv["contentId"].as_str()?.to_owned();
    let meta_vm = &lv["metadata"]["lockupMetadataViewModel"];
    let title = meta_vm["title"]["content"].as_str()?.trim().to_owned();
    if title.is_empty() {
        return None;
    }
    let channel = meta_vm["metadata"]["contentMetadataViewModel"]["metadataRows"][0]["metadataParts"][0]["text"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let mut thumbs = parse_thumbs(&lv["contentImage"]["collectionThumbnailViewModel"]["primaryThumbnail"]["thumbnailViewModel"]["image"]["sources"]);
    if thumbs.is_empty() {
        thumbs = parse_thumbs(&lv["contentImage"]["thumbnailViewModel"]["image"]["sources"]);
    }
    let overlays = lv["contentImage"]["collectionThumbnailViewModel"]["primaryThumbnail"]["thumbnailViewModel"]["overlays"]
        .as_array()
        .or_else(|| lv["contentImage"]["thumbnailViewModel"]["overlays"].as_array());
    let video_count = overlays
        .into_iter()
        .flatten()
        .find_map(|o| {
            o["thumbnailOverlayBadgeViewModel"]["thumbnailBadges"]
                .as_array()
                .and_then(|b| b.first())
                .and_then(|b| b["thumbnailBadgeViewModel"]["text"].as_str())
        })
        .unwrap_or(if ct == "LOCKUP_CONTENT_TYPE_MIX" { "Mix" } else { "" })
        .to_owned();
    Some(YtPlaylistCard { id, title, channel, channel_id: None, video_count, thumbs })
}

fn parse_video_renderer(vr: &Value) -> Option<YtVideo> {
    let id = vr["videoId"].as_str()?.to_owned();
    if !valid_id(&id) {
        return None;
    }
    let title = read_text(&vr["title"])?;
    let channel_node = if !vr["ownerText"].is_null() {
        &vr["ownerText"]
    } else if !vr["longBylineText"].is_null() {
        &vr["longBylineText"]
    } else {
        &vr["shortBylineText"]
    };
    let channel = read_text(channel_node).unwrap_or_default();
    let channel_id = channel_node["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"]
        .as_str()
        .or_else(|| vr["shortBylineText"]["runs"][0]["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str())
        .or_else(|| vr["channelThumbnailSupportedRenderers"]["channelThumbnailWithLinkRenderer"]["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str())
        .map(str::to_owned);
    let channel_avatar = vr["channelThumbnailSupportedRenderers"]["channelThumbnailWithLinkRenderer"]["thumbnail"]["thumbnails"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|t| t["url"].as_str())
        .map(normalize_thumb_url);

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
    if vr["upcomingEventData"].is_object() && !is_live {
        return None;
    }
    let duration_secs = if is_live { None } else { parse_duration(&length) };
    let duration_text = if is_live { "LIVE".to_owned() } else { length };

    let percent_watched = vr["thumbnailOverlays"].as_array().and_then(|o| {
        o.iter().find_map(|x| {
            x["thumbnailOverlayResumePlaybackRenderer"]["percentDurationWatched"]
                .as_u64()
                .map(|p| (p as f32 / 100.0).clamp(0.0, 1.0))
        })
    });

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
    Some(YtVideo { id, title, channel, channel_id, channel_avatar, meta, duration_text, duration_secs, is_live, percent_watched, thumbs })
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

    let avatar_vm = &meta_vm["image"]["decoratedAvatarViewModel"];
    let channel_avatar = avatar_vm["avatar"]["avatarViewModel"]["image"]["sources"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|t| t["url"].as_str())
        .map(normalize_thumb_url);
    let channel_id = avatar_vm["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"]["browseEndpoint"]["browseId"]
        .as_str()
        .map(str::to_owned);

    let thumb_vm = &lv["contentImage"]["thumbnailViewModel"];
    let mut thumbs = parse_thumbs(&thumb_vm["image"]["sources"]);
    if thumbs.is_empty() {
        thumbs.push(Thumb { url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"), width: 480, height: 360 });
    }

    let mut duration_text = String::new();
    let mut is_live = false;
    let mut percent_watched = None;
    if let Some(overlays) = thumb_vm["overlays"].as_array() {
        for ov in overlays {
            if let Some(p) = ov["thumbnailOverlayProgressBarViewModel"]["startPercent"].as_u64() {
                percent_watched = Some((p as f32 / 100.0).clamp(0.0, 1.0));
            }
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
    Some(YtVideo { id, title, channel, channel_id, channel_avatar, meta, duration_text, duration_secs, is_live, percent_watched, thumbs })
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

fn normalize_thumb_url(url: &str) -> String {
    if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_owned()
    }
}

fn parse_thumbs(v: &Value) -> Vec<Thumb> {
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(Thumb {
                        url: normalize_thumb_url(t["url"].as_str()?),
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

/// A single chapter parsed from a YouTube video's description (e.g. `0:00 Intro`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct YtChapter {
    pub start_secs: u32,
    pub title: String,
}

/// Piece of a description or comment split into plain text and clickable timestamps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextPart<'a> {
    Text(&'a str),
    Timestamp(&'a str, u32),
}

/// Parse a standalone `M:SS`, `MM:SS`, `H:MM:SS`, or `HH:MM:SS` token into total seconds.
fn parse_timestamp_token(s: &str) -> Option<u32> {
    let mut parts = s.split(':');
    let a = parts.next()?;
    let b = parts.next()?;
    let c = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match c {
        None => {
            if !(1..=2).contains(&a.len()) || b.len() != 2 {
                return None;
            }
            let mins: u32 = a.parse().ok()?;
            let secs: u32 = b.parse().ok()?;
            (secs < 60).then_some(mins * 60 + secs)
        }
        Some(sec_str) => {
            if !(1..=2).contains(&a.len()) || b.len() != 2 || sec_str.len() != 2 {
                return None;
            }
            let hours: u32 = a.parse().ok()?;
            let mins: u32 = b.parse().ok()?;
            let secs: u32 = sec_str.parse().ok()?;
            (mins < 60 && secs < 60).then_some(hours * 3600 + mins * 60 + secs)
        }
    }
}

fn is_ts_left_boundary(c: Option<char>) -> bool {
    !matches!(c, Some(ch) if ch.is_alphanumeric() || matches!(ch, ':' | '.' | '_' | '/' | '@'))
}

fn is_ts_right_boundary(c: Option<char>) -> bool {
    !matches!(c, Some(ch) if ch.is_alphanumeric() || matches!(ch, ':' | '.' | '_' | '/' | '%'))
}

fn in_url_word(text: &str, idx: usize) -> bool {
    let word_start = text[..idx]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(p, c)| p + c.len_utf8());
    let prefix = &text[word_start..idx];
    let lower = prefix.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")
}

/// Split `text` into alternating plain text and valid clickable timestamp spans (`M:SS` /
/// `H:MM:SS`) without false positives inside URLs, version numbers, or invalid times.
/// Concatenating all emitted slices reconstructs `text` losslessly.
pub fn split_timestamps(text: &str) -> Vec<TextPart<'_>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut plain_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let prev_char = text[..i].chars().next_back();
            if is_ts_left_boundary(prev_char) && !in_url_word(text, i) {
                let mut end = i;
                while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b':') {
                    end += 1;
                }
                let candidate = &text[i..end];
                let next_char = text[end..].chars().next();
                if candidate.contains(':')
                    && is_ts_right_boundary(next_char)
                    && let Some(secs) = parse_timestamp_token(candidate)
                {
                    if i > plain_start {
                        out.push(TextPart::Text(&text[plain_start..i]));
                    }
                    out.push(TextPart::Timestamp(candidate, secs));
                    plain_start = end;
                    i = end;
                    continue;
                }
                i = end;
                continue;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    if plain_start < text.len() {
        out.push(TextPart::Text(&text[plain_start..]));
    }
    out
}

/// Extract YouTube-style video chapters from a video description.
///
/// Matches lines containing a timestamp (either leading like `0:00 Intro` / `03:45 - Chorus`
/// or trailing like `Intro - 0:00`), requiring at least 2 chapters in strictly increasing
/// order starting at `0:00` so stray timestamps in prose aren't mistaken for chapters.
pub fn parse_chapters(description: &str) -> Vec<YtChapter> {
    fn trim_title(s: &str) -> &str {
        let mut s = s
            .trim()
            .trim_start_matches([')', ']'])
            .trim_end_matches(['(', '['])
            .trim()
            .trim_matches(['-', '–', '—', ':', '|', '•', '·'])
            .trim();
        loop {
            if let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
                s = inner.trim();
            } else if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                s = inner.trim();
            } else {
                break;
            }
        }
        s
    }
    let mut chapters: Vec<YtChapter> = Vec::new();
    for raw_line in description.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let parts = split_timestamps(line);
        let mut ts_indices = parts.iter().enumerate().filter_map(|(idx, p)| match p {
            TextPart::Timestamp(_, secs) => Some((idx, *secs)),
            TextPart::Text(_) => None,
        });
        let Some((ts_idx, secs)) = ts_indices.next() else {
            continue;
        };
        if ts_indices.next().is_some() {
            // Multiple timestamps on one line (e.g. a range `0:00 - 1:30`): keep the first
            // only if it's at the start and text follows after the range.
            if ts_idx > 1 {
                continue;
            }
        }
        let before: String = parts[..ts_idx]
            .iter()
            .filter_map(|p| match p {
                TextPart::Text(t) => Some(*t),
                TextPart::Timestamp(_, _) => None,
            })
            .collect();
        let after: String = parts[ts_idx + 1..]
            .iter()
            .filter_map(|p| match p {
                TextPart::Text(t) => Some(*t),
                TextPart::Timestamp(_, _) => None,
            })
            .collect();
        let before_clean = trim_title(&before);
        let after_clean = trim_title(&after);
        let title = if !after_clean.is_empty() && before_clean.is_empty() {
            after_clean
        } else if !before_clean.is_empty() && after_clean.is_empty() {
            before_clean
        } else if !after_clean.is_empty() {
            after_clean
        } else {
            continue;
        };
        if title.is_empty() {
            continue;
        }
        if chapters.is_empty() {
            if secs != 0 {
                continue;
            }
            chapters.push(YtChapter { start_secs: secs, title: title.to_owned() });
        } else if let Some(last) = chapters.last()
            && secs > last.start_secs
        {
            chapters.push(YtChapter { start_secs: secs, title: title.to_owned() });
        }
    }
    if chapters.len() >= 2 { chapters } else { Vec::new() }
}

/// Return the chapter active at `secs`, if any.
pub fn active_chapter(chapters: &[YtChapter], secs: u32) -> Option<&YtChapter> {
    let idx = chapters.partition_point(|c| c.start_secs <= secs);
    idx.checked_sub(1).and_then(|i| chapters.get(i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_youtube_search_params() {
        assert_eq!(search_params(Filter::All, SortBy::Relevance), None);
        assert_eq!(search_params(Filter::Videos, SortBy::Relevance).as_deref(), Some("EgIQAQ=="));
        assert_eq!(search_params(Filter::Channels, SortBy::Relevance).as_deref(), Some("EgIQAg=="));
        assert_eq!(search_params(Filter::Playlists, SortBy::Relevance).as_deref(), Some("EgIQAw=="));
        assert_eq!(search_params(Filter::Live, SortBy::Relevance).as_deref(), Some("EgJAAQ=="));
        assert_eq!(search_params(Filter::All, SortBy::Date).as_deref(), Some("CAI="));
        assert_eq!(search_params(Filter::All, SortBy::Views).as_deref(), Some("CAM="));
        assert_eq!(search_params(Filter::All, SortBy::Rating).as_deref(), Some("CAE="));
        assert_eq!(search_params(Filter::Videos, SortBy::Date).as_deref(), Some("CAISAhAB"));
    }

    #[test]
    fn parses_youtube_video_live_and_playlist_urls() {
        assert_eq!(parse_video_id("https://www.youtube.com/watch?v=jfKfPfyJRdk"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://www.youtube.com/live/jfKfPfyJRdk?si=abc"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://youtu.be/jfKfPfyJRdk?t=12"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("https://www.youtube.com/shorts/jfKfPfyJRdk"), Some("jfKfPfyJRdk".into()));
        assert_eq!(parse_video_id("lofi girl live"), None);
        assert_eq!(parse_playlist_id("https://www.youtube.com/playlist?list=PL123abc_-XYZ"), Some("PL123abc_-XYZ".into()));
        assert_eq!(parse_playlist_id("https://www.youtube.com/watch?v=jfKfPfyJRdk&list=RDjfKfPfyJRdk"), Some("RDjfKfPfyJRdk".into()));
        assert_eq!(parse_playlist_id("https://youtu.be/jfKfPfyJRdk?list=PL123"), Some("PL123".into()));
        assert!(is_mix_id("RDjfKfPfyJRdk"));
        assert!(is_mix_id("RDMM"));
        assert!(!is_mix_id("PL123abc_-XYZ"));
        assert_eq!(mix_seed_video_id("RDjfKfPfyJRdk"), Some("jfKfPfyJRdk"));
        assert_eq!(mix_seed_video_id("RDAMVMjfKfPfyJRdk"), Some("jfKfPfyJRdk"));
        assert_eq!(mix_seed_video_id("RDMM"), None);
    }

    #[test]
    fn parses_mix_search_cards_and_playlist_panel() {
        let search = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "itemSectionRenderer": {
                                    "contents": [
                                        {
                                            "radioRenderer": {
                                                "playlistId": "RDjfKfPfyJRdk",
                                                "title": { "simpleText": "Mix - Hivi!" },
                                                "shortBylineText": { "runs": [{ "text": "YouTube" }] },
                                                "videoCountShortText": { "simpleText": "50+" },
                                                "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/jfKfPfyJRdk/hqdefault.jpg", "width": 480, "height": 360 }] }
                                            }
                                        },
                                        {
                                            "lockupViewModel": {
                                                "contentId": "RDEM12345",
                                                "contentType": "LOCKUP_CONTENT_TYPE_MIX",
                                                "metadata": { "lockupMetadataViewModel": { "title": { "content": "Mix - Indie ID" } } },
                                                "contentImage": { "thumbnailViewModel": { "image": { "sources": [{ "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg", "width": 480, "height": 360 }] } } }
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
        let res = parse_search_page(&search);
        assert_eq!(res.playlists.len(), 2);
        assert_eq!(res.playlists[0].id, "RDjfKfPfyJRdk");
        assert_eq!(res.playlists[0].title, "Mix - Hivi!");
        assert_eq!(res.playlists[1].id, "RDEM12345");
        assert_eq!(res.playlists[1].video_count, "Mix");

        let next = json!({
            "contents": {
                "twoColumnWatchNextResults": {
                    "playlist": {
                        "playlist": {
                            "title": "Mix - Hivi!",
                            "isInfinite": true,
                            "contents": [
                                {
                                    "playlistPanelVideoRenderer": {
                                        "videoId": "jfKfPfyJRdk",
                                        "title": { "simpleText": "Satu-Satunya" },
                                        "shortBylineText": { "runs": [{ "text": "Hivi!" }] },
                                        "lengthText": { "simpleText": "5:20" },
                                        "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/jfKfPfyJRdk/hqdefault.jpg", "width": 480, "height": 360 }] }
                                    }
                                },
                                {
                                    "playlistPanelVideoWrapperRenderer": {
                                        "primaryRenderer": {
                                            "playlistPanelVideoRenderer": {
                                                "videoId": "dQw4w9WgXcQ",
                                                "title": { "runs": [{ "text": "Siapkah Kau Tuk Jatuh Cinta Lagi" }] },
                                                "shortBylineText": { "runs": [{ "text": "Hivi!" }] },
                                                "lengthText": { "simpleText": "4:40" }
                                            }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });
        let page = parse_playlist_panel("RDjfKfPfyJRdk", &next);
        assert_eq!(page.title, "Mix - Hivi!");
        assert_eq!(page.subtitle, "Mix");
        assert_eq!(page.videos.len(), 2);
        assert_eq!(page.videos[0].duration_secs, Some(320));
        assert_eq!(page.videos[1].title, "Siapkah Kau Tuk Jatuh Cinta Lagi");
        assert!(!page.thumbs.is_empty());
    }

    #[test]
    fn parses_live_and_vod_search_renderers() {
        let sample = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [
                                {
                                    "itemSectionRenderer": {
                                        "contents": [
                                            {
                                                "channelRenderer": {
                                                    "channelId": "UC_lofi_123",
                                                    "title": { "simpleText": "Lofi Girl" },
                                                    "subscriberCountText": { "simpleText": "@LofiGirl" },
                                                    "videoCountText": { "simpleText": "14M subscribers" },
                                                    "thumbnail": { "thumbnails": [{ "url": "//yt3.ggpht.com/a.jpg" }] }
                                                }
                                            },
                                            {
                                                "videoRenderer": {
                                                    "videoId": "jfKfPfyJRdk",
                                                    "title": { "runs": [{ "text": "lofi hip hop radio" }] },
                                                    "ownerText": { "runs": [{ "text": "Lofi Girl", "navigationEndpoint": { "browseEndpoint": { "browseId": "UC_lofi_123" } } }] },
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
                                                    "thumbnailOverlays": [{ "thumbnailOverlayResumePlaybackRenderer": { "percentDurationWatched": 42 } }],
                                                    "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hq720.jpg", "width": 720, "height": 404 }] }
                                                }
                                            }
                                        ]
                                    }
                                },
                                {
                                    "continuationItemRenderer": {
                                        "continuationEndpoint": { "continuationCommand": { "token": "search_page_2" } }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });
        let res = parse_search_page(&sample);
        assert_eq!(res.channels.len(), 1);
        assert_eq!(res.channels[0].avatar.as_deref(), Some("https://yt3.ggpht.com/a.jpg"));
        assert_eq!(res.videos.len(), 2);
        assert!(res.videos[0].is_live);
        assert_eq!(res.videos[0].channel_id.as_deref(), Some("UC_lofi_123"));
        assert_eq!(res.videos[0].duration_secs, None);
        assert!(!res.videos[1].is_live);
        assert_eq!(res.videos[1].duration_secs, Some(3735));
        assert_eq!(res.videos[1].percent_watched, Some(0.42));
        assert_eq!(res.continuation.as_deref(), Some("search_page_2"));
    }

    #[test]
    fn parses_lockup_view_model_avatar_progress_and_chip_reload() {
        let sample = json!({
            "onResponseReceivedActions": [{
                "reloadContinuationItemsCommand": {
                    "continuationItems": [
                        {
                            "richItemRenderer": {
                                "content": {
                                    "lockupViewModel": {
                                        "contentId": "abcDEF12345",
                                        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                                        "metadata": {
                                            "lockupMetadataViewModel": {
                                                "title": { "content": "Modern Rust Architecture" },
                                                "image": {
                                                    "decoratedAvatarViewModel": {
                                                        "avatar": { "avatarViewModel": { "image": { "sources": [{ "url": "https://yt3.ggpht.com/dev.jpg" }] } } },
                                                        "rendererContext": { "commandContext": { "onTap": { "innertubeCommand": { "browseEndpoint": { "browseId": "UC_dev_99" } } } } }
                                                    }
                                                },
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
                                                "overlays": [
                                                    { "thumbnailOverlayProgressBarViewModel": { "startPercent": 65 } },
                                                    { "thumbnailOverlayBadgeViewModel": { "thumbnailBadges": [{ "thumbnailBadgeViewModel": { "text": "18:40", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT" } }] } }
                                                ]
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
            }]
        });
        let feed = parse_feed(&sample);
        assert_eq!(feed.videos.len(), 1);
        assert_eq!(feed.videos[0].channel_id.as_deref(), Some("UC_dev_99"));
        assert_eq!(feed.videos[0].channel_avatar.as_deref(), Some("https://yt3.ggpht.com/dev.jpg"));
        assert_eq!(feed.videos[0].percent_watched, Some(0.65));
        assert_eq!(feed.videos[0].duration_secs, Some(1120));
        assert_eq!(feed.continuation.as_deref(), Some("next_page_tok"));
    }

    #[test]
    fn parses_watch_metadata_related_continuation_and_comments_token() {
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
                            "results": [
                                {
                                    "compactVideoRenderer": {
                                        "videoId": "xyz12345678",
                                        "title": { "simpleText": "Next Recommended Video" },
                                        "shortBylineText": { "runs": [{ "text": "Another Channel" }] },
                                        "lengthText": { "simpleText": "12:05" },
                                        "shortViewCountText": { "simpleText": "14K views" }
                                    }
                                },
                                {
                                    "continuationItemRenderer": {
                                        "continuationEndpoint": { "continuationCommand": { "token": "rel_tok_2" } }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        });
        assert_eq!(find_comments_token(&sample).as_deref(), Some("comments_tok_1"));
        let w = parse_watch("abcDEF12345", &sample);
        assert_eq!(w.title, "Building a Video Engine");
        assert_eq!(w.channel_id.as_deref(), Some("UC123456"));
        assert_eq!(w.subscribed, Some(true));
        assert_eq!(w.related.len(), 1);
        assert_eq!(w.related_continuation.as_deref(), Some("rel_tok_2"));
    }

    #[test]
    fn parses_caption_tracks_manual_before_asr() {
        let resp = json!({
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        { "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en&kind=asr", "name": { "simpleText": "English (auto-generated)" }, "languageCode": "en", "kind": "asr" },
                        { "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=id", "name": { "simpleText": "Indonesian" }, "languageCode": "id" },
                        { "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=en", "name": { "simpleText": "English" }, "languageCode": "en" }
                    ]
                }
            }
        });
        let tracks = parse_caption_tracks(&resp);
        assert_eq!(tracks.len(), 3);
        assert!(!tracks[0].is_auto && tracks[0].code == "en");
        assert!(!tracks[1].is_auto && tracks[1].code == "id");
        assert!(tracks[2].is_auto && tracks[2].key() == "en:asr");
    }

    #[test]
    fn parses_json3_and_xml_captions_and_looks_up_active_cue() {
        let j = r#"{"events":[
            {"tStartMs":1000,"dDurationMs":3000,"segs":[{"utf8":"Hello "},{"utf8":"world"}]},
            {"tStartMs":2500,"dDurationMs":2000,"segs":[{"utf8":"Second line\n"}]},
            {"tStartMs":5000,"dDurationMs":1000,"segs":[{"utf8":"   \n  "}]}
        ]}"#;
        let cues = parse_caption_json3(j);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].end_ms, 2500);
        assert_eq!(active_cue(&cues, 500), None);
        assert_eq!(active_cue(&cues, 1500), Some("Hello world"));
        assert_eq!(active_cue(&cues, 2600), Some("Second line"));
        assert_eq!(active_cue(&cues, 4600), None);

        let xml = r#"<transcript><text start="1.2" dur="2.0">Rock &amp; Roll &#39;99</text><text start="2.2" dur="1.5">Next</text></transcript>"#;
        let xc = parse_caption_xml(xml);
        assert_eq!(xc.len(), 2);
        assert_eq!(xc[0].start_ms, 1200);
        assert_eq!(xc[0].end_ms, 2200);
        assert_eq!(xc[0].text, "Rock & Roll '99");
        assert_eq!(xc[1].text, "Next");
    }

    #[test]
    fn parses_live_chat_messages_and_continuation() {
        let sample = json!({
            "continuationContents": {
                "liveChatContinuation": {
                    "actions": [
                        {
                            "addChatItemAction": {
                                "item": {
                                    "liveChatTextMessageRenderer": {
                                        "id": "m1",
                                        "authorName": { "simpleText": "Streamer" },
                                        "authorBadges": [{ "liveChatAuthorBadgeRenderer": { "icon": { "iconType": "OWNER" } } }],
                                        "message": { "runs": [
                                            { "text": "Welcome " },
                                            { "emoji": { "emojiId": "🔥", "shortcuts": [":fire:"] } },
                                            { "emoji": { "isCustomEmoji": true, "shortcuts": [":wave:"] } }
                                        ] },
                                        "authorPhoto": { "thumbnails": [{ "url": "//yt3.ggpht.com/own.jpg" }] }
                                    }
                                }
                            }
                        }
                    ],
                    "continuations": [
                        { "timedContinuationData": { "continuation": "chat_tok_2", "timeoutMs": 3500 } }
                    ]
                }
            }
        });
        let chat = parse_live_chat(&sample);
        assert_eq!(chat.messages.len(), 1);
        assert!(chat.messages[0].is_owner);
        assert_eq!(chat.messages[0].text, "Welcome 🔥 :wave:");
        assert_eq!(chat.messages[0].avatar.as_deref(), Some("https://yt3.ggpht.com/own.jpg"));
        assert_eq!(chat.continuation.as_deref(), Some("chat_tok_2"));
        assert_eq!(chat.timeout_ms, 3500);
    }

    #[test]
    fn splits_timestamps_cleanly_without_url_or_ratio_false_positives() {
        let sample = "Jump to\u{00A0}03:45\u{3000}or (1:12:30)! Visit https://example.com:8080/12:34 or v1.2:30, ignore 12:99 and 0:5.";
        let parts = split_timestamps(sample);
        let reconstructed: String = parts
            .iter()
            .map(|p| match p {
                TextPart::Text(t) | TextPart::Timestamp(t, _) => *t,
            })
            .collect();
        assert_eq!(reconstructed, sample);
        let found: Vec<(&str, u32)> = parts
            .iter()
            .filter_map(|p| match p {
                TextPart::Timestamp(t, s) => Some((*t, *s)),
                TextPart::Text(_) => None,
            })
            .collect();
        assert_eq!(found, vec![("03:45", 225), ("1:12:30", 4350)]);
    }

    #[test]
    fn parses_chapters_from_description_and_finds_active() {
        let desc = "Check out this session!\n\
                    0:00 Intro (Live)\n\
                    01:30 - First Song\n\
                    12:05 (Acoustic Solo)\n\
                    1:02:10 Encore\n\
                    Thanks for watching!";
        let chs = parse_chapters(desc);
        assert_eq!(chs.len(), 4);
        assert_eq!(chs[0], YtChapter { start_secs: 0, title: "Intro (Live)".into() });
        assert_eq!(chs[1], YtChapter { start_secs: 90, title: "First Song".into() });
        assert_eq!(chs[2], YtChapter { start_secs: 725, title: "Acoustic Solo".into() });
        assert_eq!(chs[3], YtChapter { start_secs: 3730, title: "Encore".into() });

        assert_eq!(active_chapter(&chs, 0).map(|c| c.title.as_str()), Some("Intro (Live)"));
        assert_eq!(active_chapter(&chs, 89).map(|c| c.title.as_str()), Some("Intro (Live)"));
        assert_eq!(active_chapter(&chs, 90).map(|c| c.title.as_str()), Some("First Song"));
        assert_eq!(active_chapter(&chs, 4000).map(|c| c.title.as_str()), Some("Encore"));

        // Trailing and bracketed timestamps (`[0:00] Title`, `Title (4:15)`) also work.
        let trailing = "[0:00] Opening\nMain Talk (4:15)";
        let tchs = parse_chapters(trailing);
        assert_eq!(tchs.len(), 2);
        assert_eq!(tchs[0].title, "Opening");
        assert_eq!(tchs[1].title, "Main Talk");

        // Stray non-zero timestamps without 0:00 start are ignored.
        assert!(parse_chapters("Skip to 2:15 for the demo\nBest part at 5:40").is_empty());
        // Single chapter is ignored.
        assert!(parse_chapters("0:00 Only one").is_empty());
    }
}
