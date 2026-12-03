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
use crate::playback::PlaybackSession;
use crate::{AppScreen, AppState, Colors, CurrentSubtitle, FileType, FilesLayout, FilterMode, KaraokeKind, LangOption, MainWindow, PlayerState, SettingsState, SortMode, SubtitleTextFormat, SubtitleTextPart, ThemeColor, ThemeMode, TrackInfo};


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
    let state = ui.global::<SettingsState>();

    let lang = SUPPORTED_LANGS.iter()
        .find(|(code, _)| &config.lang.as_str() == code)
        .unwrap_or(&("en", "English"));
    
    let _ = slint::select_bundled_translation(lang.0);
    state.set_active_lang_code(lang.0.to_shared_string());
    state.set_active_lang_label(lang.1.to_shared_string());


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
    ui.global::<AppState>().set_recent_paths(recent.into());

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

    pub current_file_idx: Cell<i32>,
    pub hovered_id: Cell<i32>,
    pub browse_cancel: RefCell<Arc<AtomicBool>>,
    pub dialog_open: Cell<bool>,

    pub copy_path: RefCell<Option<PathBuf>>,

    pub playback: PlaybackSession,
}

impl AppController {
    pub fn new(ui: &MainWindow) -> Rc<Self> {
        let config_store = ConfigStore::load();
        apply_config(&config_store.data, ui);
        let _ = slint::select_bundled_translation(config_store.data.lang.as_str());
        let (producer, clock, _, audio) = AudioEngine::new(
            config_store.data.sound_volume
        );
        let playback = PlaybackSession::new(ui, producer, clock, audio);

        let files = Rc::new(FileModel::new());
        ui.set_files(ModelRc::new(files.clone()));

        let state = ui.global::<AppState>();
        let settings = ui.global::<SettingsState>();

        let langs = SUPPORTED_LANGS.iter().map(|(code, lang)| {LangOption {
            code: code.to_shared_string(),
            label: lang.to_shared_string(),
        }}).collect::<Vec<LangOption>>();
        let langs = ModelRc::from(Rc::new(VecModel::from(langs)));
        settings.set_supported_langs(langs);

        Rc::new(Self {
            ui: ui.as_weak(),
            config: RefCell::new(config_store),
            files,
            current_file_idx: Cell::new(0),
            hovered_id: Cell::new(-1),
            browse_cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
            dialog_open: Cell::new(false),
            copy_path: RefCell::new(None),
            playback,
        })
    }

    pub fn open_file_at(
        &self,
        id: i32,
        preview_size: (u32, u32, bool)
    ) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();
        let Some(row) = self.files.visible_row_by_id(id) else {return};
        state.set_active_file_row(row as i32);

        let Some(data) = self.files.row_data(row) else { return };
        let path_str = data.path.as_str();
        
        self.playback.open(&ui, id, path_str, data.r#type, preview_size);

    }

    pub fn set_screen(&self, screen: AppScreen) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();
        match screen {
            AppScreen::Settings => state.set_screen(AppScreen::Settings),
            AppScreen::Files => state.set_screen(AppScreen::Files),
            AppScreen::Main => {
                self.playback.stop();
                self.browse_cancel.borrow().store(true, Ordering::Relaxed);
                self.files.clear();
                self.current_file_idx.set(0);
                state.set_active_file_row(0);
                state.set_layout(FilesLayout::List);
                state.set_screen(AppScreen::Main);
            }
        }
    }

    pub fn prev_file(&self) {
        let Some(prev) = self.files.shift_active(-1) else {return};
        self.open_file_at(prev, (0, 0, false));
    }

    pub fn next_file(&self) {
        let Some(next) = self.files.shift_active(1) else {return};
        self.open_file_at(next, (0, 0, false));
    }

    pub fn open_file(&self, id: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AppState>().set_layout(FilesLayout::Single);
        }
        self.open_file_at(id, (0, 0, false));
    }

    pub fn hover_preview_start(&self, id: i32) {
        self.hovered_id.set(id);
        self.open_file_at(id, (192, 108, true));
    }

    pub fn hover_preview_end(&self, id: i32) {
        if self.hovered_id.get() == id {
            self.hovered_id.set(-1);
            self.playback.stop();
        }
    }

    pub fn on_tick(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<AppState>();
        self.files.poll_thumbnails();

        let searched = FILE_SEARCH_CURRENTLY.lock().unwrap().clone();
        state.set_scanning_path(searched.unwrap_or_default().into());

        self.playback.tick(&ui);
    }


    pub fn open_recent_folder(self: &Rc<Self>, recent: SharedString) {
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
        ui.global::<SettingsState>().set_theme_mode(m);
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
        ui.global::<SettingsState>().set_theme_color(c);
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
        self.hovered_id.set(-1);
        self.playback.stop();
    }

    pub fn set_search_query(&self, s: SharedString) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_search_query(&s);
        self.hovered_id.set(-1);
        self.playback.stop();
    }

    pub fn set_filter_mode(&self, f: FilterMode) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_filter_mode(f.clone());
        ui.global::<AppState>().set_filter_mode(f);
        self.hovered_id.set(-1);
        self.playback.stop();
    }
    

    pub fn seek_ms(&self, time: i32) {
        self.playback.seek(time as i64 * 1000);
    }

    pub fn toggle_pause(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.playback.toggle_pause(&ui);
    }

    pub fn skip_backward(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.playback.skip_by(&ui, -10_000_000);
    }


    pub fn skip_forward(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.playback.skip_by(&ui, 10_000_000);
    }


    pub fn set_volume(&self, v: i32) {
        let Some(ui) = self.ui.upgrade() else {return};
        let mut c = self.config.borrow_mut();
        c.data.sound_volume = v;
        self.playback.audio.borrow().set_volume(v);
        ui.global::<PlayerState>().set_volume(v);
        let _ = c.save();
    }

    pub fn toggle_mute(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        let mut c = self.config.borrow_mut();
        let v = if c.data.sound_volume == 0 {50} else {0};
        c.data.sound_volume = v;
        self.playback.audio.borrow().set_volume(v);
        ui.global::<PlayerState>().set_volume(v);
        let _ = c.save();
    }
    
    pub fn select_audio_track(&self, track: i32) {
        self.playback.select_audio_track(track);
    }

    pub fn select_subtitle_track(&self, track: i32) {
        self.playback.select_subtitle_track(track);
    }

    pub fn set_layout(&self, v: FilesLayout) {
        let Some(ui) = self.ui.upgrade() else {return};
        let state = ui.global::<AppState>();
        match v {
            FilesLayout::List => {
                state.set_layout(FilesLayout::List);
                state.set_scroll_to_row(self.current_file_idx.get());
            },
            FilesLayout::Single => {
                state.set_layout(FilesLayout::Single);
            },
        }
    }

    pub fn copy_to_folder(
        self: &Rc<Self>,
        id: i32,
        last_folder: bool,
    ) {
        let app = Rc::clone(self);

        let _ = slint::spawn_local(async move {
            let mut copy_path = app.copy_path.borrow_mut();
            let folder = if last_folder && copy_path.is_some() {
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

            let Some((name, path)) = app.files.file_info(id)
                else {return};
            
            let to = unique_path(folder.join(name.as_str()));
            let from = PathBuf::from(&path);
            if std::fs::copy(from, &to).is_ok() {
                let Some(ui) = app.ui.upgrade() else {return};
                let msg = format!("Copied: {}", to.to_string_lossy())
                    .to_shared_string();
                ui.invoke_notify(msg);
            }
        });
    }
}


impl Drop for AppController {
    fn drop(&mut self) {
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

