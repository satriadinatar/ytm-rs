//! Full YouTube experience inside `Page::YouTube`: Home feed with category chips,
//! Subscriptions, History, Search, and a two-column Watch page (16:9 video player up to
//! 1080p 60fps, description, subscribe/like, full inline comments, and Up Next recommended
//! videos), with 1-click Mini PiP automatically capped at 720p30.

use egui::{Align2, Color32, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};

use crate::backend::{Backend, Req};
use crate::model::Thumb;
use crate::theme::{self, icon};
use crate::youtube::{FeedKind, Filter, YtChip, YtFeed, YtVideo, YtWatch, parse_video_id};

use super::pages::page_title;
use super::widgets::{self, icon_at, named, paint_cover, paint_cover_wide, text_at};
use super::{Action, App, fmt_time};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Home,
    Subscriptions,
    History,
    Search,
}

#[derive(Default)]
struct FeedSlot {
    videos: Vec<YtVideo>,
    chips: Vec<YtChip>,
    continuation: Option<String>,
    selected_chip: Option<String>,
    loading: bool,
    loading_more: bool,
    loaded: bool,
    error: bool,
}

#[derive(Default)]
pub(super) struct State {
    pub tab: Tab,
    pub query: String,
    pub filter: Filter,
    pub search_results: Vec<YtVideo>,
    pub search_loading: bool,
    pub search_error: bool,
    pub searched: Option<(String, Filter)>,
    pub opening: bool,
    home: FeedSlot,
    subs: FeedSlot,
    history: FeedSlot,
    /// Video currently open in the YouTube Watch page (`None`: browsing feeds/search).
    pub watching: Option<String>,
    pub watch_info: Option<YtWatch>,
    pub watch_loading: bool,
    pub desc_expanded: bool,
}

impl State {
    fn slot(&self, kind: FeedKind) -> &FeedSlot {
        match kind {
            FeedKind::Home => &self.home,
            FeedKind::Subscriptions => &self.subs,
            FeedKind::History => &self.history,
        }
    }

    fn slot_mut(&mut self, kind: FeedKind) -> &mut FeedSlot {
        match kind {
            FeedKind::Home => &mut self.home,
            FeedKind::Subscriptions => &mut self.subs,
            FeedKind::History => &mut self.history,
        }
    }

    pub(super) fn open_watch(&mut self, video_id: &str, backend: &Backend) {
        self.watching = Some(video_id.to_owned());
        if self.watch_info.as_ref().is_none_or(|w| w.video_id != video_id) {
            self.watch_info = None;
            self.watch_loading = true;
            self.desc_expanded = false;
            backend.request(Req::YouTubeWatch { video_id: video_id.to_owned() });
        }
    }

    pub(super) fn on_search(&mut self, query: String, filter: Filter, results: Vec<YtVideo>, failed: bool) {
        if self.searched.as_ref().is_some_and(|(q, f)| *q == query && *f == filter) {
            self.search_loading = false;
            self.search_error = failed;
            if !failed {
                self.search_results = results;
            }
        }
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
            for v in feed.videos {
                if !slot.videos.iter().any(|e| e.id == v.id) {
                    slot.videos.push(v);
                }
            }
        } else {
            slot.videos = feed.videos;
            if !feed.chips.is_empty() {
                slot.chips = feed.chips;
                slot.selected_chip = continuation;
            }
        }
        slot.continuation = feed.continuation;
    }

    pub(super) fn on_watch(&mut self, video_id: String, watch: Option<YtWatch>) {
        if self.watching.as_deref() == Some(video_id.as_str()) {
            self.watch_loading = false;
            if let Some(w) = watch {
                self.watch_info = Some(w);
            }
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
        if continuation.is_none() {
            slot.selected_chip = None;
        } else {
            slot.selected_chip = continuation.clone();
        }
    }
    app.backend.request(Req::YouTubeFeed { kind, continuation, append });
}

