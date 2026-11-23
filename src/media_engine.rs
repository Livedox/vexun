use ffmpeg::ChannelLayout;
use ffmpeg::format::Pixel;
use ffmpeg::format::sample::{Sample, Type as SampleType};
use ffmpeg::media::Type;
use ffmpeg::software::resampling::Context as SwrContext;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use ffmpeg_next as ffmpeg;
use flume::{Receiver, Sender};
use ringbuf::HeapProd;
use ringbuf::traits::Producer;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::media_clock::MediaClock;

#[derive(Debug, Clone)]
pub struct TrackInfo {
    pub index: usize,
    pub kind: TrackKind,
    pub language: Option<String>,
    pub title: Option<String>,
    pub codec_name: String,
    pub extra: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Debug, Clone)]
pub struct MediaMetadata {
    pub duration_us: i64,
    pub tracks: Vec<TrackInfo>,
    pub has_video: bool,
    pub has_audio: bool,
}

#[derive(Debug, Clone)]
pub struct SubtitleEvent {
    pub start_us: i64,
    pub end_us: i64,
    pub text: String,
}

pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub pts_us: i64,
}

pub enum PlayerCommand {
    Open {
        path: PathBuf,
        audio_only: bool,
        target_video_size: (u32, u32),
        target_sample_rate: u32,
    },
    Seek(i64),
    SelectVideoTrack(Option<usize>),
    SelectAudioTrack(Option<usize>),
    SelectSubtitleTrack(Option<usize>),
    ResizeVideo(u32, u32),
    WakeUp,
    Stop,
}

pub enum PlayerEvent {
    Loaded(MediaMetadata),
    Error(String),
    EndOfFile,
}

/// Единые сообщения для внутренних воркеров (один канал на воркер!)
enum VideoMsg {
    Open(ffmpeg::codec::Parameters, ffmpeg::Rational, u32, u32),
    Packet(ffmpeg::Packet, u64),
    Resize(u32, u32),
    Flush,
}

enum AudioMsg {
    Open(ffmpeg::codec::Parameters, ffmpeg::Rational, u32),
    Packet(ffmpeg::Packet, u64),
    Flush,
}

#[derive(Clone)]
pub struct MediaPlayerHandler {
    cmd_tx: Sender<PlayerCommand>,
    pub clock: MediaClock,
    join_handle: Arc<Option<JoinHandle<()>>>,
}

impl MediaPlayerHandler {
    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn set_paused(&self, paused: bool) {
        self.clock.set_paused(paused);
        if !paused {
            let _ = self.cmd_tx.send(PlayerCommand::WakeUp);
        }
    }

    pub fn seek(&self, target_us: i64) {
        let _ = self.cmd_tx.send(PlayerCommand::Seek(target_us.max(0)));
    }
}

impl Drop for MediaPlayerHandler {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(PlayerCommand::Stop);
        if let Some(h) = Arc::get_mut(&mut self.join_handle).and_then(|o| o.take()) {
            let _ = h.join();
        }
    }
}

pub struct MediaOutputs {
    pub events: Receiver<PlayerEvent>,
    pub video_frames: Receiver<DecodedVideoFrame>,
    pub subtitles: Receiver<SubtitleEvent>,
}

pub struct MediaEngine;

impl MediaEngine {
    pub fn spawn(clock: MediaClock, prod: HeapProd<f32>) -> (MediaPlayerHandler, MediaOutputs) {
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (event_tx, event_rx) = flume::unbounded();
        let (video_out_tx, video_out_rx) = flume::bounded(2);
        let (sub_tx, sub_rx) = flume::bounded(64);

        // Два простых канала к воркерам (закрытие канала автоматически завершает поток!)
        let (v_tx, v_rx) = flume::bounded::<VideoMsg>(64);
        let (a_tx, a_rx) = flume::bounded::<AudioMsg>(128);

        // 1. Поток ВИДЕО
        let v_clock = clock.clone();
        let v_handle = thread::spawn(move || run_video_worker(v_rx, video_out_tx, v_clock));

        // 2. Поток АУДИО
        let a_clock = clock.clone();
        let a_handle = thread::spawn(move || run_audio_worker(a_rx, prod, a_clock));

        // 3. Поток ДЕМУЛЬТИПЛЕКСЕРА
        let d_clock = clock.clone();
        let join_handle = thread::spawn(move || {
            Demuxer {
                cmd_rx,
                event_tx,
                sub_tx,
                v_tx,
                a_tx,
                clock: d_clock,
                ictx: None,
                active_v: None,
                active_a: None,
                active_s: None,
                sub_dec: None,
                audio_only: false,
                target_size: (0, 0),
                target_rate: 48000,
                eof: false,
            }
            .run();

            // Когда Demuxer выходит (Stop), v_tx и a_tx уничтожаются,
            // и оба воркера сами выходят из `while let Ok(msg) = rx.recv()`
            let _ = v_handle.join();
            let _ = a_handle.join();
        });

        (
            MediaPlayerHandler {
                cmd_tx,
                clock,
                join_handle: Arc::new(Some(join_handle)),
            },
            MediaOutputs {
                events: event_rx,
                video_frames: video_out_rx,
                subtitles: sub_rx,
            },
        )
    }
}

