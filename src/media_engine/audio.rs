use ffmpeg::ChannelLayout;
use ffmpeg::format::sample::{Sample, Type as SampleType};
use ffmpeg::software::resampling::Context as SwrContext;
use ffmpeg::util::frame;
use ffmpeg_next as ffmpeg;
use flume::Receiver;
use ringbuf::HeapProd;
use ringbuf::traits::Producer;
use std::thread::{self};
use std::time::Duration;

use crate::media_clock::MediaClock;
use crate::media_engine::utils::{compute_bars, pts_to_us};

pub enum AudioMsg {
    Open(i32, ffmpeg::codec::Parameters, ffmpeg::Rational, u32),
    Packet(ffmpeg::Packet, u64),
    SetSampleRate(u32),
    Flush,
    Drain(u64),
}


pub fn run_audio_worker(
    rx: Receiver<AudioMsg>,
    mut prod: HeapProd<f32>,
    bars_tx: flume::Sender<(i32, i64, u64, Vec<f32>)>,
    clock: MediaClock,
) {
    let mut state: Option<(
        ffmpeg::decoder::Audio,
        Option<SwrContext>,
        ffmpeg::Rational,
        u32,
        i64,
    )> = None;

    let mut bars_samples: Vec<f32> = Vec::with_capacity(4096);
    let mut raw = frame::Audio::empty();
    let mut id = -1;

    while let Ok(msg) = rx.recv() {
        match msg {
            AudioMsg::Open(new_id, params, tb, out_rate) => {
                let Ok(ctx) = ffmpeg::codec::context::Context::from_parameters(params) else {
                    continue;
                };
                let Ok(dec) = ctx.decoder().audio() else {
                    continue;
                };
                id = new_id;
                bars_samples.clear();
                state = Some((dec, None, tb, out_rate, 0));
            }
            AudioMsg::SetSampleRate(new_rate) => {
                if let Some((_, swr_opt, _, out_rate, _)) = &mut state
                    && *out_rate != new_rate {
                        *out_rate = new_rate;
                        *swr_opt = None;
                        bars_samples.clear();
                    }
            }
            AudioMsg::Flush => {
                if let Some((dec, swr_opt, _, _, synthetic_pts_us)) = &mut state {
                    dec.flush();
                    *synthetic_pts_us = clock.seek_target_us();
                    if let Some(swr) = swr_opt {
                        let mut dummy = frame::Audio::empty();
                        while swr.flush(&mut dummy).map(|m| m.is_some()).unwrap_or(false) {}
                    }
                }
            }
            AudioMsg::Packet(packet, genc) => {
                if genc != clock.current_generation() {
                    continue;
                }
                let Some((dec, swr_opt, tb, out_rate, synthetic_pts_us)) = &mut state else {
                    continue;
                };
                if dec.send_packet(&packet).is_err() {
                    continue;
                }

                while dec.receive_frame(&mut raw).is_ok() {
                    if genc != clock.current_generation() {
                        break;
                    }

                    let norm_layout = if raw.channel_layout().is_empty() {
                        ChannelLayout::default(raw.channels() as i32)
                    } else {
                        raw.channel_layout()
                    };
                    raw.set_channel_layout(norm_layout);

                    if swr_opt.is_none() {
                        match SwrContext::get(
                            raw.format(),
                            norm_layout,
                            raw.rate(),
                            Sample::F32(SampleType::Packed),
                            ChannelLayout::STEREO,
                            *out_rate,
                        ) {
                            Ok(s) => *swr_opt = Some(s),
                            Err(_) => continue,
                        }
                    }
                    let swr = swr_opt.as_mut().unwrap();

                    let pts_us = match raw.pts().or_else(|| raw.timestamp()) {
                        Some(p) => {
                            let t = pts_to_us(p, *tb);
                            *synthetic_pts_us = t;
                            t
                        }
                        None => {
                            let t = *synthetic_pts_us;
                            *synthetic_pts_us +=
                                (raw.samples() as i64 * 1_000_000) / (raw.rate().max(1) as i64);
                            t
                        }
                    };

                    if pts_us < clock.seek_target_us() {
                        continue;
                    }

                    let mut resampled = frame::Audio::empty();
                    let Ok(delay) = swr.run(&raw, &mut resampled) else {
                        continue;
                    };
                    push_samples(
                        &mut bars_samples,
                        &bars_tx,
                        &mut prod,
                        &clock,
                        &resampled,
                        *out_rate,
                        pts_us,
                        genc,
                        id,
                    );
                    if delay.is_none() {
                        continue;
                    }
                    while let Ok(more) = swr.flush(&mut resampled) {
                        if resampled.samples() == 0 {
                            break;
                        }
                        push_samples(
                            &mut bars_samples,
                            &bars_tx,
                            &mut prod,
                            &clock,
                            &resampled,
                            *out_rate,
                            pts_us,
                            genc,
                            id,
                        );
                        if more.is_none() {
                            break;
                        }
                    }
                }
            },
            AudioMsg::Drain(genc) => {
                if genc != clock.current_generation() {
                    continue;
                }
                let Some((dec, swr_opt, tb, out_rate, synthetic_pts_us)) = &mut state else {
                    continue;
                };

                let _ = dec.send_eof();
                while dec.receive_frame(&mut raw).is_ok() {
                    if genc != clock.current_generation() {
                        break;
                    }
                    let Some(swr) = swr_opt.as_mut() else { break };

                    let pts_us = raw.pts().or_else(|| raw.timestamp())
                        .map(|p| pts_to_us(p, *tb))
                        .unwrap_or(*synthetic_pts_us);

                    let mut resampled = frame::Audio::empty();
                    if swr.run(&raw, &mut resampled).is_ok() {
                        push_samples(
                            &mut bars_samples, &bars_tx, &mut prod, &clock,
                            &resampled, *out_rate, pts_us, genc, id,
                        );
                    }
                }

                if let Some(swr) = swr_opt.as_mut() {
                    let mut resampled = frame::Audio::empty();
                    while let Ok(more) = swr.flush(&mut resampled) {
                        if resampled.samples() == 0 {
                            break;
                        }
                        push_samples(
                            &mut bars_samples, &bars_tx, &mut prod, &clock,
                            &resampled, *out_rate, *synthetic_pts_us, genc, id,
                        );
                        if more.is_none() {
                            break;
                        }
                    }
                }
            }
        }
    }
}


