use ffmpeg::ChannelLayout;
use ffmpeg::format::Pixel;
use ffmpeg::format::sample::{Sample, Type as SampleType};
use ffmpeg::media::Type;
use ffmpeg::software::resampling::Context as SwrContext;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use ffmpeg_next as ffmpeg;
use flume::{Receiver, Sender};
use ringbuf::HeapProd;
use ringbuf::traits::Producer;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::AudioEngine;
use crate::media_clock::MediaClock;
use crate::media_engine::utils::{pts_to_us, strip_stride};
use crate::media_engine::{MediaEngine, PlayerCommand};

pub struct DecodedVideoFrame {
    pub id: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub pts_us: i64,
}

pub enum VideoMsg {
    Open(i32, ffmpeg::codec::Parameters, ffmpeg::Rational, u32, u32),
    Packet(ffmpeg::Packet, u64),
    Resize(u32, u32),
    Flush,
}


pub fn run_video_worker(
    rx: Receiver<VideoMsg>,
    out_tx: Sender<DecodedVideoFrame>,
    clock: MediaClock
) {
    let mut state: Option<(ffmpeg::decoder::Video, SwsContext, ffmpeg::Rational)> = None;
    let mut raw = frame::Video::empty();
    let mut id = -1;

    while let Ok(msg) = rx.recv() {match msg {
        VideoMsg::Open(new_id, params, tb, req_w, req_h) => {
            id = new_id;
            let Ok(mut ctx) = ffmpeg::codec::context::Context::from_parameters(params) else {continue;};
            ctx.set_threading(ffmpeg::threading::Config {
                kind: ffmpeg::threading::Type::Frame,
                count: 0,
            });
            let Ok(dec) = ctx.decoder().video() else {continue};
            let w = if req_w == 0 { dec.width() } else { req_w };
            let h = if req_h == 0 { dec.height() } else { req_h };
            if let Ok(scaler) = SwsContext::get(
                dec.format(),
                dec.width(),
                dec.height(),
                Pixel::RGBA,
                w,
                h,
                Flags::FAST_BILINEAR,
            ) {
                state = Some((dec, scaler, tb));
            }
        }
        VideoMsg::Resize(w, h) => {
            let Some((dec, scaler, _)) = &mut state else {continue};
            if w > 0 && h > 0 {
                let _ = scaler.cached(
                    dec.format(),
                    dec.width(),
                    dec.height(),
                    Pixel::RGBA,
                    w,
                    h,
                    Flags::FAST_BILINEAR,
                );
            }
        }
        VideoMsg::Flush => {
            if let Some((dec, _, _)) = &mut state {
                dec.flush();
            }
        }
        VideoMsg::Packet(packet, genc) => {
            if genc != clock.current_generation() {
                continue;
            }
            let Some((dec, scaler, tb)) = &mut state else {
                continue;
            };

            if dec.send_packet(&packet).is_err() { continue };
            
            while dec.receive_frame(&mut raw).is_ok() {
                if genc != clock.current_generation() {
                    break;
                }

                let raw_pts = raw.pts().or_else(|| raw.timestamp()).unwrap_or(0);
                let pts_us = pts_to_us(raw_pts, *tb);

                if pts_us < clock.seek_target_us() {
                    continue;
                }

                clock.anchor_video_pts_if_no_audio(pts_us);

                loop {
                    if genc != clock.current_generation() {
                        break;
                    }
                    if clock.is_paused() {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    let now_us = clock.time_us();
                    if now_us < 0 {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    let diff = pts_us - now_us;
                    if diff <= 1_500 || diff > 5_000_000 {
                        break;
                    }
                    thread::sleep(Duration::from_micros((diff - 1_000).min(5_000) as u64));
                }

                if genc != clock.current_generation() {
                    break;
                }

                let mut rgba_frame = frame::Video::empty();
                if scaler.run(&raw, &mut rgba_frame).is_ok() {
                    let frame_msg = DecodedVideoFrame {
                        id,
                        width: rgba_frame.width(),
                        height: rgba_frame.height(),
                        rgba: strip_stride(&rgba_frame),
                        pts_us,
                    };
                    if out_tx.send(frame_msg).is_err() {
                        return;
                    }
                }
            }
        }
    }}
}
