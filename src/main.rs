#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use ffmpeg_next as ffmpeg;
use slint::{Timer, TimerMode, winit_030::{WinitWindowAccessor, winit::event::WindowEvent}};

use crate::controller::AppController;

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
    #[cfg(debug_assertions)]
    ffmpeg::log::set_level(ffmpeg::log::Level::Warning);
    #[cfg(not(debug_assertions))]
    ffmpeg::log::set_level(ffmpeg::log::Level::Quiet);

    slint::BackendSelector::new()
       .backend_name("winit".into())
       .select()?;
    let ui = MainWindow::new()?;
    
    let app = AppController::new(&ui);
    // This hack is needed because slint is crap
    ui.window().on_winit_window_event(bind!(app, |_w, e| {
        if let Some(ui) = app.ui.upgrade() {
            match e {
                WindowEvent::CursorMoved { device_id: _, position: _ } => {
                    ui.global::<AppState>().set_hover_allowed(true);
                },
                WindowEvent::MouseWheel { device_id: _, delta: _, phase: _ } => {
                    ui.global::<AppState>().set_hover_allowed(false);
                },
                _ => {}
            };
        }
        slint::winit_030::EventResult::Propagate
    }));

    let file_api = ui.global::<FileApi>();
    file_api.on_can_drop_file(|t| t.file_paths().is_ok_and(|mut i| i.any(|f| f.is_dir())));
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
        bind!(app, |id| app.hover_preview_start(id)));
    state.on_hover_preview_end(bind!(app, |id| app.hover_preview_end(id)));
    state.on_open_recent_folder(bind!(app, |r| app.open_recent_folder(r)));
    state.on_open_external_link(|link| {let _ = open::that(link.as_str());});
    state.on_set_sort_mode(bind!(app, |m| app.set_sort_mode(m)));
    state.on_set_filter_mode(bind!(app, |f| app.set_filter_mode(f)));
    state.on_set_search_query(bind!(app, |m| app.set_search_query(m)));
    state.on_set_layout(
        bind!(app, |v| app.set_layout(v)));
    state.on_copy_to_folder(bind!(app, |id| app.copy_to_folder(id, false)));
    state.on_copy_to_last_folder(bind!(app, |id| app.copy_to_folder(id, true)));
    state.on_set_cursor_visible(bind!(app, |v| app.set_cursor_visible(v)));
    state.on_delete(bind!(app, |id| app.delete(id)));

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