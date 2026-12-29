//! Live YouTube HLS playback: polls the live media playlist, downloads muxed MPEG-TS
//! segments, demuxes AAC audio + H.264 video in one pass, and feeds the existing rodio
//! audio engine and OpenH264 video player in sync.

use std::collections::VecDeque;
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use openh264::OpenH264API;
use openh264::decoder::{Decoder as H264Decoder, DecoderConfig, Flush};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder as SymphDecoder, DecoderOptions};
use symphonia::core::formats::Packet;
use symphonia::default::codecs::AacDecoder;

use crate::audio::AudioStatus;
use crate::hls::{self, FRAME, adts_at, channel_mask};
use crate::innertube;
use crate::stream::Shared;
use crate::video::{self, LiveClock, LiveSink};

/// `(optional_media_pts_secs, interleaved_f32_pcm)` pushed to [`LiveAudioSource`].
type AudioChunk = (Option<f64>, Vec<f32>);

#[derive(Clone, Debug, PartialEq)]
pub struct LiveVariant {
    pub url: String,
    /// Separate audio rendition playlist URL when `#EXT-X-MEDIA:TYPE=AUDIO` is used.
    pub audio_url: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub bandwidth: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LivePlaylist {
    pub media_sequence: u64,
    pub target_duration: f64,
    pub ended: bool,
    /// `(sequence_number, duration_secs, absolute_url)`.
    pub segments: Vec<(u64, f64, String)>,
}

/// Rodio audio source fed continuously by the live HLS segment fetcher.
pub struct LiveAudioSource {
    rx: Receiver<AudioChunk>,
    buf: Vec<f32>,
    pos: usize,
    chunk_pts: f64,
    rate: u32,
    channels: u16,
    stop: Arc<AtomicBool>,
    clock: Arc<LiveClock>,
}

impl Iterator for LiveAudioSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.pos < self.buf.len() {
            let s = self.buf[self.pos];
            self.pos += 1;
            // Publish clock every ~256 stereo frames (~5 ms) with lock-free atomics.
            if self.pos.is_multiple_of(512) || self.pos == self.buf.len() {
                let consumed_secs = (self.pos / self.channels as usize) as f64 / self.rate as f64;
                self.clock.publish(self.chunk_pts + consumed_secs);
            }
            return Some(s);
        }
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        match self.rx.try_recv() {
            Ok((pts, chunk)) if !chunk.is_empty() => {
                if let Some(p) = pts {
                    self.chunk_pts = p;
                } else {
                    self.chunk_pts += (self.buf.len() / self.channels as usize) as f64 / self.rate as f64;
                }
                self.buf = chunk;
                self.pos = 1;
                self.clock.publish(self.chunk_pts);
                Some(self.buf[0])
            }
            Ok(_) | Err(TryRecvError::Empty) => {
                // Non-blocking silence on underrun: never stall the real-time audio callback.
                self.clock.set_underrun(true);
                if self.stop.load(Ordering::Relaxed) { None } else { Some(0.0) }
            }
            Err(TryRecvError::Disconnected) => None,
        }
    }
}

impl rodio::Source for LiveAudioSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        NonZero::new(self.channels).unwrap()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(self.rate).unwrap()
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }

    fn try_seek(&mut self, _: Duration) -> Result<(), rodio::source::SeekError> {
        Err(rodio::source::SeekError::NotSupported { underlying_source: "live" })
    }
}

/// Pick the best H.264+AAC variant from an HLS master playlist at or below `max_height`.
/// Full window (`allow_60fps`) prefers 60 fps; Mini PiP prefers <= 30 fps for lighter CPU.
#[cfg(test)]
pub fn pick_variant(master: &str, base: &reqwest::Url, max_height: u32, allow_60fps: bool) -> Option<LiveVariant> {
    pick_variants(master, base, max_height, allow_60fps).into_iter().next()
}

/// Return playable live HLS variants ordered best-first, attaching any matching
/// `#EXT-X-MEDIA:TYPE=AUDIO` rendition playlist URL so high-resolution demuxed streams
/// play with audio, and skipping non-H.264 video codecs when H.264 variants exist.
pub fn pick_variants(master: &str, base: &reqwest::Url, max_height: u32, allow_60fps: bool) -> Vec<LiveVariant> {
    use std::collections::HashMap;

    // 1. Collect audio renditions keyed by GROUP-ID, preferring DEFAULT=YES then AUTOSELECT=YES.
    let mut audio_groups: HashMap<String, (u8, String)> = HashMap::new();
    for line in master.lines().map(str::trim) {
        if let Some(attrs) = line.strip_prefix("#EXT-X-MEDIA:") {
            if !parse_attr(attrs, "TYPE").is_some_and(|t| t.eq_ignore_ascii_case("AUDIO")) {
                continue;
            }
            let Some(group) = parse_attr(attrs, "GROUP-ID") else { continue };
            let Some(uri) = parse_attr(attrs, "URI") else { continue };
            let Ok(url) = base.join(uri) else { continue };
            let score = if parse_attr(attrs, "DEFAULT").is_some_and(|v| v.eq_ignore_ascii_case("YES")) {
                2
            } else if parse_attr(attrs, "AUTOSELECT").is_some_and(|v| v.eq_ignore_ascii_case("YES")) {
                1
            } else {
                0
            };
            let entry = audio_groups.entry(group.to_owned()).or_insert_with(|| (0, url.to_string()));
            if score > entry.0 {
                *entry = (score, url.to_string());
            }
        }
    }

    // 2. Collect video variants.
    struct RawVariant {
        v: LiveVariant,
        is_h264: bool,
    }
    let mut variants = Vec::new();
    let mut pending: Option<(u32, u32, f64, u64, Option<String>, bool)> = None;
    for line in master.lines().map(str::trim) {
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let (w, h) = parse_resolution(attrs).unwrap_or((0, 0));
            let fps = parse_attr(attrs, "FRAME-RATE")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|f| f.is_finite() && *f >= 1.0)
                .unwrap_or(30.0);
            let bw = parse_attr(attrs, "BANDWIDTH").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            let audio_url = parse_attr(attrs, "AUDIO")
                .and_then(|gid| audio_groups.get(gid))
                .map(|(_, u)| u.clone());
            // When CODECS is listed, prefer H.264 (`avc1`) since we decode with OpenH264.
            let is_h264 = match parse_attr(attrs, "CODECS") {
                Some(c) => {
                    let low = c.to_ascii_lowercase();
                    low.contains("avc1") || (!low.contains("vp09") && !low.contains("vp9") && !low.contains("av01") && !low.contains("hev1") && !low.contains("hvc1"))
                }
                None => true,
            };
            pending = Some((w, h, fps, bw, audio_url, is_h264));
        } else if !line.starts_with('#')
            && !line.is_empty()
            && let Some((width, height, fps, bandwidth, audio_url, is_h264)) = pending.take()
            && let Ok(url) = base.join(line)
            && height > 0
        {
            variants.push(RawVariant {
                v: LiveVariant { url: url.into(), audio_url, width, height, fps, bandwidth },
                is_h264,
            });
        }
    }

    let has_h264 = variants.iter().any(|r| r.is_h264);
    let mut list: Vec<LiveVariant> = variants
        .into_iter()
        .filter(|r| !has_h264 || r.is_h264)
        .map(|r| r.v)
        .collect();

    list.sort_by(|a, b| {
        let key = |v: &LiveVariant| {
            let fits = v.height <= max_height;
            let fps_score = if allow_60fps {
                v.fps.round() as i32
            } else if v.fps <= 30.5 {
                1
            } else {
                0
            };
            // Prefer: fits max_height -> has audio rendition or muxed -> highest height <= cap -> fps -> bandwidth.
            // (We rank exact-fit descending; above-cap ascending so fallback is lightest.)
            if fits {
                (1u8, v.height, fps_score, v.bandwidth)
            } else {
                (0u8, u32::MAX - v.height, fps_score, v.bandwidth)
            }
        };
        key(b).cmp(&key(a))
    });
    list
}

