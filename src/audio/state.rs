struct PlayerState {
    is_playing: AtomicBool,
    has_audio: AtomicBool,
    clear_buffer_req: AtomicBool,
    audio_time_bits: AtomicU64,
    system_base: Mutex<(f64, Instant)>,
}

impl PlayerState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            is_playing: AtomicBool::new(false),
            has_audio: AtomicBool::new(false),
            clear_buffer_req: AtomicBool::new(false),
            audio_time_bits: AtomicU64::new(0.0_f64.to_bits()),
            system_base: Mutex::new((0.0, Instant::now())),
        })
    }

    fn get_time(&self) -> f64 {
        if self.has_audio.load(Ordering::Relaxed) {
            f64::from_bits(self.audio_time_bits.load(Ordering::Relaxed))
        } else {
            let (base, instant) = *self.system_base.lock().unwrap();
            if self.is_playing.load(Ordering::Relaxed) {
                base + instant.elapsed().as_secs_f64()
            } else {
                base
            }
        }
    }

    fn reset(&self, has_audio: bool) {
        self.has_audio.store(has_audio, Ordering::Relaxed);
        self.audio_time_bits.store(0.0_f64.to_bits(), Ordering::Relaxed);
        *self.system_base.lock().unwrap() = (0.0, Instant::now());
    }
}
