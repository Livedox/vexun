use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;

use ringbuf::HeapProd;
use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, ToSharedString,
    VecModel,
};

use crate::audio::AudioEngine;
use crate::media_clock::MediaClock;
use crate::media_engine::{MediaEngine, MediaOutputs, PlayerCommand, PlayerEvent, SubtitleEvent};
use crate::{
    PlayerState, CurrentSubtitle, FileType, KaraokeKind, MainWindow, SubtitleTextFormat,
    SubtitleTextPart, TrackInfo,
};

#[derive(Default)]
pub struct MediaTracks {
    pub subtitles: Rc<VecModel<TrackInfo>>,
    pub audio: Rc<VecModel<TrackInfo>>,
}

impl MediaTracks {
    pub fn apply(&self, tracks: Vec<crate::media_engine::TrackInfo>) {
        self.audio.clear();
        self.subtitles.clear();

        for track in tracks {
            let title = track.title.unwrap_or_default().to_shared_string();
            let lang = track.language.unwrap_or_default().to_shared_string();
            let info = TrackInfo {
                id: track.index as i32,
                title,
                lang,
            };

            match track.kind {
                crate::media_engine::TrackKind::Audio => self.audio.push(info),
                crate::media_engine::TrackKind::Subtitle => self.subtitles.push(info),
                crate::media_engine::TrackKind::Video => {}
            }
        }
    }
}

pub struct PlaybackSession {
    pub player: crate::media_engine::MediaPlayerHandler,
    pub clock: MediaClock,
    pub audio: RefCell<AudioEngine>,
    pub tracks: MediaTracks,

    outputs: MediaOutputs,
    active_media_id: Cell<i32>,
    duration_us: Cell<i64>,

    spectrum_queue: RefCell<VecDeque<(i32, i64, u64, Vec<f32>)>>,
    spectrum_rx: flume::Receiver<(i32, i64, u64, Vec<f32>)>,
    spectrum_model: Rc<VecModel<f32>>,

    subtitles_queue: RefCell<VecDeque<SubtitleEvent>>,
    subtitles_model: Rc<VecModel<CurrentSubtitle>>,
}


impl PlaybackSession {
    pub fn new(
        ui: &MainWindow,
        producer: HeapProd<f32>,
        clock: MediaClock,
        audio: AudioEngine,
    ) -> Self {
        let (bars_tx, bars_rx) = flume::bounded(64);
        let (player, outputs) = MediaEngine::spawn(clock.clone(), producer, bars_tx);

        let state = ui.global::<PlayerState>();
        let spectrum_model = Rc::new(VecModel::from(vec![0.0; 32]));
        let subtitles_model = Rc::new(VecModel::default());
        let tracks = MediaTracks::default();

        state.set_spectrum_bars(ModelRc::from(spectrum_model.clone()));
        state.set_subtitles(ModelRc::from(subtitles_model.clone()));
        state.set_subtitle_tracks(ModelRc::from(tracks.subtitles.clone()));
        state.set_audio_tracks(ModelRc::from(tracks.audio.clone()));

        Self {
            player,
            clock,
            audio: RefCell::new(audio),
            tracks,
            outputs,
            active_media_id: Cell::new(-1),
            duration_us: Cell::new(0),
            spectrum_queue: RefCell::new(VecDeque::new()),
            spectrum_rx: bars_rx,
            spectrum_model,
            subtitles_queue: RefCell::new(VecDeque::new()),
            subtitles_model,
        }
    }