fn parse_resolution(attrs: &str) -> Option<(u32, u32)> {
    let raw = parse_attr(attrs, "RESOLUTION")?;
    let (w, h) = raw.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

fn parse_attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    let mut rest = attrs;
    while !rest.is_empty() {
        let part_end = {
            let mut in_quotes = false;
            let mut end = rest.len();
            for (i, b) in rest.bytes().enumerate() {
                if b == b'"' {
                    in_quotes = !in_quotes;
                } else if b == b',' && !in_quotes {
                    end = i;
                    break;
                }
            }
            end
        };
        let p = rest[..part_end].trim();
        if let Some(val) = p.strip_prefix(&prefix) {
            return Some(val.trim_matches('"'));
        }
        rest = rest.get(part_end + 1..).unwrap_or("");
    }
    None
}

/// Extract ADTS AAC audio bytes and optional 90 kHz 33-bit PTS from either an MPEG-TS
/// segment (sync byte `0x47`) or an Apple packed-audio segment (`ID3` timestamp tag).
fn extract_audio(bytes: &[u8]) -> anyhow::Result<(Vec<u8>, Option<u64>)> {
    if bytes.first() == Some(&0x47) {
        let av = hls::unpack_av_timed(bytes)?;
        Ok((av.audio, av.audio_pts))
    } else {
        let (off, pts) = hls::id3_pts(bytes);
        Ok((bytes[off..].to_vec(), pts))
    }
}

/// Shared 90 kHz MPEG PTS origin between audio and video workers so both live streams
/// map onto the exact same media timeline (including across dropped segments and stalls).
#[derive(Default)]
struct LiveTimeline {
    base_pts: Option<u64>,
    video_offset: Option<f64>,
}

impl LiveTimeline {
    fn audio_rel_secs(&mut self, raw_pts: Option<u64>, fallback: f64) -> f64 {
        if let Some(ts) = raw_pts {
            let base = *self.base_pts.get_or_insert(ts);
            hls::mpeg_pts_diff_secs(ts, base)
        } else {
            fallback
        }
    }

    fn video_rel_secs(&mut self, raw_pts: u64, clock_secs: f64) -> f64 {
        let base = *self.base_pts.get_or_insert(raw_pts);
        let rel = hls::mpeg_pts_diff_secs(raw_pts, base);
        let offset = *self.video_offset.get_or_insert_with(|| {
            if (rel - clock_secs).abs() > 30.0 {
                log::debug!("live: video PTS origin differs from audio by {:.1}s; offsetting", rel - clock_secs);
                clock_secs - rel
            } else {
                0.0
            }
        });
        rel + offset
    }
}

/// Parse a live (or ended) HLS media playlist into numbered segments.
pub fn parse_live_playlist(text: &str, base: &reqwest::Url) -> anyhow::Result<LivePlaylist> {
    let mut media_sequence = 0u64;
    let mut target_duration = 4.0f64;
    let mut ended = false;
    let mut segments = Vec::new();
    let mut pending_dur = None;
    let mut seq = 0u64;
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence = v.trim().parse().unwrap_or(0);
            seq = media_sequence;
        } else if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_duration = v.trim().parse::<f64>().unwrap_or(4.0).clamp(1.0, 15.0);
        } else if line == "#EXT-X-ENDLIST" {
            ended = true;
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            let secs = v.split(',').next().unwrap_or("2.0").trim().parse::<f64>().unwrap_or(2.0);
            pending_dur = Some(secs.clamp(0.1, 30.0));
        } else if !line.starts_with('#') && !line.is_empty() {
            let dur = pending_dur.take().unwrap_or(target_duration);
            if let Ok(url) = base.join(line) {
                segments.push((seq, dur, url.into()));
            }
            seq += 1;
        }
    }
    Ok(LivePlaylist { media_sequence, target_duration, ended, segments })
}

struct AacState {
    decoder: AacDecoder,
    rate: u32,
    channels: u16,
    samples: Option<SampleBuffer<f32>>,
}

impl AacState {
    fn from_adts(adts: &[u8]) -> anyhow::Result<Self> {
        let first = (0..adts.len().min(4096))
            .find_map(|o| adts_at(adts, o))
            .ok_or_else(|| anyhow::anyhow!("no AAC audio frames in live segment"))?;
        anyhow::ensure!(matches!(first.channels, 1 | 2), "{}-channel live AAC unsupported", first.channels);
        let mut params = CodecParameters::new();
        params
            .for_codec(CODEC_TYPE_AAC)
            .with_sample_rate(first.rate)
            .with_channels(channel_mask(first.channels));
        let decoder = AacDecoder::try_new(&params, &DecoderOptions::default())?;
        Ok(Self { decoder, rate: first.rate, channels: first.channels, samples: None })
    }

