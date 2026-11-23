use ffmpeg_next as ffmpeg;
use ffmpeg::format::stream::Disposition;
use ffmpeg::format::Pixel;
use ffmpeg::media::Type;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use flume::{Receiver, Sender};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};


#[derive(Debug, Clone, Copy)]
pub enum PreviewPosition {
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
    req_tx: Sender<ThumbnailRequest>,
    res_rx: Receiver<ThumbnailResult>,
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
                    if let Ok(thumb) = extract_thumbnail(&req) {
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

    pub fn request(&self, req: ThumbnailRequest) {
        let _ = self.req_tx.send(req);
    }

    pub fn try_recv(&self) -> Option<ThumbnailResult> {
        self.res_rx.try_recv().ok()
    }
}

fn extract_thumbnail(req: &ThumbnailRequest) -> Result<ThumbnailResult, ffmpeg::Error> {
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

    if !is_cover {
        let duration = ictx.duration();
        let target_us = match req.position {
            PreviewPosition::Ratio(r) => {
                if duration > 0 {
                    (duration as f64 * r.clamp(0.0, 0.99)) as i64
                } else {
                    0
                }
            }
            PreviewPosition::TimestampUs(us) => us.max(0),
        };

        if target_us > 0 {
            let _ = ictx.seek(target_us, ..target_us);
        }
    }

    let stream = ictx.stream(stream_idx).ok_or(ffmpeg::Error::StreamNotFound)?;
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .video()?;

    let mut raw_frame = frame::Video::empty();
    let mut decoded = false;

    for (s, packet) in ictx.packets() {
        if s.index() == stream_idx {
            if decoder.send_packet(&packet).is_ok() && decoder.receive_frame(&mut raw_frame).is_ok() {
                decoded = true;
                break;
            }
        }
    }

    if !decoded {
        decoder.send_eof()?;
        if decoder.receive_frame(&mut raw_frame).is_ok() {
            decoded = true;
        }
    }

    if !decoded {
        return Err(ffmpeg::Error::Eof);
    }

    let src_w = raw_frame.width();
    let src_h = raw_frame.height();
    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, req.max_size);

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
    scaler.run(&raw_frame, &mut rgba_frame)?;

    let stride = rgba_frame.stride(0);
    let row_bytes = (dst_w * 4) as usize;
    let data = rgba_frame.data(0);
    let mut clean_rgba = Vec::with_capacity(row_bytes * dst_h as usize);

    for y in 0..dst_h as usize {
        let start = y * stride;
        clean_rgba.extend_from_slice(&data[start..start + row_bytes]);
    }

    Ok(ThumbnailResult {
        id: req.id,
        width: dst_w,
        height: dst_h,
        rgba: clean_rgba,
    })
}

fn fit_dimensions(w: u32, h: u32, max_size: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_size == 0 {
        return (w.max(1), h.max(1));
    }
    if w <= max_size && h <= max_size {
        return (w, h);
    }
    if w >= h {
        let new_h = ((h as f64 / w as f64) * max_size as f64).round() as u32;
        (max_size, new_h.max(1))
    } else {
        let new_w = ((w as f64 / h as f64) * max_size as f64).round() as u32;
        (new_w.max(1), max_size)
    }
}