fn run_search(app: &mut App, query: String, filter: Filter) {
    let q = query.trim().to_owned();
    if q.is_empty() {
        return;
    }
    app.yt.tab = Tab::Search;
    app.yt.watching = None;
    app.yt.query.clone_from(&q);
    app.yt.filter = filter;
    app.yt.search_loading = true;
    app.yt.search_error = false;
    app.yt.searched = Some((q.clone(), filter));
    app.backend.request(Req::YouTubeSearch { query: q, filter });
}

fn submit_input(app: &mut App, pip: bool) {
    let raw = app.yt.query.trim().to_owned();
    if raw.is_empty() {
        return;
    }
    if let Some(id) = parse_video_id(&raw) {
        app.yt.opening = true;
        app.backend.request(Req::YouTubeOpen { video_id: id, pip });
    } else {
        run_search(app, raw, app.yt.filter);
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
    browse_page(app, ui);
}

// ------------------------------------------------------------------ Browse Page

fn browse_page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();

    // Auto-load the active feed once on first visit.
    let auto_kind = match app.yt.tab {
        Tab::Home => Some(FeedKind::Home),
        Tab::Subscriptions if app.logged_in => Some(FeedKind::Subscriptions),
        Tab::History if app.logged_in => Some(FeedKind::History),
        _ => None,
    };
    if let Some(kind) = auto_kind {
        let slot = app.yt.slot(kind);
        if !slot.loaded && !slot.loading && !slot.error {
            request_feed(app, kind, None, false);
        }
    }

    // Header: YouTube title + quality selector (up to 1080p in full window, auto-capped 720p in PiP).
    ui.horizontal(|ui| {
        page_title(ui, crate::tr!("nav-youtube"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Refresh active feed/search button.
            if let Some(kind) = auto_kind {
                let r = widgets::icon_button(ui, icon::HISTORY, 16.0, crate::tr!("nav-refresh"), false);
                if r.clicked() {
                    request_feed(app, kind, None, false);
                }
                ui.add_space(6.0);
            }
            for &h in [1080u32, 720, 480, 360].iter() {
                let active = app.video_quality == h;
                let resp = chip_btn(ui, &format!("{h}p"), active, None).on_hover_text(crate::tr!("yt-pip-cap-hint"));
                if resp.clicked() {
                    super::nowplaying::set_video_quality(app, h);
                }
            }
        });
    });

    // Sub-tabs: Home | Subscriptions | History | Search.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (tab, label) in [
            (Tab::Home, crate::tr!("settings-home")),
            (Tab::Subscriptions, crate::tr!("yt-tab-subscriptions")),
            (Tab::History, crate::tr!("yt-tab-history")),
            (Tab::Search, crate::tr!("settings-search")),
        ] {
            if chip_btn(ui, label, app.yt.tab == tab, None).clicked() {
                app.yt.tab = tab;
            }
        }
    });
    ui.add_space(10.0);

    // Search / paste URL bar.
    search_bar(app, ui, avail);
    ui.add_space(10.0);

    // Resume watching banner when a YouTube video is currently playing in the background.
    if let Some(cur) = app.current().cloned()
        && app.is_youtube_playing(&cur.id)
    {
        now_watching_banner(app, ui, &cur, avail);
        ui.add_space(12.0);
    }

    match app.yt.tab {
        Tab::Home => feed_view(app, ui, FeedKind::Home, avail),
        Tab::Subscriptions => {
            if !app.logged_in {
                sign_in_prompt(app, ui);
            } else {
                feed_view(app, ui, FeedKind::Subscriptions, avail);
            }
        }
        Tab::History => {
            if !app.logged_in {
                sign_in_prompt(app, ui);
            } else {
                feed_view(app, ui, FeedKind::History, avail);
            }
        }
        Tab::Search => search_view(app, ui, avail),
    }
}