fn push_samples(
    bars_samples: &mut Vec<f32>,
    bars_tx: &flume::Sender<(i32, i64, u64, Vec<f32>)>,
    prod: &mut HeapProd<f32>,
    clock: &MediaClock,
    resampled: &frame::Audio,
    sample_rate: u32,
    pts_us: i64,
    genc: u64,
    id: i32,
) {
    while !clock.is_flushed(genc) {
        if genc != clock.current_generation() {return;}
        thread::sleep(Duration::from_millis(1));
    }
    let count = resampled.samples();
    if count == 0 || genc != clock.current_generation() {
        return;
    }
    let byte_len = count * 2 * std::mem::size_of::<f32>();
    let samples: Vec<f32> = resampled.data(0)[..byte_len]
        .chunks_exact(4)
        .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
        .collect();

    for lr in samples.chunks_exact(2) {
        bars_samples.push((lr[0] + lr[1]) * 0.5);
    }

    while bars_samples.len() >= 2048 {
        let bars = compute_bars(&bars_samples[..2048], sample_rate, 32);
        let _ = bars_tx.try_send((id, pts_us, clock.current_generation(), bars));
        bars_samples.drain(..2048);
    }

    clock.anchor_audio_pts(pts_us);
    let mut written = 0;
    let mut stalled_ms = 0;
    while written < samples.len() {
        if genc != clock.current_generation() {
            return;
        }
        written += prod.push_slice(&samples[written..]);
        if written < samples.len() {
            thread::sleep(Duration::from_millis(2));
            stalled_ms += 2;
            if stalled_ms > 60 {break;}
        }
    }
}