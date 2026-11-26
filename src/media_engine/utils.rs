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

#[inline]
pub fn pts_to_us(pts: i64, tb: ffmpeg::Rational) -> i64 {
    (pts as i128 * tb.numerator() as i128 * 1_000_000 / tb.denominator() as i128) as i64
}


pub fn strip_stride(frame: &frame::Video) -> Vec<u8> {
    let w = frame.width() as usize;
    let h = frame.height() as usize;
    let stride = frame.stride(0);
    let row_bytes = w * 4;
    let data = frame.data(0);
    if stride == row_bytes {
        return data[..row_bytes * h].to_vec();
    }
    let mut out = Vec::with_capacity(row_bytes * h);
    for y in 0..h {
        let start = y * stride;
        out.extend_from_slice(&data[start..start + row_bytes]);
    }
    out
}
