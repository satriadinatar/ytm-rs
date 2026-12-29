//! Full YouTube experience inside `Page::YouTube`: Home feed with category chips,
//! Subscriptions, History, Watch Later, Liked Videos, Search (with filters, sort, channels,
//! playlists, recent queries, and paging), Channel pages, Playlist pages, and a two-column
//! Watch page (16:9 video player up to 1080p 60fps, Theater mode, Autoplay, smooth seek
//! scrubbing, keyboard shortcuts, description, subscribe/like, full inline comments, and
//! paginated Up Next recommended videos), with 1-click Mini PiP automatically capped at
//! 720p30. Designed to stay lightweight via viewport culling, sized thumbnails, and lazy
//! loading.

use std::sync::Arc;

use egui::{Align2, Color32, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};

use crate::backend::{Backend, Req};
use crate::model::Thumb;
use crate::theme::{self, icon};
use crate::youtube::{
    FeedKind, Filter, SortBy, TextPart, YtChannelCard, YtChannelPage, YtChapter, YtChip, YtFeed,
    YtPlaylistCard, YtPlaylistPage, YtSearchResult, YtVideo, YtWatch, active_chapter,
    parse_chapters, parse_playlist_id, parse_video_id, split_timestamps,
};

use super::pages::page_title;
use super::widgets::{self, icon_at, named, paint_cover, paint_cover_wide, paint_yt_thumb, text_at};
use super::{Action, App, fmt_time};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Home,
    Subscriptions,
    History,
    WatchLater,
    Liked,
    Search,
}

impl Tab {
    fn feed_kind(self) -> Option<FeedKind> {
        match self {
            Self::Home => Some(FeedKind::Home),
            Self::Subscriptions => Some(FeedKind::Subscriptions),
            Self::History => Some(FeedKind::History),
            Self::WatchLater => Some(FeedKind::WatchLater),
            Self::Liked => Some(FeedKind::Liked),
            Self::Search => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BrowseView {
    Tabs,
    Channel(String),
    Playlist(String),
}

#[derive(Default)]
struct FeedSlot {
    videos: Arc<Vec<YtVideo>>,
    chips: Arc<Vec<YtChip>>,
    continuation: Option<String>,
    selected_chip: Option<String>,
    loading: bool,
    loading_more: bool,
    loaded: bool,
    error: bool,
}

#[derive(Default)]
struct ChannelSlot {
    id: String,
    params: Option<String>,
    page: Option<Arc<YtChannelPage>>,
    loading: bool,
    loading_more: bool,
    error: bool,
}

#[derive(Default)]
struct PlaylistSlot {
    id: String,
    page: Option<Arc<YtPlaylistPage>>,
    loading: bool,
    loading_more: bool,
    error: bool,
}

pub(super) struct State {
    pub tab: Tab,
    view: BrowseView,
    pub query: String,
    pub filter: Filter,
    pub sort: SortBy,
    pub search_results: Arc<Vec<YtVideo>>,
    search_channels: Arc<Vec<YtChannelCard>>,
    search_playlists: Arc<Vec<YtPlaylistCard>>,
    search_continuation: Option<String>,
    pub search_loading: bool,
    search_loading_more: bool,
    pub search_error: bool,
    pub searched: Option<(String, Filter, SortBy)>,
    recent_searches: Vec<String>,
    pub opening: bool,
    home: FeedSlot,
    subs: FeedSlot,
    history: FeedSlot,
    watch_later: FeedSlot,
    liked: FeedSlot,
    channel: ChannelSlot,
    playlist: PlaylistSlot,
    /// Video currently open in the YouTube Watch page (`None`: browsing feeds/search).
    pub watching: Option<String>,
    pub watch_info: Option<Arc<YtWatch>>,
    /// Chapters parsed once from `watch_info.description` when metadata arrives.
    chapters: Arc<Vec<YtChapter>>,
    pub watch_loading: bool,
    related_loading_more: bool,
    pub desc_expanded: bool,
    pub theater: bool,
    pub autoplay: bool,
    /// Active drag fraction on the Watch seek bar (`None`: follow live playback position).
    scrub_frac: Option<f32>,
    /// Active drag fraction on the Floating Miniplayer seek bar.
    mini_scrub_frac: Option<f32>,
    /// Transient center OSD feedback on the Watch player (`(label, shown_at_time)`).
    osd: Option<(String, f64)>,
    /// Recently watched YouTube IDs so Autoplay avoids looping back to the previous video.
    recent_watched: Vec<String>,
    /// Currently playing standalone YouTube video (pushed to `watch_history` on advance).
    current_video: Option<YtVideo>,
    /// Stack of previously played YouTube videos so Prev / `Shift+Alt+B` steps backward.
    watch_history: Vec<YtVideo>,
    /// Pending playlist playback queue when user clicks Play All on a YouTube playlist or Mix.
    playlist_queue: Vec<YtVideo>,
    playlist_queue_collapsed: bool,
    /// Expandable Up Next drawer above the in-window bottom-right floating miniplayer.
    miniplayer_queue_open: bool,
    /// Timestamp (egui time) when link-copied badge should clear.
    copied_until: f64,
    /// Subtitles / CC state for the active YouTube video.
    captions_for: Option<String>,
    captions_loading: bool,
    caption_tracks: Vec<crate::youtube::YtCaptionTrack>,
    /// Selected track key (`None`: Off).
    caption_key: Option<String>,
    /// Remembers whether the user wants CC on across videos and preferred language code.
    cc_on: bool,
    preferred_lang: Option<String>,
    caption_cues: Vec<crate::youtube::YtCue>,
    caption_cues_loading: bool,
    /// Live chat state for active YouTube live streams.
    chat_for: Option<String>,
    chat_messages: Arc<Vec<crate::youtube::YtChatMessage>>,
    chat_continuation: Option<String>,
    chat_in_flight: bool,
    chat_next_poll: f64,
    chat_collapsed: bool,
    /// Video ID for which the user explicitly closed (`×`) the in-window floating miniplayer.
    pub(super) miniplayer_dismissed: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tab: Tab::Home,
            view: BrowseView::Tabs,
            query: String::new(),
            filter: Filter::All,
            sort: SortBy::Relevance,
            search_results: Arc::default(),
            search_channels: Arc::default(),
            search_playlists: Arc::default(),
            search_continuation: None,
            search_loading: false,
            search_loading_more: false,
            search_error: false,
            searched: None,
            recent_searches: Vec::new(),
            opening: false,
            home: FeedSlot::default(),
            subs: FeedSlot::default(),
            history: FeedSlot::default(),
            watch_later: FeedSlot::default(),
            liked: FeedSlot::default(),
            channel: ChannelSlot::default(),
            playlist: PlaylistSlot::default(),
            watching: None,
            watch_info: None,
            chapters: Arc::default(),
            watch_loading: false,
            related_loading_more: false,
            desc_expanded: false,
            theater: false,
            autoplay: true,
            scrub_frac: None,
            mini_scrub_frac: None,
            osd: None,
            recent_watched: Vec::new(),
            current_video: None,
            watch_history: Vec::new(),
            playlist_queue: Vec::new(),
            playlist_queue_collapsed: false,
            miniplayer_queue_open: false,
            copied_until: 0.0,
            captions_for: None,
            captions_loading: false,
            caption_tracks: Vec::new(),
            caption_key: None,
            cc_on: false,
            preferred_lang: None,
            caption_cues: Vec::new(),
            caption_cues_loading: false,
            chat_for: None,
            chat_messages: Arc::default(),
            chat_continuation: None,
            chat_in_flight: false,
            chat_next_poll: 0.0,
            chat_collapsed: false,
            miniplayer_dismissed: None,
        }
    }
}

impl State {
    fn slot(&self, kind: FeedKind) -> &FeedSlot {
        match kind {
            FeedKind::Home => &self.home,
            FeedKind::Subscriptions => &self.subs,
            FeedKind::History => &self.history,
            FeedKind::WatchLater => &self.watch_later,
            FeedKind::Liked => &self.liked,
        }
    }

    fn slot_mut(&mut self, kind: FeedKind) -> &mut FeedSlot {
        match kind {
            FeedKind::Home => &mut self.home,
            FeedKind::Subscriptions => &mut self.subs,
            FeedKind::History => &mut self.history,
            FeedKind::WatchLater => &mut self.watch_later,
            FeedKind::Liked => &mut self.liked,
        }
    }

    pub(super) fn open_watch(&mut self, video_id: &str, backend: &Backend) {
        self.watching = Some(video_id.to_owned());
        self.prepare_watch_metadata(video_id, backend);
    }

    /// Fetch watch metadata, chapters, related list, live chat, and captions for `video_id`
    /// without altering `self.watching` (used when advancing inside the floating miniplayer).
    pub(super) fn prepare_watch_metadata(&mut self, video_id: &str, backend: &Backend) {
        self.miniplayer_dismissed = None;
        self.scrub_frac = None;
        self.mini_scrub_frac = None;
        if !self.recent_watched.iter().any(|id| id == video_id) {
            self.recent_watched.push(video_id.to_owned());
            if self.recent_watched.len() > 24 {
                self.recent_watched.remove(0);
            }
        }
        if self.watch_info.as_ref().is_none_or(|w| w.video_id != video_id) {
            self.watch_info = None;
            self.chapters = Arc::default();
            self.watch_loading = true;
            self.related_loading_more = false;
            self.desc_expanded = false;
            self.chat_for = None;
            Arc::make_mut(&mut self.chat_messages).clear();
            self.chat_continuation = None;
            self.chat_in_flight = false;
            self.chat_next_poll = 0.0;
            backend.request(Req::YouTubeWatch { video_id: video_id.to_owned() });
        }
        if self.captions_for.as_deref() != Some(video_id) {
            self.captions_for = Some(video_id.to_owned());
            self.captions_loading = true;
            self.caption_tracks.clear();
            self.caption_key = None;
            self.caption_cues.clear();
            self.caption_cues_loading = false;
            backend.request(Req::YouTubeCaptions { video_id: video_id.to_owned() });
        }
    }

    pub(super) fn on_captions(&mut self, video_id: String, tracks: Vec<crate::youtube::YtCaptionTrack>, backend: &Backend) {
        if self.captions_for.as_deref() != Some(video_id.as_str()) {
            return;
        }
        self.captions_loading = false;
        self.caption_tracks = tracks;
        if self.cc_on && let Some(track) = self.pick_default_caption() {
            let key = track.key();
            let url = track.base_url.clone();
            self.caption_key = Some(key.clone());
            self.caption_cues.clear();
            self.caption_cues_loading = true;
            backend.request(Req::YouTubeCaptionCues { video_id, key, url });
        }
    }

    pub(super) fn on_caption_cues(&mut self, video_id: String, key: String, cues: Vec<crate::youtube::YtCue>, failed: bool) {
        if self.captions_for.as_deref() != Some(video_id.as_str()) || self.caption_key.as_deref() != Some(key.as_str()) {
            return;
        }
        self.caption_cues_loading = false;
        if !failed {
            self.caption_cues = cues;
        }
    }

    fn pick_default_caption(&self) -> Option<&crate::youtube::YtCaptionTrack> {
        if let Some(pref) = self.preferred_lang.as_deref()
            && let Some(t) = self.caption_tracks.iter().find(|t| t.code == pref)
        {
            return Some(t);
        }
        self.caption_tracks
            .iter()
            .find(|t| !t.is_auto && (t.code.starts_with("id") || t.code.starts_with("en")))
            .or_else(|| self.caption_tracks.first())
    }

    fn select_caption(&mut self, video_id: &str, key: Option<String>, backend: &Backend) {
        match key {
            None => {
                self.cc_on = false;
                self.caption_key = None;
                self.caption_cues.clear();
                self.caption_cues_loading = false;
            }
            Some(k) => {
                if let Some(t) = self.caption_tracks.iter().find(|t| t.key() == k) {
                    let url = t.base_url.clone();
                    self.preferred_lang = Some(t.code.clone());
                    self.cc_on = true;
                    self.caption_key = Some(k.clone());
                    self.caption_cues.clear();
                    self.caption_cues_loading = true;
                    backend.request(Req::YouTubeCaptionCues { video_id: video_id.to_owned(), key: k, url });
                }
            }
        }
    }

    pub(super) fn toggle_captions(&mut self, video_id: &str, backend: &Backend) {
        if self.caption_key.is_some() {
            self.select_caption(video_id, None, backend);
        } else if let Some(key) = self.pick_default_caption().map(|t| t.key()) {
            self.select_caption(video_id, Some(key), backend);
        }
    }

    pub(super) fn captions_active(&self) -> bool {
        self.caption_key.is_some()
    }

    pub(super) fn active_subtitle(&self, video_id: &str, pos_ms: u64) -> Option<&str> {
        if self.captions_for.as_deref() != Some(video_id) || self.caption_key.is_none() {
            return None;
        }
        crate::youtube::active_cue(&self.caption_cues, pos_ms)
    }

    pub(super) fn open_channel(&mut self, channel_id: &str, backend: &Backend) {
        if channel_id.is_empty() {
            return;
        }
        self.watching = None;
        self.view = BrowseView::Channel(channel_id.to_owned());
        self.channel = ChannelSlot { id: channel_id.to_owned(), loading: true, ..Default::default() };
        backend.request(Req::YouTubeChannel {
            channel_id: channel_id.to_owned(),
            params: None,
            continuation: None,
            append: false,
        });
    }

    pub(super) fn open_playlist(&mut self, playlist_id: &str, backend: &Backend) {
        if playlist_id.is_empty() {
            return;
        }
        self.watching = None;
        self.view = BrowseView::Playlist(playlist_id.to_owned());
        self.playlist = PlaylistSlot { id: playlist_id.to_owned(), loading: true, ..Default::default() };
        backend.request(Req::YouTubePlaylist {
            playlist_id: playlist_id.to_owned(),
            continuation: None,
            append: false,
        });
    }

    pub(super) fn refresh_active(&mut self, backend: &Backend, logged_in: bool) {
        if let Some(vid) = self.watching.clone() {
            self.watch_loading = true;
            backend.request(Req::YouTubeWatch { video_id: vid });
            return;
        }
        match &self.view {
            BrowseView::Channel(cid) => {
                let cid = cid.clone();
                let params = self.channel.params.clone();
                self.channel.loading = true;
                self.channel.error = false;
                backend.request(Req::YouTubeChannel { channel_id: cid, params, continuation: None, append: false });
            }
            BrowseView::Playlist(pid) => {
                let pid = pid.clone();
                self.playlist.loading = true;
                self.playlist.error = false;
                backend.request(Req::YouTubePlaylist { playlist_id: pid, continuation: None, append: false });
            }
            BrowseView::Tabs => {
                if let Some(kind) = self.tab.feed_kind() {
                    if kind == FeedKind::Home || logged_in {
                        let slot = self.slot_mut(kind);
                        slot.loading = true;
                        slot.error = false;
                        slot.selected_chip = None;
                        backend.request(Req::YouTubeFeed { kind, continuation: None, append: false });
                    }
                } else if let Some((q, f, s)) = self.searched.clone() {
                    self.search_loading = true;
                    self.search_error = false;
                    backend.request(Req::YouTubeSearch { query: q, filter: f, sort: s, continuation: None, append: false });
                }
            }
        }
    }

    /// Track the active YouTube video for Prev history and keep `playlist_queue` only while
    /// navigating within that playlist/Mix.
    pub(super) fn record_playing(&mut self, video: &YtVideo, push_history: bool) {
        if push_history
            && let Some(prev) = self.current_video.take()
            && prev.id != video.id
            && self.watch_history.last().is_none_or(|last| last.id != prev.id)
        {
            self.watch_history.push(prev);
            if self.watch_history.len() > 50 {
                self.watch_history.remove(0);
            }
        }
        if !self.playlist_queue.is_empty() && !self.playlist_queue.iter().any(|v| v.id == video.id) {
            self.playlist_queue.clear();
        }
        self.current_video = Some(video.clone());
        self.miniplayer_dismissed = None;
    }

    /// Currently playing YouTube video metadata, when it matches `current_id`.
    pub(super) fn current_video(&self, current_id: Option<&str>) -> Option<&YtVideo> {
        self.current_video.as_ref().filter(|v| current_id.is_none_or(|cid| v.id == cid))
    }

    /// Ordered upcoming videos for the active YouTube video (active playlist/Mix queue
    /// first, otherwise Watch page recommendations).
    pub(super) fn up_next_videos(&self, current_id: Option<&str>) -> Vec<YtVideo> {
        if let Some(pos) = current_id.and_then(|cid| self.playlist_queue.iter().position(|v| v.id == cid)) {
            let rest: Vec<YtVideo> = self.playlist_queue[pos + 1..].to_vec();
            if !rest.is_empty() {
                return rest;
            }
        }
        self.watch_info
            .as_ref()
            .map(|w| w.related.iter().filter(|v| Some(v.id.as_str()) != current_id).cloned().collect())
            .unwrap_or_default()
    }

    /// Pick the next video to play (works for both Autoplay and manual Next / `Shift+Alt+N`).
    pub(super) fn next_video(&self, current_id: Option<&str>) -> Option<YtVideo> {
        if let Some(pos) = current_id.and_then(|cid| self.playlist_queue.iter().position(|v| v.id == cid))
            && let Some(next) = self.playlist_queue.get(pos + 1)
        {
            return Some(next.clone());
        }
        let related = &self.watch_info.as_ref()?.related;
        related
            .iter()
            .find(|v| !v.is_live && Some(v.id.as_str()) != current_id && !self.recent_watched.iter().any(|r| r == &v.id))
            .or_else(|| related.iter().find(|v| !v.is_live && Some(v.id.as_str()) != current_id))
            .or_else(|| related.iter().find(|v| Some(v.id.as_str()) != current_id))
            .cloned()
    }

    pub(super) fn next_autoplay_video(&mut self, current_id: Option<&str>) -> Option<YtVideo> {
        if !self.autoplay {
            return None;
        }
        self.next_video(current_id)
    }