fn search_bar(app: &mut App, ui: &mut Ui, avail: f32) {
    let mut submit = false;
    let mut submit_pip = false;
    let is_url = parse_video_id(&app.yt.query).is_some();
    ui.allocate_ui_with_layout(vec2(avail, 40.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if is_url {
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
                app.yt.search_results.clear();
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
                for c in &chips {
                    let active = match (&selected_chip, &c.continuation) {
                        (None, _) => c.selected,
                        (Some(sel), Some(tok)) => sel == tok,
                        _ => false,
                    };
                    if chip_btn(ui, &c.title, active, None).clicked() {
                        pick = Some(if c.selected && selected_chip.is_some() { None } else { c.continuation.clone() });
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
    video_grid(app, ui, &videos, avail);

    if let Some(token) = cont {
        ui.add_space(4.0);
        if loading_more {
            loading_row(ui);
        } else if widgets::pill(ui, crate::tr!("yt-load-more"), None, false).clicked() {
            request_feed(app, kind, Some(token), true);
        }
    }
}

fn search_view(app: &mut App, ui: &mut Ui, avail: f32) {
    // Filter chips (All / Live / Videos) + quick-discover topics.
    let mut pick_filter = None;
    let mut pick_preset: Option<(&str, Filter)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        for (filter, label, dot) in [
            (Filter::All, crate::tr!("yt-filter-all"), None),
            (Filter::Live, crate::tr!("yt-filter-live"), Some(theme::RED)),
            (Filter::Videos, crate::tr!("nav-videos"), None),
        ] {
            if chip_btn(ui, label, app.yt.filter == filter, dot).clicked() {
                pick_filter = Some(filter);
            }
        }
        ui.add_space(10.0);
        for &(label, query, filter) in PRESETS {
            let active = app.yt.searched.as_ref().is_some_and(|(q, f)| q == query && *f == filter);
            if chip_btn(ui, label, active, (filter == Filter::Live).then_some(theme::RED)).clicked() {
                pick_preset = Some((query, filter));
            }
        }
    });
    if let Some(filter) = pick_filter {
        app.yt.filter = filter;
        if !app.yt.query.trim().is_empty() && parse_video_id(&app.yt.query).is_none() {
            run_search(app, app.yt.query.clone(), filter);
        }
    }
    if let Some((q, f)) = pick_preset {
        run_search(app, q.to_owned(), f);
    }

    ui.add_space(14.0);

    if app.yt.search_loading || app.yt.opening {
        loading_row(ui);
        return;
    }

    if app.yt.search_results.is_empty() {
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

    let videos = app.yt.search_results.clone();
    video_grid(app, ui, &videos, avail);
}

fn video_grid(app: &mut App, ui: &mut Ui, videos: &[YtVideo], avail: f32) {
    let gap = 16.0;
    let cols = ((avail + gap) / (250.0 + gap)).floor().clamp(1.0, 4.0) as usize;
    let card_w = ((avail - gap * (cols - 1) as f32) / cols as f32).max(180.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let card_h = thumb_h + 68.0;

    let playing_id = app.current_id().map(str::to_owned);
    let accent = app.accent_color();
    let mut play: Option<(YtVideo, bool)> = None;

    for row in videos.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for v in row {
                let is_playing = playing_id.as_deref() == Some(v.id.as_str());
                if let Some(pip) = video_card(ui, v, vec2(card_w, card_h), thumb_h, is_playing, accent) {
                    play = Some((v.clone(), pip));
                }
            }
        });
        ui.add_space(14.0);
    }

    if let Some((video, pip)) = play {
        app.actions.push(Action::PlayYouTube { video, pip });
    }
}

// ------------------------------------------------------------------ Watch Page

fn watch_page(app: &mut App, ui: &mut Ui, now: f64) {
    let Some(track) = app.current().cloned() else {
        app.yt.watching = None;
        return;
    };
    let avail = ui.available_width();

    // Top bar: Back to YouTube + quick PiP button.
    ui.horizontal(|ui| {
        if widgets::pill(ui, crate::tr!("yt-back-browse"), Some(icon::CHEVRON_LEFT), false).clicked() {
            app.yt.watching = None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if widgets::pill(ui, crate::tr!("yt-mini-pip"), Some(icon::PICTURE_IN_PICTURE), true)
                .on_hover_text(crate::tr!("yt-pip-cap-hint"))
                .clicked()
            {
                app.actions.push(Action::Mini(true));
            }
        });
    });
    ui.add_space(10.0);

    let two_col = avail >= 860.0;
    if two_col {
        let gap = 20.0;
        let right_w = (avail * 0.32).clamp(280.0, 380.0);
        let left_w = (avail - right_w - gap).max(460.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(left_w);
                watch_main_column(app, ui, &track, left_w, now);
            });
            ui.vertical(|ui| {
                ui.set_width(right_w);
                watch_related_column(app, ui, right_w);
            });
        });
    } else {
        watch_main_column(app, ui, &track, avail, now);
        ui.add_space(16.0);
        watch_related_column(app, ui, avail);
    }
}

