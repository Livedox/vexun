#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use ffmpeg_next::ffi::SwrContext;
use ffmpeg_next::format::Sample;
use ffmpeg_next as ffmpeg;
use ffmpeg::format::{input, Pixel};
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{context::Context, flag::Flags};
use ffmpeg::util::frame::video::Video;
use ringbuf::HeapRb;
use ringbuf::traits::Producer;
use slint::{Image, Model, ModelError, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use directories::ProjectDirs;

use crate::audio::AudioEngine;
use crate::config::{Config, ConfigStore};
use crate::controller::AppController;
use crate::file_model::FileModel;
use crate::media_engine::{MediaEngine, PlayerCommand};
use crate::file_walker::{FILE_SEARCH_CURRENTLY, spawn_file_worker};

pub mod utils;
pub mod config;
pub mod audio;
pub mod media_clock;
pub mod media_engine;
pub mod file_walker;
pub mod thumbnailer;
pub mod file_model;
pub mod controller;
pub mod playback;

slint::include_modules!();


macro_rules! bind {
    ($app:ident, || $body:expr) => {{
        let $app = Rc::clone(&$app);
        move || $body
    }};
    ($app:ident, |$($arg:ident),*| $body:expr) => {{
        let $app = Rc::clone(&$app);
        move |$($arg),*| $body
    }};
}


fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    let ui = MainWindow::new()?;
    let app = AppController::new(&ui);
    
    let file_api = ui.global::<FileApi>();
    file_api.on_can_drop_file(|t| t.file_paths().map_or(false, |mut i| i.any(|f| f.is_dir())));
    file_api.on_handle_dropped_file(bind!(app, |t| {
        let Ok(paths) = t.file_paths() else {return};
        let r = paths
            .map(|p| p.to_owned())
            .collect::<Vec<PathBuf>>();
        app.open_folders(r);
    }));
    file_api.on_browse_file_clicked(bind!(app, || app.browse_folders()));

    let state = ui.global::<AppState>();
    state.on_set_screen(bind!(app, |screen| app.set_screen(screen)));
    state.on_shift_file(bind!(app, |v| app.shift_file(v)));
    state.on_open_file(bind!(app, |id| app.open_file(id)));
    state.on_hover_preview_start(
        bind!(app, |idx| app.hover_preview_start(idx)));
    state.on_hover_preview_end(bind!(app, |idx| app.hover_preview_end(idx)));
    state.on_open_recent_folder(bind!(app, |r| app.open_recent_folder(r)));
    state.on_open_external_link(|link| {let _ = open::that(link.as_str());});
    state.on_set_sort_mode(bind!(app, |m| app.set_sort_mode(m)));
    state.on_set_filter_mode(bind!(app, |f| app.set_filter_mode(f)));
    state.on_set_search_query(bind!(app, |m| app.set_search_query(m)));
    state.on_set_layout(
        bind!(app, |v| app.set_layout(v)));
    state.on_copy_to_folder(bind!(app, |id| app.copy_to_folder(id, false)));
    state.on_copy_to_last_folder(bind!(app, |id| app.copy_to_folder(id, true)));

    let state = ui.global::<SettingsState>();
    state.on_set_theme_mode(bind!(app, |m| app.set_theme_mode(m)));
    state.on_set_theme_color(bind!(app, |c| app.set_theme_color(c)));
    state.on_set_lang(bind!(app, |l| app.set_lang(l)));

    let state = ui.global::<PlayerState>();
    state.on_seek_ms(bind!(app, |t| app.seek_ms(t)));
    state.on_toggle_pause(bind!(app, || app.toggle_pause()));
    state.on_skip_backward(bind!(app, || app.skip_backward()));
    state.on_skip_forward(bind!(app, || app.skip_forward()));
    state.on_set_volume(bind!(app, |v| app.set_volume(v)));
    state.on_toggle_mute(bind!(app, || app.toggle_mute()));
    state.on_select_audio_track(
        bind!(app, |t| app.select_audio_track(t)));
    state.on_select_subtitle_track(
        bind!(app, |t| app.select_subtitle_track(t)));
    state.on_shift_volume(
        bind!(app, |v| app.shift_volume(v)));

    let render_timer = Timer::default();
    render_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(16),
        bind!(app, || app.on_tick()),
    );

    ui.run()?;
    Ok(())
}