    pub fn open(
        &self,
        ui: &MainWindow,
        id: i32,
        path_str: &str,
        kind: FileType,
        preview_size: (u32, u32, bool),
    ) {
        if self.active_media_id.get() == id {
            self.player.send(PlayerCommand::ResizeVideo(
                preview_size.0,
                preview_size.1,
                preview_size.2,
            ));
            self.player.seek_to_current();
            return;
        }
        // self.stop(true);
        self.active_media_id.set(id);

        let state = ui.global::<PlayerState>();
        self.clock.set_paused(false);
        self.player.set_paused(false);
        state.set_paused(false);

        match kind {
            FileType::Image | FileType::AnimatedImage => {
                let p = Path::new(path_str);
                if let Some(img) = load_image_smart(p) {
                    state.set_image_frame(img);
                    state.set_image_id(id);
                }
            }
            FileType::Video | FileType::Audio => {
                let audio_only = kind == FileType::Audio;
                let sample_rate = self.audio.borrow().sample_rate() as u32;
                self.player.send(PlayerCommand::Open {
                    id,
                    path: path_str.into(),
                    audio_only,
                    target_video_size: if audio_only {
                        (0, 0, false)
                    } else {
                        preview_size
                    },
                    target_sample_rate: sample_rate,
                });
            }
            _ => {}
        }
    }

    pub fn stop(&self, flush_audio: bool) {
        self.active_media_id.set(-1);
        self.player.send(PlayerCommand::Close {flush_audio});
        self.spectrum_queue.borrow_mut().clear();
        self.subtitles_queue.borrow_mut().clear();
        self.subtitles_model.clear();
    }

    pub fn toggle_pause(&self, ui: &MainWindow) {
        let next = !self.clock.is_paused();
        self.player.set_paused(next);
        ui.global::<PlayerState>().set_paused(next);
    }

    pub fn seek(&self, target_us: i64) {
        let clamped = target_us.clamp(0, self.duration_us.get().max(0));
        self.subtitles_queue.borrow_mut().clear();
        self.subtitles_model.clear();
        self.player.seek(clamped);
    }

    pub fn skip_by(&self, ui: &MainWindow, delta_us: i64) {
        let target = (self.clock.time_us() + delta_us).clamp(0, self.duration_us.get().max(0));
        self.seek(target);
        ui.global::<PlayerState>()
            .set_position_ms((target as f64 / 1000.0) as f32);
    }

    pub fn select_audio_track(&self, track: i32) {
        self.player
            .send(PlayerCommand::SelectAudioTrack(Some(track as usize)));
    }

    pub fn select_subtitle_track(&self, track: i32) {
        self.subtitles_queue.borrow_mut().clear();
        self.subtitles_model.clear();
        self.player
            .send(PlayerCommand::SelectSubtitleTrack(Some(track as usize)));
    }

