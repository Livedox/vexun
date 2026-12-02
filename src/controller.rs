use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, ToSharedString, VecModel, Weak};

use crate::audio::AudioEngine;
use crate::config::{self, Config, ConfigStore, SUPPORTED_LANGS};
use crate::file_model::FileModel;
use crate::file_walker::{FILE_SEARCH_CURRENTLY, spawn_file_worker};
use crate::media_clock::MediaClock;
use crate::media_engine::{MediaEngine, MediaOutputs, PlayerCommand, PlayerEvent};
use crate::{AppScreen, AppState, Colors, CurrentSubtitle, FileType, FilesView, FilterMode, KaraokeKind, LangOption, MainWindow, SortMode, SubtitleTextFormat, SubtitleTextPart, ThemeColor, ThemeMode, TrackInfo};


#[derive(Default)]
pub struct MediaData {
    pub subtitles_tracks: Rc<VecModel<TrackInfo>>,
    pub audio_tracks: Rc<VecModel<TrackInfo>>,
    pub paused: Cell<bool>,
    pub duration: Cell<i64>,
    pub current_time: Cell<i64>,
}

impl MediaData {
    pub fn apply_tracks(
        &self,
        tracks: Vec<crate::media_engine::TrackInfo>
    ) {
        self.audio_tracks.clear();
        self.subtitles_tracks.clear();

        for track in tracks {
            match track.kind {
                crate::media_engine::TrackKind::Video => {},
                crate::media_engine::TrackKind::Audio => {
                    let title = track.title.unwrap_or_default();
                    let lang = track.language.unwrap_or_default();
                    self.audio_tracks.push(TrackInfo {
                        id: track.index as i32,
                        title: title.to_shared_string(),
                        lang: lang.to_shared_string(),
                    });
                },
                crate::media_engine::TrackKind::Subtitle => {
                    let title = track.title.unwrap_or_default();
                    let lang = track.language.unwrap_or_default();
                    self.subtitles_tracks.push(TrackInfo {
                        id: track.index as i32,
                        title: title.to_shared_string(),
                        lang: lang.to_shared_string(),
                    });
                },
            }
        }
    }

    pub fn time(&self) -> i64 {self.current_time.get()}

    pub fn set_time(&self, mut time: i64) {
        let duration = self.duration.get();
        time = time.clamp(0, duration);
        self.current_time.set(time);
    }

    pub fn toggle_paused(&self) -> bool {
        let v = self.paused.get();
        self.paused.set(!v);
        v
    }
}


#[inline]
fn to_color(c: material_colors::color::Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(c.red, c.green, c.blue)
}