    pub(super) fn take_prev_video(&mut self) -> Option<YtVideo> {
        self.watch_history.pop()
    }

    pub(super) fn on_subscribed(&mut self, channel_id: &str, state: Option<bool>) {
        if let Some(w) = self.watch_info.as_mut().filter(|w| w.channel_id.as_deref() == Some(channel_id)) {
            Arc::make_mut(w).subscribed = state;
        }
        if let Some(ch) = self.channel.page.as_mut().filter(|c| c.id == channel_id) {
            Arc::make_mut(ch).subscribed = state;
        }
    }

    pub(super) fn on_search(&mut self, query: String, filter: Filter, sort: SortBy, append: bool, result: YtSearchResult, failed: bool) {
        if !self.searched.as_ref().is_some_and(|(q, f, s)| *q == query && *f == filter && *s == sort) {
            return;
        }
        self.search_loading = false;
        self.search_loading_more = false;
        self.search_error = failed;
        if failed {
            return;
        }
        if append {
            let videos = Arc::make_mut(&mut self.search_results);
            for v in result.videos {
                if !videos.iter().any(|e| e.id == v.id) {
                    videos.push(v);
                }
            }
            let channels = Arc::make_mut(&mut self.search_channels);
            for c in result.channels {
                if !channels.iter().any(|e| e.id == c.id) {
                    channels.push(c);
                }
            }
            let playlists = Arc::make_mut(&mut self.search_playlists);
            for p in result.playlists {
                if !playlists.iter().any(|e| e.id == p.id) {
                    playlists.push(p);
                }
            }
        } else {
            self.search_results = Arc::new(result.videos);
            self.search_channels = Arc::new(result.channels);
            self.search_playlists = Arc::new(result.playlists);
        }
        self.search_continuation = result.continuation;
    }

    pub(super) fn on_feed(&mut self, kind: FeedKind, continuation: Option<String>, append: bool, feed: YtFeed, failed: bool) {
        let slot = self.slot_mut(kind);
        slot.loading = false;
        slot.loading_more = false;
        if failed {
            slot.error = true;
            return;
        }
        slot.loaded = true;
        slot.error = false;
        if append {
            let videos = Arc::make_mut(&mut slot.videos);
            for v in feed.videos {
                if !videos.iter().any(|e| e.id == v.id) {
                    videos.push(v);
                }
            }
        } else {
            slot.videos = Arc::new(feed.videos);
            if !feed.chips.is_empty() {
                slot.chips = Arc::new(feed.chips);
            }
            slot.selected_chip = continuation;
        }
        slot.continuation = feed.continuation;
    }

    pub(super) fn on_watch(&mut self, video_id: String, watch: Option<YtWatch>) {
        let matches_active = self.watching.as_deref() == Some(video_id.as_str())
            || self.current_video.as_ref().is_some_and(|v| v.id == video_id);
        if matches_active {
            self.watch_loading = false;
            if let Some(w) = watch {
                if self.chat_for.as_deref() != Some(video_id.as_str()) {
                    self.chat_for = Some(video_id);
                    Arc::make_mut(&mut self.chat_messages).clear();
                    self.chat_continuation.clone_from(&w.live_chat_continuation);
                    self.chat_in_flight = false;
                    self.chat_next_poll = 0.0;
                }
                self.chapters = Arc::new(parse_chapters(&w.description));
                self.watch_info = Some(Arc::new(w));
            }
        }
    }

    pub(super) fn on_live_chat(&mut self, video_id: String, chat: Option<crate::youtube::YtLiveChat>) {
        if self.chat_for.as_deref() != Some(video_id.as_str()) {
            return;
        }
        self.chat_in_flight = false;
        let Some(chat) = chat else {
            self.chat_next_poll = 0.0;
            return;
        };
        let msgs = Arc::make_mut(&mut self.chat_messages);
        for m in chat.messages {
            let dup = !m.id.is_empty() && msgs.iter().any(|e| e.id == m.id);
            if !dup {
                msgs.push(m);
            }
        }
        // Cap live chat buffer so long streams stay lightweight.
        if msgs.len() > 150 {
            let drop_n = msgs.len() - 150;
            msgs.drain(..drop_n);
        }
        self.chat_continuation = chat.continuation;
        self.chat_next_poll = -(chat.timeout_ms as f64 / 1000.0);
    }

    pub(super) fn on_related_more(&mut self, video_id: String, videos: Vec<YtVideo>, continuation: Option<String>, failed: bool) {
        if self.watching.as_deref() != Some(video_id.as_str()) {
            return;
        }
        self.related_loading_more = false;
        if failed {
            return;
        }
        if let Some(w) = &mut self.watch_info {
            let w = Arc::make_mut(w);
            for v in videos {
                if v.id != video_id && !w.related.iter().any(|e| e.id == v.id) {
                    w.related.push(v);
                }
            }
            w.related_continuation = continuation;
        }
    }

    pub(super) fn on_channel(&mut self, channel_id: String, params: Option<String>, append: bool, page: Option<YtChannelPage>, failed: bool) {
        if self.channel.id != channel_id || self.channel.params != params {
            return;
        }
        self.channel.loading = false;
        self.channel.loading_more = false;
        if failed {
            self.channel.error = true;
            return;
        }
        self.channel.error = false;
        let Some(new_page) = page else { return };
        if append && let Some(cur) = &mut self.channel.page {
            let cur = Arc::make_mut(cur);
            for v in new_page.videos {
                if !cur.videos.iter().any(|e| e.id == v.id) {
                    cur.videos.push(v);
                }
            }
            for p in new_page.playlists {
                if !cur.playlists.iter().any(|e| e.id == p.id) {
                    cur.playlists.push(p);
                }
            }
            cur.continuation = new_page.continuation;
        } else {
            self.channel.page = Some(Arc::new(new_page));
        }
    }

    pub(super) fn on_playlist(&mut self, playlist_id: String, append: bool, page: Option<YtPlaylistPage>, failed: bool) {
        if self.playlist.id != playlist_id {
            return;
        }
        self.playlist.loading = false;
        self.playlist.loading_more = false;
        if failed {
            self.playlist.error = true;
            return;
        }
        self.playlist.error = false;
        let Some(new_page) = page else { return };
        if append && let Some(cur) = &mut self.playlist.page {
            let cur = Arc::make_mut(cur);
            for v in new_page.videos {
                if !cur.videos.iter().any(|e| e.id == v.id) {
                    cur.videos.push(v);
                }
            }
            cur.continuation = new_page.continuation;
        } else {
            self.playlist.page = Some(Arc::new(new_page));
        }
    }
}

const PRESETS: &[(&str, &str, Filter)] = &[
    ("Live News", "live news", Filter::Live),
    ("Lofi Live", "lofi hip hop radio live", Filter::Live),
    ("Tech & Coding", "programming tech talk", Filter::Videos),
    ("Gaming Live", "gaming live stream", Filter::Live),
    ("Podcasts", "podcast full episode", Filter::Videos),
    ("Music Live", "live concert performance", Filter::Live),
];

const SPEEDS: &[f32] = &[0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

fn request_feed(app: &mut App, kind: FeedKind, continuation: Option<String>, append: bool) {
    let slot = app.yt.slot_mut(kind);
    if append {
        if slot.loading_more {
            return;
        }
        slot.loading_more = true;
    } else {
        slot.loading = true;
        slot.error = false;
        slot.selected_chip = continuation.clone();
    }
    app.backend.request(Req::YouTubeFeed { kind, continuation, append });
}

fn run_search(app: &mut App, query: String, filter: Filter, sort: SortBy, continuation: Option<String>, append: bool) {
    let q = query.trim().to_owned();
    if q.is_empty() {
        return;
    }
    app.yt.tab = Tab::Search;
    app.yt.view = BrowseView::Tabs;
    app.yt.watching = None;
    app.yt.query.clone_from(&q);
    app.yt.filter = filter;
    app.yt.sort = sort;
    if append {
        if app.yt.search_loading_more {
            return;
        }
        app.yt.search_loading_more = true;
    } else {
        app.yt.search_loading = true;
        app.yt.search_error = false;
        app.yt.search_continuation = None;
        app.yt.searched = Some((q.clone(), filter, sort));
        app.yt.recent_searches.retain(|s| !s.eq_ignore_ascii_case(&q));
        app.yt.recent_searches.insert(0, q.clone());
        app.yt.recent_searches.truncate(8);
    }
    app.backend.request(Req::YouTubeSearch { query: q, filter, sort, continuation, append });
}

fn submit_input(app: &mut App, pip: bool) {
    let raw = app.yt.query.trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let playlist_id = parse_playlist_id(&raw);
    let video_id = parse_video_id(&raw);
    // Open a Mix URL (`watch?v=...&list=RD...`) or standalone `/playlist?list=...` as a playlist/Mix page
    // unless the user explicitly asked for Mini PiP on the video.
    if !pip
        && let Some(pid) = playlist_id.clone()
        && (video_id.is_none() || crate::youtube::is_mix_id(&pid))
    {
        app.yt.open_playlist(&pid, &app.backend);
    } else if let Some(id) = video_id {
        app.yt.opening = true;
        app.backend.request(Req::YouTubeOpen { video_id: id, pip });
    } else if let Some(pid) = playlist_id {
        app.yt.open_playlist(&pid, &app.backend);
    } else {
        run_search(app, raw, app.yt.filter, app.yt.sort, None, false);
    }
}

pub fn page(app: &mut App, ui: &mut Ui, now: f64) {
    // If watching a YouTube video that's currently active, show the full Watch page.
    let watching_active = app.yt.watching.as_deref().is_some_and(|w| app.current_id() == Some(w));
    if watching_active {
        watch_page(app, ui, now);
        return;
    }
    if app.yt.watching.is_some() {
        app.yt.watching = None;
    }
    match app.yt.view.clone() {
        BrowseView::Tabs => browse_page(app, ui),
        BrowseView::Channel(cid) => channel_page(app, ui, &cid),
        BrowseView::Playlist(pid) => playlist_page(app, ui, &pid),
    }
}

// ------------------------------------------------------------------ Browse Page

fn browse_page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();

    // Auto-load the active feed once on first visit.
    let auto_kind = match app.yt.tab {
        Tab::Home => Some(FeedKind::Home),
        Tab::Subscriptions | Tab::History | Tab::WatchLater | Tab::Liked if app.logged_in => app.yt.tab.feed_kind(),
        _ => None,
    };
    if let Some(kind) = auto_kind {
        let slot = app.yt.slot(kind);
        if !slot.loaded && !slot.loading && !slot.error {
            request_feed(app, kind, None, false);
        }
    }

    // Header: YouTube title + refresh + quality selector (up to 1080p60 in full window, 720p30 cap in PiP).
    ui.horizontal(|ui| {
        page_title(ui, crate::tr!("nav-youtube"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(kind) = auto_kind {
                if widgets::icon_button(ui, icon::HISTORY, 16.0, crate::tr!("nav-refresh"), false).clicked() {
                    request_feed(app, kind, None, false);
                }
                ui.add_space(6.0);
            }
            for &h in [1080u32, 720, 480, 360].iter() {
                let active = app.video_quality == h;
                if chip_btn(ui, &format!("{h}p"), active, None).on_hover_text(crate::tr!("yt-pip-cap-hint")).clicked() {
                    super::nowplaying::set_video_quality(app, h);
                }
            }
        });
    });

    // Sub-tabs: Home | Subscriptions | History | Watch Later | Liked | Search.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (tab, label) in [
            (Tab::Home, crate::tr!("settings-home")),
            (Tab::Subscriptions, crate::tr!("yt-tab-subscriptions")),
            (Tab::History, crate::tr!("yt-tab-history")),
            (Tab::WatchLater, crate::tr!("yt-tab-watch-later")),
            (Tab::Liked, crate::tr!("yt-tab-liked")),
            (Tab::Search, crate::tr!("settings-search")),
        ] {
            if chip_btn(ui, label, app.yt.tab == tab, None).clicked() {
                app.yt.tab = tab;
                app.yt.view = BrowseView::Tabs;
            }
        }
    });
    ui.add_space(10.0);

    // Search / paste URL bar.
    search_bar(app, ui, avail);
    ui.add_space(10.0);

    // Resume watching banner only if the user dismissed the floating bottom-right miniplayer.
    if !app.youtube_miniplayer_active()
        && let Some(cur) = app.current().cloned()
        && app.is_youtube_playing(&cur.id)
    {
        now_watching_banner(app, ui, &cur, avail);
        ui.add_space(12.0);
    }

    match app.yt.tab {
        Tab::Home => feed_view(app, ui, FeedKind::Home, avail),
        Tab::Subscriptions | Tab::History | Tab::WatchLater | Tab::Liked => {
            if !app.logged_in {
                sign_in_prompt(app, ui);
            } else if let Some(kind) = app.yt.tab.feed_kind() {
                feed_view(app, ui, kind, avail);
            }
        }
        Tab::Search => search_view(app, ui, avail),
    }
}

fn search_bar(app: &mut App, ui: &mut Ui, avail: f32) {
    let mut submit = false;
    let mut submit_pip = false;
    let is_url = parse_video_id(&app.yt.query).is_some() || parse_playlist_id(&app.yt.query).is_some();
    let is_video_url = parse_video_id(&app.yt.query).is_some();
    ui.allocate_ui_with_layout(vec2(avail, 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if is_video_url {
            if widgets::pill(ui, crate::tr!("yt-mini-pip"), Some(icon::PICTURE_IN_PICTURE), false).clicked() {
                submit = true;
                submit_pip = true;
            }
            ui.add_space(6.0);
        }
        let btn_label = if is_url { crate::tr!("ui-play") } else { crate::tr!("settings-search") };
        let btn_icon = if is_url { icon::PLAY } else { icon::SEARCH };
        if widgets::pill(ui, btn_label, Some(btn_icon), true).clicked() {
            submit = true;
        }
        ui.add_space(8.0);

        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().max(120.0), 40.0), Sense::hover());
        ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.08));
        ui.painter().rect_stroke(rect, theme::corner(10.0), egui::Stroke::new(1.0, theme::glass(0.14)), egui::StrokeKind::Inside);
        icon_at(ui, pos2(rect.left() + 18.0, rect.center().y), icon::SEARCH, 15.0, theme::text_dim());

        let has_text = !app.yt.query.is_empty();
        let right_pad = if has_text { 34.0 } else { 12.0 };
        let inner = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top() + 3.0), pos2(rect.right() - right_pad, rect.bottom() - 3.0));
        let edit = ui.put(
            inner,
            egui::TextEdit::singleline(&mut app.yt.query)
                .id(egui::Id::unique("yt-page-search-input"))
                .hint_text(RichText::new(crate::tr!("yt-search-hint")).color(theme::text_faint()))
                .font(theme::regular(14.0))
                .frame(egui::Frame::NONE)
                .align(Align2::LEFT_CENTER)
                .desired_width(inner.width()),
        );
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
            submit_pip = ui.input(|i| i.modifiers.shift);
        }
        if has_text {
            let clear_r = Rect::from_min_max(pos2(rect.right() - 32.0, rect.top()), rect.max);
            let cresp = named(ui.interact(clear_r, ui.scope_id().with("yt-clear"), Sense::click()), crate::tr!("nav-clear-search"))
                .on_hover_text(crate::tr!("nav-clear-search"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            icon_at(ui, clear_r.center(), icon::X, 14.0, if cresp.hovered() { theme::text() } else { theme::text_dim() });
            if cresp.clicked() {
                app.yt.query.clear();
                app.yt.search_results = Arc::default();
                app.yt.search_channels = Arc::default();
                app.yt.search_playlists = Arc::default();
                app.yt.search_continuation = None;
                app.yt.searched = None;
                app.yt.search_loading = false;
                app.yt.search_error = false;
            }
        }
    });
    if submit {
        submit_input(app, submit_pip);
    }
}

fn sign_in_prompt(app: &mut App, ui: &mut Ui) {
    ui.add_space(12.0);
    ui.label(RichText::new(crate::tr!("yt-sign-in-feed")).font(theme::regular(13.5)).color(theme::text_dim()));
    ui.add_space(8.0);
    if widgets::pill(ui, crate::tr!("nav-sign-in"), None, true).clicked() {
        app.start_sign_in(ui.ctx());
    }
}

fn now_watching_banner(app: &mut App, ui: &mut Ui, cur: &crate::model::Track, avail: f32) {
    let live = app.is_live_playing(&cur.id);
    let (bar, _) = ui.allocate_exact_size(vec2(avail, 48.0), Sense::hover());
    ui.painter().rect_filled(bar, theme::corner(10.0), theme::glass(0.08));
    ui.painter().rect_stroke(bar, theme::corner(10.0), egui::Stroke::new(1.0, theme::glass(0.14)), egui::StrokeKind::Inside);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 6.0))));
    child.horizontal_centered(|ui| {
        if live {
            live_pill(ui.painter(), pos2(ui.cursor().left(), ui.cursor().center().y));
            ui.add_space(54.0);
        } else {
            icon_at(ui, pos2(ui.cursor().left() + 8.0, ui.cursor().center().y), icon::PLAY, 14.0, app.accent_color());
            ui.add_space(22.0);
        }
        ui.label(RichText::new(&cur.title).font(theme::semibold(13.0)).color(theme::text()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::pill(ui, crate::tr!("yt-mini-pip"), Some(icon::PICTURE_IN_PICTURE), true).clicked() {
                app.yt.open_watch(&cur.id, &app.backend);
                app.actions.push(Action::Mini(true));
            }
            ui.add_space(6.0);
            if widgets::pill(ui, crate::tr!("yt-watch"), Some(icon::EXPAND), false).clicked() {
                app.yt.open_watch(&cur.id, &app.backend);
            }
        });
    });
}

