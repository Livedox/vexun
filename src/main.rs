use std::cell::RefCell;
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
use slint::{Image, ModelError, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};

use crate::audio::AudioEngine;
use crate::config::Config;
use crate::media_engine::{MediaEngine, PlayerCommand};

pub mod config;
pub mod audio;
pub mod media_clock;
pub mod media_engine;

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
    let config = Config::default();


    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::System::Ole::OleInitialize;
        let _ = OleInitialize(std::ptr::null());
    }



    let (mut producer, clock, audio) = AudioEngine::new();
    let (handler, output) = MediaEngine::spawn(clock, producer);

    handler.send(PlayerCommand::Open {
        path: PathBuf::from("vix.mp4"),
        audio_only: false,
        target_video_size: (0, 0),
        target_sample_rate: audio.sample_rate() as u32,
    });

    let ui = MainWindow::new()?;
    apply_config(&config, &ui);

    let paused = Rc::new(RefCell::new(false));
    let paused_for_btn = Rc::clone(&paused);
    let h = handler.clone();
    ui.on_toggle_play(move || {
        // h.seek(25_000_000);
        let mut p = paused_for_btn.borrow_mut();
        *p = !*p;
        h.set_paused(*p);
        // h.set_paused(paused);
    });

    let ui_weak = ui.as_weak();
    let paused_for_timer = Rc::clone(&paused);
    let render_timer = Timer::default();

    render_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(16),
        move || {
            let Some(ui) = ui_weak.upgrade() else { return };

            if *paused_for_timer.borrow() {
                return;
            }

            if let Ok(data) = output.video_frames.try_recv() {
                let width = data.width;
                let height = data.height;
                let b = data.rgba;
                let slint_img = frame_to_slint_image(width, height, &b);
                ui.set_video_frame(slint_img)
            }
        },
    );

    let skip_other_file = true;
    let files: Vec<FileData> = walkdir::WalkDir::new("d:\\p")
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|d| d.file_type().is_file())
        .filter_map(|file| {
            let file_type = if let Some(name) = file.file_name().to_str() &&
                name.ends_with(".svg")
            {
                println!("{:?}", file.file_name());
                FileType::Image
            } else {
                let Ok(Some(kind)) = infer::get_from_path(file.path()) else {
                    return None;
                };
                match kind.matcher_type() {
                    infer::MatcherType::Audio => {FileType::Audio},
                    infer::MatcherType::Video => {FileType::Video},
                    infer::MatcherType::Image => {FileType::Image},
                    _ => {FileType::Other}
                }
            };
            
            if skip_other_file && file_type == FileType::Other {return None};
            let Some(file_name) = file.file_name().to_str() else {return None};
            let Some(file_path) = file.path().to_str() else {return None};
            Some(FileData {
                idx: 0,
                name: file_name.into(),
                path: file_path.into(),
                r#type: file_type,
                ..Default::default()
            })
        })
        .collect();

    println!("{:?}", files.len());
    let files = Rc::new(VecModel::from(files));
    // ui.set_files(ModelRc::from(files.clone()));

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