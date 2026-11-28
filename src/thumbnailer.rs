use ffmpeg_next as ffmpeg;
use ffmpeg::format::stream::Disposition;
use ffmpeg::format::Pixel;
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use flume::{Receiver, Sender};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};


#[derive(Debug, Clone, Copy, Default)]
pub enum PreviewPosition {
    #[default]
    Auto,
    Ratio(f64),
    TimestampUs(i64),
}


pub struct ThumbnailRequest {
    pub id: u64,
    pub path: PathBuf,
    pub position: PreviewPosition,
    pub max_size: u32,
}

pub struct ThumbnailResult {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct Thumbnailer {
    pub req_tx: Sender<ThumbnailRequest>,
    pub res_rx: Receiver<ThumbnailResult>,
    workers: Vec<JoinHandle<()>>,
}

impl Thumbnailer {
    pub fn new(num_threads: usize) -> Self {
        let (req_tx, req_rx) = flume::unbounded::<ThumbnailRequest>();
        let (res_tx, res_rx) = flume::unbounded::<ThumbnailResult>();

        let mut workers = Vec::with_capacity(num_threads);
        for _ in 0..num_threads.max(1) {
            let rx = req_rx.clone();
            let tx = res_tx.clone();
            workers.push(thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    if let Ok(thumb) = extract_thumbnail(req) {
                        if tx.send(thumb).is_err() {
                            break;
                        }
                    }
                }
            }));
        }

        Self {
            req_tx,
            res_rx,
            workers,
        }
    }
}

pub fn extract_thumbnail(req: ThumbnailRequest) -> Result<ThumbnailResult, ffmpeg::Error> {
    let mut ictx = ffmpeg::format::input(&req.path)?;

    let attached_pic_idx = ictx
        .streams()
        .find(|s| {
            s.parameters().medium() == Type::Video
                && s.disposition().contains(Disposition::ATTACHED_PIC)
        })
        .map(|s| s.index());

    let (stream_idx, is_cover) = if let Some(idx) = attached_pic_idx {
        (idx, true)
    } else {
        let v_stream = ictx
            .streams()
            .best(Type::Video)
            .ok_or(ffmpeg::Error::StreamNotFound)?;
        (v_stream.index(), false)
    };

    let stream = ictx.stream(stream_idx).ok_or(ffmpeg::Error::StreamNotFound)?;
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .video()?;

    if is_cover {
        let raw_frame = decode_next_frame(&mut ictx, stream_idx, &mut decoder)?;
        let (width, height, rgba) = frame_to_rgba(&raw_frame, req.max_size)?;
        return Ok(ThumbnailResult {
            id: req.id,
            width,
            height,
            rgba,
        });
    }

    let duration = ictx.duration();
    let max_valid_us = if duration > 500_000 {
        duration - 500_000
    } else {
        0
    };

    let base_target_us = match req.position {
        PreviewPosition::Auto => {
            if duration > 0 {
                let ten_percent = (duration as f64 * 0.10) as i64;
                ten_percent.min(8_000_000).min(max_valid_us)
            } else {
                0
            }
        }
        PreviewPosition::Ratio(r) => {
            if duration > 0 {
                (duration as f64 * r.clamp(0.0, 0.99)) as i64
            } else {
                0
            }
        }
        PreviewPosition::TimestampUs(us) => {
            if duration > 0 {
                us.clamp(0, max_valid_us)
            } else {
                us.max(0)
            }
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
                        width: w,
                        height: h,
                        rgba,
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
            width,
            height,
            rgba,
        })
    } else {
        Err(ffmpeg::Error::Eof)
    }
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


fn fit_dimensions(src_w: u32, src_h: u32, max_size: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_size == 0 {
        return (1, 1);
    }
    if src_w <= max_size && src_h <= max_size {
        return (src_w, src_h);
    }
    if src_w >= src_h {
        let dst_w = max_size;
        let dst_h = ((src_h as f64 / src_w as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    } else {
        let dst_h = max_size;
        let dst_w = ((src_w as f64 / src_h as f64) * max_size as f64).round().max(1.0) as u32;
        (dst_w, dst_h)
    }
}