fn feed_view(app: &mut App, ui: &mut Ui, kind: FeedKind, avail: f32) {
    // Category chips (Home feed).
    let chips = app.yt.slot(kind).chips.clone();
    let selected_chip = app.yt.slot(kind).selected_chip.clone();
    if !chips.is_empty() {
        let mut pick: Option<Option<String>> = None;
        egui::ScrollArea::horizontal().id_salt(("yt-chips", kind)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for c in chips.iter() {
                    let active = match (&selected_chip, &c.continuation) {
                        (None, _) => c.selected,
                        (Some(sel), Some(tok)) => sel == tok,
                        _ => false,
                    };
                    if chip_btn(ui, &c.title, active, None).clicked() {
                        if active {
                            continue;
                        }
                        if c.selected && selected_chip.is_some() {
                            pick = Some(None);
                        } else if c.continuation.is_some() {
                            pick = Some(c.continuation.clone());
                        }
                    }
                }
            });
        });
        ui.add_space(10.0);
        if let Some(tok) = pick {
            request_feed(app, kind, tok, false);
        }
    }

    let slot = app.yt.slot(kind);
    if (slot.loading && slot.videos.is_empty()) || app.yt.opening {
        loading_row(ui);
        return;
    }
    if slot.videos.is_empty() {
        let msg = if slot.error { crate::tr!("yt-search-failed") } else { crate::tr!("nav-empty") };
        ui.label(RichText::new(msg).font(theme::regular(13.5)).color(theme::text_dim()));
        ui.add_space(8.0);
        if widgets::pill(ui, crate::tr!("ui-try-again"), None, false).clicked() {
            request_feed(app, kind, None, false);
        }
        return;
    }

    let videos = slot.videos.clone();
    let cont = slot.continuation.clone();
    let loading_more = slot.loading_more;
    let refreshing = slot.loading;
    if refreshing {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.add_space(6.0);
            ui.label(RichText::new(crate::tr!("yt-loading")).font(theme::regular(12.0)).color(theme::text_dim()));
        });
        ui.add_space(6.0);
    }
    video_grid(app, ui, &videos, avail);

    if let Some(token) = cont
        && load_more_sentinel(ui, loading_more)
    {
        request_feed(app, kind, Some(token), true);
    }
}

fn search_view(app: &mut App, ui: &mut Ui, avail: f32) {
    // Filter chips (All / Videos / Live / Channels / Playlists) + Sort picker.
    let mut pick_filter = None;
    let mut pick_sort = None;
    let mut pick_preset: Option<(&str, Filter)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (filter, label, dot) in [
            (Filter::All, crate::tr!("yt-filter-all"), None),
            (Filter::Videos, crate::tr!("yt-videos"), None),
            (Filter::Live, crate::tr!("yt-filter-live"), Some(theme::RED)),
            (Filter::Channels, crate::tr!("yt-filter-channels"), None),
            (Filter::Playlists, crate::tr!("yt-filter-playlists"), None),
        ] {
            if chip_btn(ui, label, app.yt.filter == filter, dot).clicked() {
                pick_filter = Some(filter);
            }
        }
        ui.add_space(6.0);
        let sort_lbl = match app.yt.sort {
            SortBy::Relevance => crate::tr!("yt-sort-relevance"),
            SortBy::Date => crate::tr!("yt-sort-date"),
            SortBy::Views => crate::tr!("yt-sort-views"),
            SortBy::Rating => crate::tr!("yt-sort-rating"),
        };
        let sresp = widgets::pill(ui, sort_lbl, Some(icon::CHEVRON_DOWN), false);
        widgets::menu_popup(&sresp).align(egui::RectAlign::BOTTOM_START).show(|ui| {
            widgets::menu_body(ui, 160.0);
            for (sort, label) in [
                (SortBy::Relevance, crate::tr!("yt-sort-relevance")),
                (SortBy::Date, crate::tr!("yt-sort-date")),
                (SortBy::Views, crate::tr!("yt-sort-views")),
                (SortBy::Rating, crate::tr!("yt-sort-rating")),
            ] {
                if super::pages::option_row(ui, label, app.yt.sort == sort).clicked() {
                    pick_sort = Some(sort);
                    ui.close();
                }
            }
        });
    });
    ui.add_space(8.0);
    // Quick discover topics + recent searches.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for &(label, query, filter) in PRESETS {
            let active = app.yt.searched.as_ref().is_some_and(|(q, f, _)| q == query && *f == filter);
            if chip_btn(ui, label, active, (filter == Filter::Live).then_some(theme::RED)).clicked() {
                pick_preset = Some((query, filter));
            }
        }
    });
    let mut pick_recent: Option<String> = None;
    if !app.yt.recent_searches.is_empty() && app.yt.search_results.is_empty() && !app.yt.search_loading {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.label(RichText::new(crate::tr!("yt-recent-searches")).font(theme::semibold(11.5)).color(theme::text_faint()));
            for q in &app.yt.recent_searches {
                if chip_btn(ui, q, false, None).clicked() {
                    pick_recent = Some(q.clone());
                }
            }
        });
    }

    if let Some(filter) = pick_filter {
        app.yt.filter = filter;
        if !app.yt.query.trim().is_empty() && parse_video_id(&app.yt.query).is_none() {
            let q = app.yt.query.clone();
            let s = app.yt.sort;
            run_search(app, q, filter, s, None, false);
        }
    }
    if let Some(sort) = pick_sort {
        app.yt.sort = sort;
        if !app.yt.query.trim().is_empty() && parse_video_id(&app.yt.query).is_none() {
            let q = app.yt.query.clone();
            let f = app.yt.filter;
            run_search(app, q, f, sort, None, false);
        }
    }
    if let Some((q, f)) = pick_preset {
        let s = app.yt.sort;
        run_search(app, q.to_owned(), f, s, None, false);
    }
    if let Some(q) = pick_recent {
        let f = app.yt.filter;
        let s = app.yt.sort;
        run_search(app, q, f, s, None, false);
    }

    ui.add_space(14.0);

    if app.yt.search_loading || app.yt.opening {
        loading_row(ui);
        return;
    }

    let empty = app.yt.search_results.is_empty() && app.yt.search_channels.is_empty() && app.yt.search_playlists.is_empty();
    if empty {
        let msg = if app.yt.search_error {
            crate::tr!("yt-search-failed")
        } else if app.yt.searched.is_some() {
            crate::tr!("nav-no-results")
        } else {
            crate::tr!("yt-empty-hint")
        };
        ui.label(RichText::new(msg).font(theme::regular(13.5)).color(theme::text_dim()));
        return;
    }

    // Channels section.
    if !app.yt.search_channels.is_empty() {
        let channels = app.yt.search_channels.clone();
        ui.label(RichText::new(crate::tr!("yt-channels")).font(theme::semibold(14.0)).color(theme::text()));
        ui.add_space(8.0);
        for ch in channels.iter() {
            channel_row_card(app, ui, ch, avail);
            ui.add_space(8.0);
        }
        ui.add_space(8.0);
    }

    // Playlists section.
    if !app.yt.search_playlists.is_empty() {
        let playlists = app.yt.search_playlists.clone();
        ui.label(RichText::new(crate::tr!("yt-playlists")).font(theme::semibold(14.0)).color(theme::text()));
        ui.add_space(8.0);
        playlist_grid(app, ui, &playlists, avail);
        ui.add_space(10.0);
    }

    // Videos section.
    if !app.yt.search_results.is_empty() {
        let videos = app.yt.search_results.clone();
        video_grid(app, ui, &videos, avail);
    }

    if let Some(tok) = app.yt.search_continuation.clone()
        && let Some((q, f, s)) = app.yt.searched.clone()
        && load_more_sentinel(ui, app.yt.search_loading_more)
    {
        run_search(app, q, f, s, Some(tok), true);
    }
}

// ------------------------------------------------------------------ Channel Page

fn channel_page(app: &mut App, ui: &mut Ui, channel_id: &str) {
    let avail = ui.available_width();
    ui.horizontal(|ui| {
        if widgets::pill(ui, crate::tr!("yt-back-browse"), Some(icon::CHEVRON_LEFT), false).clicked() {
            app.yt.view = BrowseView::Tabs;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, icon::HISTORY, 16.0, crate::tr!("nav-refresh"), false).clicked() {
                app.yt.refresh_active(&app.backend, app.logged_in);
            }
        });
    });
    ui.add_space(12.0);

    if app.yt.channel.loading && app.yt.channel.page.is_none() {
        loading_row(ui);
        return;
    }
    let Some(page) = app.yt.channel.page.clone() else {
        let msg = if app.yt.channel.error { crate::tr!("yt-search-failed") } else { crate::tr!("nav-empty") };
        ui.label(RichText::new(msg).font(theme::regular(13.5)).color(theme::text_dim()));
        return;
    };

    // Banner.
    if let Some(banner) = &page.banner {
        let bh = (avail * 0.16).clamp(90.0, 170.0);
        let (br, _) = ui.allocate_exact_size(vec2(avail, bh), Sense::hover());
        let thumbs = [Thumb { url: banner.clone(), width: 1280, height: 220 }];
        paint_yt_thumb(ui, br, &thumbs, theme::corner(12.0), 1.0);
        ui.add_space(12.0);
    }

    // Header row: avatar + name/handle/subs + Subscribe button.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(14.0, 8.0);
        let (av_r, _) = ui.allocate_exact_size(Vec2::splat(68.0), Sense::hover());
        if let Some(url) = &page.avatar {
            let thumbs = [Thumb { url: url.clone(), width: 176, height: 176 }];
            paint_cover(ui, av_r, &thumbs, 34.0, 1.0);
        } else {
            ui.painter().circle_filled(av_r.center(), 34.0, theme::glass(0.10));
            icon_at(ui, av_r.center(), icon::USER, 26.0, theme::text_dim());
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(RichText::new(&page.name).font(theme::semibold(22.0)).color(theme::text()));
            let meta: Vec<&str> = [page.handle.as_str(), page.subscribers.as_str(), page.video_count.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            if !meta.is_empty() {
                ui.label(RichText::new(meta.join(" · ")).font(theme::regular(12.5)).color(theme::text_dim()));
            }
            if !page.description.is_empty() {
                let short: String = page.description.chars().take(140).collect();
                let txt = if page.description.chars().count() > 140 { format!("{short}…") } else { short };
                ui.add(egui::Label::new(RichText::new(txt).font(theme::regular(12.0)).color(theme::text_faint())).wrap());
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let subbed = page.subscribed.unwrap_or(false);
            let lbl = if subbed { crate::tr!("ui-subscribed") } else { crate::tr!("ui-subscribe") };
            if widgets::pill(ui, lbl, None, !subbed).clicked() {
                if !app.logged_in {
                    app.toast(crate::tr!("status-sign-in-subscribe"));
                } else {
                    let next = !subbed;
                    if let Some(c) = &mut app.yt.channel.page {
                        Arc::make_mut(c).subscribed = Some(next);
                    }
                    app.backend.request(Req::Subscribe { channel_id: page.id.clone(), on: next });
                }
            }
        });
    });
    ui.add_space(12.0);

    // Tabs (Home / Videos / Live / Playlists).
    if !page.tabs.is_empty() {
        let mut pick_tab: Option<Option<String>> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for t in &page.tabs {
                let active = match (&app.yt.channel.params, &t.params) {
                    (None, _) => t.selected,
                    (Some(cur), Some(p)) => cur == p,
                    _ => false,
                };
                if chip_btn(ui, &t.title, active, None).clicked() && !active {
                    pick_tab = Some(t.params.clone());
                }
            }
        });
        ui.add_space(12.0);
        if let Some(params) = pick_tab {
            app.yt.channel.params.clone_from(&params);
            app.yt.channel.loading = true;
            app.yt.channel.error = false;
            app.backend.request(Req::YouTubeChannel {
                channel_id: channel_id.to_owned(),
                params,
                continuation: None,
                append: false,
            });
        }
    }

    if app.yt.channel.loading {
        loading_row(ui);
        return;
    }

    if !page.playlists.is_empty() && page.videos.is_empty() {
        playlist_grid(app, ui, &page.playlists, avail);
    } else if !page.videos.is_empty() {
        video_grid(app, ui, &page.videos, avail);
        if !page.playlists.is_empty() {
            ui.add_space(8.0);
            playlist_grid(app, ui, &page.playlists, avail);
        }
    } else {
        ui.label(RichText::new(crate::tr!("nav-empty")).font(theme::regular(13.5)).color(theme::text_dim()));
    }

    if let Some(tok) = &page.continuation
        && load_more_sentinel(ui, app.yt.channel.loading_more)
    {
        app.yt.channel.loading_more = true;
        app.backend.request(Req::YouTubeChannel {
            channel_id: channel_id.to_owned(),
            params: app.yt.channel.params.clone(),
            continuation: Some(tok.clone()),
            append: true,
        });
    }
}

// ------------------------------------------------------------------ Playlist Page

fn playlist_page(app: &mut App, ui: &mut Ui, playlist_id: &str) {
    let avail = ui.available_width();
    ui.horizontal(|ui| {
        if widgets::pill(ui, crate::tr!("yt-back-browse"), Some(icon::CHEVRON_LEFT), false).clicked() {
            app.yt.view = BrowseView::Tabs;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, icon::HISTORY, 16.0, crate::tr!("nav-refresh"), false).clicked() {
                app.yt.refresh_active(&app.backend, app.logged_in);
            }
        });
    });
    ui.add_space(12.0);

    if app.yt.playlist.loading && app.yt.playlist.page.is_none() {
        loading_row(ui);
        return;
    }
    let Some(page) = app.yt.playlist.page.clone().filter(|p| !p.title.is_empty() || !p.videos.is_empty()) else {
        let msg = if app.yt.playlist.error { crate::tr!("yt-search-failed") } else { crate::tr!("nav-empty") };
        ui.label(RichText::new(msg).font(theme::regular(13.5)).color(theme::text_dim()));
        ui.add_space(8.0);
        if widgets::pill(ui, crate::tr!("ui-try-again"), None, false).clicked() {
            app.yt.refresh_active(&app.backend, app.logged_in);
        }
        return;
    };

    // Header: thumbnail + title + channel + Play all.
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        let thumb_w = (avail * 0.28).clamp(160.0, 260.0);
        let thumb_h = (thumb_w * 9.0 / 16.0).round();
        let (tr, _) = ui.allocate_exact_size(vec2(thumb_w, thumb_h), Sense::hover());
        paint_yt_thumb(ui, tr, &page.thumbs, theme::corner(10.0), 1.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.add(egui::Label::new(RichText::new(&page.title).font(theme::semibold(20.0)).color(theme::text())).wrap());
            if !page.channel.is_empty() {
                let cresp = ui
                    .add(egui::Button::new(RichText::new(&page.channel).font(theme::semibold(13.0)).color(theme::text_dim())).frame(false))
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if cresp.clicked()
                    && let Some(cid) = &page.channel_id
                {
                    app.yt.open_channel(cid, &app.backend);
                }
            }
            if !page.subtitle.is_empty() {
                ui.label(RichText::new(&page.subtitle).font(theme::regular(12.5)).color(theme::text_faint()));
            }
            if !page.videos.is_empty()
                && widgets::pill(ui, crate::tr!("yt-play-all"), Some(icon::PLAY), true).clicked()
            {
                app.yt.playlist_queue.clone_from(&page.videos);
                let first = page.videos[0].clone();
                app.actions.push(Action::PlayYouTube { video: first, pip: false });
            }
        });
    });
    ui.add_space(16.0);

    let accent = app.accent_color();
    let mut play: Option<(YtVideo, bool)> = None;
    let mut open_ch: Option<String> = None;
    for (idx, v) in page.videos.iter().enumerate() {
        if let Some(ev) = playlist_video_row(ui, idx + 1, v, avail, accent) {
            match ev {
                RowEvent::Play(pip) => play = Some((v.clone(), pip)),
                RowEvent::Channel(cid) => open_ch = Some(cid),
            }
        }
        ui.add_space(6.0);
    }
    if let Some((video, pip)) = play {
        app.yt.playlist_queue.clone_from(&page.videos);
        app.actions.push(Action::PlayYouTube { video, pip });
    }
    if let Some(cid) = open_ch {
        app.yt.open_channel(&cid, &app.backend);
    }

    if let Some(tok) = &page.continuation
        && load_more_sentinel(ui, app.yt.playlist.loading_more)
    {
        app.yt.playlist.loading_more = true;
        app.backend.request(Req::YouTubePlaylist {
            playlist_id: playlist_id.to_owned(),
            continuation: Some(tok.clone()),
            append: true,
        });
    }
}

// ------------------------------------------------------------------ Watch Page

