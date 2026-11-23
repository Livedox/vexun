use ffmpeg::media::Type;
use ffmpeg_next as ffmpeg;
use flume::{Receiver, Sender};
use ringbuf::{HeapProd, HeapRb};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::decoder::audio::{
    AudioDecoder, AudioDecoderCommand, AudioDecoderHandler, DecodedAudioFrame,
};
use crate::decoder::video::{
    DecodedVideoFrame, VideoDecoder, VideoDecoderCommand, VideoDecoderHandler,
};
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
    SetPaused(bool),
    ResizeVideo(u32, u32),
    Stop,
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
    pub fn send(&self, cmd: PlayerCommand) -> Result<(), flume::SendError<PlayerCommand>> {
        self.cmd_tx.send(cmd)
    }

    pub fn set_paused(&self, paused: bool) {
        self.clock.set_paused(paused);
        let _ = self.cmd_tx.send(PlayerCommand::SetPaused(paused));
    }

    pub fn seek(&self, target_us: i64) {
        let clamped = target_us.max(0);
        self.clock.start_seek(clamped);
        let _ = self.cmd_tx.send(PlayerCommand::Seek(clamped));
    }
}

impl Drop for MediaPlayerHandler {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(PlayerCommand::Stop);
        if let Some(h) = Arc::get_mut(&mut self.join_handle)
            && let Some(h) = h.take() {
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
        prod: HeapProd<f32>
    ) -> (MediaPlayerHandler, MediaOutputs) {
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (event_tx, event_rx) = flume::unbounded();
        let (sub_tx, sub_rx) = flume::bounded(64);

        let (video_handler, video_rx) = VideoDecoder::spawn(clock.clone(), 32, 4);
        let audio_handler = AudioDecoder::spawn(clock.clone(), prod, 64);

        let worker_clock = clock.clone();
        let join_handle = thread::spawn(move || {
            let mut demuxer = DemuxerWorker {
                cmd_rx,
                event_tx,
                sub_tx,
                video_handler,
                audio_handler,
                clock: worker_clock,
                ictx: None,
                active_video: None,
                active_audio: None,
                active_sub: None,
                sub_decoder: None,
                audio_only: false,
                target_video_size: (0, 0),
                target_sample_rate: 0,
            };
            demuxer.run();
        });

        let handler = MediaPlayerHandler {
            cmd_tx,
            clock,
            join_handle: Arc::new(Some(join_handle)),
        };

        let outputs = MediaOutputs {
            events: event_rx,
            video_frames: video_rx,
            subtitles: sub_rx,
        };

        (handler, outputs)
    }
}

struct DemuxerWorker {
    cmd_rx: Receiver<PlayerCommand>,
    event_tx: Sender<PlayerEvent>,
    sub_tx: Sender<SubtitleEvent>,
    video_handler: VideoDecoderHandler,
    audio_handler: AudioDecoderHandler,
    clock: MediaClock,

    ictx: Option<ffmpeg::format::context::Input>,
    active_video: Option<usize>,
    active_audio: Option<usize>,
    active_sub: Option<usize>,
    sub_decoder: Option<ffmpeg::decoder::Subtitle>,

    audio_only: bool,
    target_video_size: (u32, u32),
    target_sample_rate: u32,
}

