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
use crate::media_engine::utils::pts_to_us;
use crate::media_engine::video::{VideoMsg, run_video_worker};
use crate::media_engine::audio::{AudioMsg, run_audio_worker};


pub mod utils;
pub mod audio;
pub mod video;


use crate::media_clock::MediaClock;
use crate::media_engine::video::DecodedVideoFrame;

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
    pub id: i32,
    pub duration_us: i64,
    pub tracks: Vec<TrackInfo>,
    pub has_video: bool,
    pub has_audio: bool,
}

#[derive(Debug, Clone)]
pub struct SubtitleEvent {
    pub id: i32,
    pub start_us: i64,
    pub end_us: i64,
    pub text: String,
}


#[derive(Debug, Clone)]
pub enum PlayerCommand {
    Open {
        id: i32,
        path: PathBuf,
        audio_only: bool,
        target_video_size: (u32, u32, bool),
        target_sample_rate: u32,
    },
    Seek(i64),
    SelectVideoTrack(Option<usize>),
    SelectAudioTrack(Option<usize>),
    SelectSubtitleTrack(Option<usize>),
    ResizeVideo(u32, u32, bool),
    SetSampleRate(u32),
    WakeUp,
    Shutdown,
    Close,
}

pub enum PlayerEvent {
    Loaded(MediaMetadata),
    Error(String),
    EndOfFile,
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
        let target = target_us.max(0);
        self.clock.start_seek(target);
        let _ = self.cmd_tx.send(PlayerCommand::Seek(target_us.max(0)));
    }

    pub fn seek_to_current(&self) {
        self.seek(self.clock.time_us().max(0))
    }
}

impl Drop for MediaPlayerHandler {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(PlayerCommand::Shutdown);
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
    pub fn spawn(
        clock: MediaClock,
        prod: HeapProd<f32>,
        bars_tx: flume::Sender<(i32, i64, u64, Vec<f32>)>,
    ) -> (MediaPlayerHandler, MediaOutputs) {
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (event_tx, event_rx) = flume::unbounded();
        let (video_out_tx, video_out_rx) = flume::bounded(2);
        let (sub_tx, sub_rx) = flume::bounded(64);

        let (v_tx, v_rx) = flume::bounded::<VideoMsg>(64);
        let (a_tx, a_rx) = flume::bounded::<AudioMsg>(128);

        let v_clock = clock.clone();
        let v_handle = thread::spawn(move || run_video_worker(v_rx, video_out_tx, v_clock));

        let a_clock = clock.clone();
        let a_handle = thread::spawn(move || run_audio_worker(a_rx, prod, bars_tx, a_clock));

        let d_clock = clock.clone();
        let join_handle = thread::spawn(move || {
            Demuxer {
                id: -1,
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
                target_size: (0, 0, false),
                target_rate: 48000,
                eof: false,
            }
            .run();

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
    target_size: (u32, u32, bool),
    target_rate: u32,
    eof: bool,
    id: i32,
}


impl Demuxer {
    fn run(&mut self) {
        let mut packet = ffmpeg::Packet::empty();
        loop {
            let blocked_by_pause = self.clock.is_paused() && !self.clock.has_preview_pending();
            if self.ictx.is_none() || self.eof || blocked_by_pause {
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
            if self.eof || (self.clock.is_paused() && !self.clock.has_preview_pending()) {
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

    fn seek_to_current(&mut self) {
        self.seek(self.clock.time_us().max(0))
    }

    fn seek(&mut self, target_us: i64) {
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


    fn handle_cmd(&mut self, cmd: PlayerCommand) -> bool {
        match cmd {
            PlayerCommand::Open {
                id,
                path,
                audio_only,
                target_video_size,
                target_sample_rate,
            } => {
                self.id = id;
                self.audio_only = audio_only;
                self.target_size = target_video_size;
                self.target_rate = target_sample_rate;
                self.open_file(&path);
            }
            PlayerCommand::SetSampleRate(rate) => {
                self.target_rate = rate;
                let _ = self.a_tx.send(AudioMsg::SetSampleRate(rate));
            }
            PlayerCommand::Seek(target_us) => {
                self.seek(target_us);
            }
            PlayerCommand::SelectVideoTrack(idx) => {
                self.active_v = idx;
                self.init_video();
                self.seek_to_current();
            }
            PlayerCommand::SelectAudioTrack(idx) => {
                self.active_a = idx;
                self.init_audio();
                self.seek_to_current();
            }
            PlayerCommand::SelectSubtitleTrack(idx) => {
                self.active_s = idx;
                self.init_sub();
                self.seek_to_current();
            }
            PlayerCommand::ResizeVideo(w, h, b) => {
                self.target_size = (w, h, b);
                let _ = self.v_tx.send(VideoMsg::Resize(w, h, b));
            }
            PlayerCommand::WakeUp => {},
            PlayerCommand::Close => {
                self.ictx = None;
                self.active_v = None;
                self.active_a = None;
                self.active_s = None;
                self.sub_dec = None;

                let _ = self.v_tx.send(VideoMsg::Flush);
                let _ = self.a_tx.send(AudioMsg::Flush);
                
                self.clock.set_paused(true);
                self.clock.reset(false);
            }
            PlayerCommand::Shutdown => return false,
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
            id: self.id,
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
                    self.id,
                    s.parameters(),
                    s.time_base(),
                    self.target_size.0,
                    self.target_size.1,
                    self.target_size.2,
                ));
            }
        }
    }


    fn init_audio(&self) {
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_a) {
            if let Some(s) = ictx.stream(idx) {
                let _ = self.a_tx.send(AudioMsg::Open(
                    self.id,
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
            let dur_us = if sub.end() > sub.start() {
                (sub.end() as i64 - sub.start() as i64) * 1_000
            } else if packet.duration() > 0 {
                pts_to_us(packet.duration(), s.time_base())
            } else {
                3_000_000
            };

            for rect in sub.rects() {
                let text = match rect {
                    ffmpeg::subtitle::Rect::Text(t) => t.get().to_string(),
                    ffmpeg::subtitle::Rect::Ass(a) => {
                        let s = a.get().to_string();
                        let r = if s.starts_with("Dialogue:") ||
                            s.starts_with("Comment:")
                        {
                            s.splitn(10, ',').nth(9).unwrap_or(&s)
                        } else {
                            s.splitn(9, ',').nth(8).unwrap_or(&s)
                        };
                        r.to_string()
                    },
                    _ => continue,
                };
                let _ = self.sub_tx.try_send(SubtitleEvent {
                    id: self.id,
                    start_us,
                    end_us: start_us + dur_us,
                    text,
                });
            }
        }
    }
}