    fn decode_segment(&mut self, adts: &[u8]) -> Vec<f32> {
        let mut out = Vec::new();
        let mut off = 0;
        while off < adts.len() {
            if let Some(f) = adts_at(adts, off) {
                off = f.next;
                let packet = Packet::new_from_slice(0, 0, FRAME, &adts[f.payload]);
                if let Ok(decoded) = self.decoder.decode(&packet) {
                    let (spec, cap) = (*decoded.spec(), decoded.capacity() as u64);
                    let sb = match &mut self.samples {
                        Some(sb) if sb.capacity() >= cap as usize * spec.channels.count() => sb,
                        slot => slot.insert(SampleBuffer::new(cap, spec)),
                    };
                    sb.copy_interleaved_ref(decoded);
                    out.extend_from_slice(sb.samples());
                }
            } else {
                match (off + 1..adts.len().saturating_sub(1)).find(|&i| adts[i] == 0xFF && adts[i + 1] & 0xF6 == 0xF0) {
                    Some(next) => off = next,
                    None => break,
                }
            }
        }
        out
    }
}

/// Non-reference coded slice (`nal_ref_idc == 0`, `nal_unit_type == 1`): nothing later
/// depends on it, so it can be skipped during live catch-up to cut decode CPU in half.
fn is_disposable_annex_b_nal(nal: &[u8]) -> bool {
    let header = if nal.starts_with(&[0, 0, 0, 1]) {
        nal.get(4)
    } else if nal.starts_with(&[0, 0, 1]) {
        nal.get(3)
    } else {
        nal.first()
    };
    header.is_some_and(|&h| (h & 0x1f) == 1 && ((h >> 5) & 3) == 0)
}

#[allow(clippy::too_many_arguments)]
fn decode_and_push_h264_segment(
    dec: &mut H264Decoder,
    pending_pts: &mut VecDeque<f64>,
    seg_pts: &[f64],
    h264: &[u8],
    sink: &LiveSink,
    status: &AudioStatus,
    clock: &LiveClock,
    fallback_start_pts: f64,
    fps: f64,
    alive: &impl Fn() -> bool,
) -> (usize, f64) {
    let step = if fps.is_finite() && fps >= 10.0 { 1.0 / fps } else { 1.0 / 30.0 };
    if !seg_pts.is_empty() {
        let monotonic = seg_pts.windows(2).all(|w| w[1] >= w[0]);
        if monotonic {
            pending_pts.extend(seg_pts.iter().copied());
        } else {
            // B-frames: PES packets arrive in decode order; sort for display order.
            let mut sorted = seg_pts.to_vec();
            sorted.sort_by(f64::total_cmp);
            pending_pts.extend(sorted);
        }
        // Keep queue bounded if an earlier damaged segment dropped frames without emitting.
        let max_queued = seg_pts.len() + 8;
        if pending_pts.len() > max_queued {
            let drop = pending_pts.len() - (seg_pts.len() + 4);
            pending_pts.drain(..drop);
        }
    }
    let mut emitted = 0usize;
    let mut next_pts = fallback_start_pts;
    for nal in openh264::nal_units(h264) {
        if !alive() || sink.stopped() {
            break;
        }
        let now = clock.heard_secs(status);
        let peek_pts = pending_pts.front().copied().unwrap_or(next_pts);
        if now - peek_pts > 0.35 && is_disposable_annex_b_nal(nal) {
            if let Some(p) = pending_pts.pop_front() {
                next_pts = p + step;
            }
            continue;
        }
        if let Ok(Some(yuv)) = dec.decode(nal) {
            let pts = pending_pts.pop_front().unwrap_or(next_pts);
            next_pts = pts + step;
            emitted += 1;
            // Skip YUV->RGB conversion if this frame is already behind the heard audio clock
            // so software decoding catches up smoothly instead of turning into a slideshow.
            if now - pts > 0.06 {
                continue;
            }
            if !sink.wait_room(Duration::from_millis(600)) {
                break;
            }
            sink.push(pts, video::yuv_to_image(&yuv, sink.half_res()));
        }
    }
    (emitted, next_pts)
}

async fn resolve_variants(http: &reqwest::Client, video_id: &str, visitor_data: &str, max_height: u32, allow_60fps: bool) -> anyhow::Result<Vec<LiveVariant>> {
    let resp = innertube::player(http, video_id, visitor_data).await?;
    let master_url = resp["streamingData"]["hlsManifestUrl"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no HLS manifest for live stream {video_id}"))?;
    let master_resp = http
        .get(master_url)
        .header("User-Agent", innertube::UA)
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    let base = master_resp.url().clone();
    let master_text = master_resp.text().await?;
    let list = pick_variants(&master_text, &base, max_height, allow_60fps);
    anyhow::ensure!(!list.is_empty(), "no playable H.264 variant in live HLS manifest");
    Ok(list)
}

async fn resolve_variant(http: &reqwest::Client, video_id: &str, visitor_data: &str, max_height: u32, allow_60fps: bool) -> anyhow::Result<LiveVariant> {
    resolve_variants(http, video_id, visitor_data, max_height, allow_60fps)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("no playable H.264 variant in live HLS manifest"))
}

async fn fetch_playlist(http: &reqwest::Client, url: &str) -> anyhow::Result<LivePlaylist> {
    let resp = http
        .get(url)
        .header("User-Agent", innertube::UA)
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    let base = resp.url().clone();
    let text = resp.text().await?;
    parse_live_playlist(&text, &base)
}

async fn fetch_segment(http: &reqwest::Client, url: &str) -> anyhow::Result<bytes::Bytes> {
    Ok(http
        .get(url)
        .header("User-Agent", innertube::UA)
        .timeout(Duration::from_secs(12))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?)
}

/// Where a live stream's decoded pictures go. The audio always plays; the picture is only
/// decoded while a [`video::Player`] is attached (the video is on show), so a live stream
/// heard in the background costs no video decoding. Attaching again later just starts a
/// fresh decoder at the next segment, which begins with a keyframe.
pub struct LiveHub {
    sink: Mutex<Option<LiveSink>>,
    epoch: std::sync::atomic::AtomicU64,
    clock: Arc<LiveClock>,
}