fn apply_config(config: &Config, ui: &MainWindow) {
    let schema = config.theme.schema();
    let colors = ui.global::<Colors>();
    let state = ui.global::<AppState>();

    let lang = SUPPORTED_LANGS.iter()
        .find(|(code, _)| &config.lang.as_str() == code)
        .unwrap_or(&("en", "English"));
    
    let _ = slint::select_bundled_translation(lang.0);
    state.set_active_lang_code(lang.0.to_shared_string());
    state.set_active_lang(lang.1.to_shared_string());


    state.set_theme_color(
        match &config.theme.color {
            config::theme::ThemeColor::Peach => ThemeColor::Peach,
            config::theme::ThemeColor::Mint => ThemeColor::Mint,
            config::theme::ThemeColor::Hydrangea => ThemeColor::Hydrangea,
            config::theme::ThemeColor::Wallpaper(..) => ThemeColor::Wallpaper,
        }
    );

    state.set_theme_mode(
        match config.theme.mode {
            config::theme::ThemeMode::Light => ThemeMode::Light ,
            config::theme::ThemeMode::Dark => ThemeMode::Dark,
            config::theme::ThemeMode::System => ThemeMode::System,
        }
    );

    let recent = config.recent.iter()
        .map(|s| SharedString::from(s))
        .collect::<Vec<SharedString>>();
    let recent = Rc::new(VecModel::from(recent));
    state.set_recents(recent.into());

    colors.set_primary(to_color(schema.primary));
    colors.set_on_primary(to_color(schema.on_primary));
    colors.set_primary_container(to_color(schema.primary_container));
    colors.set_on_primary_container(to_color(schema.on_primary_container));

    colors.set_secondary(to_color(schema.secondary));
    colors.set_on_secondary(to_color(schema.on_secondary));
    colors.set_secondary_container(to_color(schema.secondary_container));
    colors.set_on_secondary_container(to_color(schema.on_secondary_container));

    colors.set_tertiary(to_color(schema.tertiary));
    colors.set_on_tertiary(to_color(schema.on_tertiary));
    colors.set_tertiary_container(to_color(schema.tertiary_container));
    colors.set_on_tertiary_container(to_color(schema.on_tertiary_container));

    colors.set_surface(to_color(schema.surface));
    colors.set_on_surface(to_color(schema.on_surface));
    colors.set_surface_variant(to_color(schema.surface_variant));
    colors.set_on_surface_variant(to_color(schema.on_surface_variant));

    colors.set_surface_container_lowest(to_color(schema.surface_container_lowest));
    colors.set_surface_container_low(to_color(schema.surface_container_low));
    colors.set_surface_container(to_color(schema.surface_container));
    colors.set_surface_container_high(to_color(schema.surface_container_high));
    colors.set_surface_container_highest(to_color(schema.surface_container_highest));

    colors.set_outline(to_color(schema.outline));
    colors.set_outline_variant(to_color(schema.outline_variant));

    colors.set_error(to_color(schema.error));
    colors.set_on_error(to_color(schema.on_error));
    colors.set_error_container(to_color(schema.error_container));
    colors.set_on_error_container(to_color(schema.on_error_container));

    colors.set_inverse_surface(to_color(schema.inverse_surface));
    colors.set_inverse_on_surface(to_color(schema.inverse_on_surface));
    colors.set_inverse_primary(to_color(schema.inverse_primary));
}


pub struct AppController {
    pub ui: Weak<MainWindow>,
    pub config: RefCell<ConfigStore>,
    pub files: Rc<FileModel>,
    pub player: crate::media_engine::MediaPlayerHandler,
    pub clock: MediaClock,
    pub sample_rate: u32,

    pub current_file_idx: Cell<i32>,
    pub hovered_idx: Cell<i32>,
    pub browse_cancel: RefCell<Arc<AtomicBool>>,
    pub paused: Cell<bool>,
    pub dialog_open: Cell<bool>,

    pub bars_queue: RefCell<VecDeque<(i32, i64, u64, Vec<f32>)>>,
    pub bars_rx: flume::Receiver<(i32, i64, u64, Vec<f32>)>,
    pub bars_model: Rc<VecModel<f32>>,
    pub media_outputs: MediaOutputs,
    pub media_data: MediaData,
    pub copy_path: RefCell<Option<PathBuf>>,

    pub subtitles_model: Rc<VecModel<CurrentSubtitle>>,
    pub subtitles: RefCell<VecDeque<(i32, i64, i64, Vec<SubtitleTextPart>)>>,
    pub audio: RefCell<AudioEngine>,
}

impl AppController {
    pub fn new(ui: &MainWindow) -> Rc<Self> {
        let config_store = ConfigStore::load();
        apply_config(&config_store.data, ui);
        let _ = slint::select_bundled_translation(config_store.data.lang.as_str());
        let (producer, clock, _, audio) = AudioEngine::new(
            config_store.data.sound_volume
        );
        let (bars_tx, bars_rx) = flume::bounded(64);
        let (player, media_outputs) = MediaEngine::spawn(clock.clone(), producer, bars_tx);

        let files = Rc::new(FileModel::new());
        ui.set_files(ModelRc::new(files.clone()));

        let state = ui.global::<AppState>();
        let bars_model = Rc::new(VecModel::from(vec![0.0; 32]));

        state.set_audio_bars(ModelRc::from(bars_model.clone()));

        let langs = SUPPORTED_LANGS.iter().map(|(code, lang)| {LangOption {
            code: code.to_shared_string(),
            label: lang.to_shared_string(),
        }}).collect::<Vec<LangOption>>();
        let langs = ModelRc::from(Rc::new(VecModel::from(langs)));
        state.set_supported_langs(langs);

        let media_data = MediaData::default();

        state.set_subtitle_tracks(
            ModelRc::from(media_data.subtitles_tracks.clone()));
        state.set_audio_tracks(
            ModelRc::from(media_data.audio_tracks.clone()));

        let subtitles_model = Rc::new(VecModel::default());
        state.set_subtitles(ModelRc::from(subtitles_model.clone()));


        Rc::new(Self {
            ui: ui.as_weak(),
            config: RefCell::new(config_store),
            files,
            player,
            clock,
            sample_rate: audio.sample_rate() as u32,
            current_file_idx: Cell::new(0),
            hovered_idx: Cell::new(-1),
            browse_cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
            paused: Cell::new(false),
            bars_queue: RefCell::new(VecDeque::new()),
            dialog_open: Cell::new(false),
            bars_rx,
            bars_model,
            media_outputs,
            audio: RefCell::new(audio),
            copy_path: RefCell::new(None),
            subtitles_model,
            subtitles: RefCell::new(VecDeque::new()),

            media_data,
        })
    }

