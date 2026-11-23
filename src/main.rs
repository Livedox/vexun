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
use slint::{Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::audio::AudioEngine;
use crate::decoder::video::DecodedVideoFrame;
use crate::media_engine::{MediaEngine, PlayerCommand};

pub mod decoder;
pub mod audio;
pub mod media_clock;
pub mod media_engine;

slint::include_modules!();

fn frame_to_slint_image(width: u32, height: u32, src_rgba: &[u8]) -> Image {
    let mut pixel_buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    pixel_buffer.make_mut_bytes().copy_from_slice(src_rgba);
    Image::from_rgba8(pixel_buffer)
}

pub fn into_rgba_bytes(frame: &Video) -> Vec<u8> {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    let stride = frame.stride(0);
    let row_bytes = width * 4;
    let data = frame.data(0);

    if stride == row_bytes {
        return data[..row_bytes * height].to_vec();
    }

    let mut out = Vec::with_capacity(row_bytes * height);
    for y in 0..height {
        let start = y * stride;
        out.extend_from_slice(&data[start..start + row_bytes]);
    }
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    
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

    let paused = Rc::new(RefCell::new(false));
    let paused_for_btn = Rc::clone(&paused);
    let h = handler.clone();
    ui.set_playback_position(30.0);
    ui.on_toggle_play(move || {
        // h.seek(25_000_000);
        let mut p = paused_for_btn.borrow_mut();
        *p = !*p;
        h.set_paused(*p);
        // h.set_paused(paused);
    });
    println!("{:?}", ui.get_playback_position());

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

    let tiles_model = std::rc::Rc::new(
        slint::VecModel::from(vec![
            TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
            TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
            TileData {image: Image::load_from_path(Path::new("1.webp")).unwrap()},
        ])
    );
    ui.set_memory_tiles(tiles_model.clone().into());

    // ui.set_video_frame(Image::load_from_path(Path::new("mb1.webp")).unwrap());

    ui.run()?;
    Ok(())
}