fn watch_main_column(app: &mut App, ui: &mut Ui, track: &crate::model::Track, width: f32, now: f64) {
    let is_live = app.is_live_playing(&track.id);

    // 16:9 video player stage.
    let stage_h = (width * 9.0 / 16.0).round().max(180.0);
    let (stage, resp) = ui.allocate_exact_size(vec2(width, stage_h), Sense::click());
    let radius = theme::corner(12.0);
    ui.painter().rect_filled(stage, radius, Color32::BLACK);

    let frame = super::nowplaying::video_frame(app, ui.ctx(), track);
    if let Some(tex) = &frame {
        let size = tex.size_vec2();
        let fit = size * (stage.width() / size.x).min(stage.height() / size.y);
        egui::Image::from_texture((tex.id(), fit))
            .corner_radius(radius)
            .paint_at(ui, Rect::from_center_size(stage.center(), fit));
    } else {
        paint_cover_wide(ui, stage, &track.thumbs, radius, 1.0);
        ui.painter().rect_filled(stage, radius, Color32::from_black_alpha(95));
        let c = stage.center();
        if app.buffering {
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

    // Bottom overlay controls bar (fades in on hover, when paused, or while a menu is open).
    let show_bar = pointer_in || !app.playing() || popup_open;
    let reveal = theme::anim_bool(ui.ctx(), "yt-watch-controls", show_bar, 0.14);
    let bar_h = 52.0;
    let bar_rect = Rect::from_min_max(pos2(stage.left(), stage.bottom() - bar_h), stage.max);
    let over_bar = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| bar_rect.contains(p));

    if resp.double_clicked() && !over_bar {
        app.np_open = true;
        app.set_video_fullscreen(ui.ctx(), true);
    } else if resp.clicked() && !over_bar {
        app.toggle();
    }

    if reveal > 0.01 {
        let mut fade = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect));
        fade.multiply_opacity(reveal);
        // Dark gradient strip behind controls.
        fade.painter().rect_filled(
            bar_rect,
            egui::CornerRadius { nw: 0, ne: 0, sw: radius as u8, se: radius as u8 },
            Color32::from_black_alpha(180),
        );

        // Seek bar (or live red line) across the top edge of the control bar.
        let seek_r = Rect::from_min_max(pos2(bar_rect.left() + 12.0, bar_rect.top() + 4.0), pos2(bar_rect.right() - 12.0, bar_rect.top() + 16.0));
        let status = app.audio.status.clone();
        let total = status.duration().map(|d| d.as_secs_f32()).or(track.duration.map(|d| d as f32)).unwrap_or(0.0);
        let pos = status.position_smooth().as_secs_f32();
        if is_live {
            let line = Rect::from_min_size(pos2(seek_r.left(), seek_r.center().y - 1.5), vec2(seek_r.width(), 3.0));
            fade.painter().rect_filled(line, 1.5, Color32::from_rgb(0xE0, 0x24, 0x24));
        } else {
            let sresp = fade.interact(seek_r, fade.scope_id().with("yt-seek"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let frac = if total > 0.0 { (pos / total).clamp(0.0, 1.0) } else { 0.0 };
            let line_h = if sresp.hovered() || sresp.dragged() { 5.0 } else { 3.0 };
            let track_r = Rect::from_min_size(pos2(seek_r.left(), seek_r.center().y - line_h / 2.0), vec2(seek_r.width(), line_h));
            fade.painter().rect_filled(track_r, line_h / 2.0, Color32::from_white_alpha(65));
            let fill_w = (track_r.width() * frac).max(0.0);
            fade.painter().rect_filled(Rect::from_min_size(track_r.min, vec2(fill_w, line_h)), line_h / 2.0, app.accent_color());
            if sresp.hovered() || sresp.dragged() {
                fade.painter().circle_filled(pos2(track_r.left() + fill_w, track_r.center().y), 6.0, Color32::WHITE);
            }
            if (sresp.clicked() || sresp.dragged())
                && total > 0.0
                && let Some(p) = sresp.interact_pointer_pos()
            {
                let f = ((p.x - seek_r.left()) / seek_r.width().max(1.0)).clamp(0.0, 1.0);
                app.actions.push(Action::Seek(f * total));
            }
        }

        // Control row below the seek bar.
        let ctrl_r = Rect::from_min_max(pos2(bar_rect.left() + 10.0, bar_rect.top() + 18.0), pos2(bar_rect.right() - 10.0, bar_rect.bottom() - 4.0));
        let mut crow = fade.new_child(egui::UiBuilder::new().max_rect(ctrl_r));
        crow.horizontal_centered(|ui| {
            let play_icon = if app.playing() { icon::PAUSE } else { icon::PLAY };
            if overlay_icon_btn(ui, play_icon, if app.playing() { crate::tr!("ui-pause") } else { crate::tr!("ui-play") }).clicked() {
                app.toggle();
            }
            ui.add_space(4.0);
            let vol = app.audio.volume();
            let vglyph = if vol == 0.0 { icon::VOLUME_X } else if vol < 0.5 { icon::VOLUME_1 } else { icon::VOLUME_2 };
            if overlay_icon_btn(ui, vglyph, crate::tr!("ui-mute")).clicked() {
                super::mini::toggle_mute(app, ui);
            }
            ui.add_space(6.0);
            let time_label = if is_live {
                "● LIVE".to_owned()
            } else {
                format!("{} / {}", fmt_time(pos as u32), fmt_time(total as u32))
            };
            ui.label(RichText::new(time_label).font(theme::semibold(12.0)).color(Color32::WHITE));

            // Right side: Fullscreen, PiP, Quality, Speed.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if overlay_icon_btn(ui, icon::EXPAND, &crate::tr!("player-with-shortcut", action = crate::tr!("player-full-screen"), key = "F")).clicked() {
                    app.np_open = true;
                    app.set_video_fullscreen(ui.ctx(), true);
                }
                if overlay_icon_btn(ui, icon::PICTURE_IN_PICTURE, &crate::tr!("player-with-shortcut", action = crate::tr!("yt-mini-pip"), key = "Ctrl+M")).clicked() {
                    app.actions.push(Action::Mini(true));
                }
                // Quality picker menu (360p – 1080p 60fps).
                let playing_h = app.video.as_ref().and_then(|(_, p)| p.as_ref()).map(|p| p.height()).unwrap_or(app.video_quality);
                let q_resp = overlay_pill_btn(ui, &format!("{playing_h}p"), crate::tr!("settings-video-quality"));
                widgets::menu_popup(&q_resp).align(egui::RectAlign::TOP_END).show(|ui| {
                    widgets::menu_body(ui, 140.0);
                    for &q in super::VIDEO_QUALITIES.iter() {
                        if super::pages::option_row(ui, &format!("{q}p"), q == app.video_quality).clicked() {
                            super::nowplaying::set_video_quality(app, q);
                            ui.close();
                        }
                    }
                });
                // Playback speed picker (VOD only).
                if !is_live {
                    let cur_speed = if app.tempo_on { app.speed } else { 1.0 };
                    let s_label = if (cur_speed - 1.0).abs() < 0.01 {
                        "1x".to_owned()
                    } else {
                        let raw = format!("{cur_speed:.2}");
                        format!("{}x", raw.trim_end_matches('0').trim_end_matches('.'))
                    };
                    let s_resp = overlay_pill_btn(ui, &s_label, crate::tr!("yt-speed"));
                    widgets::menu_popup(&s_resp).align(egui::RectAlign::TOP_END).show(|ui| {
                        widgets::menu_body(ui, 120.0);
                        for &sp in SPEEDS {
                            let lbl = if (sp - 1.0).abs() < 0.01 { "1x".to_owned() } else { format!("{sp}x") };
                            if super::pages::option_row(ui, &lbl, (cur_speed - sp).abs() < 0.01).clicked() {
                                app.speed = sp;
                                app.tempo_on = (sp - 1.0).abs() >= 0.01;
                                ui.close();
                            }
                        }
                    });
                }
            });
        });
    }

    ui.add_space(12.0);

    // Video Title.
    let watch = app.yt.watch_info.clone();
    let title = watch.as_ref().filter(|w| !w.title.is_empty()).map_or(track.title.as_str(), |w| w.title.as_str());
    ui.add(egui::Label::new(RichText::new(title).font(theme::semibold(18.0)).color(theme::text())).wrap());
    ui.add_space(10.0);

    // Channel + Subscribe + Like / Dislike row.
    let ch_name = watch.as_ref().filter(|w| !w.channel.is_empty()).map(|w| w.channel.clone()).unwrap_or_else(|| track.artist_line());
    let ch_subs = watch.as_ref().map(|w| w.subscribers.clone()).unwrap_or_default();
    let ch_id = watch.as_ref().and_then(|w| w.channel_id.clone());
    let ch_avatar = watch.as_ref().and_then(|w| w.channel_avatar.clone());
    let ch_subscribed = watch.as_ref().and_then(|w| w.subscribed);
    let like_label = watch.as_ref().map(|w| w.likes.clone()).unwrap_or_default();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 8.0);
        // Channel avatar.
        let (av_r, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
        if let Some(url) = ch_avatar {
            let thumbs = [Thumb { url, width: 88, height: 88 }];
            paint_cover(ui, av_r, &thumbs, 19.0, 1.0);
        } else {
            ui.painter().circle_filled(av_r.center(), 19.0, theme::glass(0.10));
            icon_at(ui, av_r.center(), icon::USER, 17.0, theme::text_dim());
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(RichText::new(&ch_name).font(theme::semibold(14.0)).color(theme::text()));
            if !ch_subs.is_empty() {
                ui.label(RichText::new(&ch_subs).font(theme::regular(12.0)).color(theme::text_dim()));
            }
        });
        if let Some(cid) = ch_id {
            let subbed = ch_subscribed.unwrap_or(false);
            let label = if subbed { crate::tr!("ui-subscribed") } else { crate::tr!("ui-subscribe") };
            if widgets::pill(ui, label, None, !subbed).clicked() {
                if !app.logged_in {
                    app.toast(crate::tr!("status-sign-in-subscribe"));
                } else {
                    let next = !subbed;
                    if let Some(w) = &mut app.yt.watch_info {
                        w.subscribed = Some(next);
                    }
                    app.backend.request(Req::Subscribe { channel_id: cid, on: next });
                }
            }
        }

        // Right-aligned Like / Dislike actions.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let disliked = app.ratings.get(&track.id) == Some(crate::ytm::SongRating::Dislike);
            if widgets::icon_button(ui, icon::THUMBS_DOWN, 16.0, crate::tr!("ui-dislike-song"), disliked).clicked() {
                if disliked {
                    app.actions.push(Action::RemoveDislike(track.id.clone()));
                } else {
                    app.actions.push(Action::Dislike(track.clone()));
                }
            }
            let liked = app.heard_liked();
            let ltext = if like_label.is_empty() {
                crate::tr!("ui-like").to_owned()
            } else {
                like_label
            };
            if widgets::pill(ui, &ltext, Some(icon::HEART), liked).clicked()
                && let Some(act) = app.heard_like_action(!liked)
            {
                app.actions.push(act);
            }
        });
    });

    ui.add_space(12.0);

    // Expandable Description box.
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
                        let shown = if app.yt.desc_expanded || w.description.chars().count() <= 220 {
                            w.description.clone()
                        } else {
                            let short: String = w.description.chars().take(220).collect();
                            format!("{short}…")
                        };
                        ui.add(egui::Label::new(RichText::new(shown).font(theme::regular(12.5)).color(theme::text_dim())).wrap());
                        if w.description.chars().count() > 220 {
                            ui.add_space(4.0);
                            let toggle_lbl = if app.yt.desc_expanded { crate::tr!("yt-show-less") } else { crate::tr!("yt-show-more") };
                            if ui.add(egui::Button::new(RichText::new(toggle_lbl).font(theme::semibold(12.0)).color(theme::text())).frame(false)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                app.yt.desc_expanded = !app.yt.desc_expanded;
                            }
                        }
                    }
                });
            ui.add_space(16.0);
        }
    }

    // Full YouTube Comments inline directly below description!
    if !is_live {
        super::comments::inline(app, ui);
    }
}

