use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::language::ColorScheme;
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Model, ModelRc, SharedString, ToSharedString, VecModel, Weak};

use crate::audio::AudioEngine;
use crate::config::{self, ConfigStore, SUPPORTED_LANGS};
use crate::file_model::FileModel;
use crate::file_walker::{FILE_SEARCH_CURRENTLY, spawn_file_worker};
use crate::playback::PlaybackSession;
use crate::utils::get_wallpaper_theme_color;
use crate::{AppScreen, AppState, Colors, FileType, FilesLayout, FilterMode, SelectOption, MainWindow, Palette, PlayerState, SettingsState, SortMode, ThemeColor, ThemeMode};


#[inline]
fn to_color(c: material_colors::color::Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(c.red, c.green, c.blue)
}


fn apply_config(config: &ConfigStore, ui: &MainWindow) {
    let theme = config.theme();
    let schema = theme.schema();
    let colors = ui.global::<Colors>();
    let state = ui.global::<SettingsState>();
    let curr_lang = config.lang();
    let lang = SUPPORTED_LANGS.iter()
        .find(|(code, _)| &curr_lang == code)
        .unwrap_or(&("en", "English"));
    
    let _ = slint::select_bundled_translation(lang.0);
    state.set_active_lang_code(lang.0.to_shared_string());
    state.set_active_lang_label(lang.1.to_shared_string());

    state.set_theme_color(
        match &theme.color {
            config::theme::ThemeColor::Peach => ThemeColor::Peach,
            config::theme::ThemeColor::Mint => ThemeColor::Mint,
            config::theme::ThemeColor::Hydrangea => ThemeColor::Hydrangea,
            config::theme::ThemeColor::Wallpaper(..) => ThemeColor::Wallpaper,
        }
    );

    let (tm, scheme) = match theme.mode {
        config::theme::ThemeMode::Light => (ThemeMode::Light, ColorScheme::Light),
        config::theme::ThemeMode::Dark => (ThemeMode::Dark, ColorScheme::Dark),
        config::theme::ThemeMode::System => (ThemeMode::System, ColorScheme::Unknown),
    };

    state.set_theme_mode(tm);
    ui.global::<Palette>().set_color_scheme(scheme);
    let player_state = ui.global::<PlayerState>();
    player_state.set_muted(config.muted());
    player_state.set_volume(config.volume());

    let recent = config.recent().into_iter()
        .map(SharedString::from)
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
    pub config: ConfigStore,
    pub files: Rc<FileModel>,

    pub hovered_id: Cell<i32>,
    pub browse_cancel: RefCell<Arc<AtomicBool>>,
    pub dialog_open: Cell<bool>,
    pub cursor_visible: Cell<bool>,

    pub copy_path: RefCell<Option<PathBuf>>,

    pub playback: PlaybackSession,
    pub preview_width: u32,
    pub preview_height: u32,
}


impl AppController {
    pub fn new(ui: &MainWindow) -> Rc<Self> {
        let config = ConfigStore::load();
        apply_config(&config, ui);
        let _ = slint::select_bundled_translation(&config.lang());
        let (producer, clock, _, audio) = AudioEngine::new(
            config.volume_with_muted()
        );
        let playback = PlaybackSession::new(ui, producer, clock, audio);

        let files = Rc::new(FileModel::new());
        ui.set_files(ModelRc::new(files.clone()));

        let settings = ui.global::<SettingsState>();

        let langs = SUPPORTED_LANGS.iter().map(|(code, lang)| {SelectOption {
            value: code.to_shared_string(),
            label: lang.to_shared_string(),
        }}).collect::<Vec<SelectOption>>();
        let langs = ModelRc::from(Rc::new(VecModel::from(langs)));
        settings.set_supported_langs(langs);

        let state = ui.global::<AppState>();
        let preview_width = state.get_preview_width() as u32;
        let preview_height = state.get_preview_height() as u32;

        Rc::new(Self {
            ui: ui.as_weak(),
            config,
            files,
            hovered_id: Cell::new(-1),
            browse_cancel: RefCell::new(Arc::new(AtomicBool::new(false))),
            dialog_open: Cell::new(false),
            copy_path: RefCell::new(None),
            playback,
            preview_width,
            preview_height,
            cursor_visible: Cell::new(true),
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
        self.files.set_active_id(id);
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
                state.set_active_file_row(0);
                state.set_layout(FilesLayout::List);
                state.set_screen(AppScreen::Main);
            }
        }
    }

    pub fn shift_file(&self, v: i32) {
        if v != 0 {self.playback.stop();}
        let Some(prev) = self.files.shift_active(v) else {return};
        let Some(ui) = self.ui.upgrade() else {return};
        let state = ui.global::<AppState>();
        if state.get_layout() == FilesLayout::List {
            let row = self.files.active_row().unwrap_or(0) as i32;
            state.set_scroll_to_row(row);
            state.set_active_file_row(row);
        } else {
            self.open_file_at(prev, (0, 0, false));
        }
    }