impl DemuxerWorker {
    fn run(&mut self) {
        loop {
            if self.ictx.is_none() || self.clock.is_paused() {
                let Ok(cmd) = self.cmd_rx.recv() else {return};
                if !self.handle_command(cmd) {return;}
                continue;
            }

            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if !self.handle_command(cmd) {return;}
            }

            if self.clock.is_paused() {continue;}

            let Some(ictx) = &mut self.ictx else { continue };
            match ictx.packets().next() {
                Some((stream, packet)) => {
                    let idx = stream.index();

                    if !self.audio_only && Some(idx) == self.active_video {
                        self.send_video_or_handle_cmd(packet);
                    } else if Some(idx) == self.active_audio {
                        let mut pkt = packet;
                        loop {
                            match self.audio_handler.try_send_packet(pkt) {
                                Ok(()) => break,
                                Err(flume::TrySendError::Full(returned_pkt)) => {
                                    pkt = returned_pkt.packet;
                                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                                        if !self.handle_command(cmd) {
                                            return;
                                        }
                                    }
                                    if self.clock.is_paused() {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(2));
                                }
                                Err(flume::TrySendError::Disconnected(_)) => return,
                            }
                        }
                    } else if Some(idx) == self.active_sub {
                        Self::decode_subtitle(
                            &mut self.sub_decoder, 
                            &self.sub_tx,
                            &stream, 
                            &packet);
                    }
                }
                None => {
                    let _ = self.event_tx.send(PlayerEvent::EndOfFile);
                }
            }
        }
    }

    fn handle_command(&mut self, cmd: PlayerCommand) -> bool {
        match cmd {
            PlayerCommand::Open {
                path,
                audio_only,
                target_video_size,
                target_sample_rate,
            } => {
                self.audio_only = audio_only;
                self.target_video_size = target_video_size;
                self.target_sample_rate = target_sample_rate;
                self.open_file(&path);
            }
            PlayerCommand::Seek(target_us) => {
                if let Some(ictx) = &mut self.ictx {
                    if ictx.seek(target_us, ..target_us).is_ok() {
                        let _ = self.video_handler.send_command(
                            VideoDecoderCommand::Flush);
                        let _ = self.audio_handler.send_command(
                            AudioDecoderCommand::Flush);
                        if let Some(sub_dec) = &mut self.sub_decoder {
                            sub_dec.flush();
                        }
                    }
                }
            }
            PlayerCommand::SelectAudioTrack(new_idx) => {
                self.active_audio = new_idx;
                self.reconfigure_audio();
            }
            PlayerCommand::SelectVideoTrack(new_idx) => {
                self.active_video = new_idx;
                self.reconfigure_video();
            }
            PlayerCommand::SelectSubtitleTrack(new_idx) => {
                self.active_sub = new_idx;
                self.reconfigure_subtitle();
            }
            PlayerCommand::SetPaused(p) => {
            },
            PlayerCommand::ResizeVideo(w, h) => {
                self.target_video_size = (w, h);
                let _ = self
                    .video_handler
                    .send_command(VideoDecoderCommand::ChangeSize(w, h));
            }
            PlayerCommand::Stop => return false,
        }
        true
    }

    fn send_video_or_handle_cmd(&mut self, mut packet: ffmpeg::Packet) -> bool {
        loop {
            match self.video_handler.try_send_packet(packet) {
                Ok(()) => return true,
                Err(flume::TrySendError::Full(returned)) => {
                    packet = returned.packet;
                    while let Ok(cmd) = self.cmd_rx.try_recv() {
                        let is_reset = matches!(
                            cmd,
                            PlayerCommand::Seek(_)
                                | PlayerCommand::Open { .. }
                                | PlayerCommand::SelectVideoTrack(_)
                        );
                        if !self.handle_command(cmd) {
                            return false;
                        }
                        if is_reset {
                            return true;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(flume::TrySendError::Disconnected(_)) => return false,
            }
        }
    }

    fn open_file(&mut self, path: &PathBuf) {
        let ictx = match ffmpeg::format::input(path) {
            Ok(ctx) => ctx,
            Err(e) => {
                let _ = self.event_tx.send(
                    PlayerEvent::Error(e.to_string()));
                return;
            }
        };

        let mut tracks = Vec::new();
        let mut first_video = None;
        let mut first_audio = None;
        let mut first_sub = None;

        for stream in ictx.streams() {
            let idx = stream.index();
            let params = stream.parameters();
            let meta = stream.metadata();

            let language = meta.get("language").map(|s| s.to_string());
            let title = meta
                .get("title")
                .or_else(|| meta.get("handler_name"))
                .map(|s| s.to_string());
            let codec_name = ffmpeg::codec::decoder::find(params.id())
                .map(|c| c.name().to_string())
                .unwrap_or_else(|| "unknown".into());

            match params.medium() {
                Type::Video => {
                    if first_video.is_none() {
                        first_video = Some(idx);
                    }
                    let (w, h) = ffmpeg::codec::context::Context::from_parameters(params)
                        .and_then(|c| c.decoder().video())
                        .map(|d| (d.width(), d.height()))
                        .unwrap_or((0, 0));
                    tracks.push(TrackInfo {
                        index: idx,
                        kind: TrackKind::Video,
                        language,
                        title,
                        codec_name,
                        extra: format!("{w}x{h}"),
                    });
                }
                Type::Audio => {
                    if first_audio.is_none() {
                        first_audio = Some(idx);
                    }
                    let (rate, ch) = ffmpeg::codec::context::Context::from_parameters(params)
                        .and_then(|c| c.decoder().audio())
                        .map(|d| (d.rate(), d.channels()))
                        .unwrap_or((0, 0));
                    tracks.push(TrackInfo {
                        index: idx,
                        kind: TrackKind::Audio,
                        language,
                        title,
                        codec_name,
                        extra: format!("{rate} Hz, {ch} ch"),
                    });
                }
                Type::Subtitle => {
                    if first_sub.is_none() {
                        first_sub = Some(idx);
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
        let duration_us = if ictx.duration() > 0 {
            ictx.duration()
        } else {
            0
        };
        let metadata = MediaMetadata {
            duration_us,
            has_video: first_video.is_some() && !self.audio_only,
            has_audio: first_audio.is_some(),
            tracks,
        };
        self.clock.reset(metadata.has_audio);
        self.ictx = Some(ictx);
        self.active_video = if self.audio_only { None } else { first_video };
        self.active_audio = first_audio;
        self.active_sub = first_sub;
        self.reconfigure_video();
        self.reconfigure_audio();
        self.reconfigure_subtitle();
        let _ = self.event_tx.send(PlayerEvent::Loaded(metadata));
    }


    fn reconfigure_video(&mut self) {
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_video) {
            if let Some(stream) = ictx.stream(idx) {
                let _ = self.video_handler.send_command(
                    VideoDecoderCommand::Open {
                        params: stream.parameters(),
                        time_base: stream.time_base(),
                        width: self.target_video_size.0,
                        height: self.target_video_size.1,
                    }
                );
            }
        }
    }


    fn reconfigure_audio(&mut self) {
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_audio) {
            if let Some(stream) = ictx.stream(idx) {
                let _ = self.audio_handler.send_command(
                    AudioDecoderCommand::Open {
                        params: stream.parameters(),
                        time_base: stream.time_base(),
                        target_sample_rate: self.target_sample_rate,
                    }
                );
            }
        }
    }


    fn reconfigure_subtitle(&mut self) {
        self.sub_decoder = None;
        if let (Some(ictx), Some(idx)) = (&self.ictx, self.active_sub) {
            if let Some(stream) = ictx.stream(idx) {
                if let Ok(ctx) =
                    ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                {
                    if let Ok(dec) = ctx.decoder().subtitle() {
                        self.sub_decoder = Some(dec);
                    }
                }
            }
        }
    }

    
    fn decode_subtitle(
        sub_decoder: &mut Option<ffmpeg::decoder::Subtitle>,
        sub_tx: &Sender<SubtitleEvent>,
        stream: &ffmpeg::Stream,
        packet: &ffmpeg::Packet
    ) {
        let Some(sub_dec) = sub_decoder else {return;};
        let mut sub = ffmpeg::Subtitle::new();
        if sub_dec.decode(packet, &mut sub).is_ok() {
            let tb = stream.time_base();
            let pts = packet.pts().unwrap_or(0);
            let start_us = (pts as i128 * tb.numerator() as i128 * 1_000_000
                / tb.denominator() as i128) as i64;
            let duration_us = (sub.end() as i64 - sub.start() as i64) * 1_000;
            for rect in sub.rects() {
                let text = match rect {
                    ffmpeg::subtitle::Rect::Text(t) => t.get().to_string(),
                    ffmpeg::subtitle::Rect::Ass(a) => a.get().to_string(),
                    _ => continue,
                };
                let _ = sub_tx.try_send(SubtitleEvent {
                    start_us,
                    end_us: start_us + duration_us,
                    text,
                });
            }
        }
    }
}