// ============================================================================
// 1. ВОРКЕР ВИДЕО (ровно одна функция!)
// ============================================================================
fn run_video_worker(rx: Receiver<VideoMsg>, out_tx: Sender<DecodedVideoFrame>, clock: MediaClock) {
    let mut state: Option<(ffmpeg::decoder::Video, SwsContext, ffmpeg::Rational)> = None;
    let mut raw = frame::Video::empty();

    while let Ok(msg) = rx.recv() {
        match msg {
            VideoMsg::Open(params, tb, req_w, req_h) => {
                if let Ok(mut ctx) = ffmpeg::codec::context::Context::from_parameters(params) {
                    ctx.set_threading(ffmpeg::threading::Config {
                        kind: ffmpeg::threading::Type::Frame,
                        count: 0,
                    });
                    if let Ok(dec) = ctx.decoder().video() {
                        let w = if req_w == 0 { dec.width() } else { req_w };
                        let h = if req_h == 0 { dec.height() } else { req_h };
                        if let Ok(scaler) = SwsContext::get(
                            dec.format(),
                            dec.width(),
                            dec.height(),
                            Pixel::RGBA,
                            w,
                            h,
                            Flags::FAST_BILINEAR,
                        ) {
                            state = Some((dec, scaler, tb));
                        }
                    }
                }
            }
            VideoMsg::Resize(w, h) => {
                if let Some((dec, scaler, _)) = &mut state {
                    if w > 0 && h > 0 {
                        let _ = scaler.cached(
                            dec.format(),
                            dec.width(),
                            dec.height(),
                            Pixel::RGBA,
                            w,
                            h,
                            Flags::FAST_BILINEAR,
                        );
                    }
                }
            }
            VideoMsg::Flush => {
                if let Some((dec, _, _)) = &mut state {
                    dec.flush();
                }
            }
            VideoMsg::Packet(packet, genc) => {
                if genc != clock.current_generation() {
                    continue;
                }
                let Some((dec, scaler, tb)) = &mut state else {
                    continue;
                };

                if dec.send_packet(&packet).is_ok() {
                    while dec.receive_frame(&mut raw).is_ok() {
                        if genc != clock.current_generation() {
                            break;
                        }

                        let raw_pts = raw.pts().or_else(|| raw.timestamp()).unwrap_or(0);
                        let pts_us = pts_to_us(raw_pts, *tb);

                        if pts_us < clock.seek_target_us() {
                            continue;
                        }

                        clock.anchor_video_pts_if_no_audio(pts_us);

                        // Точная синхронизация со звуком + мгновенная пауза
                        loop {
                            if genc != clock.current_generation() {
                                break;
                            }
                            if clock.is_paused() {
                                thread::sleep(Duration::from_millis(5));
                                continue;
                            }
                            let now_us = clock.time_us();
                            if now_us < 0 {
                                thread::sleep(Duration::from_millis(2));
                                continue;
                            }
                            let diff = pts_us - now_us;
                            if diff <= 1_500 || diff > 5_000_000 {
                                break;
                            }
                            thread::sleep(Duration::from_micros((diff - 1_000).min(5_000) as u64));
                        }

                        if genc != clock.current_generation() {
                            break;
                        }

                        let mut rgba_frame = frame::Video::empty();
                        if scaler.run(&raw, &mut rgba_frame).is_ok() {
                            let frame_msg = DecodedVideoFrame {
                                width: rgba_frame.width(),
                                height: rgba_frame.height(),
                                rgba: strip_stride(&rgba_frame),
                                pts_us,
                            };
                            if out_tx.send(frame_msg).is_err() {
                                return; // UI закрылся
                            }
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// 2. ВОРКЕР АУДИО (ровно одна функция!)
// ============================================================================
fn run_audio_worker(rx: Receiver<AudioMsg>, mut prod: HeapProd<f32>, clock: MediaClock) {
    let mut state: Option<(ffmpeg::decoder::Audio, SwrContext, ffmpeg::Rational)> = None;
    let mut raw = frame::Audio::empty();
    while let Ok(msg) = rx.recv() {
        match msg {
            AudioMsg::Open(params, tb, out_rate) => {
                if let Ok(ctx) = ffmpeg::codec::context::Context::from_parameters(params) {
                    if let Ok(dec) = ctx.decoder().audio() {
                        let layout = if dec.channel_layout().is_empty() {
                            ChannelLayout::default(dec.channels() as i32)
                        } else {
                            dec.channel_layout()
                        };
                        if let Ok(swr) = SwrContext::get(
                            dec.format(),
                            layout,
                            dec.rate(),
                            Sample::F32(SampleType::Packed),
                            ChannelLayout::STEREO,
                            out_rate,
                        ) {
                            state = Some((dec, swr, tb));
                        }
                    }
                }
            }
            AudioMsg::Flush => {
                if let Some((dec, swr, _)) = &mut state {
                    dec.flush();
                    let mut dummy = frame::Audio::empty();
                    while swr.flush(&mut dummy).map(|m| m.is_some()).unwrap_or(false) {}
                }
            }
            AudioMsg::Packet(packet, genc) => {
                if genc != clock.current_generation() {
                    continue;
                }
                let Some((dec, swr, tb)) = &mut state else {
                    continue;
                };
                if dec.send_packet(&packet).is_ok() {
                    while dec.receive_frame(&mut raw).is_ok() {
                        if genc != clock.current_generation() {
                            break;
                        }
                        let raw_pts = raw.pts().or_else(|| raw.timestamp()).unwrap_or(0);
                        let pts_us = pts_to_us(raw_pts, *tb);
                        if pts_us < clock.seek_target_us() {
                            continue;
                        }
                        let mut resampled = frame::Audio::empty();
                        if let Ok(delay) = swr.run(&raw, &mut resampled) {
                            push_samples(&mut prod, &clock, &resampled, pts_us, genc);
                            if delay.is_some() {
                                while let Ok(more) = swr.flush(&mut resampled) {
                                    if resampled.samples() == 0 {
                                        break;
                                    }
                                    push_samples(&mut prod, &clock, &resampled, pts_us, genc);
                                    if more.is_none() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
fn push_samples(
    prod: &mut HeapProd<f32>,
    clock: &MediaClock,
    resampled: &frame::Audio,
    pts_us: i64,
    genc: u64,
) {
    let count = resampled.samples();
    if count == 0 || genc != clock.current_generation() {
        return;
    }
    let byte_len = count * 2 * std::mem::size_of::<f32>();
    let samples: Vec<f32> = resampled.data(0)[..byte_len]
        .chunks_exact(4)
        .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    clock.anchor_audio_pts(pts_us);
    let mut written = 0;
    while written < samples.len() {
        if genc != clock.current_generation() {
            return;
        }
        written += prod.push_slice(&samples[written..]);
        if written < samples.len() {
            thread::sleep(Duration::from_millis(2));
        }
    }
}
// ============================================================================
// 3. ДЕМУЛЬТИПЛЕКСЕР (управляет чтением файла и рассылкой)
// ============================================================================
struct Demuxer {
    cmd_rx: Receiver<PlayerCommand>,
    event_tx: Sender<PlayerEvent>,
    sub_tx: Sender<SubtitleEvent>,
    v_tx: Sender<VideoMsg>,
    a_tx: Sender<AudioMsg>,
    clock: MediaClock,
    ictx: Option<ffmpeg::format::context::Input>,
    active_v: Option<usize>,
    active_a: Option<usize>,
    active_s: Option<usize>,
    sub_dec: Option<ffmpeg::decoder::Subtitle>,
    audio_only: bool,
    target_size: (u32, u32),
    target_rate: u32,
    eof: bool,
}


impl Demuxer {
    fn run(&mut self) {
        let mut packet = ffmpeg::Packet::empty();
        loop {
            if self.ictx.is_none() || self.eof || self.clock.is_paused() {
                let Ok(cmd) = self.cmd_rx.recv() else { return };
                if !self.handle_cmd(cmd) {
                    return;
                }
                continue;
            }
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if !self.handle_cmd(cmd) {
                    return;
                }
            }
            if self.eof || self.clock.is_paused() {
                continue;
            }
            let read_res = self.ictx.as_mut().map(|ctx| packet.read(ctx));
            match read_res {
                Some(Ok(())) => {
                    let idx = packet.stream();
                    let genc = self.clock.current_generation();
                    if Some(idx) == self.active_v {
                        if !self.send_video(packet.clone(), genc) {
                            return;
                        }
                    } else if Some(idx) == self.active_a {
                        if !self.send_audio(packet.clone(), genc) {
                            return;
                        }
                    } else if Some(idx) == self.active_s {
                        self.decode_sub(&packet);
                    }
                }
                Some(Err(ffmpeg::Error::Eof)) => {
                    self.eof = true;
                    let _ = self.event_tx.send(PlayerEvent::EndOfFile);
                }
                Some(Err(_)) | None => {}
            }
        }
    }
    /// Неблокирующая отправка в видеоворкер (не теряет пакет при паузе, но сбрасывает при Seek!)
    fn send_video(&mut self, pkt: ffmpeg::Packet, genc: u64) -> bool {
        let mut msg = VideoMsg::Packet(pkt, genc);
        loop {
            match self.v_tx.try_send(msg) {
                Ok(()) => return true,
                Err(flume::TrySendError::Full(returned)) => {
                    msg = returned;
                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                        let reset =
                            matches!(cmd, PlayerCommand::Seek(..) | PlayerCommand::Open { .. });
                        if !self.handle_cmd(cmd) {
                            return false;
                        }
                        if reset {
                            return true;
                        }
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(flume::TrySendError::Disconnected(..)) => return false,
            }
        }
    }
    fn send_audio(&mut self, pkt: ffmpeg::Packet, genc: u64) -> bool {
        let mut msg = AudioMsg::Packet(pkt, genc);
        loop {
            match self.a_tx.try_send(msg) {
                Ok(()) => return true,
                Err(flume::TrySendError::Full(returned)) => {
                    msg = returned;
                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                        let reset =
                            matches!(cmd, PlayerCommand::Seek(..) | PlayerCommand::Open { .. });
                        if !self.handle_cmd(cmd) {
                            return false;
                        }
                        if reset {
                            return true;
                        }
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(flume::TrySendError::Disconnected(..)) => return false,
            }
        }
    }
    fn handle_cmd(&mut self, cmd: PlayerCommand) -> bool {
        match cmd {
            PlayerCommand::Open {
                path,
                audio_only,
                target_video_size,
                target_sample_rate,
            } => {
                self.audio_only = audio_only;
                self.target_size = target_video_size;
                self.target_rate = target_sample_rate;
                self.open_file(&path);
            }
            PlayerCommand::Seek(target_us) => {
                self.clock.start_seek(target_us);
                self.eof = false;
                if let Some(ictx) = &mut self.ictx {
                    let min_ts = (target_us - 10_000_000).max(0);
                    if ictx
                        .seek(target_us, min_ts..target_us)
                        .or_else(|_| ictx.seek(target_us, ..target_us))
                        .is_ok()
                    {
                        let _ = self.v_tx.send(VideoMsg::Flush);
                        let _ = self.a_tx.send(AudioMsg::Flush);
                        if let Some(s) = &mut self.sub_dec {
                            s.flush();
                        }
                    }
                }
            }
            PlayerCommand::SelectVideoTrack(idx) => {
                self.active_v = idx;
                self.init_video();
            }
            PlayerCommand::SelectAudioTrack(idx) => {
                self.active_a = idx;
                self.init_audio();
            }
            PlayerCommand::SelectSubtitleTrack(idx) => {
                self.active_s = idx;
                self.init_sub();
            }
            PlayerCommand::ResizeVideo(w, h) => {
                self.target_size = (w, h);
                let _ = self.v_tx.send(VideoMsg::Resize(w, h));
            }
            PlayerCommand::WakeUp => {}
            PlayerCommand::Stop => return false,
        }
        true
    }
    fn open_file(&mut self, path: &PathBuf) {
        let ictx = match ffmpeg::format::input(path) {
            Ok(ctx) => ctx,
            Err(e) => {
                let _ = self.event_tx.send(PlayerEvent::Error(e.to_string()));
                return;
            }
        };
        let mut tracks = Vec::new();
        let mut first_v = None;
        let mut first_a = None;
        let mut first_s = None;
        for s in ictx.streams() {
            let idx = s.index();
            let params = s.parameters();
            let meta = s.metadata();
            let language = meta.get("language").map(str::to_string);
            let title = meta
                .get("title")
                .or_else(|| meta.get("handler_name"))
                .map(str::to_string);
            let codec_name = ffmpeg::codec::decoder::find(params.id())
                .map(|c| c.name().to_string())
                .unwrap_or_default();
            match params.medium() {
                Type::Video => {
                    if s.disposition()
                        .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC)
                    {
                        continue;
                    }
                    if first_v.is_none() {
                        first_v = Some(idx);
                    }
                    tracks.push(TrackInfo {
                        index: idx,
                        kind: TrackKind::Video,
                        language,
                        title,
                        codec_name,
                        extra: String::new(),
                    });
                }
                Type::Audio => {
                    if first_a.is_none() {
                        first_a = Some(idx);
                    }
                    tracks.push(TrackInfo {
                        index: idx,
                        kind: TrackKind::Audio,
                        language,
                        title,
                        codec_name,
                        extra: String::new(),
                    });
                }
                Type::Subtitle => {
                    if first_s.is_none() {
                        first_s = Some(idx);
                    }
                    tracks.push(TrackInfo {
                        index: idx,
                        kind: TrackKind::Subtitle,
                        language,
                        title,
                        codec_name,
                        extra: String::new(),
                    });
                }
                _ => {}
            }
        }
        let meta = MediaMetadata {
            duration_us: ictx.duration().max(0),
            has_video: first_v.is_some() && !self.audio_only,
            has_audio: first_a.is_some(),
            tracks,
        };
        self.clock.reset(meta.has_audio);
        self.ictx = Some(ictx);
        self.eof = false;
        self.active_v = if self.audio_only { None } else { first_v };
        self.active_a = first_a;
        self.active_s = first_s;
        self.init_video();
        self.init_audio();
        self.init_sub();
        let _ = self.event_tx.send(PlayerEvent::Loaded(meta));
    }
    fn init_video(&self) {
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_v) {
            if let Some(s) = ictx.stream(idx) {
                let _ = self.v_tx.send(VideoMsg::Open(
                    s.parameters(),
                    s.time_base(),
                    self.target_size.0,
                    self.target_size.1,
                ));
            }
        }
    }
    fn init_audio(&self) {
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_a) {
            if let Some(s) = ictx.stream(idx) {
                let _ = self.a_tx.send(AudioMsg::Open(
                    s.parameters(),
                    s.time_base(),
                    self.target_rate,
                ));
            }
        }
    }
    fn init_sub(&mut self) {
        self.sub_dec = None;
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_s) {
            if let Some(s) = ictx.stream(idx) {
                if let Ok(ctx) = ffmpeg::codec::context::Context::from_parameters(s.parameters()) {
                    self.sub_dec = ctx.decoder().subtitle().ok();
                }
            }
        }
    }
    fn decode_sub(&mut self, packet: &ffmpeg::Packet) {
        let (Some(dec), Some(ictx), Some(idx)) = (&mut self.sub_dec, &self.ictx, self.active_s)
        else {
            return;
        };
        let Some(s) = ictx.stream(idx) else { return };
        let mut sub = ffmpeg::Subtitle::new();
        if dec.decode(packet, &mut sub).is_ok() {
            let start_us = pts_to_us(packet.pts().unwrap_or(0), s.time_base());
            let dur_us = (sub.end() as i64 - sub.start() as i64) * 1_000;
            for rect in sub.rects() {
                let text = match rect {
                    ffmpeg::subtitle::Rect::Text(t) => t.get().to_string(),
                    ffmpeg::subtitle::Rect::Ass(a) => a.get().to_string(),
                    _ => continue,
                };
                let _ = self.sub_tx.try_send(SubtitleEvent {
                    start_us,
                    end_us: start_us + dur_us,
                    text,
                });
            }
        }
    }
}
#[inline]
fn pts_to_us(pts: i64, tb: ffmpeg::Rational) -> i64 {
    (pts as i128 * tb.numerator() as i128 * 1_000_000 / tb.denominator() as i128) as i64
}
fn strip_stride(frame: &frame::Video) -> Vec<u8> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let stride = frame.stride(0);
    let row_bytes = w * 4;
    let data = frame.data(0);
    if stride == row_bytes {
        return data[..row_bytes * h].to_vec();
    }
    let mut out = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        let start = y * stride;
        out.extend_from_slice(&data[start..start + row_bytes]);
    }
    out
}