fn watch_page(app: &mut App, ui: &mut Ui, now: f64) {
    let Some(track) = app.current().cloned() else {
        app.yt.watching = None;
        return;
    };
    let avail = ui.available_width();
    let is_live = app.is_live_playing(&track.id);

    // Watch-page YouTube keyboard shortcuts when no text input has focus.
    handle_watch_shortcuts(app, ui, &track, is_live, now);

    // Top bar (YouTube Web style): Back to Home + inline Search bar + Pop-out PiP.
    ui.horizontal(|ui| {
        if widgets::icon_button(ui, icon::CHEVRON_LEFT, 16.0, crate::tr!("yt-back-browse"), false).clicked() {
            app.yt.watching = None;
        }
        ui.add_space(4.0);
        let search_w = (avail - 160.0).clamp(160.0, 560.0);
        let mut submit = false;
        let (srect, _) = ui.allocate_exact_size(vec2(search_w, 34.0), Sense::hover());
        ui.painter().rect_filled(srect, 17.0, theme::glass(0.08));
        ui.painter().rect_stroke(srect, 17.0, egui::Stroke::new(1.0, theme::glass(0.14)), egui::StrokeKind::Inside);
        icon_at(ui, pos2(srect.left() + 16.0, srect.center().y), icon::SEARCH, 14.0, theme::text_dim());
        let inner = Rect::from_min_max(pos2(srect.left() + 34.0, srect.top() + 2.0), pos2(srect.right() - 12.0, srect.bottom() - 2.0));
        let edit = ui.put(
            inner,
            egui::TextEdit::singleline(&mut app.yt.query)
                .id(egui::Id::unique("yt-watch-search-input"))
                .hint_text(RichText::new(crate::tr!("yt-search-hint")).color(theme::text_faint()))
                .font(theme::regular(13.0))
                .frame(egui::Frame::NONE)
                .align(Align2::LEFT_CENTER)
                .desired_width(inner.width()),
        );
        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !app.yt.query.trim().is_empty() {
            submit = true;
        }
        if submit {
            // Leave Watch page so the current video shrinks to the bottom-right miniplayer while searching.
            app.yt.watching = None;
            submit_input(app, false);
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::pill(ui, crate::tr!("yt-popout-pip"), Some(icon::PICTURE_IN_PICTURE), false)
                .on_hover_text(crate::tr!("yt-pip-cap-hint"))
                .clicked()
            {
                app.actions.push(Action::Mini(true));
            }
        });
    });
    ui.add_space(10.0);

    let two_col = avail >= 860.0 && !app.yt.theater;
    if two_col {
        let gap = 20.0;
        let right_w = (avail * 0.32).clamp(290.0, 400.0);
        let left_w = (avail - right_w - gap).max(460.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(left_w);
                watch_player_stage(app, ui, &track, left_w, is_live, now);
                ui.add_space(12.0);
                watch_details_and_comments(app, ui, &track, left_w, is_live, false, now);
            });
            ui.vertical(|ui| {
                ui.set_width(right_w);
                if is_live {
                    live_chat_panel(app, ui, &track.id, right_w, now);
                    ui.add_space(14.0);
                }
                watch_related_column(app, ui, &track.id, right_w);
            });
        });
    } else {
        // Theater mode or narrow window: full-width stage, then two columns below if wide enough.
        watch_player_stage(app, ui, &track, avail, is_live, now);
        ui.add_space(12.0);
        if avail >= 860.0 {
            let gap = 20.0;
            let right_w = (avail * 0.32).clamp(290.0, 400.0);
            let left_w = (avail - right_w - gap).max(460.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    watch_details_and_comments(app, ui, &track, left_w, is_live, false, now);
                });
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    if is_live {
                        live_chat_panel(app, ui, &track.id, right_w, now);
                        ui.add_space(14.0);
                    }
                    watch_related_column(app, ui, &track.id, right_w);
                });
            });
        } else {
            watch_details_and_comments(app, ui, &track, avail, is_live, is_live, now);
            ui.add_space(16.0);
            watch_related_column(app, ui, &track.id, avail);
        }
    }
}

fn show_osd(yt: &mut State, text: impl Into<String>, now: f64) {
    yt.osd = Some((text.into(), now));
}

fn handle_watch_shortcuts(app: &mut App, ui: &mut Ui, track: &crate::model::Track, is_live: bool, now: f64) {
    if ui.ctx().egui_wants_keyboard_input() {
        return;
    }
    let total = app.audio.status.duration().map(|d| d.as_secs_f32()).or(track.duration.map(|d| d as f32)).unwrap_or(0.0);
    let pos = app.audio.status.position_smooth().as_secs_f32();
    let (toggle, mute, captions, theater, pip, fs, seek_delta, seek_pct) = ui.input(|i| {
        if i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command {
            return (false, false, false, false, false, false, 0.0f32, None);
        }
        let toggle = i.key_pressed(egui::Key::K);
        let mute = i.key_pressed(egui::Key::M);
        let captions = i.key_pressed(egui::Key::C);
        let theater = i.key_pressed(egui::Key::T);
        let pip = i.key_pressed(egui::Key::I);
        let fs = i.key_pressed(egui::Key::F);
        let delta = if i.key_pressed(egui::Key::J) {
            -10.0
        } else if i.key_pressed(egui::Key::L) {
            10.0
        } else if i.key_pressed(egui::Key::ArrowLeft) {
            -5.0
        } else if i.key_pressed(egui::Key::ArrowRight) {
            5.0
        } else {
            0.0
        };
        let mut pct = None;
        for (d, k) in [
            (0.0, egui::Key::Num0), (0.1, egui::Key::Num1), (0.2, egui::Key::Num2),
            (0.3, egui::Key::Num3), (0.4, egui::Key::Num4), (0.5, egui::Key::Num5),
            (0.6, egui::Key::Num6), (0.7, egui::Key::Num7), (0.8, egui::Key::Num8),
            (0.9, egui::Key::Num9),
        ] {
            if i.key_pressed(k) {
                pct = Some(d);
            }
        }
        (toggle, mute, captions, theater, pip, fs, delta, pct)
    });
    if toggle {
        let was_playing = app.playing();
        app.toggle();
        show_osd(&mut app.yt, if was_playing { "⏸" } else { "▶" }, now);
    }
    if mute {
        super::mini::toggle_mute(app, ui);
        let v = app.audio.volume();
        let lbl = if v == 0.0 {
            crate::tr!("yt-muted").to_owned()
        } else {
            format!("{}%", (v * 100.0).round() as u32)
        };
        show_osd(&mut app.yt, lbl, now);
    }
    if captions && !is_live {
        app.yt.toggle_captions(&track.id, &app.backend);
    }
    if theater {
        app.yt.theater = !app.yt.theater;
    }
    if pip {
        // Like YouTube Web: `I` shrinks into the in-window bottom-right miniplayer and returns to browse.
        app.yt.watching = None;
        app.yt.miniplayer_dismissed = None;
    }
    if fs {
        app.set_video_fullscreen(ui.ctx(), !app.video_full);
    }
    if !is_live && total > 0.0 {
        if seek_delta != 0.0 {
            app.actions.push(Action::Seek((pos + seek_delta).clamp(0.0, total)));
            let secs = seek_delta.abs() as u32;
            let lbl = if seek_delta < 0.0 { format!("« {secs}s") } else { format!("{secs}s »") };
            show_osd(&mut app.yt, lbl, now);
        } else if let Some(p) = seek_pct {
            app.actions.push(Action::Seek(total * p));
        }
    }
}

fn watch_player_stage(app: &mut App, ui: &mut Ui, track: &crate::model::Track, width: f32, is_live: bool, now: f64) {
    let max_h = if app.yt.theater {
        (ui.ctx().content_rect().height() * 0.72).max(320.0)
    } else {
        f32::INFINITY
    };
    let stage_h = (width * 9.0 / 16.0).round().clamp(180.0, max_h);
    let (stage, resp) = ui.allocate_exact_size(vec2(width, stage_h), Sense::click());
    let radius = theme::corner(12.0);
    super::nowplaying::paint_stage_ambient(app, ui, stage);
    ui.painter().rect_filled(stage, radius, Color32::BLACK);

    let frame = super::nowplaying::video_frame(app, ui.ctx(), track);
    let stream_failed = app.video.as_ref().and_then(|(_, p)| p.as_ref()).is_some_and(|p| p.failed());
    if let Some(tex) = &frame {
        let size = tex.size_vec2();
        let fit = size * (stage.width() / size.x).min(stage.height() / size.y);
        egui::Image::from_texture((tex.id(), fit))
            .corner_radius(radius)
            .paint_at(ui, Rect::from_center_size(stage.center(), fit));
    } else {
        paint_cover_wide(ui, stage, &track.thumbs, radius, 1.0);
        ui.painter().rect_filled(stage, radius, Color32::from_black_alpha(120));
        let c = stage.center();
        if stream_failed {
            let mut err_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(c, vec2(320.0, 96.0))));
            err_ui.vertical_centered(|ui| {
                ui.label(RichText::new(crate::tr!("yt-stream-failed")).font(theme::semibold(14.0)).color(Color32::WHITE));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if widgets::pill(ui, crate::tr!("ui-try-again"), Some(icon::HISTORY), true).clicked() {
                        app.video = None;
                        app.video_spec = None;
                        app.play_current();
                    }
                    ui.add_space(6.0);
                    if widgets::pill(ui, crate::tr!("yt-open-browser"), None, false).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://www.youtube.com/watch?v={}", track.id)));
                    }
                });
            });
        } else if app.buffering {
            let a = now as f32 * 6.0;
            let pts = (0..20).map(|i| c + vec2((a + i as f32 * 0.22).cos(), (a + i as f32 * 0.22).sin()) * 14.0).collect();
            ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(2.5, Color32::WHITE))));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
    }

    if is_live {
        live_pill(ui.painter(), pos2(stage.left() + 12.0, stage.top() + 22.0));
    }

    let pointer_in = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| stage.contains(p));
    let popup_open = egui::Popup::is_any_open(ui.ctx());
    if !popup_open {
        app.volume_wheel.cover(ui, stage, false);
    }

    // Bottom overlay controls bar.
    let show_bar = pointer_in || !app.playing() || popup_open || app.yt.scrub_frac.is_some();
    let reveal = theme::anim_bool(ui.ctx(), "yt-watch-controls", show_bar, 0.14);
    let bar_h = 54.0;
    let bar_rect = Rect::from_min_max(pos2(stage.left(), stage.bottom() - bar_h), stage.max);
    let over_bar = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| bar_rect.contains(p));

    let status = app.audio.status.clone();
    let total = status.duration().map(|d| d.as_secs_f32()).or(track.duration.map(|d| d as f32)).unwrap_or(0.0);
    let pos = status.position_smooth().as_secs_f32();
    let shown_pos = app.yt.scrub_frac.map_or(pos, |f| f * total);

    // Paint active subtitles above the control bar when visible.
    if !is_live {
        let pos_ms = status.position_smooth().as_millis() as u64;
        let lift = 18.0 + (bar_h + 6.0) * reveal;
        paint_subtitles(app, ui, stage, &track.id, pos_ms, lift);
    }

    if !stream_failed {
        if resp.double_clicked() && !over_bar {
            // Undo click #1's play/pause toggle so double-clicking seeks or toggles fullscreen
            // without unintentionally pausing playback.
            app.toggle();
            let rel_x = resp
                .interact_pointer_pos()
                .map_or(0.5, |p| ((p.x - stage.left()) / stage.width().max(1.0)).clamp(0.0, 1.0));
            if !is_live && total > 0.0 && rel_x < 0.35 {
                app.actions.push(Action::Seek((pos - 10.0).max(0.0)));
                show_osd(&mut app.yt, "« 10s", now);
            } else if !is_live && total > 0.0 && rel_x > 0.65 {
                app.actions.push(Action::Seek((pos + 10.0).min(total)));
                show_osd(&mut app.yt, "10s »", now);
            } else {
                app.yt.osd = None;
                app.set_video_fullscreen(ui.ctx(), !app.video_full);
            }
        } else if resp.clicked() && !over_bar {
            let was_playing = app.playing();
            app.toggle();
            show_osd(&mut app.yt, if was_playing { "⏸" } else { "▶" }, now);
        }
    }

    // Transient center OSD badge (auto-fades over 0.75s, matching YouTube Web).
    if let Some((ref osd_text, started)) = app.yt.osd {
        let age = (now - started).max(0.0);
        if age < 0.75 {
            let alpha = (1.0 - ((age - 0.32) / 0.43).clamp(0.0, 1.0)) as f32;
            let g = widgets::galley(ui, osd_text, theme::semibold(18.0), Color32::WHITE.gamma_multiply(alpha), 180.0);
            let pill_w = (g.size().x + 28.0).max(56.0);
            let pill_h = (g.size().y + 20.0).max(46.0);
            let pill = Rect::from_center_size(stage.center(), vec2(pill_w, pill_h));
            ui.painter().rect_filled(pill, pill_h / 2.0, Color32::from_black_alpha((175.0 * alpha) as u8));
            ui.painter().galley(pill.center() - g.size() / 2.0, g, Color32::WHITE.gamma_multiply(alpha));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
        } else {
            app.yt.osd = None;
        }
    }

    if reveal > 0.01 {
        let mut fade = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
        fade.multiply_opacity(reveal);
        fade.painter().rect_filled(
            bar_rect,
            egui::CornerRadius { nw: 0, ne: 0, sw: radius as u8, se: radius as u8 },
            Color32::from_black_alpha(190),
        );

        let seek_r = Rect::from_min_max(pos2(bar_rect.left() + 12.0, bar_rect.top() + 4.0), pos2(bar_rect.right() - 12.0, bar_rect.top() + 18.0));
        let chapters = app.yt.chapters.clone();

        if is_live {
            let line = Rect::from_min_size(pos2(seek_r.left(), seek_r.center().y - 1.5), vec2(seek_r.width(), 3.0));
            fade.painter().rect_filled(line, 1.5, Color32::from_rgb(0xE0, 0x24, 0x24));
        } else {
            let sresp = fade.interact(seek_r, fade.scope_id().with("yt-seek"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let frac = if total > 0.0 {
                app.yt.scrub_frac.unwrap_or_else(|| (pos / total).clamp(0.0, 1.0))
            } else {
                0.0
            };
            let active_seek = sresp.hovered() || sresp.dragged() || app.yt.scrub_frac.is_some();
            let line_h = if active_seek { 5.0 } else { 3.0 };
            let track_r = Rect::from_min_size(pos2(seek_r.left(), seek_r.center().y - line_h / 2.0), vec2(seek_r.width(), line_h));
            fade.painter().rect_filled(track_r, line_h / 2.0, Color32::from_white_alpha(65));
            let fill_w = (track_r.width() * frac).max(0.0);
            fade.painter().rect_filled(Rect::from_min_size(track_r.min, vec2(fill_w, line_h)), line_h / 2.0, Color32::from_rgb(0xFF, 0x2E, 0x2E));
            // Chapter segment gaps along the seek bar.
            if total > 0.0 && !chapters.is_empty() {
                for ch in chapters.iter() {
                    if ch.start_secs > 0 && (ch.start_secs as f32) < total {
                        let cx = track_r.left() + track_r.width() * (ch.start_secs as f32 / total);
                        let gap_r = Rect::from_center_size(pos2(cx, track_r.center().y), vec2(2.0, line_h + 1.0));
                        fade.painter().rect_filled(gap_r, 0.0, Color32::from_black_alpha(230));
                    }
                }
            }
            if active_seek {
                fade.painter().circle_filled(pos2(track_r.left() + fill_w, track_r.center().y), 6.0, Color32::from_rgb(0xFF, 0x2E, 0x2E));
                // Hover timestamp + chapter title preview tooltip above the seek bar.
                if let Some(hp) = sresp.hover_pos().or_else(|| sresp.interact_pointer_pos())
                    && total > 0.0
                {
                    let hf = ((hp.x - seek_r.left()) / seek_r.width().max(1.0)).clamp(0.0, 1.0);
                    let hover_secs = (hf * total) as u32;
                    let tip = fmt_time(hover_secs);
                    let ch_title = active_chapter(&chapters, hover_secs).map(|c| c.title.as_str());
                    let tg = widgets::galley(&fade, &tip, theme::semibold(11.0), Color32::WHITE, 64.0);
                    if let Some(ct) = ch_title {
                        let max_cw = (seek_r.width() - 24.0).clamp(40.0, 260.0);
                        let cg = widgets::galley(&fade, ct, theme::semibold(11.5), Color32::WHITE, max_cw);
                        let pw = cg.size().x.max(tg.size().x) + 16.0;
                        let ph = cg.size().y + tg.size().y + 10.0;
                        let lo = seek_r.left() + pw / 2.0 + 2.0;
                        let hi = seek_r.right() - pw / 2.0 - 2.0;
                        let tx = if lo < hi { hp.x.clamp(lo, hi) } else { seek_r.center().x };
                        let pill = Rect::from_center_size(pos2(tx, bar_rect.top() - ph / 2.0 - 4.0), vec2(pw, ph));
                        fade.painter().rect_filled(pill, 6.0, Color32::from_black_alpha(220));
                        fade.painter().galley(pos2(pill.center().x - cg.size().x / 2.0, pill.top() + 4.0), cg, Color32::WHITE);
                        fade.painter().galley(pos2(pill.center().x - tg.size().x / 2.0, pill.bottom() - tg.size().y - 4.0), tg, Color32::from_white_alpha(220));
                    } else {
                        let lo = seek_r.left() + tg.size().x / 2.0 + 4.0;
                        let hi = seek_r.right() - tg.size().x / 2.0 - 4.0;
                        let tx = if lo < hi { hp.x.clamp(lo, hi) } else { seek_r.center().x };
                        let pill = Rect::from_center_size(pos2(tx, bar_rect.top() - 12.0), vec2(tg.size().x + 12.0, 20.0));
                        fade.painter().rect_filled(pill, 4.0, Color32::from_black_alpha(210));
                        fade.painter().galley(pill.center() - tg.size() / 2.0, tg, Color32::WHITE);
                    }
                }
            }
            // Preview smoothly during drag; commit seek once on release or click.
            if sresp.dragged() && total > 0.0 && let Some(p) = sresp.interact_pointer_pos() {
                app.yt.scrub_frac = Some(((p.x - seek_r.left()) / seek_r.width().max(1.0)).clamp(0.0, 1.0));
            } else if sresp.drag_stopped() {
                if let Some(f) = app.yt.scrub_frac.take()
                    && total > 0.0
                {
                    app.actions.push(Action::Seek(f * total));
                }
            } else if sresp.clicked() && total > 0.0 && let Some(p) = sresp.interact_pointer_pos() {
                let f = ((p.x - seek_r.left()) / seek_r.width().max(1.0)).clamp(0.0, 1.0);
                app.yt.scrub_frac = None;
                app.actions.push(Action::Seek(f * total));
            }
        }

        // Control row below the seek bar.
        let ctrl_r = Rect::from_min_max(pos2(bar_rect.left() + 10.0, bar_rect.top() + 18.0), pos2(bar_rect.right() - 10.0, bar_rect.bottom() - 4.0));
        let mut crow = fade.new_child(egui::UiBuilder::new().max_rect(ctrl_r));
        crow.horizontal_centered(|ui| {
            if overlay_icon_btn(ui, icon::SKIP_BACK, crate::tr!("ui-previous")).clicked() {
                app.prev();
            }
            let play_icon = if app.playing() { icon::PAUSE } else { icon::PLAY };
            if overlay_icon_btn(ui, play_icon, if app.playing() { crate::tr!("ui-pause") } else { crate::tr!("ui-play") }).clicked() {
                app.toggle();
            }
            if overlay_icon_btn(ui, icon::SKIP_FORWARD, crate::tr!("ui-next")).clicked() {
                app.next();
            }
            ui.add_space(4.0);
            let vol = app.audio.volume();
            let vglyph = if vol == 0.0 { icon::VOLUME_X } else if vol < 0.5 { icon::VOLUME_1 } else { icon::VOLUME_2 };
            let vbtn = overlay_icon_btn(ui, vglyph, crate::tr!("ui-mute"));
            if vbtn.clicked() {
                super::mini::toggle_mute(app, ui);
            }
            // Compact YouTube-style inline volume slider right next to the speaker icon.
            let (vr, vresp) = ui.allocate_exact_size(vec2(58.0, 24.0), Sense::click_and_drag());
            let vresp = named(vresp, crate::tr!("ui-volume")).on_hover_cursor(egui::CursorIcon::PointingHand);
            let vline = Rect::from_min_size(pos2(vr.left() + 2.0, vr.center().y - 1.5), vec2(vr.width() - 4.0, 3.0));
            ui.painter().rect_filled(vline, 1.5, Color32::from_white_alpha(75));
            let vfill = (vline.width() * vol.clamp(0.0, 1.0)).max(0.0);
            ui.painter().rect_filled(Rect::from_min_size(vline.min, vec2(vfill, 3.0)), 1.5, Color32::WHITE);
            ui.painter().circle_filled(pos2(vline.left() + vfill, vline.center().y), if vresp.hovered() || vresp.dragged() { 5.5 } else { 4.5 }, Color32::WHITE);
            if (vresp.clicked() || vresp.dragged()) && let Some(p) = vresp.interact_pointer_pos() {
                let next_v = ((p.x - vline.left()) / vline.width().max(1.0)).clamp(0.0, 1.0);
                app.audio.set_volume(next_v);
            }
            ui.add_space(6.0);
            let time_label = if is_live {
                "● LIVE".to_owned()
            } else {
                format!("{} / {}", fmt_time(shown_pos as u32), fmt_time(total as u32))
            };
            ui.label(RichText::new(time_label).font(theme::semibold(12.0)).color(if is_live { Color32::from_rgb(0xFF, 0x4E, 0x4E) } else { Color32::WHITE }));
            if !is_live
                && width >= 660.0
                && let Some(ch) = active_chapter(&chapters, shown_pos as u32)
            {
                let max_ch_w = (width - 540.0).clamp(60.0, 220.0);
                let g = widgets::galley(ui, &format!("·  {}", ch.title), theme::regular(11.5), Color32::from_white_alpha(200), max_ch_w);
                let (cr, _) = ui.allocate_exact_size(vec2(g.size().x.min(max_ch_w), 20.0), Sense::hover());
                ui.painter().galley(pos2(cr.left(), cr.center().y - g.size().y / 2.0), g, Color32::from_white_alpha(200));
            }

            // Right side (YouTube Web order): Fullscreen, Theater, Miniplayer, Pop-out PiP, Settings gear, CC.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if overlay_icon_btn(ui, icon::EXPAND, &crate::tr!("player-with-shortcut", action = crate::tr!("player-full-screen"), key = "F")).clicked() {
                    app.set_video_fullscreen(ui.ctx(), !app.video_full);
                }
                let t_label = if app.yt.theater { "▣" } else { "▢" };
                if overlay_pill_btn(ui, t_label, &crate::tr!("player-with-shortcut", action = crate::tr!("yt-theater"), key = "T")).clicked() {
                    app.yt.theater = !app.yt.theater;
                }
                // In-window YouTube Web Miniplayer (`I`).
                if overlay_pill_btn(ui, "◲", &crate::tr!("player-with-shortcut", action = crate::tr!("yt-miniplayer"), key = "I")).clicked() {
                    app.yt.watching = None;
                    app.yt.miniplayer_dismissed = None;
                }
                // Desktop OS-level Pop-out PiP.
                if overlay_icon_btn(ui, icon::PICTURE_IN_PICTURE, crate::tr!("yt-popout-pip")).clicked() {
                    app.actions.push(Action::Mini(true));
                }
                // Unified YouTube-style Settings gear menu (Ambient mode, Speed, Quality) with HD badge.
                let playing_h = app.video.as_ref().and_then(|(_, p)| p.as_ref()).map(|p| p.height()).unwrap_or(app.video_quality);
                let gear_resp = overlay_icon_btn(ui, icon::SETTINGS, crate::tr!("yt-settings"));
                if playing_h >= 720 {
                    let badge = Rect::from_min_size(pos2(gear_resp.rect.right() - 13.0, gear_resp.rect.top() + 1.0), vec2(14.0, 9.0));
                    ui.painter().rect_filled(badge, 2.0, Color32::from_rgb(0xFF, 0x00, 0x33));
                    let hg = widgets::galley(ui, "HD", theme::semibold(7.5), Color32::WHITE, 18.0);
                    ui.painter().galley(badge.center() - hg.size() / 2.0, hg, Color32::WHITE);
                }
                let cur_speed = if app.tempo_on { app.speed } else { 1.0 };
                let mut picked_speed: Option<f32> = None;
                let mut picked_quality: Option<u32> = None;
                let mut toggle_ambient = false;
                widgets::menu_popup(&gear_resp).align(egui::RectAlign::TOP_END).show(|ui| {
                    widgets::menu_body(ui, 210.0);
                    // 1. Ambient mode toggle.
                    if super::pages::option_row(ui, crate::tr!("yt-ambient-mode"), app.ambient_light).clicked() {
                        toggle_ambient = true;
                    }
                    // 2. Playback speed (VOD only).
                    if !is_live {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.label(RichText::new(crate::tr!("yt-speed")).font(theme::semibold(11.5)).color(theme::text_faint()));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                            for &sp in SPEEDS {
                                let lbl = if (sp - 1.0).abs() < 0.01 { "1x".to_owned() } else { format!("{sp}x") };
                                if chip_btn(ui, &lbl, (cur_speed - sp).abs() < 0.01, None).clicked() {
                                    picked_speed = Some(sp);
                                    ui.close();
                                }
                            }
                        });
                    }
                    // 3. Video quality.
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    ui.label(RichText::new(crate::tr!("settings-video-quality")).font(theme::semibold(11.5)).color(theme::text_faint()));
                    ui.add_space(2.0);
                    for &q in super::VIDEO_QUALITIES.iter() {
                        let lbl = if q >= 720 { format!("{q}p60") } else { format!("{q}p") };
                        if super::pages::option_row(ui, &lbl, q == app.video_quality).clicked() {
                            picked_quality = Some(q);
                            ui.close();
                        }
                    }
                });
                if toggle_ambient {
                    app.ambient_light = !app.ambient_light;
                    if !app.ambient_light {
                        app.glow = None;
                    }
                }
                if let Some(sp) = picked_speed {
                    app.speed = sp;
                    app.tempo_on = (sp - 1.0).abs() >= 0.01;
                    let lbl = if (sp - 1.0).abs() < 0.01 { "1x".to_owned() } else { format!("{sp}x") };
                    show_osd(&mut app.yt, lbl, now);
                }
                if let Some(q) = picked_quality {
                    super::nowplaying::set_video_quality(app, q);
                }
                // Subtitles / CC picker (VOD only) with YouTube red underline when active.
                if !is_live {
                    let cc_active = app.yt.caption_key.is_some();
                    let cc_resp = overlay_pill_btn(
                        ui,
                        "CC",
                        &crate::tr!("player-with-shortcut", action = crate::tr!("yt-subtitles"), key = "C"),
                    );
                    if cc_active {
                        let u = Rect::from_min_max(
                            pos2(cc_resp.rect.left() + 5.0, cc_resp.rect.bottom() - 3.0),
                            pos2(cc_resp.rect.right() - 5.0, cc_resp.rect.bottom() - 1.0),
                        );
                        ui.painter().rect_filled(u, 1.0, Color32::from_rgb(0xFF, 0x00, 0x33));
                    }
                    captions_popup(app, &cc_resp, &track.id, egui::RectAlign::TOP_END, 280.0);
                }
            });
        });
    }
}

