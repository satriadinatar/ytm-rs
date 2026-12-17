//! Dedicated YouTube video and live stream browser (`Page::YouTube`), isolated from
//! YouTube Music's library, search, and radio queues.

use egui::{Align2, Color32, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};

use crate::backend::Req;
use crate::theme::{self, icon};
use crate::youtube::{Filter, YtVideo, parse_video_id};

use super::pages::page_title;
use super::widgets::{self, icon_at, named, paint_cover_wide, text_at};
use super::{Action, App};

#[derive(Default)]
pub(super) struct State {
    pub query: String,
    pub filter: Filter,
    pub results: Vec<YtVideo>,
    pub loading: bool,
    pub opening: bool,
    pub searched: Option<(String, Filter)>,
    pub error: bool,
}

impl State {
    pub(super) fn on_results(&mut self, query: String, filter: Filter, results: Vec<YtVideo>, failed: bool) {
        if self.searched.as_ref().is_some_and(|(q, f)| *q == query && *f == filter) {
            self.loading = false;
            self.error = failed;
            if !failed {
                self.results = results;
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

fn run_search(app: &mut App, query: String, filter: Filter) {
    let q = query.trim().to_owned();
    if q.is_empty() {
        return;
    }
    app.yt.query.clone_from(&q);
    app.yt.filter = filter;
    app.yt.loading = true;
    app.yt.error = false;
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

pub fn page(app: &mut App, ui: &mut Ui) {
    let avail = ui.available_width();
    ui.horizontal(|ui| {
        page_title(ui, crate::tr!("nav-youtube"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // Compact quality selector right in the header for light CPU watching.
            for &h in [720u32, 480, 360].iter() {
                let active = app.video_quality == h;
                if chip_btn(ui, &format!("{h}p"), active, None).clicked() {
                    super::nowplaying::set_video_quality(app, h);
                }
            }
        });
    });
    ui.label(RichText::new(crate::tr!("yt-subtitle")).font(theme::regular(13.0)).color(theme::text_dim()));
    ui.add_space(12.0);

    // Search / paste YouTube link bar.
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
                app.yt.results.clear();
                app.yt.searched = None;
                app.yt.loading = false;
                app.yt.error = false;
            }
        }
    });
    if submit {
        submit_input(app, submit_pip);
    }

    ui.add_space(10.0);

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

    // Active YouTube watching banner for 1-click PiP jump.
    if let Some(cur) = app.current().cloned()
        && app.is_youtube_playing(&cur.id)
    {
        let live = app.is_live_playing(&cur.id);
        ui.add_space(12.0);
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
                    app.np_open = true;
                    app.actions.push(Action::Mini(true));
                }
                ui.add_space(6.0);
                if widgets::pill(ui, crate::tr!("yt-watch"), Some(icon::EXPAND), false).clicked() {
                    app.np_open = true;
                }
            });
        });
    }

    ui.add_space(16.0);

    if app.yt.loading || app.yt.opening {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.add_space(8.0);
            ui.label(RichText::new(crate::tr!("yt-loading")).font(theme::regular(13.5)).color(theme::text_dim()));
        });
        return;
    }

    if app.yt.results.is_empty() {
        let msg = if app.yt.error {
            crate::tr!("yt-search-failed")
        } else if app.yt.searched.is_some() {
            crate::tr!("nav-no-results")
        } else {
            crate::tr!("yt-empty-hint")
        };
        ui.label(RichText::new(msg).font(theme::regular(13.5)).color(theme::text_dim()));
        return;
    }

    // Responsive 16:9 grid.
    let gap = 16.0;
    let cols = ((avail + gap) / (250.0 + gap)).floor().clamp(1.0, 4.0) as usize;
    let card_w = ((avail - gap * (cols - 1) as f32) / cols as f32).max(180.0);
    let thumb_h = (card_w * 9.0 / 16.0).round();
    let card_h = thumb_h + 68.0;

    let videos = app.yt.results.clone();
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

        let pip_rect = Rect::from_min_max(pos2(thumb_rect.right() - 82.0, thumb_rect.top() + 8.0), pos2(thumb_rect.right() - 8.0, thumb_rect.top() + 32.0));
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
        let pg = widgets::galley(ui, "PiP", theme::semibold(11.0), Color32::WHITE.gamma_multiply(h), 46.0);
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
