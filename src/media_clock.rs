use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct WallClockState {
    anchor_instant: Instant,
    anchor_pts_us: i64,
    paused_at_us: i64,
    started: bool,
}

#[derive(Clone)]
pub struct MediaClock {
    has_audio: Arc<AtomicBool>,
    wall: Arc<Mutex<WallClockState>>,
    base_pts_us: Arc<AtomicI64>,
    samples_played: Arc<AtomicU64>,
    generation: Arc<AtomicU64>,
    seek_target_us: Arc<AtomicI64>,
    paused: Arc<AtomicBool>,
    flushed_gen: Arc<AtomicU64>,
    sample_rate: Arc<AtomicU32>,
    channels: Arc<AtomicU32>,
    need_preview_frame: Arc<AtomicBool>,
}

impl MediaClock {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        Self {
            has_audio: Arc::new(AtomicBool::new(true)),
            base_pts_us: Arc::new(AtomicI64::new(-1)),
            samples_played: Arc::new(AtomicU64::new(0)),
            sample_rate: Arc::new(AtomicU32::new(sample_rate)),
            channels: Arc::new(AtomicU32::new(channels)),
            wall: Arc::new(Mutex::new(WallClockState {
                anchor_instant: Instant::now(),
                anchor_pts_us: 0,
                paused_at_us: 0,
                started: false,
            })),
            generation: Arc::new(AtomicU64::new(0)),
            seek_target_us: Arc::new(AtomicI64::new(0)),
            paused: Arc::new(AtomicBool::new(false)),
            need_preview_frame: Arc::new(AtomicBool::new(false)),
            flushed_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn update_audio_format(&self, new_sample_rate: u32, new_channels: u32) {
        let old_sr = self.sample_rate.load(Ordering::Relaxed);
        let old_ch = self.channels.load(Ordering::Relaxed);

        if old_sr == new_sample_rate && old_ch == new_channels {
            return;
        }

        let base = self.base_pts_us.load(Ordering::SeqCst);
        if base >= 0 {
            let played = self.samples_played.swap(0, Ordering::SeqCst) as i128;
            let old_divisor = (old_sr.max(1) as i128) * (old_ch.max(1) as i128);
            let current_pts = base + ((played * 1_000_000) / old_divisor) as i64;
            
            self.base_pts_us.store(current_pts, Ordering::SeqCst);
        }

        self.sample_rate.store(new_sample_rate, Ordering::SeqCst);
        self.channels.store(new_channels, Ordering::SeqCst);
    }

    pub fn reset(&self, has_audio: bool, flush_audio: bool) {
        self.has_audio.store(has_audio, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.start_seek(0, flush_audio);
    }

    pub fn start_seek(&self, target_us: i64, flush_audio: bool) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.base_pts_us.store(-1, Ordering::SeqCst);
        self.samples_played.store(0, Ordering::SeqCst);
        self.seek_target_us.store(target_us, Ordering::SeqCst);
        self.need_preview_frame.store(true, Ordering::SeqCst);
        let mut w = self.wall.lock().unwrap();
        w.anchor_instant = Instant::now();
        w.anchor_pts_us = target_us;
        w.paused_at_us = target_us;
        w.started = false;
    }

    pub fn take_preview_frame(&self) -> bool {
        self.need_preview_frame.swap(false, Ordering::SeqCst)
    }

    pub fn has_preview_pending(&self) -> bool {
        self.need_preview_frame.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        let was_paused = self.paused.swap(paused, Ordering::SeqCst);
        if was_paused == paused {
            return;
        }

        let mut w = self.wall.lock().unwrap();
        if !w.started {
            return;
        }

        if paused {
            w.paused_at_us = w.anchor_pts_us + w.anchor_instant.elapsed().as_micros() as i64;
        } else {
            w.anchor_instant = Instant::now();
            w.anchor_pts_us = w.paused_at_us;
        }
    }

    #[inline]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn anchor_video_pts_if_no_audio(&self, pts_us: i64) {
        if self.has_audio.load(Ordering::Relaxed) {
            return;
        }
        let mut w = self.wall.lock().unwrap();
        if !w.started {
            w.anchor_instant = Instant::now();
            w.anchor_pts_us = pts_us;
            w.paused_at_us = pts_us;
            w.started = true;
        }
    }

    pub fn anchor_audio_pts(&self, pts_us: i64) {
        let _ = self.base_pts_us.compare_exchange(
            -1,
            pts_us,
            Ordering::SeqCst,
            Ordering::Relaxed,
        );
    }

    #[inline]
    pub fn advance_samples(&self, count: usize) {
        if self.base_pts_us.load(Ordering::Relaxed) >= 0 {
            self.samples_played.fetch_add(count as u64, Ordering::Relaxed);
        }
    }

    pub fn time_us(&self) -> i64 {
        if self.has_audio.load(Ordering::Relaxed) {
            let base = self.base_pts_us.load(Ordering::Relaxed);
            if base < 0 {
                return self.seek_target_us.load(Ordering::Relaxed);
            }
            let played = self.samples_played.load(Ordering::Relaxed) as i128;
            let sr = self.sample_rate.load(Ordering::Relaxed).max(1) as i128;
            let ch = self.channels.load(Ordering::Relaxed).max(1) as i128;
            return base + ((played * 1_000_000) / (sr * ch)) as i64;
        }

        let w = self.wall.lock().unwrap();
        if !w.started {
            return self.seek_target_us.load(Ordering::Relaxed);
        }
        if self.is_paused() {
            w.paused_at_us
        } else {
            w.anchor_pts_us + w.anchor_instant.elapsed().as_micros() as i64
        }
    }

    #[inline]
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    #[inline]
    pub fn seek_target_us(&self) -> i64 {
        self.seek_target_us.load(Ordering::Relaxed)
    }

    pub fn reanchor_audio_on_reconnect(&self, new_sr: u32, new_ch: u32) {
        self.base_pts_us.store(-1, Ordering::SeqCst);
        self.samples_played.store(0, Ordering::SeqCst);
        self.sample_rate.store(new_sr, Ordering::SeqCst);
        self.channels.store(new_ch, Ordering::SeqCst);
    }

    #[inline]
    pub fn ack_flush(&self, genc: u64) {
        self.flushed_gen.store(genc, Ordering::Release);
    }

    #[inline]
    pub fn is_flushed(&self, genc: u64) -> bool {
        self.flushed_gen.load(Ordering::Acquire) == genc
    }

}
