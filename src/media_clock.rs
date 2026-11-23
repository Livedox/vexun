use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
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
    flush_audio: Arc<AtomicBool>,
    sample_rate: u32,
    channels: u32,
}

impl MediaClock {
    pub fn new(sample_rate: u32, channels: u32) -> Self {
        Self {
            has_audio: Arc::new(AtomicBool::new(true)),
            base_pts_us: Arc::new(AtomicI64::new(-1)),
            samples_played: Arc::new(AtomicU64::new(0)),
            flush_audio: Arc::new(AtomicBool::new(false)),
            sample_rate,
            channels,
            wall: Arc::new(Mutex::new(WallClockState {
                anchor_instant: Instant::now(),
                anchor_pts_us: 0,
                paused_at_us: 0,
                started: false,
            })),
            generation: Arc::new(AtomicU64::new(0)),
            seek_target_us: Arc::new(AtomicI64::new(0)),
            paused: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn reset(&self, has_audio: bool) {
        self.has_audio.store(has_audio, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.start_seek(0);
    }

    pub fn start_seek(&self, target_us: i64) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.base_pts_us.store(-1, Ordering::SeqCst);
        self.samples_played.store(0, Ordering::SeqCst);
        self.seek_target_us.store(target_us, Ordering::SeqCst);
        self.flush_audio.store(true, Ordering::SeqCst);

        let mut w = self.wall.lock().unwrap();
        w.anchor_instant = Instant::now();
        w.anchor_pts_us = target_us;
        w.paused_at_us = target_us;
        w.started = false;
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

    pub fn take_flush_audio(&self) -> bool {
        self.flush_audio.swap(false, Ordering::SeqCst)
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
                return -1;
            }
            let played = self.samples_played.load(Ordering::Relaxed) as i128;
            let divisor = (self.sample_rate as i128) * (self.channels as i128);
            return base + ((played * 1_000_000) / divisor) as i64;
        }

        let w = self.wall.lock().unwrap();
        if !w.started {
            return -1;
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
}
