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

pub mod config;
pub mod audio;
pub mod media_clock;
pub mod media_engine;
pub mod file_walker;
pub mod thumbnailer;
pub mod file_model;
pub mod controller;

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
    file_api.on_handle_dropped_file(|t| {
        if let Ok(paths) = t.file_paths() {
            paths.for_each(|f| println!("{:?}", f));
        }
    });
    file_api.on_browse_file_clicked(bind!(app, || app.browse_folders()));

    let state = ui.global::<AppState>();
    state.on_change_screen(bind!(app, |screen| app.change_screen(screen)));
    state.on_next_file(bind!(app, || app.next_file()));
    state.on_view_file(bind!(app, |id| app.view_file(id)));
    state.on_start_hover_file(bind!(app, |idx| app.start_hover(idx)));
    state.on_stop_hover_file(bind!(app, |idx| app.stop_hover(idx)));
    state.on_open_recent(bind!(app, |r| app.open_recent(r)));
    state.on_set_theme_mode(bind!(app, |m| app.set_theme_mode(m)));
    state.on_set_theme_color(bind!(app, |c| app.set_theme_color(c)));
    state.on_set_lang(bind!(app, |l| app.set_lang(l)));
    state.on_open_link(|link| {let _ = open::that(link.as_str());});
    state.on_set_sort_mode(bind!(app, |m| app.set_sort_mode(m)));
    state.on_set_filter_mode(bind!(app, |f| app.set_filter_mode(f)));
    state.on_set_filter_string(bind!(app, |m| app.set_filter_string(m)));

    let render_timer = Timer::default();
    render_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(16),
        bind!(app, || app.on_tick()),
    );

    ui.run()?;
    Ok(())
}