fn watch_details_and_comments(app: &mut App, ui: &mut Ui, track: &crate::model::Track, width: f32, is_live: bool, inline_chat: bool, now: f64) {
    // Video Title.
    let watch = app.yt.watch_info.clone();
    let title = watch.as_ref().filter(|w| !w.title.is_empty()).map_or(track.title.as_str(), |w| w.title.as_str());
    ui.add(egui::Label::new(RichText::new(title).font(theme::semibold(18.0)).color(theme::text())).wrap());
    ui.add_space(10.0);

    // Channel + Subscribe + Like / Dislike / Copy Link / Browser row.
    let ch_name = watch.as_ref().filter(|w| !w.channel.is_empty()).map(|w| w.channel.clone()).unwrap_or_else(|| track.artist_line());
    let ch_subs = watch.as_ref().map(|w| w.subscribers.clone()).unwrap_or_default();
    let ch_id = watch.as_ref().and_then(|w| w.channel_id.clone());
    let ch_avatar = watch.as_ref().and_then(|w| w.channel_avatar.clone());
    let ch_subscribed = watch.as_ref().and_then(|w| w.subscribed);
    let like_label = watch.as_ref().map(|w| w.likes.clone()).unwrap_or_default();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
        // Clickable channel avatar + name -> opens Channel page.
        let (av_r, av_resp) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::click());
        let av_resp = av_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if let Some(url) = ch_avatar {
            let thumbs = [Thumb { url, width: 88, height: 88 }];
            paint_cover(ui, av_r, &thumbs, 19.0, 1.0);
        } else {
            ui.painter().circle_filled(av_r.center(), 19.0, theme::glass(0.10));
            icon_at(ui, av_r.center(), icon::USER, 17.0, theme::text_dim());
        }
        let mut open_ch = false;
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            let nresp = ui
                .add(egui::Button::new(RichText::new(&ch_name).font(theme::semibold(14.0)).color(theme::text())).frame(false))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if nresp.clicked() || av_resp.clicked() {
                open_ch = true;
            }
            if !ch_subs.is_empty() {
                ui.label(RichText::new(&ch_subs).font(theme::regular(12.0)).color(theme::text_dim()));
            }
        });
        if open_ch && let Some(cid) = &ch_id {
            app.yt.open_channel(cid, &app.backend);
            return;
        }
        if let Some(cid) = ch_id {
            let subbed = ch_subscribed.unwrap_or(false);
            let label = if subbed { crate::tr!("ui-subscribed") } else { crate::tr!("ui-subscribe") };
            if widgets::pill(ui, label, None, !subbed).clicked() {
                if !app.logged_in {
                    app.toast(crate::tr!("status-sign-in-subscribe"));
                } else {
                    let next = !subbed;
                    if let Some(w) = &mut app.yt.watch_info {
                        Arc::make_mut(w).subscribed = Some(next);
                    }
                    app.backend.request(Req::Subscribe { channel_id: cid, on: next });
                }
            }
        }

        // Right-aligned actions (YouTube Web style): Browser, Copy link, joined Like | Dislike pill.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::icon_button(ui, icon::EXPAND, 15.0, crate::tr!("yt-open-browser"), false).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!("https://www.youtube.com/watch?v={}", track.id)));
            }
            let copied = now < app.yt.copied_until;
            let copy_lbl = if copied { crate::tr!("yt-link-copied") } else { crate::tr!("yt-copy-link") };
            if chip_btn(ui, copy_lbl, copied, None).clicked() {
                ui.ctx().copy_text(format!("https://www.youtube.com/watch?v={}", track.id));
                app.yt.copied_until = now + 1.8;
            }

            // Joined YouTube-style Like | Dislike pill.
            let liked = app.heard_liked();
            let disliked = app.ratings.get(&track.id) == Some(crate::ytm::SongRating::Dislike);
            let ltext = if like_label.is_empty() { crate::tr!("ui-like").to_owned() } else { like_label };
            let lg = widgets::galley(ui, &ltext, theme::semibold(12.5), theme::text(), 100.0);
            let like_w = 34.0 + lg.size().x + 12.0;
            let dis_w = 40.0;
            let pill_h = 34.0;
            let (pr, _) = ui.allocate_exact_size(vec2(like_w + dis_w + 1.0, pill_h), Sense::hover());
            ui.painter().rect_filled(pr, pill_h / 2.0, theme::glass(0.09));
            let lr = Rect::from_min_size(pr.min, vec2(like_w, pill_h));
            let dr = Rect::from_min_max(pos2(lr.right() + 1.0, pr.top()), pr.max);
            let lresp = named(ui.interact(lr, ui.scope_id().with("yt-like-pill"), Sense::click()), crate::tr!("ui-like"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let dresp = named(ui.interact(dr, ui.scope_id().with("yt-dislike-pill"), Sense::click()), crate::tr!("ui-dislike-song"))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if lresp.hovered() {
                ui.painter().rect_filled(lr, egui::CornerRadius { nw: 17, sw: 17, ne: 0, se: 0 }, theme::glass(0.10));
            }
            if dresp.hovered() {
                ui.painter().rect_filled(dr, egui::CornerRadius { nw: 0, sw: 0, ne: 17, se: 17 }, theme::glass(0.10));
            }
            ui.painter().line_segment(
                [pos2(lr.right(), pr.top() + 8.0), pos2(lr.right(), pr.bottom() - 8.0)],
                egui::Stroke::new(1.0, theme::glass(0.16)),
            );
            let lcol = if liked { app.accent_color() } else { theme::text() };
            let dcol = if disliked { app.accent_color() } else { theme::text() };
            icon_at(ui, pos2(lr.left() + 19.0, lr.center().y), icon::HEART, 15.0, lcol);
            ui.painter().galley(pos2(lr.left() + 33.0, lr.center().y - lg.size().y / 2.0), lg, lcol);
            icon_at(ui, dr.center(), icon::THUMBS_DOWN, 15.0, dcol);
            if lresp.clicked() && let Some(act) = app.heard_like_action(!liked) {
                app.actions.push(act);
            }
            if dresp.clicked() {
                if disliked {
                    app.actions.push(Action::RemoveDislike(track.id.clone()));
                } else {
                    app.actions.push(Action::Dislike(track.clone()));
                }
            }
        });
    });

    ui.add_space(12.0);

    // Expandable Description box + shortcut hint.
    if let Some(w) = &watch {
        let header = match (w.views.is_empty(), w.date.is_empty()) {
            (false, false) => format!("{} · {}", w.views, w.date),
            (false, true) => w.views.clone(),
            (true, false) => w.date.clone(),
            (true, true) => String::new(),
        };
        if !header.is_empty() || !w.description.is_empty() {
            egui::Frame::new()
                .fill(theme::glass(0.06))
                .corner_radius(theme::corner(10.0))
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width((width - 24.0).max(120.0));
                    if !header.is_empty() {
                        ui.label(RichText::new(&header).font(theme::semibold(12.5)).color(theme::text()));
                        ui.add_space(4.0);
                    }
                    if !w.description.is_empty() {
                        let char_count = w.description.chars().count();
                        let shown = if app.yt.desc_expanded || char_count <= 220 {
                            w.description.clone()
                        } else {
                            let short: String = w.description.chars().take(220).collect();
                            format!("{short}…")
                        };
                        let desc_w = (width - 24.0).max(120.0);
                        if let Some(secs) = paint_timestamped_text(ui, &shown, desc_w, !is_live, "yt-desc-ts") {
                            app.actions.push(Action::Seek(secs as f32));
                        }
                        if char_count > 220 {
                            ui.add_space(4.0);
                            let toggle_lbl = if app.yt.desc_expanded { crate::tr!("yt-show-less") } else { crate::tr!("yt-show-more") };
                            if ui.add(egui::Button::new(RichText::new(toggle_lbl).font(theme::semibold(12.0)).color(theme::text())).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                app.yt.desc_expanded = !app.yt.desc_expanded;
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new(crate::tr!("yt-shortcuts-hint")).font(theme::regular(11.0)).color(theme::text_faint()));
                });
            ui.add_space(16.0);
        }
    }

    // Full YouTube Comments inline for VOD, or inline Live Chat on narrow screens.
    if inline_chat {
        live_chat_panel(app, ui, &track.id, width, now);
    } else if !is_live {
        super::comments::inline(app, ui);
    }
}

