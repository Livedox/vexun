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
use spectrum_analyzer::scaling::divide_by_N_sqrt;
use spectrum_analyzer::windows::hann_window;
use spectrum_analyzer::{FrequencyLimit, NonNegF32, samples_fft_to_spectrum};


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


pub fn compute_bars(samples: &[f32], sample_rate: u32, num_bars: usize) -> Vec<f32> {
    if num_bars == 0 || samples.is_empty() {
        return Vec::new();
    }

    let min_freq = 45.0_f32;
    let max_freq = 16000.0_f32;

    let fft_min = NonNegF32::try_new(20.0).unwrap();
    let fft_max = NonNegF32::try_new(max_freq).unwrap();

    let windowed = hann_window(samples);
    let Ok(spectrum) = samples_fft_to_spectrum(
        &windowed,
        sample_rate,
        FrequencyLimit::Range(fft_min, fft_max),
        Some(&divide_by_N_sqrt),
    ) else {
        return vec![0.0; num_bars];
    };

    let data = spectrum.data();
    if data.is_empty() {
        return vec![0.0; num_bars];
    }

    let ratio = max_freq / min_freq;
    let mut bars = Vec::with_capacity(num_bars);

    for i in 0..num_bars {
        let f_start = min_freq * ratio.powf(i as f32 / num_bars as f32);
        let f_end = min_freq * ratio.powf((i + 1) as f32 / num_bars as f32);
        let f_center = (f_start + f_end) * 0.5;

        let mut max_val = 0.0_f32;
        let mut found = false;

        for (freq, val) in data {
            let f = freq.val();
            if f >= f_start && f < f_end {
                max_val = max_val.max(val.val());
                found = true;
            } else if f >= f_end {
                break;
            }
        }

        if !found {
            if let Some((_, val)) = data.iter().min_by(|(f1, _), (f2, _)| {
                (f1.val() - f_center)
                    .abs()
                    .total_cmp(&(f2.val() - f_center).abs())
            }) {
                max_val = val.val();
            }
        }

        // let tilt = 1.0 + (i as f32 / num_bars as f32) * 0.8;
        // bars.push((max_val * 0.65 * tilt).clamp(0.0, 1.0));

        let tilt = 1.0 + (i as f32 / num_bars as f32) * 1.5;
        bars.push((max_val * 2.0 * tilt).clamp(0.0, 1.0));
    }

    bars
}