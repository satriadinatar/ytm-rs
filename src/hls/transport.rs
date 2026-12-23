//! Extract the ADTS audio track from a complete MPEG-TS HLS segment.

use bytes::Bytes;
use mpeg2ts_reader::StreamType;
use mpeg2ts_reader::demultiplex::{self, Demultiplex, FilterChangeset, FilterRequest, NullPacketFilter, PatPacketFilter, PmtPacketFilter};
use mpeg2ts_reader::packet::{Packet, Pid};
use mpeg2ts_reader::pes::{ElementaryStreamConsumer, PesContents, PesHeader, PesPacketFilter, PtsDts};

mpeg2ts_reader::packet_filter_switch! {
    Filter<AudioContext> {
        Pat: PatPacketFilter<AudioContext>,
        Pmt: PmtPacketFilter<AudioContext>,
        Audio: PesPacketFilter<AudioContext, AudioConsumer>,
        Ignore: NullPacketFilter<AudioContext>,
    }
}

#[derive(Default)]
pub struct AudioContext {
    changes: FilterChangeset<Filter>,
    audio_pid: Option<Pid>,
    audio: Vec<u8>,
    damaged: bool,
}

impl demultiplex::DemuxContext for AudioContext {
    type F = Filter;

    fn filter_changeset(&mut self) -> &mut FilterChangeset<Filter> {
        &mut self.changes
    }

    fn construct(&mut self, request: FilterRequest<'_, '_>) -> Filter {
        match request {
            FilterRequest::ByPid(Pid::PAT) => Filter::Pat(PatPacketFilter::default()),
            FilterRequest::Pmt { pid, program_number } => Filter::Pmt(PmtPacketFilter::new(pid, program_number)),
            FilterRequest::ByStream { stream_type: StreamType::ADTS, stream_info, .. }
                if *self.audio_pid.get_or_insert(stream_info.elementary_pid()) == stream_info.elementary_pid() =>
            {
                Filter::Audio(PesPacketFilter::new(AudioConsumer))
            }
            _ => Filter::Ignore(NullPacketFilter::default()),
        }
    }
}

pub struct AudioConsumer;

impl ElementaryStreamConsumer<AudioContext> for AudioConsumer {
    fn start_stream(&mut self, _: &mut AudioContext) {}

    fn begin_packet(&mut self, ctx: &mut AudioContext, header: PesHeader<'_>) {
        match header.contents() {
            PesContents::Parsed(Some(packet)) => ctx.audio.extend_from_slice(packet.payload()),
            _ => ctx.damaged = true,
        }
    }

    fn continue_packet(&mut self, ctx: &mut AudioContext, data: &[u8]) {
        ctx.audio.extend_from_slice(data);
    }

    fn end_packet(&mut self, _: &mut AudioContext) {}

    fn continuity_error(&mut self, ctx: &mut AudioContext) {
        ctx.damaged = true;
    }
}

pub(crate) fn unpack_audio(segment: &[u8]) -> anyhow::Result<Bytes> {
    let (packets, remainder) = segment.as_chunks::<{ Packet::SIZE }>();
    anyhow::ensure!(!packets.is_empty() && remainder.is_empty()
        && packets.iter().all(|packet| packet[0] == 0x47), "invalid MPEG-TS segment");
    let mut ctx = AudioContext::default();
    Demultiplex::new(&mut ctx).push(&mut ctx, segment);
    anyhow::ensure!(!ctx.damaged, "damaged MPEG-TS audio track");
    anyhow::ensure!(!ctx.audio.is_empty(), "no AAC frames in MPEG-TS segment");
    let mut offset = 0;
    while offset < ctx.audio.len() {
        let frame = super::adts_at(&ctx.audio, offset)
            .ok_or_else(|| anyhow::anyhow!("incomplete or invalid AAC frame in MPEG-TS segment"))?;
        offset = frame.next;
    }
    Ok(ctx.audio.into())
}

mpeg2ts_reader::packet_filter_switch! {
    AvFilter<AvContext> {
        Pat: PatPacketFilter<AvContext>,
        Pmt: PmtPacketFilter<AvContext>,
        Audio: PesPacketFilter<AvContext, AvAudioConsumer>,
        Video: PesPacketFilter<AvContext, AvVideoConsumer>,
        Ignore: NullPacketFilter<AvContext>,
    }
}

#[derive(Default)]
pub struct AvContext {
    changes: FilterChangeset<AvFilter>,
    audio_pid: Option<Pid>,
    video_pid: Option<Pid>,
    audio: Vec<u8>,
    video: Vec<u8>,
    audio_pts: Option<u64>,
    video_pes_pts: Vec<u64>,
    seen_streams: Vec<u8>,
}

/// Demuxed audio/video payloads from an MPEG-TS segment with their 90 kHz 33-bit PES PTS.
#[derive(Default)]
pub(crate) struct AvSegment {
    pub audio: Vec<u8>,
    pub video: Vec<u8>,
    /// First audio PES PTS seen in this segment, if present.
    pub audio_pts: Option<u64>,
    /// Video PES PTS values in packet arrival order (one per video access unit that had PTS).
    pub video_pes_pts: Vec<u64>,
}

/// Signed delta `(ts - base)` in seconds on a 33-bit 90 kHz MPEG clock.
pub(crate) fn mpeg_pts_diff_secs(ts: u64, base: u64) -> f64 {
    const WRAP: u64 = 1u64 << 33;
    const HALF: u64 = 1u64 << 32;
    let diff = ts.wrapping_sub(base) & (WRAP - 1);
    let signed = if diff >= HALF {
        diff as i64 - WRAP as i64
    } else {
        diff as i64
    };
    signed as f64 / 90_000.0
}