fn live_chat_panel(app: &mut App, ui: &mut Ui, video_id: &str, width: f32, now: f64) {
    // Convert negative delay marker from `on_live_chat` into an absolute egui time target.
    if app.yt.chat_next_poll < 0.0 {
        let wait = (-app.yt.chat_next_poll).clamp(2.0, 12.0);
        app.yt.chat_next_poll = now + wait;
    }
    if !app.yt.chat_collapsed
        && app.yt.chat_for.as_deref() == Some(video_id)
        && !app.yt.chat_in_flight
        && let Some(tok) = app.yt.chat_continuation.clone()
    {
        if now >= app.yt.chat_next_poll {
            app.yt.chat_in_flight = true;
            app.yt.chat_next_poll = now + 4.0;
            app.backend.request(Req::YouTubeLiveChat { video_id: video_id.to_owned(), continuation: tok });
        } else {
            let left = (app.yt.chat_next_poll - now).max(0.1);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
    }

    egui::Frame::new()
        .fill(theme::glass(0.05))
        .stroke(egui::Stroke::new(1.0, theme::glass(0.10)))
        .corner_radius(theme::corner(12.0))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_width((width - 24.0).max(160.0));
            ui.horizontal(|ui| {
                ui.painter().circle_filled(pos2(ui.cursor().left() + 4.0, ui.cursor().center().y), 3.5, Color32::from_rgb(0xE0, 0x24, 0x24));
                ui.add_space(12.0);
                ui.label(RichText::new(crate::tr!("yt-live-chat")).font(theme::semibold(14.0)).color(theme::text()));
                if !app.yt.chat_collapsed && app.yt.chat_in_flight {
                    ui.add_space(6.0);
                    ui.spinner();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if app.yt.chat_collapsed { crate::tr!("yt-show-chat") } else { crate::tr!("yt-hide-chat") };
                    if ui
                        .add(egui::Button::new(RichText::new(lbl).font(theme::semibold(11.5)).color(theme::text_dim())).frame(false))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        app.yt.chat_collapsed = !app.yt.chat_collapsed;
                    }
                });
            });
            if app.yt.chat_collapsed {
                return;
            }
            ui.add_space(8.0);

            if app.yt.chat_messages.is_empty() {
                let msg = if app.yt.watch_loading {
                    crate::tr!("yt-loading")
                } else if app.yt.chat_continuation.is_none() && !app.yt.chat_in_flight {
                    crate::tr!("yt-live-chat-off")
                } else {
                    crate::tr!("yt-live-chat-waiting")
                };
                ui.label(RichText::new(msg).font(theme::regular(12.5)).color(theme::text_dim()));
                return;
            }

            let msgs = app.yt.chat_messages.clone();
            egui::ScrollArea::vertical()
                .id_salt(("yt-live-chat", video_id))
                .max_height(360.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for m in msgs.iter() {
                        ui.horizontal_top(|ui| {
                            let (av_r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                            if let Some(url) = &m.avatar {
                                paint_cover(ui, av_r, &[Thumb { url: url.clone(), width: 48, height: 48 }], 11.0, 1.0);
                            } else {
                                ui.painter().circle_filled(av_r.center(), 11.0, theme::glass(0.10));
                            }
                            ui.add_space(6.0);
                            let name_color = if m.is_owner {
                                Color32::from_rgb(0xFF, 0xC8, 0x3D)
                            } else if m.is_mod {
                                Color32::from_rgb(0x5E, 0x84, 0xF1)
                            } else {
                                theme::text_dim()
                            };
                            let mut line = egui::text::LayoutJob::default();
                            line.append(&m.author, 0.0, egui::TextFormat { font_id: theme::semibold(12.0), color: name_color, ..Default::default() });
                            if let Some(paid) = &m.paid {
                                line.append(&format!(" [{paid}]"), 0.0, egui::TextFormat { font_id: theme::semibold(11.5), color: Color32::from_rgb(0xFF, 0xC8, 0x3D), ..Default::default() });
                            }
                            if !m.text.is_empty() {
                                line.append(&format!("  {}", m.text), 0.0, egui::TextFormat { font_id: theme::regular(12.5), color: theme::text(), ..Default::default() });
                            }
                            ui.add(egui::Label::new(line).wrap());
                        });
                        ui.add_space(5.0);
                    }
                });
        });
}

fn paint_timestamped_text(ui: &mut Ui, text: &str, max_width: f32, seekable: bool, salt: &str) -> Option<u32> {
    let ts_color = if theme::light() { Color32::from_rgb(0x06, 0x5F, 0xD4) } else { Color32::from_rgb(0x3E, 0xA6, 0xFF) };
    let fmt = |font, color| egui::TextFormat { font_id: font, color, line_height: Some(18.0), ..Default::default() };
    let mut job = egui::text::LayoutJob::default();
    let mut ts_spans: Vec<(std::ops::Range<usize>, u32)> = Vec::new();
    let mut char_idx = 0usize;
    if seekable {
        for part in split_timestamps(text) {
            match part {
                TextPart::Text(t) => {
                    job.append(t, 0.0, fmt(theme::regular(12.5), theme::text_dim()));
                    char_idx += t.chars().count();
                }
                TextPart::Timestamp(t, secs) => {
                    let len = t.chars().count();
                    job.append(t, 0.0, fmt(theme::semibold(12.5), ts_color));
                    ts_spans.push((char_idx..char_idx + len, secs));
                    char_idx += len;
                }
            }
        }
    } else {
        job.append(text, 0.0, fmt(theme::regular(12.5), theme::text_dim()));
    }
    job.wrap.max_width = max_width;
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let (rect, _) = ui.allocate_exact_size(vec2(max_width.min(galley.size().x.max(1.0)), galley.size().y), Sense::hover());
    ui.painter().galley(rect.min, galley.clone(), theme::text_dim());
    let mut clicked_secs = None;
    for (idx, (range, secs)) in ts_spans.iter().enumerate() {
        let mut start_c = egui::text::CCursor::new(range.start);
        start_c.prefer_next_row = true;
        let start_r = galley.pos_from_cursor(start_c);
        let end_r = galley.pos_from_cursor(egui::text::CCursor::new(range.end));
        if (end_r.min.x - start_r.min.x).abs() < 2.0 && (end_r.min.y - start_r.min.y).abs() < 2.0 {
            continue;
        }
        let ts_rect = if (start_r.min.y - end_r.min.y).abs() < 2.0 {
            Rect::from_min_max(rect.min + start_r.min.to_vec2(), rect.min + end_r.max.to_vec2())
        } else {
            Rect::from_min_max(rect.min + start_r.min.to_vec2(), pos2(rect.min.x + galley.size().x, rect.min.y + start_r.max.y))
        };
        let tresp = ui
            .interact(ts_rect.expand2(vec2(1.0, 1.0)), ui.scope_id().with((salt, idx)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if tresp.hovered() {
            ui.painter().hline(ts_rect.x_range(), ts_rect.bottom() - 1.0, egui::Stroke::new(1.0, ts_color));
        }
        if tresp.clicked() {
            clicked_secs = Some(*secs);
        }
    }
    clicked_secs
}

fn watch_playlist_queue_box(app: &mut App, ui: &mut Ui, video_id: &str, width: f32) {
    if app.yt.playlist_queue.is_empty() {
        return;
    }
    let total = app.yt.playlist_queue.len();
    let cur_idx = app.yt.playlist_queue.iter().position(|v| v.id == video_id);
    let mut play_pick: Option<YtVideo> = None;
    let mut clear_queue = false;

    egui::Frame::new()
        .fill(theme::glass(0.05))
        .stroke(egui::Stroke::new(1.0, theme::glass(0.10)))
        .corner_radius(theme::corner(12.0))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width((width - 20.0).max(160.0));
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                icon_at(ui, ir.center(), icon::LIST_MUSIC, 14.0, theme::text());
                let pos_text = match cur_idx {
                    Some(i) => format!("{} · {}/{}", crate::tr!("yt-queue"), i + 1, total),
                    None => format!("{} · {total}", crate::tr!("yt-queue")),
                };
                ui.label(RichText::new(pos_text).font(theme::semibold(13.5)).color(theme::text()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::icon_button(ui, icon::X, 13.0, crate::tr!("ui-close"), false).clicked() {
                        clear_queue = true;
                    }
                    let chev = if app.yt.playlist_queue_collapsed { icon::CHEVRON_DOWN } else { icon::CHEVRON_UP };
                    if widgets::icon_button(ui, chev, 13.0, crate::tr!("yt-queue"), false).clicked() {
                        app.yt.playlist_queue_collapsed = !app.yt.playlist_queue_collapsed;
                    }
                });
            });
            if app.yt.playlist_queue_collapsed {
                return;
            }
            ui.add_space(6.0);
            let inner_w = (width - 26.0).max(150.0);
            egui::ScrollArea::vertical()
                .id_salt(("yt-watch-pl-queue", total))
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (idx, v) in app.yt.playlist_queue.iter().enumerate() {
                        let active = v.id == video_id;
                        let row_h = 54.0;
                        let (rect, resp) = ui.allocate_exact_size(vec2(inner_w, row_h), Sense::click());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if active {
                            ui.painter().rect_filled(rect, 8.0, theme::glass(0.12));
                        } else if resp.hovered() {
                            ui.painter().rect_filled(rect, 8.0, theme::glass(0.07));
                        }
                        let idx_x = rect.left() + 4.0;
                        if active {
                            icon_at(ui, pos2(idx_x + 8.0, rect.center().y), icon::PLAY, 11.0, Color32::from_rgb(0xFF, 0x2E, 0x2E));
                        } else {
                            text_at(ui, pos2(idx_x, rect.center().y - 6.0), &(idx + 1).to_string(), theme::regular(11.0), theme::text_faint(), 18.0);
                        }
                        let thumb_r = Rect::from_min_size(pos2(rect.left() + 24.0, rect.top() + 4.0), vec2(82.0, row_h - 8.0));
                        paint_yt_thumb(ui, thumb_r, &v.thumbs, theme::corner(5.0), 1.0);
                        paint_thumb_badge(ui, thumb_r, v, true);
                        let tx = thumb_r.right() + 8.0;
                        let tw = (rect.right() - tx - 6.0).max(40.0);
                        text_at(ui, pos2(tx, rect.top() + 8.0), &v.title, theme::semibold(12.0), theme::text(), tw);
                        text_at(ui, pos2(tx, rect.top() + 28.0), &v.channel, theme::regular(11.0), theme::text_dim(), tw);
                        if resp.clicked() && !active {
                            play_pick = Some(v.clone());
                        }
                    }
                });
        });
    ui.add_space(12.0);

    if clear_queue {
        app.yt.playlist_queue.clear();
    } else if let Some(video) = play_pick {
        app.actions.push(Action::PlayYouTube { video, pip: false });
    }
}

fn watch_related_column(app: &mut App, ui: &mut Ui, video_id: &str, width: f32) {
    watch_playlist_queue_box(app, ui, video_id, width);
    ui.horizontal(|ui| {
        ui.label(RichText::new(crate::tr!("ui-up-next")).font(theme::semibold(15.0)).color(theme::text()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if chip_btn(ui, crate::tr!("yt-autoplay"), app.yt.autoplay, None).clicked() {
                app.yt.autoplay = !app.yt.autoplay;
            }
        });
    });
    ui.add_space(10.0);

    if app.yt.watch_loading && app.yt.watch_info.is_none() {
        loading_row(ui);
        return;
    }

    let watch = app.yt.watch_info.clone();
    let Some(watch) = watch else {
        ui.label(RichText::new(crate::tr!("nav-empty")).font(theme::regular(12.5)).color(theme::text_dim()));
        return;
    };
    let related = &watch.related;
    let cont = watch.related_continuation.clone();
    if related.is_empty() {
        ui.label(RichText::new(crate::tr!("nav-empty")).font(theme::regular(12.5)).color(theme::text_dim()));
        return;
    }

    let accent = app.accent_color();
    let mut play: Option<(YtVideo, bool)> = None;
    let mut open_ch: Option<String> = None;
    for v in related {
        if let Some(ev) = related_row(ui, v, width, accent) {
            match ev {
                RowEvent::Play(pip) => play = Some((v.clone(), pip)),
                RowEvent::Channel(cid) => open_ch = Some(cid),
            }
        }
        ui.add_space(8.0);
    }
    if let Some((video, pip)) = play {
        app.actions.push(Action::PlayYouTube { video, pip });
    }
    if let Some(cid) = open_ch {
        app.yt.open_channel(&cid, &app.backend);
    }
    if let Some(token) = cont
        && load_more_sentinel(ui, app.yt.related_loading_more)
    {
        app.yt.related_loading_more = true;
        app.backend.request(Req::YouTubeRelatedMore {
            video_id: video_id.to_owned(),
            continuation: token,
        });
    }
}

enum RowEvent {
    Play(bool),
    Channel(String),
}

fn related_row(ui: &mut Ui, v: &YtVideo, width: f32, accent: Color32) -> Option<RowEvent> {
    let row_h = 84.0;
    let thumb_w = 148.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-rel-h"), over, 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect.expand2(vec2(4.0, 2.0)), 8.0, theme::glass(0.08 * h));
    }

    let thumb_rect = Rect::from_min_size(rect.min, vec2(thumb_w, row_h));
    let r = theme::corner(8.0);
    paint_yt_thumb(ui, thumb_rect, &v.thumbs, r, 1.0 + 0.03 * h);
    paint_progress_bar(ui.painter(), thumb_rect, v.percent_watched);
    paint_thumb_badge(ui, thumb_rect, v, true);

    let mut pip_clicked = false;
    if h > 0.01 {
        let pip_r = Rect::from_min_max(pos2(thumb_rect.right() - 28.0, thumb_rect.top() + 5.0), pos2(thumb_rect.right() - 5.0, thumb_rect.top() + 27.0));
        let presp = named(ui.interact(pip_r, resp.id.with("rel-pip"), Sense::click()), crate::tr!("yt-mini-pip"))
            .on_hover_text(crate::tr!("yt-mini-pip"))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let bg = if presp.hovered() { accent } else { Color32::from_black_alpha(195) };
        ui.painter().rect_filled(pip_r, 5.0, bg.gamma_multiply(h));
        icon_at(ui, pip_r.center(), icon::PICTURE_IN_PICTURE, 12.0, Color32::WHITE.gamma_multiply(h));
        if presp.clicked() {
            pip_clicked = true;
        }
    }

    let tx = thumb_rect.right() + 10.0;
    let tw = (rect.right() - tx).max(40.0);
    let mut job = egui::text::LayoutJob::simple(v.title.clone(), theme::semibold(12.5), theme::text(), tw);
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = false;
    job.wrap.overflow_character = Some('…');
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(pos2(tx, rect.top() + 2.0), g, theme::text());

    let mut ch_clicked = false;
    if !v.channel.is_empty() {
        let cg = widgets::galley(ui, &v.channel, theme::regular(11.5), theme::text_dim(), tw);
        let cr = Rect::from_min_size(pos2(tx, rect.top() + 38.0), vec2(cg.size().x.min(tw), cg.size().y));
        if v.channel_id.is_some() {
            let cresp = ui.interact(cr, resp.id.with("rel-ch"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let fg = if cresp.hovered() { theme::text() } else { theme::text_dim() };
            ui.painter().galley(cr.min, widgets::galley(ui, &v.channel, theme::regular(11.5), fg, tw), fg);
            if cresp.clicked() {
                ch_clicked = true;
            }
        } else {
            ui.painter().galley(cr.min, cg, theme::text_dim());
        }
    }
    if !v.meta.is_empty() {
        text_at(ui, pos2(tx, rect.top() + 55.0), &v.meta, theme::regular(11.0), theme::text_faint(), tw);
    }

    if pip_clicked {
        Some(RowEvent::Play(true))
    } else if ch_clicked && let Some(cid) = &v.channel_id {
        Some(RowEvent::Channel(cid.clone()))
    } else if resp.clicked() {
        Some(RowEvent::Play(ui.input(|i| i.modifiers.shift)))
    } else {
        None
    }
}

fn playlist_video_row(ui: &mut Ui, index: usize, v: &YtVideo, width: f32, accent: Color32) -> Option<RowEvent> {
    let row_h = 72.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-plv-h"), over, 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect, 8.0, theme::glass(0.07 * h));
    }
    let num_w = 28.0;
    text_at(ui, pos2(rect.left() + 6.0, rect.center().y - 7.0), &index.to_string(), theme::regular(12.5), theme::text_faint(), num_w);
    let thumb_rect = Rect::from_min_size(pos2(rect.left() + num_w, rect.top() + 4.0), vec2(114.0, row_h - 8.0));
    paint_yt_thumb(ui, thumb_rect, &v.thumbs, theme::corner(6.0), 1.0 + 0.02 * h);
    paint_progress_bar(ui.painter(), thumb_rect, v.percent_watched);
    paint_thumb_badge(ui, thumb_rect, v, true);

    let tx = thumb_rect.right() + 12.0;
    let tw = (rect.right() - tx - 40.0).max(60.0);
    text_at(ui, pos2(tx, rect.top() + 12.0), &v.title, theme::semibold(13.5), theme::text(), tw);
    let sub = if v.meta.is_empty() {
        v.channel.clone()
    } else if v.channel.is_empty() {
        v.meta.clone()
    } else {
        format!("{} · {}", v.channel, v.meta)
    };
    text_at(ui, pos2(tx, rect.top() + 34.0), &sub, theme::regular(12.0), theme::text_dim(), tw);

    let mut pip_clicked = false;
    if h > 0.01 {
        let pip_r = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), Vec2::splat(26.0));
        let presp = named(ui.interact(pip_r, resp.id.with("plv-pip"), Sense::click()), crate::tr!("yt-mini-pip"))
            .on_hover_text(crate::tr!("yt-mini-pip"))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let bg = if presp.hovered() { accent } else { theme::glass(0.18) };
        ui.painter().rect_filled(pip_r, 6.0, bg.gamma_multiply(h));
        icon_at(ui, pip_r.center(), icon::PICTURE_IN_PICTURE, 13.0, Color32::WHITE.gamma_multiply(h));
        if presp.clicked() {
            pip_clicked = true;
        }
    }

    if pip_clicked {
        Some(RowEvent::Play(true))
    } else if resp.clicked() {
        Some(RowEvent::Play(ui.input(|i| i.modifiers.shift)))
    } else {
        None
    }
}

// ------------------------------------------------------------------ Shared Cards & Helpers

fn video_grid(app: &mut App, ui: &mut Ui, videos: &[YtVideo], avail: f32) {
    let gap = 16.0;
    let cols = ((avail + gap) / (260.0 + gap)).floor().clamp(1.0, 4.0) as usize;
    let card_w = ((avail - gap * (cols - 1) as f32) / cols as f32).max(180.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let card_h = thumb_h + 74.0;

    let playing_id = app.current_id().map(str::to_owned);
    let accent = app.accent_color();
    let mut play: Option<(YtVideo, bool)> = None;
    let mut open_ch: Option<String> = None;

    for row in videos.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for v in row {
                let is_playing = playing_id.as_deref() == Some(v.id.as_str());
                if let Some(ev) = video_card(ui, v, vec2(card_w, card_h), thumb_h, is_playing, accent) {
                    match ev {
                        RowEvent::Play(pip) => play = Some((v.clone(), pip)),
                        RowEvent::Channel(cid) => open_ch = Some(cid),
                    }
                }
            }
        });
        ui.add_space(14.0);
    }

    if let Some((video, pip)) = play {
        app.actions.push(Action::PlayYouTube { video, pip });
    }
    if let Some(cid) = open_ch {
        app.yt.open_channel(&cid, &app.backend);
    }
}