    pub fn open_file(&self, id: i32) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AppState>().set_layout(FilesLayout::Single);
        }
        self.open_file_at(id, (0, 0, false));
    }

    pub fn hover_preview_start(&self, id: i32) {
        self.hovered_id.set(id);
        let size = (self.preview_width, self.preview_height, true);
        self.open_file_at(id, size);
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

        if !self.cursor_visible.get() {
            let data = self.files.row_data(state.get_active_file_row() as usize);
            let r = data.map_or(true, |d| d.r#type != FileType::Video);
            if state.get_screen() != AppScreen::Files ||
                state.get_layout() != FilesLayout::Single ||
                r
            {
                self.set_cursor_visible(true);
            }
        }

        self.playback.tick(&ui);
    }

    pub fn open_folders(self: &Rc<Self>, folders: Vec<PathBuf>) {
        let app = Rc::clone(self);
        let _ = slint::spawn_local(async move {
            for folder in folders.iter() {
                let s = folder.to_string_lossy().into_owned();
                app.config.insert_recent(s);
            }

            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut current_cancel = app.browse_cancel.borrow_mut();
                current_cancel.store(true, Ordering::Relaxed);
                *current_cancel = Arc::clone(&cancel);
            }

            if let Some(ui) = app.ui.upgrade() {
                ui.global::<AppState>().set_screen(AppScreen::Files);
                apply_config(&app.config, &ui);
            }

            let (_, rx) = spawn_file_worker(folders);
            while let Ok(item) = rx.recv_async().await {
                if cancel.load(Ordering::Relaxed) {break;}
                app.files.push(item);
            }
        });
    }

    pub fn open_recent_folder(self: &Rc<Self>, recent: SharedString) {
        let path = PathBuf::from(recent.as_str());
        self.open_folders(vec![path]);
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

            for dir in dirs.iter() {
                app.config.insert_recent(
                    dir.to_string_lossy().into_owned());
            }

            let cancel = Arc::new(AtomicBool::new(false));
            {
                let mut current_cancel = app.browse_cancel.borrow_mut();
                current_cancel.store(true, Ordering::Relaxed);
                *current_cancel = Arc::clone(&cancel);
            }

            if let Some(ui) = app.ui.upgrade() {
                ui.global::<AppState>().set_screen(AppScreen::Files);
                apply_config(&app.config, &ui);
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
        self.config.set_theme_mode(match m {
            ThemeMode::System => config::theme::ThemeMode::System,
            ThemeMode::Light => config::theme::ThemeMode::Light,
            ThemeMode::Dark => config::theme::ThemeMode::Dark,
        });

        apply_config(&self.config, &ui);
    }

    pub fn set_theme_color(&self, c: ThemeColor) {
        let Some(ui) = self.ui.upgrade() else {return};
        let theme_color = match c {
            ThemeColor::Wallpaper => {
                match get_wallpaper_theme_color() {
                    Ok(color) => config::theme::ThemeColor::Wallpaper(color),
                    Err(err) => {
                        ui.invoke_notify(err.to_shared_string());
                        self.config.theme().color
                    },
                }
            },
            ThemeColor::Peach => config::theme::ThemeColor::Peach,
            ThemeColor::Mint => config::theme::ThemeColor::Mint,
            ThemeColor::Hydrangea => config::theme::ThemeColor::Hydrangea,
        };

        self.config.set_theme_color(theme_color);

        apply_config(&self.config, &ui);
    }

    pub fn set_lang(&self, lang: SharedString) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.config.set_lang(lang.as_str());
        apply_config(&self.config, &ui);
    }

    pub fn set_sort_mode(&self, m: SortMode) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.files.set_sort(m);
        ui.global::<AppState>().set_sort_mode(m);
        self.hovered_id.set(-1);
        self.playback.stop();
    }

    pub fn set_search_query(&self, s: SharedString) {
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

    pub fn shift_volume(&self, v: i32) {
        self.set_volume(self.config.volume() + v);
    } 

    pub fn set_volume(&self, v: i32) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.config.set_volume(v);
        self.config.set_muted(false);
        let v = self.config.volume_with_muted();
        self.playback.audio.borrow().set_volume(v);
        let v = self.config.volume();
        let muted = self.config.muted();
        let state = ui.global::<PlayerState>();
        state.set_volume(v);
        state.set_muted(muted);
    }

    pub fn toggle_mute(&self) {
        let Some(ui) = self.ui.upgrade() else {return};
        self.config.toggle_muted();
        let muted = self.config.muted();
        if !muted && self.config.volume() == 0 {
            self.config.set_volume(20);
        }
        
        let v = self.config.volume_with_muted();
        self.playback.audio.borrow().set_volume(v);
        let v = self.config.volume();
        let state = ui.global::<PlayerState>();
        state.set_volume(v);
        state.set_muted(muted);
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
                state.set_scroll_to_row(self.files.active_row().unwrap_or(0) as i32);
                self.playback.stop();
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
            let cp = {app.copy_path.borrow().clone()};
            let folder = if let Some(cp) = cp && last_folder {cp}
            else {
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
                let mut copy_path = app.copy_path.borrow_mut();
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


    pub fn set_cursor_visible(&self, v: bool) {
        if self.cursor_visible.get() == v {return};
        let Some(ui) = self.ui.upgrade() else {return};
        self.cursor_visible.set(v);
        ui.window().with_winit_window(|w| {
            w.set_cursor_visible(v);
        });
    }

    pub fn delete(&self, id: i32) {
        let Some((_name, path)) = self.files.file_info(id) else {return};
        let Some(ui) = self.ui.upgrade() else {return;};
        self.playback.stop();
        // The code is absolutely terrible, but I’m just fed up with working on this
        let mut rerr = None;
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(50));
            match trash::delete(path.as_str()) {
                Err(err) => {rerr = Some(err)}
                Ok(_) => {
                    self.files.remove_by_id(id);
                    ui.invoke_notify(format!("Moved to trash: {}", path).into());
                    return;
                }
            }
        }
        if let Some(err) = rerr {
            ui.invoke_notify(format!("Failed to move to trash: {}", err).into());
        }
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