fn pes_pts(header: &PesHeader<'_>) -> Option<u64> {
    let PesContents::Parsed(Some(packet)) = header.contents() else { return None };
    match packet.pts_dts() {
        Ok(PtsDts::PtsOnly(Ok(ts))) | Ok(PtsDts::Both { pts: Ok(ts), .. }) => Some(ts.value()),
        _ => None,
    }
}

impl demultiplex::DemuxContext for AvContext {
    type F = AvFilter;

    fn filter_changeset(&mut self) -> &mut FilterChangeset<AvFilter> {
        &mut self.changes
    }

    fn construct(&mut self, request: FilterRequest<'_, '_>) -> AvFilter {
        match request {
            FilterRequest::ByPid(Pid::PAT) => AvFilter::Pat(PatPacketFilter::default()),
            FilterRequest::Pmt { pid, program_number } => AvFilter::Pmt(PmtPacketFilter::new(pid, program_number)),
            FilterRequest::ByStream { stream_type, stream_info, .. } => {
                let raw = stream_type.0;
                if !self.seen_streams.contains(&raw) {
                    self.seen_streams.push(raw);
                }
                match stream_type {
                    StreamType::ADTS
                        if *self.audio_pid.get_or_insert(stream_info.elementary_pid()) == stream_info.elementary_pid() =>
                    {
                        AvFilter::Audio(PesPacketFilter::new(AvAudioConsumer))
                    }
                    StreamType::H264
                        if *self.video_pid.get_or_insert(stream_info.elementary_pid()) == stream_info.elementary_pid() =>
                    {
                        AvFilter::Video(PesPacketFilter::new(AvVideoConsumer))
                    }
                    _ => AvFilter::Ignore(NullPacketFilter::default()),
                }
            }
            _ => AvFilter::Ignore(NullPacketFilter::default()),
        }
    }
}

pub struct AvAudioConsumer;

impl ElementaryStreamConsumer<AvContext> for AvAudioConsumer {
    fn start_stream(&mut self, _: &mut AvContext) {}
    fn begin_packet(&mut self, ctx: &mut AvContext, header: PesHeader<'_>) {
        if ctx.audio_pts.is_none()
            && let Some(pts) = pes_pts(&header)
        {
            ctx.audio_pts = Some(pts);
        }
        if let PesContents::Parsed(Some(packet)) = header.contents() {
            ctx.audio.extend_from_slice(packet.payload());
        }
    }
    fn continue_packet(&mut self, ctx: &mut AvContext, data: &[u8]) {
        ctx.audio.extend_from_slice(data);
    }
    fn end_packet(&mut self, _: &mut AvContext) {}
    fn continuity_error(&mut self, _: &mut AvContext) {}
}

pub struct AvVideoConsumer;

impl ElementaryStreamConsumer<AvContext> for AvVideoConsumer {
    fn start_stream(&mut self, _: &mut AvContext) {}
    fn begin_packet(&mut self, ctx: &mut AvContext, header: PesHeader<'_>) {
        if let Some(pts) = pes_pts(&header) {
            ctx.video_pes_pts.push(pts);
        }
        if let PesContents::Parsed(Some(packet)) = header.contents() {
            ctx.video.extend_from_slice(packet.payload());
        }
    }
    fn continue_packet(&mut self, ctx: &mut AvContext, data: &[u8]) {
        ctx.video.extend_from_slice(data);
    }
    fn end_packet(&mut self, _: &mut AvContext) {}
    fn continuity_error(&mut self, _: &mut AvContext) {}
}

/// Extract ADTS AAC audio, Annex-B H.264 video, and PES PTS timestamps from a muxed
/// MPEG-TS live HLS segment.
pub(crate) fn unpack_av_timed(segment: &[u8]) -> anyhow::Result<AvSegment> {
    let (packets, remainder) = segment.as_chunks::<{ Packet::SIZE }>();
    anyhow::ensure!(
        !packets.is_empty() && remainder.is_empty() && packets.iter().all(|packet| packet[0] == 0x47),
        "invalid MPEG-TS segment"
    );
    let mut ctx = AvContext::default();
    Demultiplex::new(&mut ctx).push(&mut ctx, segment);
    if ctx.audio.is_empty() && !ctx.seen_streams.is_empty() {
        log::debug!("mpeg-ts segment had no ADTS audio; PMT stream types: {:02X?}", ctx.seen_streams);
    }
    Ok(AvSegment {
        audio: ctx.audio,
        video: ctx.video,
        audio_pts: ctx.audio_pts,
        video_pes_pts: ctx.video_pes_pts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpeg_pts_diff_handles_33bit_wrap() {
        let wrap = 1u64 << 33;
        assert!((mpeg_pts_diff_secs(90_000, 0) - 1.0).abs() < 1e-6);
        assert!((mpeg_pts_diff_secs(0, 90_000) + 1.0).abs() < 1e-6);
        assert!((mpeg_pts_diff_secs(45_000, wrap - 45_000) - 1.0).abs() < 1e-6);
        assert!((mpeg_pts_diff_secs(wrap - 45_000, 45_000) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_missing_transport_packet_cannot_leave_a_partial_aac_frame() {
        // A 440 Hz sine at 44.1 kHz, encoded as stereo AAC in MPEG-TS.
        let segment = include_bytes!("testdata/aac.ts");
        let audio = unpack_audio(segment).unwrap();
        assert_eq!(audio.len(), 1379);

        // The last AAC frame spans two TS packets. Dropping the last packet leaves
        // a valid TS sync and continuity count, but fewer bytes than ADTS declares.
        assert!(unpack_audio(&segment[..segment.len() - Packet::SIZE]).is_err());
    }
}