fn watch_related_column(app: &mut App, ui: &mut Ui, width: f32) {
    ui.label(RichText::new(crate::tr!("ui-up-next")).font(theme::semibold(15.0)).color(theme::text()));
    ui.add_space(10.0);

    if app.yt.watch_loading && app.yt.watch_info.is_none() {
        loading_row(ui);
        return;
    }

    let related = app.yt.watch_info.as_ref().map(|w| w.related.clone()).unwrap_or_default();
    if related.is_empty() {
        ui.label(RichText::new(crate::tr!("nav-empty")).font(theme::regular(12.5)).color(theme::text_dim()));
        return;
    }

    let accent = app.accent_color();
    let mut play: Option<(YtVideo, bool)> = None;
    for v in &related {
        if let Some(pip) = related_row(ui, v, width, accent) {
            play = Some((v.clone(), pip));
        }
        ui.add_space(8.0);
    }
    if let Some((video, pip)) = play {
        app.actions.push(Action::PlayYouTube { video, pip });
    }
}

fn related_row(ui: &mut Ui, v: &YtVideo, width: f32, accent: Color32) -> Option<bool> {
    let row_h = 84.0;
    let thumb_w = 148.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
    let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-rel-h"), over, 0.12);
    if h > 0.0 {
        ui.painter().rect_filled(rect.expand2(vec2(4.0, 2.0)), 8.0, theme::glass(0.08 * h));
    }

    let thumb_rect = Rect::from_min_size(rect.min, vec2(thumb_w, row_h));
    let r = theme::corner(8.0);
    paint_cover_wide(ui, thumb_rect, &v.thumbs, r, 1.0 + 0.03 * h);

    if v.is_live {
        let badge = Rect::from_min_max(pos2(thumb_rect.right() - 46.0, thumb_rect.bottom() - 20.0), pos2(thumb_rect.right() - 5.0, thumb_rect.bottom() - 5.0));
        ui.painter().rect_filled(badge, 4.0, Color32::from_rgb(0xE0, 0x24, 0x24));
        let g = widgets::galley(ui, "LIVE", theme::semibold(9.5), Color32::WHITE, badge.width());
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    } else if !v.duration_text.is_empty() {
        let g = widgets::galley(ui, &v.duration_text, theme::semibold(10.0), Color32::WHITE, 64.0);
        let bw = g.size().x + 8.0;
        let badge = Rect::from_min_max(pos2(thumb_rect.right() - bw - 5.0, thumb_rect.bottom() - 20.0), pos2(thumb_rect.right() - 5.0, thumb_rect.bottom() - 5.0));
        ui.painter().rect_filled(badge, 4.0, Color32::from_black_alpha(195));
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    }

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
    text_at(ui, pos2(tx, rect.top() + 38.0), &v.channel, theme::regular(11.5), theme::text_dim(), tw);
    if !v.meta.is_empty() {
        text_at(ui, pos2(tx, rect.top() + 55.0), &v.meta, theme::regular(11.0), theme::text_faint(), tw);
    }

    if pip_clicked {
        Some(true)
    } else if resp.clicked() {
        Some(ui.input(|i| i.modifiers.shift))
    } else {
        None
    }
}

