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
use crate::media_engine::utils::pts_to_us;
use crate::media_engine::{MediaEngine, PlayerCommand};

pub enum AudioMsg {
    Open(ffmpeg::codec::Parameters, ffmpeg::Rational, u32),
    Packet(ffmpeg::Packet, u64),
    Flush,
}

pub fn run_audio_worker(
    rx: Receiver<AudioMsg>,
    mut prod: HeapProd<f32>,
    clock: MediaClock
) {
    let mut state: Option<(ffmpeg::decoder::Audio, SwrContext, ffmpeg::Rational)> = None;
    let mut raw = frame::Audio::empty();
    while let Ok(msg) = rx.recv() {match msg {
        AudioMsg::Open(params, tb, out_rate) => {
            let Ok(ctx) = ffmpeg::codec::context::Context::from_parameters(params) else {continue;};
            let Ok(dec) = ctx.decoder().audio() else {continue;};

            let layout = if dec.channel_layout().is_empty() {
                ChannelLayout::default(dec.channels() as i32)
            } else {
                dec.channel_layout()
            };
            if let Ok(swr) = SwrContext::get(
                dec.format(),
                layout,
                dec.rate(),
                Sample::F32(SampleType::Packed),
                ChannelLayout::STEREO,
                out_rate,
            ) {
                state = Some((dec, swr, tb));
            }
        }
        AudioMsg::Flush => {
            if let Some((dec, swr, _)) = &mut state {
                dec.flush();
                let mut dummy = frame::Audio::empty();
                while swr.flush(&mut dummy).map(|m| m.is_some())
                    .unwrap_or(false) {}
            }
        }
        AudioMsg::Packet(packet, genc) => {
            if genc != clock.current_generation() {continue;}
            let Some((dec, swr, tb)) = &mut state else {continue;};
            if dec.send_packet(&packet).is_err() {continue};
            
            while dec.receive_frame(&mut raw).is_ok() {
                if genc != clock.current_generation() {break;}
                let raw_pts = raw.pts().or_else(|| raw.timestamp()).unwrap_or(0);
                let pts_us = pts_to_us(raw_pts, *tb);
                if pts_us < clock.seek_target_us() {continue;}

                let mut resampled = frame::Audio::empty();
                let Ok(delay) = swr.run(&raw, &mut resampled) else {continue};
                push_samples(&mut prod, &clock, &resampled, pts_us, genc);
                if delay.is_none() {continue}
                while let Ok(more) = swr.flush(&mut resampled) {
                    if resampled.samples() == 0 {break;}
                    push_samples(&mut prod, &clock, &resampled, pts_us, genc);
                    if more.is_none() {break;}
                }
            }
        }
    }}
}


fn push_samples(
    prod: &mut HeapProd<f32>,
    clock: &MediaClock,
    resampled: &frame::Audio,
    pts_us: i64,
    genc: u64,
) {
    let count = resampled.samples();
    if count == 0 || genc != clock.current_generation() {
        return;
    }
    let byte_len = count * 2 * std::mem::size_of::<f32>();
    let samples: Vec<f32> = resampled.data(0)[..byte_len]
        .chunks_exact(4)
        .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    clock.anchor_audio_pts(pts_us);
    let mut written = 0;
    while written < samples.len() {
        if genc != clock.current_generation() {
            return;
        }
        written += prod.push_slice(&samples[written..]);
        if written < samples.len() {
            thread::sleep(Duration::from_millis(2));
        }
    }
}