use ffmpeg_next::{self as ffmpeg};
use ffmpeg::format::stream::Disposition;
use ffmpeg::format::Pixel;
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use ffmpeg::format::sample::{Sample, Type as SampleType};
use ffmpeg::software::resampling::context::Context as SwrContext;
use ffmpeg::ChannelLayout;

use flume::{Receiver};
use image::ImageReader;
use std::collections::VecDeque;
use std::path::{PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::media_engine::utils::compute_bars;
use crate::utils::fit_dimensions;


#[derive(Debug, Clone, Copy, Default)]
pub enum PreviewPosition {
    #[default]
    Auto,
    Ratio(f64),
    TimestampUs(i64),
}


pub struct ThumbnailRequest {
    pub id: i32,
    pub path: PathBuf,
    pub position: PreviewPosition,
    pub max_size: u32,
}


#[derive(Debug, Clone)]
pub enum ThumbnailData {
    Image {width: u32, height: u32, rgba: Vec<u8>},
    Svg {path: PathBuf},
    Audio {bars: Vec<f32>},
}

pub struct ThumbnailResult {
    pub id: i32,
    pub data: ThumbnailData,
}


const MAX_QUEUE_SIZE: usize = 32;

pub struct SharedQueue {
    deque: Mutex<VecDeque<ThumbnailRequest>>,
    cvar: Condvar,
}

pub struct Thumbnailer {
    pub queue: Arc<SharedQueue>,
    pub res_rx: Receiver<ThumbnailResult>,
    _workers: Vec<JoinHandle<()>>,
}

impl Thumbnailer {
    pub fn new(num_threads: usize) -> Self {
        let queue = Arc::new(SharedQueue {
            deque: Mutex::new(VecDeque::with_capacity(MAX_QUEUE_SIZE)),
            cvar: Condvar::new(),
        });
        let (res_tx, res_rx) = flume::bounded::<ThumbnailResult>(MAX_QUEUE_SIZE*2);

        let mut workers = Vec::with_capacity(num_threads);
        for _ in 0..num_threads.max(1) {
            let q = Arc::clone(&queue);
            let tx = res_tx.clone();
            workers.push(thread::spawn(move || {
                loop {
                    let req = {
                        let mut guard = q.deque.lock().unwrap();
                        while guard.is_empty() {
                            if Arc::strong_count(&q) <= num_threads {
                                return;
                            }
                            guard = q.cvar.wait(guard).unwrap();
                        }
                        guard.pop_back()
                    };

                    let Some(req) = req else {continue};
                    let Ok(thumb) = extract_thumbnail(req) 
                        else {continue};

                    if tx.send(thumb).is_err() {break;}

                }
            }));
        }

        Self {
            queue,
            res_rx,
            _workers: workers,
        }
    }

    pub fn request(&self, req: ThumbnailRequest) -> Option<ThumbnailRequest> {
        let mut guard = self.queue.deque.lock().unwrap();
        let res = if guard.len() >= MAX_QUEUE_SIZE {
            guard.pop_front()
        } else {
            None
        };
        guard.push_back(req);
        self.queue.cvar.notify_one();
        res
    }
}


pub fn extract_thumbnail(req: ThumbnailRequest) -> Result<ThumbnailResult, ffmpeg::Error> {
    if req.path.extension().map_or(false, |ext| ext == "svg") {
        return Ok(ThumbnailResult {
            id: req.id,
            data: ThumbnailData::Svg { path: req.path }
        });
    }

    let inf = infer::get_from_path(&req.path);

    let (is_image, is_audio, is_video) = if let Ok(Some(kind)) = inf {
        match kind.matcher_type() {
            infer::MatcherType::Image => (true, false, false),
            infer::MatcherType::Audio => (false, true, false),
            infer::MatcherType::Video => (false, false, true),
            _ => (false, false, false),
        }
    } else {
        (false, false, false)
    };
    
    let is_media = is_audio || is_video;

    if is_image { return extract_image_thumbnail(req)}
    if is_media { return extract_media_thumbnail(req, is_audio)}

    Err(ffmpeg::Error::Eof)
}


fn extract_image_thumbnail(
    req: ThumbnailRequest
) -> Result<ThumbnailResult, ffmpeg::Error> {
    let Ok(reader) = ImageReader::open(&req.path)
        else {return Err(ffmpeg::Error::Eof)};
    let Ok(reader) = reader.with_guessed_format()
        else {return Err(ffmpeg::Error::Eof)};
    
    let Ok(img) = reader.decode() else {
        return Err(ffmpeg::Error::Eof)
    };
    let size = fit_dimensions(img.width(), img.height(), req.max_size);

    let filter = image::imageops::FilterType::Nearest;
    let img = img.resize(size.0, size.1, filter);
    let img = img.to_rgba8();

    Ok(ThumbnailResult {
        id: req.id,
        data: ThumbnailData::Image {
            width: img.width(),
            height: img.height(),
            rgba: img.into_vec(),
        }
    })
}


fn extract_media_thumbnail(
    req: ThumbnailRequest,
    is_audio: bool,
) -> Result<ThumbnailResult, ffmpeg::Error> {
    let mut ictx = ffmpeg::format::input(&req.path)?;

    let attached_pic_idx = ictx
        .streams()
        .find(|s| {
            s.parameters().medium() == Type::Video
                && s.disposition().contains(Disposition::ATTACHED_PIC)
        })
        .map(|s| s.index());

    if let Some(idx) = attached_pic_idx {
        if let Ok(res) = extract_attached_pic(&mut ictx, idx, req.id, req.max_size) {
            return Ok(res);
        }
        if is_audio {
            return extract_audio_thumbnail(req, &mut ictx);
        }
    }

    if is_audio {
        return extract_audio_thumbnail(req, &mut ictx);
    }

    let v_stream = ictx
        .streams()
        .best(Type::Video)
        .ok_or(ffmpeg::Error::StreamNotFound)?;
    let stream_idx = v_stream.index();

    let mut decoder = ffmpeg::codec::context::Context::from_parameters(v_stream.parameters())?
        .decoder()
        .video()?;

    let duration = ictx.duration();
    let max_valid_us = if duration > 500_000 { duration - 500_000 } else { 0 };

    let base_target_us = match req.position {
        PreviewPosition::Auto => {
            if duration > 0 {
                ((duration as f64 * 0.10) as i64).min(8_000_000).min(max_valid_us)
            } else {
                0
            }
        }
        PreviewPosition::Ratio(r) => {
            if duration > 0 { (duration as f64 * r.clamp(0.0, 0.99)) as i64 } else { 0 }
        }
        PreviewPosition::TimestampUs(us) => {
            if duration > 0 { us.clamp(0, max_valid_us) } else { us.max(0) }
        }
    };

    let mut candidate_timestamps = vec![base_target_us];
    if duration > 3_000_000 {
        let step1 = (base_target_us + 3_000_000).min(max_valid_us);
        if step1 != base_target_us {
            candidate_timestamps.push(step1);
        }
        let step2 = (base_target_us + 10_000_000).min(max_valid_us);
        if step2 != step1 {
            candidate_timestamps.push(step2);
        }
    }
    if base_target_us > 0 {
        candidate_timestamps.push(0);
    }

    const GOOD_CONTRAST_THRESHOLD: f32 = 22.0;
    let mut best_candidate: Option<(f32, u32, u32, Vec<u8>)> = None;

    for &ts in &candidate_timestamps {
        if ts > 0 {
            if ictx.seek(ts, ..ts).is_err() {
                continue;
            }
        } else {
            let _ = ictx.seek(0, ..);
        }

        decoder.flush();

        if let Ok(raw_frame) = decode_next_frame(&mut ictx, stream_idx, &mut decoder) {
            if let Ok((w, h, rgba)) = frame_to_rgba(&raw_frame, req.max_size) {
                let score = calculate_contrast_score(&rgba, w, h);

                if score >= GOOD_CONTRAST_THRESHOLD {
                    return Ok(ThumbnailResult {
                        id: req.id,
                        data: ThumbnailData::Image { width: w, height: h, rgba },
                    });
                }

                if best_candidate
                    .as_ref()
                    .map_or(true, |(best_score, _, _, _)| score > *best_score)
                {
                    best_candidate = Some((score, w, h, rgba));
                }
            }
        }
    }

    if let Some((_, width, height, rgba)) = best_candidate {
        Ok(ThumbnailResult {
            id: req.id,
            data: ThumbnailData::Image { width, height, rgba },
        })
    } else {
        Err(ffmpeg::Error::Eof)
    }
}


fn extract_attached_pic(
    ictx: &mut ffmpeg::format::context::Input,
    stream_idx: usize,
    req_id: i32,
    max_size: u32,
) -> Result<ThumbnailResult, ffmpeg::Error> {
    let stream = ictx.stream(stream_idx).ok_or(ffmpeg::Error::StreamNotFound)?;

    let attached_bytes: Option<Vec<u8>> = unsafe {
        let av_stream = stream.as_ptr();
        if !av_stream.is_null() {
            let pkt = (*av_stream).attached_pic;
            if !pkt.data.is_null() && pkt.size > 0 {
                let slice = std::slice::from_raw_parts(pkt.data, pkt.size as usize);
                Some(slice.to_vec())
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(bytes) = attached_bytes {
        if let Ok(img) = image::load_from_memory(&bytes) {
            let (w, h) = fit_dimensions(img.width(), img.height(), max_size);
            let img = img
                .resize(w, h, image::imageops::FilterType::Triangle)
                .to_rgba8();
            return Ok(ThumbnailResult {
                id: req_id,
                data: ThumbnailData::Image {
                    width: img.width(),
                    height: img.height(),
                    rgba: img.into_vec(),
                },
            });
        }

        let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
            .decoder()
            .video()?;
        let pkt = ffmpeg::Packet::copy(&bytes);
        decoder.send_packet(&pkt)?;
        decoder.send_eof()?;

        let mut raw_frame = frame::Video::empty();
        if decoder.receive_frame(&mut raw_frame).is_ok() {
            let (width, height, rgba) = frame_to_rgba(&raw_frame, max_size)?;
            return Ok(ThumbnailResult {
                id: req_id,
                data: ThumbnailData::Image { width, height, rgba },
            });
        }
    }

    let _ = ictx.seek(0, ..);
    let stream = ictx.stream(stream_idx).ok_or(ffmpeg::Error::StreamNotFound)?;
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .video()?;
    let raw_frame = decode_next_frame(ictx, stream_idx, &mut decoder)?;
    let (width, height, rgba) = frame_to_rgba(&raw_frame, max_size)?;

    Ok(ThumbnailResult {
        id: req_id,
        data: ThumbnailData::Image { width, height, rgba },
    })
}


fn extract_audio_thumbnail(
    req: ThumbnailRequest,
    ictx: &mut ffmpeg::format::context::Input,
) -> Result<ThumbnailResult, ffmpeg::Error> {
    let stream = ictx
        .streams()
        .best(Type::Audio)
        .ok_or(ffmpeg::Error::StreamNotFound)?;
    let stream_idx = stream.index();

    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;

    let sample_rate = decoder.rate();
    if sample_rate == 0 {
        return Err(ffmpeg::Error::InvalidData);
    }

    let duration = ictx.duration();
    let target_us = match req.position {
        PreviewPosition::Auto => {
            if duration > 4_000_000 { duration / 4 } else { 0 }
        }
        PreviewPosition::Ratio(r) => {
            if duration > 0 { (duration as f64 * r.clamp(0.0, 0.90)) as i64 } else { 0 }
        }
        PreviewPosition::TimestampUs(us) => us.max(0),
    };

    if target_us > 0 {
        if ictx.seek(target_us, ..target_us).is_err() {
            let _ = ictx.seek(0, ..);
        }
    } else {
        let _ = ictx.seek(0, ..);
    }
    decoder.flush();

    let target_samples = (sample_rate as usize) * 2;
    let mut mono: Vec<f32> = Vec::with_capacity(target_samples);

    let mut raw_frame = frame::Audio::empty();
    let mut resampler: Option<SwrContext> = None;

    let read_audio_chunk = |ictx: &mut ffmpeg::format::context::Input,
                            decoder: &mut ffmpeg::decoder::Audio,
                            resampler: &mut Option<SwrContext>,
                            raw_frame: &mut frame::Audio,
                            mono: &mut Vec<f32>|
     -> Result<(), ffmpeg::Error> {
        for (s, packet) in ictx.packets() {
            if s.index() != stream_idx {
                continue;
            }
            if decoder.send_packet(&packet).is_err() {
                continue;
            }
            while decoder.receive_frame(raw_frame).is_ok() {
                drain_audio_frame(raw_frame, resampler, sample_rate, mono)?;
                if mono.len() >= target_samples {
                    return Ok(());
                }
            }
        }
        Ok(())
    };

    read_audio_chunk(ictx, &mut decoder, &mut resampler, &mut raw_frame, &mut mono)?;

    if mono.is_empty() && target_us > 0 {
        let _ = ictx.seek(0, ..);
        decoder.flush();
        read_audio_chunk(ictx, &mut decoder, &mut resampler, &mut raw_frame, &mut mono)?;
    }

    let _ = decoder.send_eof();
    while decoder.receive_frame(&mut raw_frame).is_ok() {
        drain_audio_frame(&mut raw_frame, &mut resampler, sample_rate, &mut mono)?;
    }
    if let Some(swr) = resampler.as_mut() {
        let mut out = frame::Audio::empty();
        if swr.flush(&mut out).is_ok() && out.samples() > 0 {
            mono.extend_from_slice(out.plane::<f32>(0));
        }
    }

    if mono.is_empty() {
        return Err(ffmpeg::Error::Eof);
    }

    const FFT_SIZE: usize = 4096;
    const NUM_BARS: usize = 32;

    if mono.len() < FFT_SIZE {
        let pow2_len = mono.len().next_power_of_two().max(512);
        mono.resize(pow2_len, 0.0);
    }

    let mut avg_bars = vec![0.0_f32; NUM_BARS];
    let mut chunks_count = 0_usize;

    for chunk in mono.chunks_exact(FFT_SIZE) {
        let bars = compute_bars(chunk, sample_rate, NUM_BARS);
        for (acc, val) in avg_bars.iter_mut().zip(bars.iter()) {
            *acc += *val;
        }
        chunks_count += 1;
    }

    if chunks_count > 0 {
        for acc in &mut avg_bars {
            *acc /= chunks_count as f32;
        }
    }

    Ok(ThumbnailResult {
        id: req.id,
        data: ThumbnailData::Audio { bars: avg_bars },
    })
}


fn drain_audio_frame(
    raw_frame: &mut frame::Audio,
    resampler: &mut Option<SwrContext>,
    sample_rate: u32,
    mono: &mut Vec<f32>,
) -> Result<(), ffmpeg::Error> {
    let in_layout = if raw_frame.channel_layout().is_empty() {
        ChannelLayout::default(raw_frame.channels() as i32)
    } else {
        raw_frame.channel_layout()
    };
    raw_frame.set_channel_layout(in_layout);

    if resampler.is_none() {
        *resampler = Some(SwrContext::get(
            raw_frame.format(),
            in_layout,
            raw_frame.rate(),
            Sample::F32(SampleType::Packed),
            ChannelLayout::MONO,
            sample_rate,
        )?);
    }

    let swr = resampler.as_mut().unwrap();
    let mut out = frame::Audio::empty();
    swr.run(raw_frame, &mut out)?;

    if out.samples() > 0 {
        mono.extend_from_slice(out.plane::<f32>(0));
    }
    Ok(())
}


fn decode_next_frame(
    ictx: &mut ffmpeg::format::context::Input,
    stream_idx: usize,
    decoder: &mut ffmpeg::decoder::Video,
) -> Result<frame::Video, ffmpeg::Error> {
    let mut raw_frame = frame::Video::empty();

    for (s, packet) in ictx.packets() {
        if s.index() == stream_idx {
            if decoder.send_packet(&packet).is_ok()
                && decoder.receive_frame(&mut raw_frame).is_ok()
            {
                return Ok(raw_frame);
            }
        }
    }

    decoder.send_eof()?;
    if decoder.receive_frame(&mut raw_frame).is_ok() {
        return Ok(raw_frame);
    }

    Err(ffmpeg::Error::Eof)
}


fn frame_to_rgba(
    raw_frame: &frame::Video,
    max_size: u32,
) -> Result<(u32, u32, Vec<u8>), ffmpeg::Error> {
    let src_w = raw_frame.width();
    let src_h = raw_frame.height();
    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, max_size);

    let mut scaler = SwsContext::get(
        raw_frame.format(),
        src_w,
        src_h,
        Pixel::RGBA,
        dst_w,
        dst_h,
        Flags::BILINEAR,
    )?;

    let mut rgba_frame = frame::Video::empty();
    scaler.run(raw_frame, &mut rgba_frame)?;

    let stride = rgba_frame.stride(0);
    let row_bytes = (dst_w * 4) as usize;
    let data = rgba_frame.data(0);
    let mut clean_rgba = Vec::with_capacity(row_bytes * dst_h as usize);

    for y in 0..dst_h as usize {
        let start = y * stride;
        clean_rgba.extend_from_slice(&data[start..start + row_bytes]);
    }

    Ok((dst_w, dst_h, clean_rgba))
}


fn calculate_contrast_score(rgba: &[u8], width: u32, height: u32) -> f32 {
    let pixel_count = (width * height) as usize;
    if pixel_count == 0 {
        return 0.0;
    }

    let step = 4;
    let mut sum: f64 = 0.0;
    let mut sum_sq: f64 = 0.0;
    let mut samples: usize = 0;

    for i in (0..pixel_count).step_by(step) {
        let offset = i * 4;
        let r = rgba[offset] as f64;
        let g = rgba[offset + 1] as f64;
        let b = rgba[offset + 2] as f64;
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;

        sum += luma;
        sum_sq += luma * luma;
        samples += 1;
    }

    if samples == 0 {
        return 0.0;
    }

    let mean = sum / samples as f64;
    let variance = (sum_sq / samples as f64) - (mean * mean);
    variance.max(0.0).sqrt() as f32
}