fn channel_row_card(app: &mut App, ui: &mut Ui, ch: &YtChannelCard, width: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 64.0), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let resp = named(resp, &ch.name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-ch-h"), resp.hovered(), 0.12);
    ui.painter().rect_filled(rect, theme::corner(10.0), theme::glass(0.05 + 0.06 * h));

    let av_r = Rect::from_center_size(pos2(rect.left() + 34.0, rect.center().y), Vec2::splat(44.0));
    if let Some(url) = &ch.avatar {
        paint_cover(ui, av_r, &[Thumb { url: url.clone(), width: 88, height: 88 }], 22.0, 1.0);
    } else {
        ui.painter().circle_filled(av_r.center(), 22.0, theme::glass(0.10));
        icon_at(ui, av_r.center(), icon::USER, 18.0, theme::text_dim());
    }
    let tx = av_r.right() + 14.0;
    let tw = (rect.right() - tx - 16.0).max(60.0);
    text_at(ui, pos2(tx, rect.top() + 12.0), &ch.name, theme::semibold(14.5), theme::text(), tw);
    let meta: Vec<&str> = [ch.handle.as_str(), ch.subscribers.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    if !meta.is_empty() {
        text_at(ui, pos2(tx, rect.top() + 34.0), &meta.join(" · "), theme::regular(12.0), theme::text_dim(), tw);
    }
    if resp.clicked() {
        app.yt.open_channel(&ch.id, &app.backend);
    }
}

fn playlist_grid(app: &mut App, ui: &mut Ui, playlists: &[YtPlaylistCard], avail: f32) {
    let gap = 16.0;
    let cols = ((avail + gap) / (240.0 + gap)).floor().clamp(1.0, 4.0) as usize;
    let card_w = ((avail - gap * (cols - 1) as f32) / cols as f32).max(170.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let card_h = thumb_h + 52.0;
    let mut open_pid: Option<String> = None;

    for row in playlists.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for p in row {
                let (rect, resp) = ui.allocate_exact_size(vec2(card_w, card_h), Sense::click());
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let resp = named(resp, &p.title).on_hover_cursor(egui::CursorIcon::PointingHand);
                let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-pl-h"), resp.hovered(), 0.12);
                let thumb_rect = Rect::from_min_size(rect.min, vec2(card_w, thumb_h));
                paint_yt_thumb(ui, thumb_rect, &p.thumbs, theme::corner(10.0), 1.0 + 0.03 * h);
                if !p.video_count.is_empty() {
                    let g = widgets::galley(ui, &p.video_count, theme::semibold(10.5), Color32::WHITE, 120.0);
                    let bw = g.size().x + 12.0;
                    let badge = Rect::from_min_max(pos2(thumb_rect.right() - bw - 8.0, thumb_rect.bottom() - 24.0), pos2(thumb_rect.right() - 8.0, thumb_rect.bottom() - 6.0));
                    ui.painter().rect_filled(badge, 4.0, Color32::from_black_alpha(205));
                    ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
                }
                text_at(ui, pos2(rect.left(), thumb_rect.bottom() + 7.0), &p.title, theme::semibold(13.0), theme::text(), card_w);
                if !p.channel.is_empty() {
                    text_at(ui, pos2(rect.left(), thumb_rect.bottom() + 26.0), &p.channel, theme::regular(11.5), theme::text_dim(), card_w);
                }
                if resp.clicked() {
                    open_pid = Some(p.id.clone());
                }
            }
        });
        ui.add_space(12.0);
    }
    if let Some(pid) = open_pid {
        app.yt.open_playlist(&pid, &app.backend);
    }
}

/// Auto-triggers when scrolled near the bottom, with a manual "Load more" fallback button.
fn load_more_sentinel(ui: &mut Ui, loading_more: bool) -> bool {
    ui.add_space(8.0);
    if loading_more {
        loading_row(ui);
        return false;
    }
    let rect = ui.allocate_space(vec2(ui.available_width(), 4.0)).1;
    let visible = ui.is_rect_visible(rect.expand2(vec2(0.0, 260.0)));
    let clicked = widgets::pill(ui, crate::tr!("yt-load-more"), None, false).clicked();
    visible || clicked
}

fn loading_row(ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.spinner();
        ui.add_space(8.0);
        ui.label(RichText::new(crate::tr!("yt-loading")).font(theme::regular(13.5)).color(theme::text_dim()));
    });
}

fn overlay_icon_btn(ui: &mut Ui, glyph: char, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let resp = named(resp, tip).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().circle_filled(rect.center(), 14.0, Color32::from_white_alpha(38));
    }
    icon_at(ui, rect.center(), glyph, 16.0, Color32::WHITE);
    resp
}

fn overlay_pill_btn(ui: &mut Ui, label: &str, tip: &str) -> egui::Response {
    let g = widgets::galley(ui, label, theme::semibold(11.5), Color32::WHITE, 80.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 14.0, 24.0), Sense::click());
    let resp = named(resp, tip).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.painter().rect_filled(rect, 12.0, Color32::from_white_alpha(if resp.hovered() { 48 } else { 26 }));
    ui.painter().galley(rect.center() - g.size() / 2.0, g, Color32::WHITE);
    resp
}

fn paint_progress_bar(painter: &egui::Painter, thumb_rect: Rect, percent: Option<f32>) {
    let Some(p) = percent.filter(|&p| p > 0.02) else { return };
    let h = 3.0;
    let bg = Rect::from_min_max(pos2(thumb_rect.left(), thumb_rect.bottom() - h), thumb_rect.max);
    painter.rect_filled(bg, 0.0, Color32::from_white_alpha(80));
    let fg = Rect::from_min_size(bg.min, vec2(bg.width() * p.clamp(0.0, 1.0), h));
    painter.rect_filled(fg, 0.0, Color32::from_rgb(0xFF, 0x2E, 0x2E));
}

fn paint_thumb_badge(ui: &Ui, thumb_rect: Rect, v: &YtVideo, compact: bool) {
    let bottom_pad = if v.percent_watched.is_some() { 7.0 } else { 5.0 };
    if v.is_live {
        let w = if compact { 44.0 } else { 52.0 };
        let badge = Rect::from_min_max(
            pos2(thumb_rect.right() - w - 6.0, thumb_rect.bottom() - 20.0 - bottom_pad + 3.0),
            pos2(thumb_rect.right() - 6.0, thumb_rect.bottom() - bottom_pad),
        );
        ui.painter().rect_filled(badge, 4.0, Color32::from_rgb(0xE0, 0x24, 0x24));
        let lbl = if compact { "LIVE" } else { "● LIVE" };
        let g = widgets::galley(ui, lbl, theme::semibold(if compact { 9.5 } else { 10.0 }), Color32::WHITE, badge.width());
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    } else if !v.duration_text.is_empty() {
        let g = widgets::galley(ui, &v.duration_text, theme::semibold(if compact { 10.0 } else { 10.5 }), Color32::WHITE, 80.0);
        let bw = g.size().x + if compact { 8.0 } else { 10.0 };
        let badge = Rect::from_min_max(
            pos2(thumb_rect.right() - bw - 6.0, thumb_rect.bottom() - 19.0 - bottom_pad + 3.0),
            pos2(thumb_rect.right() - 6.0, thumb_rect.bottom() - bottom_pad),
        );
        ui.painter().rect_filled(badge, 4.0, Color32::from_black_alpha(200));
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    }
}

