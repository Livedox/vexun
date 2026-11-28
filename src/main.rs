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


slint::include_modules!();

fn frame_to_slint_image(width: u32, height: u32, src_rgba: &[u8]) -> Image {
    let mut pixel_buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    pixel_buffer.make_mut_bytes().copy_from_slice(src_rgba);
    Image::from_rgba8(pixel_buffer)
}


#[inline]
fn to_color(c: material_colors::color::Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(c.red, c.green, c.blue)
}


fn apply_config(config: &Config, ui: &MainWindow) {
    let schema = config.theme.schema();
    let colors = ui.global::<Colors>();
    let state = ui.global::<AppState>();

    state.set_theme_color(
        match &config.theme.color {
            config::theme::ThemeColor::Peach => ThemeColor::Peach,
            config::theme::ThemeColor::Mint => ThemeColor::Mint,
            config::theme::ThemeColor::Hydrangea => ThemeColor::Hydrangea,
            config::theme::ThemeColor::Wallpaper(..) => ThemeColor::Wallpaper,
        }
    );

    state.set_theme_mode(
        match config.theme.tmod {
            config::theme::ThemeMod::Light => ThemeMode::Light ,
            config::theme::ThemeMod::Dark => ThemeMode::Dark,
            config::theme::ThemeMod::System => ThemeMode::System,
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


fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    let config_store = Rc::new(RefCell::new(ConfigStore::load()));
    let current_file_index = Rc::new(RefCell::new(0i32));

    let (producer, clock, audio) = AudioEngine::new();
    let (bars_tx, sound_bars_rx) = flume::bounded(64);
    let clock_clone = clock.clone();
    let (handler, output) = MediaEngine::spawn(clock_clone, producer, bars_tx);
    let ui = MainWindow::new()?;
    apply_config(&config_store.borrow().data, &ui);

    let paused = Rc::new(RefCell::new(false));
    let file_model = Rc::new(FileModel::new());

    let stop_file_browsing = Rc::new(RefCell::new(false));
    ui.global::<FileApi>().on_can_drop_file(|t| {
        let Ok(mut i) = t.file_paths() else {
            return false
        };
        i.any(|f| f.is_dir())
    });

    ui.global::<FileApi>().on_handle_dropped_file(|t| {
        let Ok(mut i) = t.file_paths() else {return};
        i.for_each(|f| println!("{:?}", f.to_str()));
    });

    let f0 = file_model.clone();
    let ui_weak = ui.as_weak();
    let sfb = stop_file_browsing.clone();
    let h = handler.clone();
    let cfi = current_file_index.clone();
    ui.global::<AppState>().on_change_screen(move |screen| {
        let Some(ui) = ui_weak.upgrade() else {return};
        let state = ui.global::<AppState>();
        match screen {
            AppScreen::Setting => {
                state.set_screen(AppScreen::Setting);
            },
            AppScreen::Main => {
                h.send(PlayerCommand::Close);
                *sfb.borrow_mut() = true;
                f0.clear();
                state.set_current_file_idx(0);
                *cfi.borrow_mut() = 0;
                state.set_screen(AppScreen::Main);
            },
            AppScreen::Files => {
                state.set_screen(AppScreen::Files);
            },
        }
    });

    let cfi = current_file_index.clone();
    let ui_weak = ui.as_weak();
    let f = file_model.clone();
    let sample_rate = audio.sample_rate();
    let h = handler.clone();
    let mut bars_queue = Rc::new(RefCell::new(VecDeque::new()));
    let bq = bars_queue.clone();
    ui.global::<AppState>().on_next_file(move || {
        let Some(ui) = ui_weak.upgrade() else {return};
        let state = ui.global::<AppState>();
        *cfi.borrow_mut() += 1;
        state.set_current_file_idx(*cfi.borrow());
        h.send(PlayerCommand::Close);
        bq.borrow_mut().clear();
        if let Some(data) = f.row_data(*cfi.borrow() as usize) {
            match data.r#type {
                FileType::Image => {
                    let s = data.path.as_str();
                    let p = Path::new(s);
                    if let Ok(img) = Image::load_from_path(p) {
                        state.set_current_image(img);
                    } else {
                        if let Ok(data) = std::fs::read(p) {
                            if let Ok(img) = Image::load_from_data(&data, None) {
                                state.set_current_image(img);
                            }
                        }
                    }
                },
                FileType::Video => {
                    h.send(PlayerCommand::Open {
                        path: data.path.as_str().into(),
                        audio_only: false,
                        target_video_size: (0, 0), 
                        target_sample_rate: sample_rate as u32,
                    }); 
                },
                FileType::Audio => {
                    h.send(PlayerCommand::Open {
                        path: data.path.as_str().into(),
                        audio_only: true,
                        target_video_size: (0, 0), 
                        target_sample_rate: sample_rate as u32,
                    }); 
                }
                _ => {},
            }
        }
    });
    
    let model = ModelRc::new(file_model.clone());
    ui.set_files(model);

    let ui_weak = ui.as_weak();
    let sfb = stop_file_browsing.clone();
    let f = file_model.clone();
    let cs = config_store.clone();
    ui.global::<FileApi>().on_browse_file_clicked(move || {
        let f1 = f.clone();
        let ui1 = ui_weak.clone();
        let sfb0 = sfb.clone();
        let cs0 = cs.clone();
        slint::spawn_local(async move {
            let res = rfd::AsyncFileDialog::new()
                .pick_folders().await;
            *sfb0.borrow_mut() = false;
            if let Some(dirs) = res {
                let dirs = dirs.iter()
                    .map(|f| f.path().to_path_buf())
                    .collect::<Vec<PathBuf>>();
                for dir in dirs.iter() {
                    cs0.borrow_mut().data.insert_recent(
                        dir.to_string_lossy().to_string());
                }
                let _ = cs0.borrow().save();

                let (_, rx) = spawn_file_worker(dirs);
                let f2 = f1.clone();
                let sfb1 = sfb0.clone();
                if slint::spawn_local(async move {
                    while let Ok(t) = rx.recv_async().await {
                        if *sfb1.borrow() {break};
                        f2.push(t);
                    }
                }).is_ok() {
                    if let Some(ui) = ui1.upgrade() {
                        ui.global::<AppState>().set_screen(AppScreen::Files);
                        apply_config(&cs0.borrow().data, &ui);
                    }
                };
            }
        }).unwrap();
    });

    // ui.on_toggle_play(move || {
    //     // h.seek(25_000_000);
    //     let mut p = paused_for_btn.borrow_mut();
    //     *p = !*p;
    //     h.set_paused(*p);
    //     // h.set_paused(paused);
    // });
    let state = ui.global::<AppState>();
    let currently_hovered = Rc::new(RefCell::new(-1));
    let ch = currently_hovered.clone();
    let cfi = current_file_index.clone();
    let ui_weak = ui.as_weak();
    let sample_rate = audio.sample_rate();
    let h = handler.clone();
    let bq = bars_queue.clone();
    let f = file_model.clone();
    state.on_start_hover_file(move |idx| {
        *ch.borrow_mut() = idx;
        let Some(ui) = ui_weak.upgrade() else {return};
        let state = ui.global::<AppState>();
        *cfi.borrow_mut() = idx;
        state.set_current_file_idx(idx);
        h.send(PlayerCommand::Close);
        bq.borrow_mut().clear();
        if let Some(data) = f.row_data(*cfi.borrow() as usize) {
            match data.r#type {
                FileType::Video => {
                    h.send(PlayerCommand::Open {
                        path: data.path.as_str().into(),
                        audio_only: false,
                        target_video_size: (192, 108), 
                        target_sample_rate: sample_rate as u32,
                    }); 
                },
                FileType::Audio => {
                    h.send(PlayerCommand::Open {
                        path: data.path.as_str().into(),
                        audio_only: true,
                        target_video_size: (0, 0), 
                        target_sample_rate: sample_rate as u32,
                    }); 
                }
                _ => {},
            }
        }
    });

    let ch = currently_hovered.clone();
    let h = handler.clone();
    state.on_stop_hover_file(move |idx| {
        let mut ch = ch.borrow_mut();
        if *ch == idx {
            *ch = -1;
            h.send(PlayerCommand::Close);
        }
    });


    let ui_weak = ui.as_weak();
    let paused_for_timer = Rc::clone(&paused);
    let render_timer = Timer::default();
    let sounds_bars = Rc::new(VecModel::from(vec![0.0; 32]));
    let bars_model = ModelRc::from(sounds_bars.clone());
    ui.global::<AppState>().set_sound_bars(bars_model.clone());
    
    let files = file_model.clone();
    render_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };

            files.update_icons();

            let mut queue = bars_queue.borrow_mut();
            while let Ok(item) = sound_bars_rx.try_recv() {
                queue.push_back(item);
            }

            let file = FILE_SEARCH_CURRENTLY.lock().unwrap().clone();
            if let Some(file) = file {
                ui.global::<AppState>().set_file_searched(file.into());
            } else {
                ui.global::<AppState>().set_file_searched("".into());
            }

            if *paused_for_timer.borrow() {
                return;
            }

            let now_us = clock.time_us();

            let mut current_bars = None;

            while let Some(&(pts, genc, _)) = queue.front() {
                if pts <= now_us || genc != clock.current_generation() {
                    current_bars = queue.pop_front().map(|(_, _, b)| b);
                } else {
                    break;
                }
            }
            if let Some(bars) = current_bars {
                for (i, &val) in bars.iter().enumerate() {
                    bars_model.set_row_data(i, val);
                }
            }

            if let Ok(data) = output.video_frames.try_recv() {
                let width = data.width;
                let height = data.height;
                let b = data.rgba;
                let slint_img = frame_to_slint_image(width, height, &b);
                ui.global::<AppState>().set_video_frame(slint_img);
            }
        },
    );


    // let tiles_model = std::rc::Rc::new(
    //     slint::VecModel::from(vec![
    //         TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
    //         TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
    //         TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
    //     ])
    // );

    // ui.set_video_frame(Image::load_from_path(Path::new("mb1.webp")).unwrap());

    ui.run()?;
    Ok(())
}