impl LiveHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sink: Mutex::new(None),
            epoch: std::sync::atomic::AtomicU64::new(0),
            clock: Arc::new(LiveClock::default()),
        })
    }

    /// A player for the live picture, replacing any earlier one.
    pub fn attach(&self, status: Arc<AudioStatus>, height: u32) -> video::Player {
        let (player, sink) = video::Player::from_live(status, self.clock.clone(), height);
        *self.sink.lock().unwrap() = Some(sink);
        self.epoch.fetch_add(1, Ordering::Relaxed);
        player
    }

    fn current(&self) -> (Option<LiveSink>, u64) {
        let sink = self.sink.lock().unwrap().clone().filter(|s| !s.stopped());
        (sink, self.epoch.load(Ordering::Relaxed))
    }

    fn clock(&self) -> Arc<LiveClock> {
        self.clock.clone()
    }
}

/// Start a live YouTube HLS stream: resolves the HLS manifest (including separate
/// `#EXT-X-MEDIA:TYPE=AUDIO` renditions when present), decodes the first live segment so
/// the audio format is known, and spawns a thread that keeps polling the live playlist(s)
/// and feeding new segments until `shared` is cancelled or playback moves on.
/// If the preferred variant yields no AAC audio frames, tries lower/alternate candidates.
#[allow(clippy::too_many_arguments)]
pub async fn start(
    http: reqwest::Client,
    video_id: String,
    visitor_data: String,
    max_height: u32,
    allow_60fps: bool,
    status: Arc<AudioStatus>,
    generation: u64,
    hub: Arc<LiveHub>,
    shared: Arc<Shared>,
) -> anyhow::Result<(LiveAudioSource, u32)> {
    let candidates = resolve_variants(&http, &video_id, &visitor_data, max_height, allow_60fps).await?;
    let mut last_err: Option<anyhow::Error> = None;
    let mut chosen = None;
    for variant in candidates.into_iter().take(4) {
        log::info!(
            "live {video_id}: trying {}x{}@{:.2}fps ({})",
            variant.width,
            variant.height,
            variant.fps,
            if variant.audio_url.is_some() { "separate audio" } else { "muxed" }
        );
        match open_variant(&http, &variant).await {
            Ok(opened) => {
                chosen = Some((variant, opened));
                break;
            }
            Err(e) => {
                log::warn!("live {video_id}: {}x{}@{:.2}fps failed: {e:#}", variant.width, variant.height, variant.fps);
                last_err = Some(e);
            }
        }
    }
    let (variant, opened) = chosen.ok_or_else(|| last_err.unwrap_or_else(|| anyhow::anyhow!("no playable live HLS variant")))?;
    let height = variant.height;
    let OpenedVariant {
        aac,
        first_pcm,
        first_audio_pts,
        first_dur,
        first_seq,
        pending,
        target_dur,
        last_audio_seq,
        pending_audio,
    } = opened;
    let (rate, channels) = (aac.rate, aac.channels);
    let first_secs = if first_pcm.is_empty() { first_dur } else { (first_pcm.len() / channels as usize) as f64 / rate as f64 };

    let timeline = Arc::new(Mutex::new(LiveTimeline::default()));
    let first_media_pts = timeline.lock().unwrap().audio_rel_secs(first_audio_pts, 0.0);
    let clock = hub.clock();
    clock.publish(first_media_pts);

    let (tx, rx): (Sender<AudioChunk>, Receiver<AudioChunk>) = bounded(16);
    if !first_pcm.is_empty() {
        let _ = tx.send((Some(first_media_pts), first_pcm));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let source = LiveAudioSource {
        rx,
        buf: Vec::new(),
        pos: 0,
        chunk_pts: first_media_pts,
        rate,
        channels,
        stop: stop.clone(),
        clock: clock.clone(),
    };

    let handle = tokio::runtime::Handle::current();
    let media_url = variant.url;
    let audio_url = variant.audio_url;
    let variant_fps = if variant.fps.is_finite() && variant.fps >= 10.0 { variant.fps } else { 30.0 };

    if let Some(aurl) = audio_url {
        // Run separate audio and video workers concurrently so audio never stalls behind
        // software H.264 decoding and video streams frame-by-frame with backpressure.
        let http_v = http.clone();
        let handle_v = handle.clone();
        let vid_v = video_id.clone();
        let vis_v = visitor_data.clone();
        let status_v = status.clone();
        let shared_v = shared.clone();
        let stop_v = stop.clone();
        let timeline_a = timeline.clone();
        let timeline_v = timeline;
        let clock_v = clock;

        std::thread::Builder::new()
            .name("live-hls-audio".into())
            .spawn(move || {
                let mut audio_worker = AudioWorker {
                    http,
                    handle,
                    video_id,
                    visitor_data,
                    max_height,
                    allow_60fps,
                    status,
                    generation,
                    shared,
                    stop,
                    audio_url: aurl,
                    last_seq: last_audio_seq,
                    next_pts: first_media_pts + first_secs,
                    pending: pending_audio,
                    target_dur,
                    aac,
                    timeline: timeline_a,
                };
                audio_worker.run(tx);
            })
            .expect("a thread for live HLS audio");

        std::thread::Builder::new()
            .name("live-hls-video".into())
            .spawn(move || {
                let mut video_worker = VideoWorker {
                    http: http_v,
                    handle: handle_v,
                    video_id: vid_v,
                    visitor_data: vis_v,
                    max_height,
                    allow_60fps,
                    status: status_v,
                    generation,
                    hub,
                    shared: shared_v,
                    stop: stop_v,
                    media_url,
                    last_seq: first_seq,
                    next_pts: first_media_pts,
                    pending,
                    target_dur,
                    fps: variant_fps,
                    timeline: timeline_v,
                    clock: clock_v,
                    video: None,
                };
                video_worker.run();
            })
            .expect("a thread for live HLS video");
    } else {
        std::thread::Builder::new()
            .name("live-hls".into())
            .spawn(move || {
                let mut session = Session {
                    http,
                    handle,
                    video_id,
                    visitor_data,
                    max_height,
                    allow_60fps,
                    status,
                    generation,
                    hub,
                    shared,
                    stop,
                    media_url,
                    last_seq: first_seq,
                    next_pts: first_media_pts + first_secs,
                    pending,
                    target_dur,
                    fps: variant_fps,
                    aac,
                    timeline,
                    clock,
                    video: None,
                };
                session.run(tx, rate, channels);
            })
            .expect("a thread for live HLS");
    }

    Ok((source, height))
}

struct OpenedVariant {
    aac: AacState,
    first_pcm: Vec<f32>,
    first_audio_pts: Option<u64>,
    first_dur: f64,
    first_seq: u64,
    pending: Vec<(u64, f64, String)>,
    target_dur: f64,
    last_audio_seq: u64,
    pending_audio: Vec<(u64, f64, String)>,
}

async fn open_variant(http: &reqwest::Client, variant: &LiveVariant) -> anyhow::Result<OpenedVariant> {
    let playlist = fetch_playlist(http, &variant.url).await?;
    anyhow::ensure!(!playlist.segments.is_empty(), "live HLS playlist has no segments");

    // Start near the live edge with a 3-segment cushion when available so playback doesn't
    // underrun on initial jitter.
    let start_idx = playlist.segments.len().saturating_sub(4);
    let (mut first_seq, first_dur, first_url) = playlist.segments[start_idx].clone();

    let (first_adts, first_audio_pts, last_audio_seq, pending_audio, pending) = if let Some(aurl) = &variant.audio_url {
        let aplaylist = fetch_playlist(http, aurl).await?;
        anyhow::ensure!(!aplaylist.segments.is_empty(), "live HLS audio playlist has no segments");
        let a_idx = aplaylist
            .segments
            .iter()
            .position(|(seq, _, _)| *seq == first_seq)
            .unwrap_or_else(|| aplaylist.segments.len().saturating_sub(2));
        let (a_seq, _, a_seg_url) = aplaylist.segments[a_idx].clone();
        let a_bytes = fetch_segment(http, &a_seg_url).await?;
        let (adts, audio_pts) = extract_audio(&a_bytes)?;
        let pending_a: Vec<(u64, f64, String)> = aplaylist.segments.into_iter().skip(a_idx + 1).collect();
        // Start video on the same sequence as audio so the first picture matches `first_pcm`.
        let v_idx = playlist.segments.iter().position(|(seq, _, _)| *seq == a_seq).unwrap_or(start_idx);
        first_seq = playlist.segments[v_idx].0.saturating_sub(1);
        let pending_v: Vec<(u64, f64, String)> = playlist.segments.into_iter().skip(v_idx).collect();
        (adts, audio_pts, a_seq, pending_a, pending_v)
    } else {
        let first_bytes = fetch_segment(http, &first_url).await?;
        let av = hls::unpack_av_timed(&first_bytes)?;
        let pending_v: Vec<(u64, f64, String)> = playlist.segments.into_iter().skip(start_idx + 1).collect();
        (av.audio, av.audio_pts, first_seq, Vec::new(), pending_v)
    };

    let mut aac = AacState::from_adts(&first_adts)?;
    let first_pcm = aac.decode_segment(&first_adts);
    Ok(OpenedVariant {
        aac,
        first_pcm,
        first_audio_pts,
        first_dur,
        first_seq,
        pending,
        target_dur: playlist.target_duration,
        last_audio_seq,
        pending_audio,
    })
}

struct AudioWorker {
    http: reqwest::Client,
    handle: tokio::runtime::Handle,
    video_id: String,
    visitor_data: String,
    max_height: u32,
    allow_60fps: bool,
    status: Arc<AudioStatus>,
    generation: u64,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    audio_url: String,
    last_seq: u64,
    next_pts: f64,
    pending: Vec<(u64, f64, String)>,
    target_dur: f64,
    aac: AacState,
    timeline: Arc<Mutex<LiveTimeline>>,
}

impl AudioWorker {
    fn alive(&self) -> bool {
        !self.shared.is_cancelled() && !self.stop.load(Ordering::Relaxed) && self.status.wanted_gen.load(Ordering::Relaxed) == self.generation
    }

    fn nap(&self, wait: Duration) {
        let step = Duration::from_millis(80);
        let mut slept = Duration::ZERO;
        while slept < wait && self.alive() {
            std::thread::sleep(step);
            slept += step;
        }
    }

    fn run(&mut self, tx: Sender<AudioChunk>) {
        crate::boost_media_thread(true);
        let mut errors = 0u32;
        type SegFetch = (u64, f64, tokio::task::JoinHandle<anyhow::Result<bytes::Bytes>>);
        let mut in_flight: Option<SegFetch> = None;
        while self.alive() {
            if in_flight.is_none() && self.pending.len() <= 1 {
                match self.handle.block_on(fetch_playlist(&self.http, &self.audio_url)) {
                    Ok(pl) => {
                        errors = 0;
                        self.target_dur = pl.target_duration;
                        let last = self.last_seq;
                        let before = self.pending.len();
                        self.pending.extend(pl.segments.into_iter().filter(|s| s.0 > last));
                        if pl.ended && self.pending.is_empty() {
                            break;
                        }
                        if self.pending.is_empty() && self.pending.len() == before {
                            self.nap(Duration::from_millis(300));
                            continue;
                        }
                    }
                    Err(e) => {
                        errors += 1;
                        log::warn!("live {}: audio playlist poll failed ({errors}): {e:#}", self.video_id);
                        if errors >= 3
                            && let Ok(v) = self.handle.block_on(resolve_variant(&self.http, &self.video_id, &self.visitor_data, self.max_height, self.allow_60fps))
                            && let Some(aurl) = v.audio_url
                        {
                            self.audio_url = aurl;
                            errors = 0;
                        } else if errors >= 8 {
                            break;
                        }
                        if self.pending.is_empty() {
                            self.nap(Duration::from_millis(350));
                            continue;
                        }
                    }
                }
            }
            if self.pending.len() > 6 {
                let drop = self.pending.len() - 3;
                self.pending.drain(..drop);
            }
            let (seq, dur, fetch_res) = if let Some((s, d, h)) = in_flight.take() {
                let r = self.handle.block_on(h).map_err(anyhow::Error::from).and_then(|x| x);
                (s, d, r)
            } else {
                let (s, d, url) = self.pending.remove(0);
                self.last_seq = self.last_seq.max(s);
                let r = self.handle.block_on(fetch_segment(&self.http, &url));
                (s, d, r)
            };
            // Pipeline next audio segment download concurrently while we decode & queue this one.
            if in_flight.is_none() && !self.pending.is_empty() {
                let (ns, nd, nurl) = self.pending.remove(0);
                self.last_seq = self.last_seq.max(ns);
                let http = self.http.clone();
                let jh = self.handle.spawn(async move { fetch_segment(&http, &nurl).await });
                in_flight = Some((ns, nd, jh));
            }
            let _ = seq;
            let Ok(bytes) = fetch_res else {
                self.next_pts += dur;
                continue;
            };
            if !self.alive() {
                break;
            }
            let Ok((adts, raw_pts)) = extract_audio(&bytes) else {
                self.next_pts += dur;
                continue;
            };
            let chunk_pts = self.timeline.lock().unwrap().audio_rel_secs(raw_pts, self.next_pts);
            let pcm = self.aac.decode_segment(&adts);
            let secs = if pcm.is_empty() { dur } else { (pcm.len() / self.aac.channels as usize) as f64 / self.aac.rate as f64 };
            self.next_pts = chunk_pts + secs;
            let mut item = (Some(chunk_pts), pcm);
            while !item.1.is_empty() {
                if !self.alive() {
                    if let Some((_, _, h)) = in_flight.take() {
                        h.abort();
                    }
                    self.stop.store(true, Ordering::Relaxed);
                    return;
                }
                match tx.send_timeout(item, Duration::from_millis(100)) {
                    Ok(()) => break,
                    Err(crossbeam_channel::SendTimeoutError::Timeout(c)) => item = c,
                    Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                        if let Some((_, _, h)) = in_flight.take() {
                            h.abort();
                        }
                        self.stop.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            }
        }
        if let Some((_, _, h)) = in_flight.take() {
            h.abort();
        }
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct VideoWorker {
    http: reqwest::Client,
    handle: tokio::runtime::Handle,
    video_id: String,
    visitor_data: String,
    max_height: u32,
    allow_60fps: bool,
    status: Arc<AudioStatus>,
    generation: u64,
    hub: Arc<LiveHub>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    media_url: String,
    last_seq: u64,
    next_pts: f64,
    pending: Vec<(u64, f64, String)>,
    target_dur: f64,
    fps: f64,
    timeline: Arc<Mutex<LiveTimeline>>,
    clock: Arc<LiveClock>,
    video: Option<(u64, H264Decoder, VecDeque<f64>)>,
}

impl VideoWorker {
    fn alive(&self) -> bool {
        !self.shared.is_cancelled() && !self.stop.load(Ordering::Relaxed) && self.status.wanted_gen.load(Ordering::Relaxed) == self.generation
    }

    fn nap(&self, wait: Duration) {
        let step = Duration::from_millis(80);
        let mut slept = Duration::ZERO;
        while slept < wait && self.alive() {
            std::thread::sleep(step);
            slept += step;
        }
    }

    fn run(&mut self) {
        crate::boost_media_thread(false);
        let mut errors = 0u32;
        let mut prev_seq: Option<u64> = None;
        type SegFetch = (u64, f64, tokio::task::JoinHandle<anyhow::Result<bytes::Bytes>>);
        let mut in_flight: Option<SegFetch> = None;
        while self.alive() {
            if self.hub.current().0.is_none() {
                self.video = None;
                if let Some((_, _, h)) = in_flight.take() {
                    h.abort();
                }
                self.pending.clear();
                self.nap(Duration::from_millis(150));
                continue;
            }
            if in_flight.is_none() && self.pending.len() <= 1 {
                match self.handle.block_on(fetch_playlist(&self.http, &self.media_url)) {
                    Ok(pl) => {
                        errors = 0;
                        self.target_dur = pl.target_duration;
                        let last = self.last_seq;
                        let before = self.pending.len();
                        self.pending.extend(pl.segments.into_iter().filter(|s| s.0 > last));
                        if pl.ended && self.pending.is_empty() {
                            break;
                        }
                        if self.pending.is_empty() && self.pending.len() == before {
                            self.nap(Duration::from_millis(300));
                            continue;
                        }
                    }
                    Err(e) => {
                        errors += 1;
                        log::warn!("live {}: video playlist poll failed ({errors}): {e:#}", self.video_id);
                        if errors >= 3
                            && let Ok(v) = self.handle.block_on(resolve_variant(&self.http, &self.video_id, &self.visitor_data, self.max_height, self.allow_60fps))
                        {
                            self.media_url = v.url;
                            self.fps = if v.fps.is_finite() && v.fps >= 10.0 { v.fps } else { 30.0 };
                            errors = 0;
                        } else if errors >= 8 {
                            break;
                        }
                        if self.pending.is_empty() {
                            self.nap(Duration::from_millis(350));
                            continue;
                        }
                    }
                }
            }
            let mut jumped = false;
            if self.pending.len() > 5 {
                let drop = self.pending.len() - 2;
                self.pending.drain(..drop);
                jumped = true;
            }
            let (seq, dur, fetch_res) = if let Some((s, d, h)) = in_flight.take() {
                let r = self.handle.block_on(h).map_err(anyhow::Error::from).and_then(|x| x);
                (s, d, r)
            } else {
                let (s, d, url) = self.pending.remove(0);
                self.last_seq = self.last_seq.max(s);
                let r = self.handle.block_on(fetch_segment(&self.http, &url));
                (s, d, r)
            };
            // Prefetch next video segment over HTTP in parallel while OpenH264 decodes this one.
            if in_flight.is_none() && !self.pending.is_empty() {
                let (ns, nd, nurl) = self.pending.remove(0);
                self.last_seq = self.last_seq.max(ns);
                let http = self.http.clone();
                let jh = self.handle.spawn(async move { fetch_segment(&http, &nurl).await });
                in_flight = Some((ns, nd, jh));
            }
            if prev_seq.is_some_and(|p| seq != p + 1) {
                jumped = true;
            }
            prev_seq = Some(seq);
            let Ok(bytes) = fetch_res else {
                self.next_pts += dur;
                continue;
            };
            if !self.alive() {
                break;
            }
            let Ok(av) = hls::unpack_av_timed(&bytes) else {
                self.next_pts += dur;
                continue;
            };
            let clock_secs = self.clock.heard_secs(&self.status);
            let seg_pts: Vec<f64> = {
                let mut tl = self.timeline.lock().unwrap();
                av.video_pes_pts.iter().map(|&p| tl.video_rel_secs(p, clock_secs)).collect()
            };
            let seg_start = seg_pts.iter().copied().min_by(f64::total_cmp).unwrap_or(self.next_pts);
            let (sink, epoch) = self.hub.current();
            let Some(sink) = sink else {
                self.video = None;
                continue;
            };
            if av.video.is_empty() {
                self.next_pts = seg_start + dur;
                continue;
            }
            if self.video.as_ref().is_none_or(|(e, _, _)| *e != epoch) {
                match H264Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new().flush_after_decode(Flush::NoFlush)) {
                    Ok(d) => self.video = Some((epoch, d, VecDeque::new())),
                    Err(e) => {
                        log::warn!("live {}: no H.264 decoder: {e}", self.video_id);
                        sink.set_failed();
                        break;
                    }
                }
            }
            let alive = || !self.shared.is_cancelled() && !self.stop.load(Ordering::Relaxed) && self.status.wanted_gen.load(Ordering::Relaxed) == self.generation;
            let (emitted, end_pts) = if let Some((_, dec, pending_pts)) = &mut self.video {
                if jumped {
                    pending_pts.clear();
                }
                decode_and_push_h264_segment(dec, pending_pts, &seg_pts, &av.video, &sink, &self.status, &self.clock, seg_start, self.fps, &alive)
            } else {
                (0, seg_start)
            };
            self.next_pts = if emitted > 0 { end_pts } else { seg_start + dur };
        }
        if let Some((_, _, h)) = in_flight.take() {
            h.abort();
        }
    }
}

/// What the muxed live thread keeps between segments.
struct Session {
    http: reqwest::Client,
    handle: tokio::runtime::Handle,
    video_id: String,
    visitor_data: String,
    max_height: u32,
    allow_60fps: bool,
    status: Arc<AudioStatus>,
    generation: u64,
    hub: Arc<LiveHub>,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    media_url: String,
    last_seq: u64,
    /// When the next segment's picture is due, in the shared media clock's seconds.
    next_pts: f64,
    pending: Vec<(u64, f64, String)>,
    target_dur: f64,
    fps: f64,
    aac: AacState,
    timeline: Arc<Mutex<LiveTimeline>>,
    clock: Arc<LiveClock>,
    /// The picture decoder, the hub epoch it was made for, and pending frame PTSs.
    video: Option<(u64, H264Decoder, VecDeque<f64>)>,
}

impl Session {
    fn alive(&self) -> bool {
        !self.shared.is_cancelled() && !self.stop.load(Ordering::Relaxed) && self.status.wanted_gen.load(Ordering::Relaxed) == self.generation
    }

    /// Sleeps `wait` in short steps, so a cancel is seen at once.
    fn nap(&self, wait: Duration) {
        let step = Duration::from_millis(80);
        let mut slept = Duration::ZERO;
        while slept < wait && self.alive() {
            std::thread::sleep(step);
            slept += step;
        }
    }

    fn run(&mut self, tx: Sender<AudioChunk>, rate: u32, channels: u16) {
        crate::boost_media_thread(true);
        let mut errors = 0u32;
        let mut prev_seq: Option<u64> = None;
        while self.alive() {
            if self.pending.is_empty() {
                match self.handle.block_on(fetch_playlist(&self.http, &self.media_url)) {
                    Ok(pl) => {
                        errors = 0;
                        self.target_dur = pl.target_duration;
                        let last = self.last_seq;
                        let before = self.pending.len();
                        self.pending.extend(pl.segments.into_iter().filter(|s| s.0 > last));
                        if pl.ended && self.pending.is_empty() {
                            log::info!("live {}: the stream ended", self.video_id);
                            break;
                        }
                        if self.pending.len() == before {
                            self.nap(Duration::from_millis(350));
                            continue;
                        }
                    }
                    Err(e) => {
                        errors += 1;
                        log::warn!("live {}: playlist poll failed ({errors}): {e:#}", self.video_id);
                        // The playlist's address can expire: ask for a fresh one.
                        if errors >= 3
                            && let Ok(v) = self.handle.block_on(resolve_variant(&self.http, &self.video_id, &self.visitor_data, self.max_height, self.allow_60fps))
                        {
                            self.media_url = v.url;
                            self.fps = if v.fps.is_finite() && v.fps >= 10.0 { v.fps } else { 30.0 };
                            errors = 0;
                        } else if errors >= 8 {
                            break;
                        }
                        self.nap(Duration::from_millis(400));
                        continue;
                    }
                }
            }
            // Far behind (a stall, a slow network): skip ahead to the live edge.
            let mut jumped = false;
            if self.pending.len() > 5 {
                let drop = self.pending.len() - 2;
                self.pending.drain(..drop);
                jumped = true;
            }

            let (seq, dur, url) = self.pending.remove(0);
            if prev_seq.is_some_and(|p| seq != p + 1) {
                jumped = true;
            }
            prev_seq = Some(seq);
            self.last_seq = self.last_seq.max(seq);
            let bytes = match self.handle.block_on(fetch_segment(&self.http, &url)) {
                Ok(b) => b,
                Err(e) => {
                    log::debug!("live {}: segment {seq} failed: {e:#}", self.video_id);
                    self.next_pts += dur;
                    continue;
                }
            };
            if !self.alive() {
                break;
            }
            let Ok(av) = hls::unpack_av_timed(&bytes) else {
                self.next_pts += dur;
                continue;
            };
            let audio_pts = self.timeline.lock().unwrap().audio_rel_secs(av.audio_pts, self.next_pts);
            let pcm = self.aac.decode_segment(&av.audio);
            let secs = if pcm.is_empty() { dur } else { (pcm.len() / channels as usize) as f64 / rate as f64 };
            let clock_secs = self.clock.heard_secs(&self.status);
            let seg_pts: Vec<f64> = {
                let mut tl = self.timeline.lock().unwrap();
                av.video_pes_pts.iter().map(|&p| tl.video_rel_secs(p, clock_secs)).collect()
            };
            let seg_start = seg_pts.iter().copied().min_by(f64::total_cmp).unwrap_or(audio_pts);
            if !pcm.is_empty() && !self.send_audio(&tx, Some(audio_pts), pcm) {
                break;
            }
            self.show(&av.video, &seg_pts, seg_start, jumped);
            self.next_pts = audio_pts + secs;
        }
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Queues `pcm` for playing, waiting while the queue is full. False: playback is over.
    fn send_audio(&self, tx: &Sender<AudioChunk>, pts: Option<f64>, pcm: Vec<f32>) -> bool {
        let mut chunk = (pts, pcm);
        loop {
            if !self.alive() {
                return false;
            }
            match tx.send_timeout(chunk, Duration::from_millis(100)) {
                Ok(()) => return true,
                Err(crossbeam_channel::SendTimeoutError::Timeout(c)) => chunk = c,
                Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return false,
            }
        }
    }

    /// Decodes the segment's picture frame-by-frame with pacing, when the video is on show.
    fn show(&mut self, h264: &[u8], seg_pts: &[f64], seg_start: f64, jumped: bool) {
        let (sink, epoch) = self.hub.current();
        let Some(sink) = sink else {
            self.video = None;
            return;
        };
        if h264.is_empty() {
            return;
        }
        if self.video.as_ref().is_none_or(|(e, _, _)| *e != epoch) {
            // A new player starts from a keyframe, which a segment begins with.
            match H264Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new().flush_after_decode(Flush::NoFlush)) {
                Ok(d) => self.video = Some((epoch, d, VecDeque::new())),
                Err(e) => {
                    log::warn!("live {}: no H.264 decoder: {e}", self.video_id);
                    sink.set_failed();
                    return;
                }
            }
        }
        let alive = || !self.shared.is_cancelled() && !self.stop.load(Ordering::Relaxed) && self.status.wanted_gen.load(Ordering::Relaxed) == self.generation;
        if let Some((_, dec, pending_pts)) = &mut self.video {
            if jumped {
                pending_pts.clear();
            }
            decode_and_push_h264_segment(dec, pending_pts, seg_pts, h264, &sink, &self.status, &self.clock, seg_start, self.fps, &alive);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_best_variant_under_max_height_preferring_30fps() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,FRAME-RATE=30.000
v360.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1800000,RESOLUTION=1280x720,FRAME-RATE=60.000
v720_60.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=1280x720,FRAME-RATE=30.000
v720_30.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3500000,RESOLUTION=1920x1080,FRAME-RATE=30.000
v1080.m3u8
";
        let base = reqwest::Url::parse("https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8").unwrap();
        let v720 = pick_variant(master, &base, 720, false).unwrap();
        assert_eq!(v720.height, 720);
        assert!((v720.fps - 30.0).abs() < 1e-6);
        assert!(v720.url.ends_with("/v720_30.m3u8"));

        let v720_60 = pick_variant(master, &base, 720, true).unwrap();
        assert_eq!(v720_60.height, 720);
        assert!((v720_60.fps - 60.0).abs() < 1e-6);
        assert!(v720_60.url.ends_with("/v720_60.m3u8"));

        let v480 = pick_variant(master, &base, 480, false).unwrap();
        assert_eq!(v480.height, 360);
    }

    #[test]
    fn preserves_fractional_frame_rate() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=1280x720,FRAME-RATE=29.970
v720_2997.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1280x720,FRAME-RATE=59.940
v720_5994.m3u8
";
        let base = reqwest::Url::parse("https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8").unwrap();
        let v30 = pick_variant(master, &base, 720, false).unwrap();
        assert!((v30.fps - 29.97).abs() < 1e-4);
        let v60 = pick_variant(master, &base, 720, true).unwrap();
        assert!((v60.fps - 59.94).abs() < 1e-4);
    }

    #[test]
    fn timeline_keeps_audio_and_video_on_same_clock_and_offsets_unrelated_origins() {
        let mut tl = LiveTimeline::default();
        assert!((tl.audio_rel_secs(Some(900_000), 0.0) - 0.0).abs() < 1e-6);
        assert!((tl.video_rel_secs(900_000 + 45_000, 0.0) - 0.5).abs() < 1e-6);

        let mut unrelated = LiveTimeline::default();
        assert!((unrelated.audio_rel_secs(Some(90_000), 0.0) - 0.0).abs() < 1e-6);
        assert!((unrelated.video_rel_secs(90_000 * 1000, 1.5) - 1.5).abs() < 1e-6);
        assert!((unrelated.video_rel_secs(90_000 * 1001, 1.5) - 2.5).abs() < 1e-6);
    }

    #[test]
    fn attaches_separate_audio_rendition_and_prefers_h264() {
        let master = r#"#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="234",NAME="Default",DEFAULT=YES,AUTOSELECT=YES,URI="a128.m3u8"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="234",NAME="Low",DEFAULT=NO,AUTOSELECT=NO,URI="a64.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=4200000,RESOLUTION=1920x1080,FRAME-RATE=60.000,CODECS="vp09.00.41.08,mp4a.40.2",AUDIO="234"
v1080_vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3800000,RESOLUTION=1920x1080,FRAME-RATE=60.000,CODECS="avc1.64002a,mp4a.40.2",AUDIO="234"
v1080_h264.m3u8
"#;
        let base = reqwest::Url::parse("https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8").unwrap();
        let v = pick_variant(master, &base, 1080, true).unwrap();
        assert_eq!(v.height, 1080);
        assert!(v.url.ends_with("/v1080_h264.m3u8"));
        assert_eq!(v.audio_url.as_deref(), Some("https://manifest.googlevideo.com/api/manifest/hls_variant/a128.m3u8"));
    }

    #[test]
    fn parses_live_media_playlist_sequences() {
        let media = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:5
#EXT-X-MEDIA-SEQUENCE:420
#EXTINF:5.0,
sq/420.ts
#EXTINF:5.0,
sq/421.ts
";
        let base = reqwest::Url::parse("https://manifest.googlevideo.com/live/index.m3u8").unwrap();
        let pl = parse_live_playlist(media, &base).unwrap();
        assert_eq!(pl.media_sequence, 420);
        assert_eq!(pl.target_duration, 5.0);
        assert!(!pl.ended);
        assert_eq!(pl.segments.len(), 2);
        assert_eq!(pl.segments[0].0, 420);
        assert_eq!(pl.segments[1].0, 421);
        assert_eq!(pl.segments[1].2, "https://manifest.googlevideo.com/live/sq/421.ts");
    }
}