/// YouTube Web-style card with viewport culling, lightweight thumbnail, watched progress bar,
/// channel avatar, clickable channel name, hover Play overlay, and 1-click Mini PiP button.
fn video_card(ui: &mut Ui, v: &YtVideo, size: Vec2, thumb_h: f32, playing: bool, accent: Color32) -> Option<RowEvent> {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-h"), over, 0.14);

    let thumb_rect = Rect::from_min_size(rect.min, vec2(size.x, thumb_h));
    let radius = theme::corner(10.0);
    paint_yt_thumb(ui, thumb_rect, &v.thumbs, radius, 1.0 + 0.03 * h);
    paint_progress_bar(ui.painter(), thumb_rect, v.percent_watched);
    if playing {
        ui.painter().rect_stroke(thumb_rect, radius, egui::Stroke::new(2.0, accent), egui::StrokeKind::Inside);
    }
    paint_thumb_badge(ui, thumb_rect, v, false);

    // Hover dim + center play icon + top-right "PiP" quick button.
    let mut pip_clicked = false;
    if h > 0.01 {
        ui.painter().rect_filled(thumb_rect, radius, Color32::from_black_alpha((75.0 * h) as u8));
        ui.painter().circle_filled(thumb_rect.center(), 20.0, Color32::from_black_alpha((165.0 * h) as u8));
        icon_at(ui, thumb_rect.center() + vec2(1.5, 0.0), icon::PLAY, 16.0, Color32::WHITE.gamma_multiply(h));

        let pip_rect = Rect::from_min_max(pos2(thumb_rect.right() - 66.0, thumb_rect.top() + 8.0), pos2(thumb_rect.right() - 8.0, thumb_rect.top() + 32.0));
        let presp = named(ui.interact(pip_rect, resp.id.with("yt-pip"), Sense::click()), crate::tr!("yt-mini-pip"))
            .on_hover_text(crate::tr!("yt-mini-pip"))
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let ph = theme::anim_bool(ui.ctx(), presp.id.with("h"), presp.hovered(), 0.12);
        let bg = if ph > 0.0 {
            theme::lerp_color(Color32::from_black_alpha(190), accent, ph * 0.85)
        } else {
            Color32::from_black_alpha(190)
        };
        ui.painter().rect_filled(pip_rect, 6.0, bg.gamma_multiply(h));
        icon_at(ui, pos2(pip_rect.left() + 13.0, pip_rect.center().y), icon::PICTURE_IN_PICTURE, 12.0, Color32::WHITE.gamma_multiply(h));
        let pg = widgets::galley(ui, "PiP", theme::semibold(11.0), Color32::WHITE.gamma_multiply(h), 40.0);
        ui.painter().galley(pos2(pip_rect.left() + 26.0, pip_rect.center().y - pg.size().y / 2.0), pg, Color32::WHITE.gamma_multiply(h));
        if presp.clicked() {
            pip_clicked = true;
        }
    }

    // Footer: optional round channel avatar on left + 2-line title + clickable channel + meta.
    let y = thumb_rect.bottom() + 9.0;
    let mut ch_clicked = false;
    let has_avatar = v.channel_avatar.is_some();
    let tx = if has_avatar {
        let av_r = Rect::from_min_size(pos2(rect.left(), y + 1.0), Vec2::splat(32.0));
        if let Some(url) = &v.channel_avatar {
            paint_cover(ui, av_r, &[Thumb { url: url.clone(), width: 68, height: 68 }], 16.0, 1.0);
        }
        if v.channel_id.is_some()
            && ui.interact(av_r, resp.id.with("yt-av"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
        {
            ch_clicked = true;
        }
        rect.left() + 42.0
    } else {
        rect.left()
    };
    let tw = (rect.right() - tx).max(40.0);
    let title_color = if playing { accent } else { theme::text() };
    let mut job = egui::text::LayoutJob::simple(v.title.clone(), theme::semibold(13.0), title_color, tw);
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = false;
    job.wrap.overflow_character = Some('…');
    let title_galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(pos2(tx, y), title_galley, title_color);

    let sub_y = y + 36.0;
    if !v.channel.is_empty() {
        let cg = widgets::galley(ui, &v.channel, theme::regular(11.5), theme::text_dim(), tw);
        let cr = Rect::from_min_size(pos2(tx, sub_y), vec2(cg.size().x.min(tw), cg.size().y));
        if v.channel_id.is_some() {
            let cresp = ui.interact(cr, resp.id.with("yt-ch"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let fg = if cresp.hovered() { theme::text() } else { theme::text_dim() };
            ui.painter().galley(cr.min, widgets::galley(ui, &v.channel, theme::regular(11.5), fg, tw), fg);
            if cresp.clicked() {
                ch_clicked = true;
            }
        } else {
            ui.painter().galley(cr.min, cg, theme::text_dim());
        }
    }
    if !v.meta.is_empty() {
        text_at(ui, pos2(tx, sub_y + 15.0), &v.meta, theme::regular(11.0), theme::text_faint(), tw);
    }

    if pip_clicked {
        Some(RowEvent::Play(true))
    } else if ch_clicked && let Some(cid) = &v.channel_id {
        Some(RowEvent::Channel(cid.clone()))
    } else if resp.clicked() {
        Some(RowEvent::Play(ui.input(|i| i.modifiers.shift)))
    } else {
        None
    }
}

/// Compact pill chip with optional leading colored dot.
fn chip_btn(ui: &mut Ui, label: &str, active: bool, dot: Option<Color32>) -> egui::Response {
    let g = widgets::galley(ui, label, theme::semibold(12.0), theme::text(), 220.0);
    let dot_w = if dot.is_some() { 11.0 } else { 0.0 };
    let size = vec2(g.size().x + dot_w + 20.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.12);
    let fill = if active {
        theme::text()
    } else {
        theme::glass(0.08 + 0.08 * h)
    };
    let fg = if active { theme::on_text() } else { theme::text() };
    ui.painter().rect_filled(rect, 14.0, fill);
    let mut x = rect.left() + 10.0;
    if let Some(c) = dot {
        ui.painter().circle_filled(pos2(x + 3.0, rect.center().y), 3.2, c);
        x += dot_w;
    }
    let g = widgets::galley(ui, label, theme::semibold(12.0), fg, size.x);
    ui.painter().galley(pos2(x, rect.center().y - g.size().y / 2.0), g, fg);
    resp
}

/// Shared red `● LIVE` badge painter (used on the YouTube page, Now playing, and PiP).
pub(super) fn live_pill(painter: &egui::Painter, left_center: egui::Pos2) {
    let badge = Rect::from_min_size(pos2(left_center.x, left_center.y - 10.0), vec2(48.0, 20.0));
    painter.rect_filled(badge, 5.0, Color32::from_rgb(0xE0, 0x24, 0x24));
    painter.circle_filled(pos2(badge.left() + 10.0, badge.center().y), 3.0, Color32::WHITE);
    painter.text(pos2(badge.left() + 17.0, badge.center().y), Align2::LEFT_CENTER, "LIVE", theme::semibold(10.0), Color32::WHITE);
}

/// Draw crisp YouTube-style closed captions centered near the bottom of `stage`, lifted
/// `bottom_offset` logical pixels above its bottom edge. Reused by Watch page, fullscreen,
/// and Mini PiP.
pub(super) fn paint_subtitles(app: &App, ui: &Ui, stage: Rect, video_id: &str, pos_ms: u64, bottom_offset: f32) {
    let Some(text) = app.yt.active_subtitle(video_id, pos_ms) else { return };
    let font_size = (stage.width() * 0.028).clamp(12.0, 28.0);
    let max_w = (stage.width() * 0.86).max(120.0);
    let galley = widgets::galley(ui, text, theme::semibold(font_size), Color32::WHITE, max_w);
    let pad_x = (font_size * 0.55).round();
    let pad_y = (font_size * 0.25).round();
    let box_size = vec2(galley.size().x + pad_x * 2.0, galley.size().y + pad_y * 2.0);
    let center = pos2(stage.center().x, (stage.bottom() - bottom_offset - box_size.y / 2.0).max(stage.top() + box_size.y / 2.0 + 8.0));
    let bg = Rect::from_center_size(center, box_size);
    ui.painter().rect_filled(bg, 6.0, Color32::from_black_alpha(195));
    ui.painter().galley(bg.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// Subtitles / CC track picker popup anchored to `anchor`. Reused by Watch page, fullscreen, and Mini PiP.
pub(super) fn captions_popup(app: &mut App, anchor: &egui::Response, video_id: &str, align: egui::RectAlign, max_height: f32) {
    let mut pick_cc: Option<Option<String>> = None;
    let tracks_snap = app.yt.caption_tracks.clone();
    let active_key = app.yt.caption_key.clone();
    let loading_cc = app.yt.captions_loading || app.yt.caption_cues_loading;
    widgets::menu_popup(anchor).align(align).show(|ui| {
        widgets::menu_body(ui, 210.0);
        if super::pages::option_row(ui, crate::tr!("yt-subtitles-off"), active_key.is_none()).clicked() {
            pick_cc = Some(None);
            ui.close();
        }
        if loading_cc && tracks_snap.is_empty() {
            ui.label(RichText::new(crate::tr!("yt-subtitles-loading")).font(theme::regular(12.0)).color(theme::text_dim()));
        } else if tracks_snap.is_empty() {
            ui.label(RichText::new(crate::tr!("yt-subtitles-none")).font(theme::regular(12.0)).color(theme::text_faint()));
        } else {
            egui::ScrollArea::vertical()
                .id_salt("yt-captions-list")
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for t in &tracks_snap {
                        let k = t.key();
                        let lbl = if t.is_auto && !t.name.to_ascii_lowercase().contains("auto") {
                            crate::tr!("yt-subtitles-auto", name = t.name.as_str()).to_owned()
                        } else {
                            t.name.clone()
                        };
                        if super::pages::option_row(ui, &lbl, active_key.as_deref() == Some(k.as_str())).clicked() {
                            pick_cc = Some(Some(k));
                            ui.close();
                        }
                    }
                });
        }
    });
    if let Some(choice) = pick_cc {
        app.yt.select_caption(video_id, choice, &app.backend);
    }
}

/// YouTube Web-style floating bottom-right miniplayer inside the main window: lets the user
/// browse Home, Search, Subscriptions, Channels, or Playlists while keeping the active video
/// playing live in the corner with quick controls, expand-to-watch, pop-out OS PiP, and close.
pub fn floating_miniplayer(app: &mut App, ctx: &egui::Context, screen: Rect, under_bar: f32, now: f64) {
    let Some(track) = app.current().cloned() else { return };
    if !app.is_youtube_playing(&track.id) {
        return;
    }
    let is_live = app.is_live_playing(&track.id);

    // Pressing `I` outside text fields expands back to the Watch page (matching YouTube Web).
    if !ctx.egui_wants_keyboard_input()
        && ctx.input(|i| !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command && i.key_pressed(egui::Key::I))
    {
        app.page = super::Page::YouTube;
        app.yt.open_watch(&track.id, &app.backend);
        return;
    }

    let card_w = (screen.width() - 32.0).clamp(240.0, 356.0);
    let video_h = (card_w * 9.0 / 16.0).round();
    let footer_h = 54.0;
    let queue_items: Vec<YtVideo> = if !app.yt.playlist_queue.is_empty() {
        app.yt.playlist_queue.clone()
    } else {
        app.yt
            .watch_info
            .as_ref()
            .map(|w| w.related.clone())
            .unwrap_or_default()
    };
    let has_queue = !queue_items.is_empty();
    let margin = 16.0;
    let max_list_h = (screen.height() - under_bar - video_h - footer_h - 2.0 * margin - 30.0).clamp(50.0, 190.0);
    let list_h = if app.yt.miniplayer_queue_open && has_queue {
        (queue_items.len() as f32 * 50.0).min(max_list_h)
    } else {
        0.0
    };
    let drawer_h = if list_h > 0.0 { 30.0 + list_h } else { 0.0 };
    let card_h = drawer_h + video_h + footer_h;
    let pos = pos2(
        (screen.right() - card_w - margin).max(screen.left() + margin),
        (screen.bottom() - under_bar - card_h - margin).max(screen.top() + margin),
    );

    egui::Area::new(egui::Id::unique("yt-in-window-miniplayer"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            let frame = egui::Frame::new()
                .fill(theme::panel(0.98))
                .stroke(egui::Stroke::new(1.0, theme::glass(0.16)))
                .corner_radius(theme::corner(12.0))
                .shadow(egui::Shadow {
                    offset: [0, 6],
                    blur: 20,
                    spread: 0,
                    color: Color32::from_black_alpha(155),
                })
                .inner_margin(egui::Margin::ZERO);

            let mut expand_watch = false;
            let mut popout_pip = false;
            let mut dismiss = false;
            let mut play_from_drawer: Option<YtVideo> = None;

            frame.show(ui, |ui| {
                ui.set_width(card_w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // Optional collapsible Up Next / Playlist Queue drawer stacked directly above the video.
                if drawer_h > 0.0 {
                    let (hdr, _) = ui.allocate_exact_size(vec2(card_w, 30.0), Sense::hover());
                    text_at(
                        ui,
                        pos2(hdr.left() + 12.0, hdr.center().y - 7.0),
                        &format!("{} · {}", crate::tr!("ui-up-next"), queue_items.len()),
                        theme::semibold(12.0),
                        theme::text(),
                        card_w - 52.0,
                    );
                    let close_q = Rect::from_center_size(pos2(hdr.right() - 18.0, hdr.center().y), Vec2::splat(22.0));
                    let cq = named(ui.interact(close_q, ui.scope_id().with("yt-mp-q-close"), Sense::click()), crate::tr!("ui-close"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if cq.hovered() {
                        ui.painter().circle_filled(close_q.center(), 11.0, theme::glass(0.12));
                    }
                    icon_at(ui, close_q.center(), icon::X, 12.0, theme::text_dim());
                    if cq.clicked() {
                        app.yt.miniplayer_queue_open = false;
                    }
                    ui.painter().hline(hdr.x_range(), hdr.bottom(), egui::Stroke::new(1.0, theme::glass(0.10)));

                    egui::ScrollArea::vertical()
                        .id_salt("yt-mp-queue-scroll")
                        .max_height(list_h)
                        .show(ui, |ui| {
                            for v in &queue_items {
                                let active = v.id == track.id;
                                let (rr, rresp) = ui.allocate_exact_size(vec2(card_w, 50.0), Sense::click());
                                if !ui.is_rect_visible(rr) {
                                    continue;
                                }
                                let rresp = named(rresp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
                                if active {
                                    ui.painter().rect_filled(rr, 0.0, theme::glass(0.12));
                                } else if rresp.hovered() {
                                    ui.painter().rect_filled(rr, 0.0, theme::glass(0.07));
                                }
                                let tr = Rect::from_min_size(pos2(rr.left() + 10.0, rr.top() + 5.0), vec2(70.0, 40.0));
                                paint_yt_thumb(ui, tr, &v.thumbs, theme::corner(4.0), 1.0);
                                let tx = tr.right() + 8.0;
                                let tw = (rr.right() - tx - 10.0).max(40.0);
                                text_at(ui, pos2(tx, rr.top() + 8.0), &v.title, theme::semibold(11.5), theme::text(), tw);
                                text_at(ui, pos2(tx, rr.top() + 26.0), &v.channel, theme::regular(10.5), theme::text_dim(), tw);
                                if rresp.clicked() && !active {
                                    play_from_drawer = Some(v.clone());
                                }
                            }
                        });
                    ui.painter().hline(ui.max_rect().x_range(), ui.cursor().top(), egui::Stroke::new(1.0, theme::glass(0.12)));
                }

                // 16:9 live video stage.
                let (stage, vresp) = ui.allocate_exact_size(vec2(card_w, video_h), Sense::click());
                let top_radius = if drawer_h > 0.0 {
                    egui::CornerRadius::ZERO
                } else {
                    egui::CornerRadius { nw: 12, ne: 12, sw: 0, se: 0 }
                };
                ui.painter().rect_filled(stage, top_radius, Color32::BLACK);

                let tex = super::nowplaying::video_frame(app, ui.ctx(), &track);
                if let Some(tex) = &tex {
                    let size = tex.size_vec2();
                    let fit = size * (stage.width() / size.x).min(stage.height() / size.y);
                    egui::Image::from_texture((tex.id(), fit))
                        .corner_radius(top_radius)
                        .paint_at(ui, Rect::from_center_size(stage.center(), fit));
                } else {
                    paint_cover_wide(ui, stage, &track.thumbs, if drawer_h > 0.0 { 0.0 } else { 12.0 }, 1.0);
                    if app.buffering {
                        ui.painter().rect_filled(stage, top_radius, Color32::from_black_alpha(95));
                        let a = now as f32 * 6.0;
                        let c = stage.center();
                        let pts = (0..18)
                            .map(|i| c + vec2((a + i as f32 * 0.25).cos(), (a + i as f32 * 0.25).sin()) * 11.0)
                            .collect();
                        ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(pts, egui::epaint::PathStroke::new(2.0, Color32::WHITE))));
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
                    }
                }

                if is_live {
                    live_pill(ui.painter(), pos2(stage.left() + 8.0, stage.top() + 16.0));
                } else {
                    let pos_ms = app.audio.status.position_smooth().as_millis() as u64;
                    paint_subtitles(app, ui, stage, &track.id, pos_ms, 8.0);
                }

                let over_video = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| stage.contains(p));
                let reveal = theme::anim_bool(ui.ctx(), "yt-miniplayer-hover", over_video || !app.playing(), 0.14);
                let mut button_hit = false;

                if reveal > 0.01 {
                    ui.painter().rect_filled(stage, top_radius, Color32::from_black_alpha((115.0 * reveal) as u8));
                    let mut ov = ui.new_child(egui::UiBuilder::new().max_rect(stage));
                    ov.multiply_opacity(reveal);

                    // Top-left: Expand back to Watch page.
                    let exp_r = Rect::from_min_size(stage.min + vec2(8.0, 8.0), Vec2::splat(28.0));
                    let eresp = named(ov.interact(exp_r, ov.scope_id().with("yt-mp-exp"), Sense::click()), crate::tr!("yt-expand-watch"))
                        .on_hover_text(crate::tr!("player-with-shortcut", action = crate::tr!("yt-expand-watch"), key = "I"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if eresp.hovered() {
                        ov.painter().circle_filled(exp_r.center(), 14.0, Color32::from_black_alpha(150));
                    }
                    icon_at(&ov, exp_r.center(), icon::EXPAND, 14.0, Color32::WHITE);
                    if eresp.clicked() {
                        expand_watch = true;
                        button_hit = true;
                    }

                    // Top-right: Pop-out OS PiP + Close (`×`).
                    let close_r = Rect::from_min_size(pos2(stage.right() - 36.0, stage.top() + 8.0), Vec2::splat(28.0));
                    let cresp = named(ov.interact(close_r, ov.scope_id().with("yt-mp-close"), Sense::click()), crate::tr!("ui-close"))
                        .on_hover_text(crate::tr!("ui-close"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if cresp.hovered() {
                        ov.painter().circle_filled(close_r.center(), 14.0, Color32::from_black_alpha(150));
                    }
                    icon_at(&ov, close_r.center(), icon::X, 14.0, Color32::WHITE);
                    if cresp.clicked() {
                        dismiss = true;
                        button_hit = true;
                    }

                    let pip_r = Rect::from_min_size(pos2(close_r.left() - 32.0, stage.top() + 8.0), Vec2::splat(28.0));
                    let presp = named(ov.interact(pip_r, ov.scope_id().with("yt-mp-pip"), Sense::click()), crate::tr!("yt-popout-pip"))
                        .on_hover_text(crate::tr!("yt-popout-pip"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if presp.hovered() {
                        ov.painter().circle_filled(pip_r.center(), 14.0, Color32::from_black_alpha(150));
                    }
                    icon_at(&ov, pip_r.center(), icon::PICTURE_IN_PICTURE, 14.0, Color32::WHITE);
                    if presp.clicked() {
                        popout_pip = true;
                        button_hit = true;
                    }

                    // Center: Previous / Play-Pause / Next.
                    let c = stage.center();
                    let play_r = Rect::from_center_size(c, Vec2::splat(42.0));
                    let plresp = named(
                        ov.interact(play_r, ov.scope_id().with("yt-mp-play"), Sense::click()),
                        if app.playing() { crate::tr!("ui-pause") } else { crate::tr!("ui-play") },
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                    ov.painter().circle_filled(c, 21.0, Color32::from_black_alpha(if plresp.hovered() { 190 } else { 145 }));
                    icon_at(&ov, c, if app.playing() { icon::PAUSE } else { icon::PLAY }, 18.0, Color32::WHITE);
                    if plresp.clicked() {
                        app.toggle();
                        button_hit = true;
                    }

                    let prev_r = Rect::from_center_size(pos2(c.x - 48.0, c.y), Vec2::splat(30.0));
                    let prresp = named(ov.interact(prev_r, ov.scope_id().with("yt-mp-prev"), Sense::click()), crate::tr!("ui-previous"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if prresp.hovered() {
                        ov.painter().circle_filled(prev_r.center(), 15.0, Color32::from_black_alpha(150));
                    }
                    icon_at(&ov, prev_r.center(), icon::SKIP_BACK, 15.0, Color32::WHITE);
                    if prresp.clicked() {
                        app.prev();
                        button_hit = true;
                    }

                    let next_r = Rect::from_center_size(pos2(c.x + 48.0, c.y), Vec2::splat(30.0));
                    let nxresp = named(ov.interact(next_r, ov.scope_id().with("yt-mp-next"), Sense::click()), crate::tr!("ui-next"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if nxresp.hovered() {
                        ov.painter().circle_filled(next_r.center(), 15.0, Color32::from_black_alpha(150));
                    }
                    icon_at(&ov, next_r.center(), icon::SKIP_FORWARD, 15.0, Color32::WHITE);
                    if nxresp.clicked() {
                        app.next();
                        button_hit = true;
                    }
                }

                // Interactive YouTube Red progress bar along the bottom edge of the video.
                let seek_hit = Rect::from_min_max(pos2(stage.left(), stage.bottom() - 10.0), stage.max);
                if is_live {
                    let prog_r = Rect::from_min_max(pos2(stage.left(), stage.bottom() - 3.0), stage.max);
                    ui.painter().rect_filled(prog_r, 0.0, Color32::from_rgb(0xFF, 0x00, 0x33));
                } else {
                    let total = app.audio.status.duration().map(|d| d.as_secs_f32()).or(track.duration.map(|d| d as f32)).unwrap_or(0.0);
                    let p = app.audio.status.position_smooth().as_secs_f32();
                    let sresp = ui.interact(seek_hit, ui.scope_id().with("yt-mp-seek"), Sense::click_and_drag())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if sresp.hovered() || sresp.dragged() || sresp.drag_stopped() || sresp.clicked() {
                        button_hit = true;
                    }
                    let frac = if total > 0.0 {
                        app.yt.mini_scrub_frac.unwrap_or_else(|| (p / total).clamp(0.0, 1.0))
                    } else {
                        0.0
                    };
                    let active_seek = sresp.hovered() || sresp.dragged() || app.yt.mini_scrub_frac.is_some();
                    let bar_h = if active_seek { 5.0 } else { 3.0 };
                    let prog_r = Rect::from_min_max(pos2(stage.left(), stage.bottom() - bar_h), stage.max);
                    ui.painter().rect_filled(prog_r, 0.0, Color32::from_white_alpha(65));
                    let fill_w = prog_r.width() * frac;
                    ui.painter().rect_filled(Rect::from_min_size(prog_r.min, vec2(fill_w, bar_h)), 0.0, Color32::from_rgb(0xFF, 0x00, 0x33));
                    if active_seek {
                        ui.painter().circle_filled(pos2(prog_r.left() + fill_w, prog_r.center().y), 5.5, Color32::from_rgb(0xFF, 0x00, 0x33));
                        if let Some(hp) = sresp.hover_pos().or_else(|| sresp.interact_pointer_pos())
                            && total > 0.0
                        {
                            let hf = ((hp.x - prog_r.left()) / prog_r.width().max(1.0)).clamp(0.0, 1.0);
                            let tip = fmt_time((hf * total) as u32);
                            let g = widgets::galley(ui, &tip, theme::semibold(10.5), Color32::WHITE, 60.0);
                            let lo = prog_r.left() + g.size().x / 2.0 + 6.0;
                            let hi = prog_r.right() - g.size().x / 2.0 - 6.0;
                            let tx = if lo < hi { hp.x.clamp(lo, hi) } else { prog_r.center().x };
                            let pill = Rect::from_center_size(pos2(tx, prog_r.top() - 12.0), vec2(g.size().x + 10.0, 18.0));
                            ui.painter().rect_filled(pill, 4.0, Color32::from_black_alpha(215));
                            ui.painter().galley(pill.center() - g.size() / 2.0, g, Color32::WHITE);
                        }
                    }
                    if sresp.dragged() && total > 0.0 && let Some(pt) = sresp.interact_pointer_pos() {
                        app.yt.mini_scrub_frac = Some(((pt.x - prog_r.left()) / prog_r.width().max(1.0)).clamp(0.0, 1.0));
                    } else if sresp.drag_stopped() {
                        if let Some(f) = app.yt.mini_scrub_frac.take()
                            && total > 0.0
                        {
                            app.actions.push(Action::Seek(f * total));
                        }
                    } else if sresp.clicked() && total > 0.0 && let Some(pt) = sresp.interact_pointer_pos() {
                        let f = ((pt.x - prog_r.left()) / prog_r.width().max(1.0)).clamp(0.0, 1.0);
                        app.yt.mini_scrub_frac = None;
                        app.actions.push(Action::Seek(f * total));
                    }
                }

                if vresp.clicked() && !button_hit {
                    expand_watch = true;
                }

                // Bottom metadata strip: clickable to return to the Watch page, plus Queue toggle button.
                let (foot, fresp) = ui.allocate_exact_size(vec2(card_w, footer_h), Sense::click());
                let fresp = named(fresp, &track.title)
                    .on_hover_text(crate::tr!("yt-expand-watch"))
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let mut q_hit = false;
                if fresp.hovered() {
                    let bot_radius = egui::CornerRadius { nw: 0, ne: 0, sw: 12, se: 12 };
                    ui.painter().rect_filled(foot, bot_radius, theme::glass(0.06));
                }
                let reserve_right = if has_queue { 44.0 } else { 12.0 };
                let text_w = (foot.width() - 12.0 - reserve_right).max(40.0);
                let title = app
                    .yt
                    .watch_info
                    .as_ref()
                    .filter(|w| w.video_id == track.id && !w.title.is_empty())
                    .map_or(track.title.as_str(), |w| w.title.as_str());
                let channel = app
                    .yt
                    .watch_info
                    .as_ref()
                    .filter(|w| w.video_id == track.id && !w.channel.is_empty())
                    .map(|w| w.channel.clone())
                    .unwrap_or_else(|| track.artist_line());
                text_at(ui, pos2(foot.left() + 12.0, foot.top() + 9.0), title, theme::semibold(12.5), theme::text(), text_w);
                text_at(ui, pos2(foot.left() + 12.0, foot.top() + 28.0), &channel, theme::regular(11.5), theme::text_dim(), text_w);
                if has_queue {
                    let q_r = Rect::from_center_size(pos2(foot.right() - 22.0, foot.center().y), Vec2::splat(28.0));
                    let qresp = named(ui.interact(q_r, ui.scope_id().with("yt-mp-q-btn"), Sense::click()), crate::tr!("yt-queue"))
                        .on_hover_text(crate::tr!("yt-queue"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if app.yt.miniplayer_queue_open || qresp.hovered() {
                        ui.painter().circle_filled(q_r.center(), 14.0, theme::glass(if app.yt.miniplayer_queue_open { 0.16 } else { 0.10 }));
                    }
                    icon_at(
                        ui,
                        q_r.center(),
                        icon::LIST_MUSIC,
                        15.0,
                        if app.yt.miniplayer_queue_open { app.accent_color() } else { theme::text_dim() },
                    );
                    if qresp.clicked() {
                        app.yt.miniplayer_queue_open = !app.yt.miniplayer_queue_open;
                        q_hit = true;
                    }
                }
                if fresp.clicked() && !q_hit {
                    expand_watch = true;
                }
            });

            if let Some(video) = play_from_drawer {
                app.play_youtube_in_place(video, true);
            } else if expand_watch {
                app.page = super::Page::YouTube;
                app.yt.open_watch(&track.id, &app.backend);
            } else if popout_pip {
                app.page = super::Page::YouTube;
                app.yt.open_watch(&track.id, &app.backend);
                app.actions.push(Action::Mini(true));
            } else if dismiss {
                app.yt.miniplayer_dismissed = Some(track.id);
                if app.playing() {
                    app.toggle();
                }
            }
        });
}