    pub fn tick(&self, ui: &MainWindow) {
        let state = ui.global::<PlayerState>();
        let active_id = self.active_media_id.get();

        while let Ok(ev) = self.outputs.events.try_recv() {
            match ev {
                PlayerEvent::EndOfFile => {}
                PlayerEvent::Error(e) => {
                    ui.invoke_notify(format!("Playback error: {e}").to_shared_string());
                }
                PlayerEvent::Loaded(meta) if meta.id == active_id => {
                    self.duration_us.set(meta.duration_us);
                    state.set_media_id(meta.id);
                    state.set_duration_ms((meta.duration_us as f64 / 1000.0) as f32);
                    state.set_position_ms(0.0);
                    self.tracks.apply(meta.tracks);
                }
                PlayerEvent::Loaded(_) => {}
            }
        }

        while let Ok(frame) = self.outputs.video_frames.try_recv() {
            if frame.id != active_id {
                continue;
            }
            let mut pixel_buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
            pixel_buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
            state.set_video_frame(Image::from_rgba8(pixel_buffer));
            state.set_video_id(frame.id);
        }

        {
            let mut audio = self.audio.borrow_mut();
            audio.reconnect_on_error();
            if audio.format().take_changed() {
                let rate = audio.sample_rate() as u32;
                self.player.send(PlayerCommand::SetSampleRate(rate));
            }
        }

        if self.clock.is_paused() {
            return;
        }

        let now_us = self.clock.time_us();
        state.set_position_ms((now_us as f64 / 1000.0) as f32);

        let mut queue = self.spectrum_queue.borrow_mut();
        while let Ok(item) = self.spectrum_rx.try_recv() {
            if item.0 == active_id {
                queue.push_back(item);
            }
        }

        let mut current_bars = None;
        while let Some(&(id, pts, genc, _)) = queue.front() {
            if id != active_id || pts <= now_us || genc != self.clock.current_generation() {
                current_bars = queue.pop_front().map(|(id, _, _, b)| (id, b));
            } else {
                break;
            }
        }

        if let Some((id, bars)) = current_bars {
            for (i, &val) in bars.iter().enumerate() {
                self.spectrum_model.set_row_data(i, val);
            }
            state.set_audio_id(id);
        }

        let mut subs = self.subtitles_queue.borrow_mut();
        while let Ok(sub) = self.outputs.subtitles.try_recv() {
            if sub.id == active_id {
                subs.push_back(sub);
            }
        }

        while let Some(front) = subs.front() {
            if front.id != active_id || front.end_us < now_us {
                subs.pop_front();
            } else if front.start_us <= now_us {
                let sub = subs.pop_front().unwrap();
                let parts = parse_subtitle_parts(&sub.text);
                self.subtitles_model.push(CurrentSubtitle {
                    id: sub.id,
                    start: (sub.start_us / 1000) as i32,
                    end: (sub.end_us / 1000) as i32,
                    parts: ModelRc::from(Rc::new(VecModel::from(parts))),
                });
                state.set_subtitle_id(sub.id);
            } else {
                break;
            }
        }

        for row in (0..self.subtitles_model.row_count()).rev() {
            if let Some(data) = self.subtitles_model.row_data(row)
                && (data.end as i64) * 1000 < now_us {
                    self.subtitles_model.remove(row);
                }
        }
    }
}

impl Drop for PlaybackSession {
    fn drop(&mut self) {
        self.player.send(PlayerCommand::Shutdown);
    }
}


fn parse_subtitle_parts(text: &str) -> Vec<SubtitleTextPart> {
    subtitler::ass::parse_ass_tags(text)
        .into_iter()
        .map(|part| {
            let format = SubtitleTextFormat {
                bold: part.bold(),
                italic: part.italic(),
                underline: part.underline(),
            };
            let voice = part.voice.unwrap_or_default().to_shared_string();
            let karaoke_dur_ms = part
                .karaoke
                .map(|k| (k.duration_cs * 10) as i32)
                .unwrap_or(0);
            let karaoke_kind = part
                .karaoke
                .map(|k| match k.kind {
                    subtitler::model::KaraokeKind::K => KaraokeKind::K,
                    subtitler::model::KaraokeKind::Kf => KaraokeKind::Kf,
                    subtitler::model::KaraokeKind::Ko => KaraokeKind::Ko,
                })
                .unwrap_or(KaraokeKind::None);
            let has_color = part.color.is_some();
            let color = part
                .color
                .and_then(|c| hex_to_color(&c))
                .unwrap_or(Color::from_rgb_u8(255, 255, 255));
            SubtitleTextPart {
                text: part.text.to_shared_string(),
                format,
                voice,
                karaoke_dur_ms,
                karaoke_kind,
                has_color,
                color,
            }
        })
        .collect()
}


fn hex_to_color(hex: &str) -> Option<Color> {
    let hex = hex.trim_start_matches('#');
    match hex.len() {
        6 => Some(Color::from_rgb_u8(
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
        )),
        8 => Some(Color::from_argb_u8(
            u8::from_str_radix(&hex[6..8], 16).ok()?,
            u8::from_str_radix(&hex[0..2], 16).ok()?,
            u8::from_str_radix(&hex[2..4], 16).ok()?,
            u8::from_str_radix(&hex[4..6], 16).ok()?,
        )),
        _ => None,
    }
}


fn load_image_smart(path: &Path) -> Option<Image> {
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) {
        return Image::load_from_path(path).ok();
    }
    let bytes = std::fs::read(path).ok()?;
    Image::load_from_data(&bytes, None).ok()
}