// ------------------------------------------------------------------ Shared UI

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

/// Returns `Some(false)` to watch in full window, `Some(true)` to launch directly in Mini PiP.
fn video_card(ui: &mut Ui, v: &YtVideo, size: Vec2, thumb_h: f32, playing: bool, accent: Color32) -> Option<bool> {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = named(resp, &v.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let h = theme::anim_bool(ui.ctx(), resp.id.with("yt-h"), over, 0.14);

    let thumb_rect = Rect::from_min_size(rect.min, vec2(size.x, thumb_h));
    let radius = theme::corner(10.0);
    paint_cover_wide(ui, thumb_rect, &v.thumbs, radius, 1.0 + 0.03 * h);
    if playing {
        ui.painter().rect_stroke(thumb_rect, radius, egui::Stroke::new(2.0, accent), egui::StrokeKind::Inside);
    }

    // Bottom-right LIVE or duration badge.
    if v.is_live {
        let badge = Rect::from_min_max(pos2(thumb_rect.right() - 52.0, thumb_rect.bottom() - 24.0), pos2(thumb_rect.right() - 8.0, thumb_rect.bottom() - 6.0));
        ui.painter().rect_filled(badge, 4.0, Color32::from_rgb(0xE0, 0x24, 0x24));
        let g = widgets::galley(ui, "● LIVE", theme::semibold(10.0), Color32::WHITE, badge.width());
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    } else if !v.duration_text.is_empty() {
        let g = widgets::galley(ui, &v.duration_text, theme::semibold(10.5), Color32::WHITE, 80.0);
        let bw = g.size().x + 10.0;
        let badge = Rect::from_min_max(pos2(thumb_rect.right() - bw - 8.0, thumb_rect.bottom() - 23.0), pos2(thumb_rect.right() - 8.0, thumb_rect.bottom() - 6.0));
        ui.painter().rect_filled(badge, 4.0, Color32::from_black_alpha(195));
        ui.painter().galley(badge.center() - g.size() / 2.0, g, Color32::WHITE);
    }

    // Hover dim + center play icon + top-right "Mini PiP" quick button.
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

    // Footer: 2-line title, channel, meta.
    let y = thumb_rect.bottom() + 7.0;
    let title_color = if playing { accent } else { theme::text() };
    let mut job = egui::text::LayoutJob::simple(v.title.clone(), theme::semibold(13.0), title_color, size.x.max(10.0));
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = false;
    job.wrap.overflow_character = Some('…');
    let title_galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(pos2(rect.left(), y), title_galley, title_color);
    let sub = if v.meta.is_empty() {
        v.channel.clone()
    } else if v.channel.is_empty() {
        v.meta.clone()
    } else {
        format!("{} · {}", v.channel, v.meta)
    };
    text_at(ui, pos2(rect.left(), y + 36.0), &sub, theme::regular(11.5), theme::text_dim(), size.x);

    if pip_clicked {
        Some(true)
    } else if resp.clicked() {
        Some(ui.input(|i| i.modifiers.shift))
    } else {
        None
    }
}

/// Compact pill chip with optional leading colored dot.
fn chip_btn(ui: &mut Ui, label: &str, active: bool, dot: Option<Color32>) -> egui::Response {
    let g = widgets::galley(ui, label, theme::semibold(12.0), theme::text(), 200.0);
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