    pub fn open_file_at(
        &self,
        idx: i32,
        video_preview_size: (u32, u32, bool)
    ) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();

        self.current_file_idx.set(idx);
        state.set_current_file_idx(idx);

        self.player.send(PlayerCommand::Close);
        self.bars_queue.borrow_mut().clear();

        let Some(data) = self.files.row_data(idx as usize) else { return };
        let id = data.id;
        let path_str = data.path.as_str();
        
        match data.r#type {
            FileType::Image => {
                let p = Path::new(path_str);
                let img = Image::load_from_path(p).ok().or_else(|| {
                    std::fs::read(p)
                        .ok()
                        .and_then(|bytes| Image::load_from_data(&bytes, None).ok())
                });
                if let Some(img) = img {
                    state.set_image(img);
                    state.set_image_id(id);
                }
            }
            FileType::Video => {
                self.player.send(PlayerCommand::Open {
                    id,
                    path: path_str.into(),
                    audio_only: false,
                    target_video_size: video_preview_size,
                    target_sample_rate: self.sample_rate,
                });
            }
            FileType::Audio => {
                self.player.send(PlayerCommand::Open {
                    id,
                    path: path_str.into(),
                    audio_only: true,
                    target_video_size: (0, 0, false),
                    target_sample_rate: self.sample_rate,
                });
            }
            _ => {}
        }
    }

    pub fn change_screen(&self, screen: AppScreen) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();
        match screen {
            AppScreen::Setting => state.set_screen(AppScreen::Setting),
            AppScreen::Files => state.set_screen(AppScreen::Files),
            AppScreen::Main => {
                self.player.send(PlayerCommand::Close);
                self.browse_cancel.borrow().store(true, Ordering::Relaxed);
                self.files.clear();
                self.current_file_idx.set(0);
                state.set_current_file_idx(0);
                state.set_files_view(FilesView::List);
                state.set_screen(AppScreen::Main);
            }
        }
    }

    pub fn next_file(&self) {
        let next = self.current_file_idx.get() + 1;
        self.open_file_at(next, (0, 0, false));
    }

    pub fn view_file(&self, id: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AppState>().set_files_view(FilesView::One);
        }
        self.open_file_at(id, (0, 0, false));
    }

    pub fn start_hover(&self, idx: i32) {
        self.hovered_idx.set(idx);
        self.open_file_at(idx, (192, 108, true));
    }

    pub fn stop_hover(&self, idx: i32) {
        if self.hovered_idx.get() == idx {
            self.hovered_idx.set(-1);
            self.player.send(PlayerCommand::Close);
        }
    }

    pub fn on_tick(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();
        self.files.update_icons();

        while let Ok(ev) = self.media_outputs.events.try_recv() {
            match ev {
                PlayerEvent::EndOfFile => {}
                PlayerEvent::Error(e) => eprintln!("Player error: {e}"),
                PlayerEvent::Loaded(meta) => {
                    let secs = meta.duration_us as f64 / 1000.0;
                    state.set_media_id(meta.id);
                    state.set_media_duration(secs as f32);
                    self.media_data.apply_tracks(meta.tracks);
                    self.media_data.duration.set(meta.duration_us);
                    self.media_data.current_time.set(0);
                }
            }
        }

        let mut queue = self.bars_queue.borrow_mut();
        while let Ok(item) = self.bars_rx.try_recv() {
            queue.push_back(item);
        }

        let searched = FILE_SEARCH_CURRENTLY.lock().unwrap().clone();
        state.set_file_searched(searched.unwrap_or_default().into());

        if self.paused.get() {
            return;
        }

        let now_us = self.clock.time_us();
        state.set_media_time((now_us as f64 / 1000.0) as f32);
        self.media_data.set_time(now_us);
        let mut current_bars = None;
        while let Some(&(_, pts, genc, _)) = queue.front() {
            if pts <= now_us || genc != self.clock.current_generation() {
                current_bars = queue.pop_front().map(|(id, _, _, b)| (id, b));
            } else {
                break;
            }
        }

        if let Some((id, bars)) = current_bars {
            for (i, &val) in bars.iter().enumerate() {
                self.bars_model.set_row_data(i, val);
            }
            state.set_audio_id(id);
        }

        if let Ok(frame) = self.media_outputs.video_frames.try_recv() {
            let mut pixel_buffer = SharedPixelBuffer::<Rgba8Pixel>::new(frame.width, frame.height);
            pixel_buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
            state.set_video_frame(Image::from_rgba8(pixel_buffer));
            state.set_video_id(frame.id);
        }

        let mut subtitles = self.subtitles.borrow_mut();
        if let Ok(sub) = self.media_outputs.subtitles.try_recv() {
            let res = subtitler::ass::parse_ass_tags(&sub.text)
                .into_iter().map(|part| {
                    let format = SubtitleTextFormat {
                        bold: part.bold(),
                        italic: part.italic(),
                        underline: part.underline(),
                    };

                    let voice = part.voice.unwrap_or_default();
                    let karaoke_dur = part.karaoke
                        .map(|k| (k.duration_cs*10) as i32)
                        .unwrap_or(0);
                    let karaoke_kind = part.karaoke
                        .map(|k| {
                            match k.kind {
                                subtitler::model::KaraokeKind::K => KaraokeKind::K,
                                subtitler::model::KaraokeKind::Kf => KaraokeKind::Kf,
                                subtitler::model::KaraokeKind::Ko => KaraokeKind::Ko,
                            }
                        })
                        .unwrap_or(KaraokeKind::None);
                    let has_color = part.color.is_some();
                    let color = part.color
                        .and_then(|c| {hex_to_color(&c)})
                        .unwrap_or(Color::from_rgb_u8(255, 255, 255));
                    SubtitleTextPart {
                        text: part.text.to_shared_string(),
                        format,
                        voice: voice.to_shared_string(),
                        karaoke_dur,
                        karaoke_kind,
                        has_color,
                        color,
                    }
                })
                .collect::<Vec<SubtitleTextPart>>();
            subtitles.push_back((sub.id, sub.start_us, sub.end_us, res));
        }

        let mut current_sub = None;
        while let Some(&(_, start, end, _)) = subtitles.front() {
            if start <= now_us && end >= now_us {
                current_sub = subtitles.pop_front()
                    .map(|(id, start, end, b)| (id, start, end, b));
            } else {
                break;
            }
        }

        if let Some((id, start, end, sub)) = current_sub {
            self.subtitles_model.push(CurrentSubtitle {
                id,
                start: (start/1000) as i32,
                end: (end/1000) as i32,
                parts: ModelRc::from(Rc::new(VecModel::from(sub))),
            });
            state.set_subtitles_id(id);
        }

        for row in 0..self.subtitles_model.row_count() {
            let mut remove = false;
            if let Some(data) = self.subtitles_model.row_data(row) {
                remove = data.end as i64 *1000 < now_us;
            }
            if remove {self.subtitles_model.remove(row);}
        }

        let mut audio = self.audio.borrow_mut();
        if audio.reconnect_on_error() {
            let rate = audio.sample_rate() as u32;
            self.player.send(PlayerCommand::SetSampleRate(rate));
        }
    }


    pub fn open_recent(self: &Rc<Self>, recent: SharedString) {
        let path = PathBuf::from(recent.as_str());
        let app = Rc::clone(self);
        let _ = slint::spawn_local(async move {
            {
                let mut cfg = app.config.borrow_mut();
                cfg.data.insert_recent(recent.to_string());
                let _ = cfg.save();
            }

            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut current_cancel = app.browse_cancel.borrow_mut();
                current_cancel.store(true, Ordering::Relaxed);
                *current_cancel = Arc::clone(&cancel);
            }

            if let Some(ui) = app.ui.upgrade() {
                ui.global::<AppState>().set_screen(AppScreen::Files);
                apply_config(&app.config.borrow().data, &ui);
            }

            let (_, rx) = spawn_file_worker(vec![path]);
            while let Ok(item) = rx.recv_async().await {
                if cancel.load(Ordering::Relaxed) {break;}
                app.files.push(item);
            }
        });
    }


    pub fn browse_folders(self: &Rc<Self>) {
        let app = Rc::clone(self);

        let _ = slint::spawn_local(async move {
            if app.dialog_open.replace(true) {
                return;
            }
            let Some(handles) = rfd::AsyncFileDialog::new()
                .pick_folders().await else {
                app.dialog_open.replace(false);
                return;
            };
            app.dialog_open.replace(false);

            let dirs: Vec<PathBuf> = handles
                .into_iter()
                .map(|h| h.path().to_path_buf())
                .collect();

            if dirs.is_empty() { return; }

            {
                let mut cfg = app.config.borrow_mut();
                for dir in &dirs {
                    cfg.data.insert_recent(dir.to_string_lossy().into_owned());
                }
                let _ = cfg.save();
            }

            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut current_cancel = app.browse_cancel.borrow_mut();
                current_cancel.store(true, Ordering::Relaxed);
                *current_cancel = Arc::clone(&cancel);
            }

            if let Some(ui) = app.ui.upgrade() {
                ui.global::<AppState>().set_screen(AppScreen::Files);
                apply_config(&app.config.borrow().data, &ui);
            }

            let (_, rx) = spawn_file_worker(dirs);
            while let Ok(item) = rx.recv_async().await {
                if cancel.load(Ordering::Relaxed) {break;}
                app.files.push(item);
            }
        });
    }


    pub fn set_theme_mode(&self, m: ThemeMode) {
        let Some(ui) = self.ui.upgrade() else {return};
        ui.global::<AppState>().set_theme_mode(m);
        let mut config = self.config.borrow_mut();
        config.data.theme.mode = match m {
            ThemeMode::System => config::theme::ThemeMode::System,
            ThemeMode::Light => config::theme::ThemeMode::Light,
            ThemeMode::Dark => config::theme::ThemeMode::Dark,
        };

        apply_config(&config.data, &ui);
        let _ = config.save();
    }

    pub fn set_theme_color(&self, c: ThemeColor) {
        let Some(ui) = self.ui.upgrade() else {return};
        ui.global::<AppState>().set_theme_color(c);
        let mut config = self.config.borrow_mut();
        match c {
            ThemeColor::Wallpaper => {
                config.data.theme.set_from_wallpaper().unwrap();
            },
            ThemeColor::Peach => config.data.theme.set_peach(),
            ThemeColor::Mint => config.data.theme.set_mint(),
            ThemeColor::Hydrangea => config.data.theme.set_hydrangea(),
        };

        apply_config(&config.data, &ui);
        let _ = config.save();
    }

    pub fn set_lang(&self, lang: SharedString) {
        let Some(ui) = self.ui.upgrade() else {return};
        let mut config = self.config.borrow_mut();
        config.data.set_lang(lang.as_str());
        apply_config(&config.data, &ui);
        let _ = config.save();
    }

    pub fn set_sort_mode(&self, m: SortMode) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_sort(m);
        ui.global::<AppState>().set_sort_mode(m);
        self.hovered_idx.set(-1);
        self.player.send(PlayerCommand::Close);
    }

    pub fn set_filter_string(&self, s: SharedString) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_filter(&s);
        self.hovered_idx.set(-1);
        self.player.send(PlayerCommand::Close);
    }

    pub fn set_filter_mode(&self, f: FilterMode) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_filter_mode(f.clone());
        ui.global::<AppState>().set_filter_mode(f);
        self.hovered_idx.set(-1);
        self.player.send(PlayerCommand::Close);
    }
    

    pub fn seek(&self, time: i32) {
        self.player.seek(time as i64 * 1000);
    }

    pub fn play_pause(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        let p = self.media_data.toggle_paused();
        self.player.set_paused(!p);
        ui.global::<AppState>().set_paused(!p);
    }

    pub fn skip_backward(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        let c = self.media_data.time();
        self.media_data.set_time(c - 10_000_000);
        self.player.seek(self.media_data.time());
        ui.global::<AppState>()
            .set_media_time((self.media_data.time() as f64 / 1000.0) as f32);
    }


    pub fn skip_forward(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        let c = self.media_data.time();
        self.media_data.set_time(c + 10_000_000);
        self.player.seek(self.media_data.time());
        ui.global::<AppState>()
            .set_media_time((self.media_data.time() as f64 / 1000.0) as f32);
    }


    pub fn set_volume(&self, v: i32) {
        let Some(ui) = self.ui.upgrade() else {return};
        let mut c = self.config.borrow_mut();
        c.data.sound_volume = v;
        self.audio.borrow().set_volume(v);
        ui.global::<AppState>().set_audio_volume(v);
        let _ = c.save();
    }

    pub fn toggle_mute(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        let mut c = self.config.borrow_mut();
        let v = if c.data.sound_volume == 0 {50} else {0};
        c.data.sound_volume = v;
        self.audio.borrow().set_volume(v);
        ui.global::<AppState>().set_audio_volume(v);
        let _ = c.save();
    }
    
    pub fn select_audio_track(&self, track: i32) {
        let cmd = PlayerCommand::SelectAudioTrack(Some(track as usize));
        self.player.send(cmd);
    }

    pub fn select_subtitle_track(&self, track: i32) {
        let cmd = PlayerCommand::SelectSubtitleTrack(Some(track as usize));
        self.player.send(cmd);
    }

    pub fn change_file_view(&self, v: FilesView) {
        let Some(ui) = self.ui.upgrade() else {return};
        let state = ui.global::<AppState>();
        match v {
            FilesView::List => {
                state.set_files_view(FilesView::List);
                state.set_scroll_to_index(self.current_file_idx.get());
            },
            FilesView::One => {
                state.set_files_view(FilesView::One);
            },
        }
    }

    pub fn copy(self: &Rc<Self>, idx: i32, fast: bool) {
        let app = Rc::clone(self);

        let _ = slint::spawn_local(async move {
            let mut copy_path = app.copy_path.borrow_mut();
            let folder = if fast && copy_path.is_some() {
                copy_path.clone().unwrap()
            } else {
                if app.dialog_open.replace(true) {
                    return;
                }
                let Some(handle) = rfd::AsyncFileDialog::new()
                    .pick_folder().await else {
                    app.dialog_open.replace(false);
                    return;
                };
                app.dialog_open.replace(false);
                let p = handle.path().to_path_buf();
                *copy_path = Some(p.clone());
                p
            };

            let Some((name, path)) = app.files.get_name_path(idx as usize)
                else {return};
            
            let to = unique_path(folder.join(name.as_str()));
            let from = PathBuf::from(&path);
            let _ = std::fs::copy(from, to);
        });
    }
}


impl Drop for AppController {
    fn drop(&mut self) {
        self.player.send(PlayerCommand::Shutdown);
        self.browse_cancel.borrow().store(true, Ordering::Relaxed);
    }
}


pub fn unique_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    if !path.exists() {
        return path.to_path_buf();
    }

    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let (stem, ext) = if path.is_dir() {
        (path.file_name().unwrap_or_default().to_string_lossy(), None)
    } else {
        (
            path.file_stem().unwrap_or_default().to_string_lossy(),
            path.extension().map(|e| e.to_string_lossy()),
        )
    };

    let mut counter = 1u32;
    loop {
        let new_name = match &ext {
            Some(ext) => format!("{stem} ({counter}).{ext}"),
            None => format!("{stem} ({counter})"),
        };

        let candidate = parent.join(new_name);
        if !candidate.exists() {
            return candidate;
        }
        counter += 1;
    }
}

fn hex_to_color(hex: &str) -> Option<Color> {
    let hex = hex.trim_start_matches('#');

    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::from_rgb_u8(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Color::from_argb_u8(a, r, g, b))
        }
        _ => None,
    }
}