use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, FromSample, Sample, SampleFormat, SizedSample, Stream, SupportedBufferSize};
use ringbuf::traits::{Consumer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::media_clock::MediaClock;


fn i32_to_volume(v: i32) -> f32 {
    ((v.clamp(0, 100) as f32) / 100.0).powi(2)
}


#[derive(Clone)]
pub struct AudioFormat {
    sample_rate: Arc<AtomicUsize>,
    channels: Arc<AtomicUsize>,
    changed: Arc<AtomicBool>,
}


impl AudioFormat {
    pub fn new(sample_rate: usize, channels: usize) -> Self {
        Self {
            sample_rate: Arc::new(AtomicUsize::new(sample_rate)),
            channels: Arc::new(AtomicUsize::new(channels)),
            changed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn sample_rate(&self) -> usize {
        self.sample_rate.load(Ordering::Relaxed)
    }

    pub fn channels(&self) -> usize {
        self.channels.load(Ordering::Relaxed)
    }

    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    fn update(&self, new_sample_rate: usize, new_channels: usize) -> bool {
        let old_sr = self.sample_rate.swap(new_sample_rate, Ordering::Relaxed);
        let old_ch = self.channels.swap(new_channels, Ordering::Relaxed);

        if old_sr != new_sample_rate || old_ch != new_channels {
            self.changed.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}

pub struct AudioEngine {
    format: AudioFormat,
    stream: Option<Stream>,
    volume: Arc<AtomicU32>,
    consumer: Arc<Mutex<HeapCons<f32>>>,
    media_clock: MediaClock,
    needs_reconnect: Arc<AtomicBool>,
}

impl AudioEngine {
    pub fn new(volume: i32) -> (HeapProd<f32>, MediaClock, AudioFormat, Self) {
        let initial_volume = i32_to_volume(volume);
        let volume_atomic = Arc::new(AtomicU32::new(initial_volume.to_bits()));
        let needs_reconnect = Arc::new(AtomicBool::new(false));

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .expect("no output device available");

        let supported_config = device
            .default_output_config()
            .expect("no default output config");

        let sample_rate = supported_config.sample_rate() as usize;
        let channels = supported_config.channels() as usize;

        let rb = HeapRb::<f32>::new(192_000 * 2);
        let (producer, consumer) = rb.split();

        let consumer = Arc::new(Mutex::new(consumer));
        let media_clock = MediaClock::new(sample_rate as u32, channels as u32);
        let format = AudioFormat::new(sample_rate, channels);

        let stream = Self::create_stream_for_device(
            &device,
            Arc::clone(&consumer),
            media_clock.clone(),
            Arc::clone(&volume_atomic),
            Arc::clone(&needs_reconnect),
        );

        if let Some(ref s) = stream {
            let _ = s.play();
        } else {
            needs_reconnect.store(true, Ordering::Relaxed);
        }

        (
            producer,
            media_clock.clone(),
            format.clone(),
            Self {
                format,
                stream,
                volume: volume_atomic,
                consumer,
                media_clock,
                needs_reconnect,
            },
        )
    }


    pub fn reconnect_on_error(&mut self) -> bool {
        if !self.needs_reconnect.load(Ordering::Relaxed) {
            return false;
        }

        self.stream.take();

        let host = cpal::default_host();
        let Some(device) = host.default_output_device() else {
            return false;
        };

        let Ok(supported_config) = device.default_output_config() else {
            return false;
        };

        let Some(new_stream) = Self::create_stream_for_device(
            &device,
            Arc::clone(&self.consumer),
            self.media_clock.clone(),
            Arc::clone(&self.volume),
            Arc::clone(&self.needs_reconnect),
        ) else {
            return false;
        };

        if new_stream.play().is_err() {
            return false;
        }

        let new_sr = supported_config.sample_rate() as u32;
        let new_ch = supported_config.channels() as u32;
        self.media_clock.update_audio_format(new_sr, new_ch);

        self.needs_reconnect.store(false, Ordering::Relaxed);
        self.stream = Some(new_stream);

        true
    }


    fn create_stream_for_device(
        device: &Device,
        consumer: Arc<Mutex<HeapCons<f32>>>,
        clock: MediaClock,
        v: Arc<AtomicU32>,
        needs_reconnect: Arc<AtomicBool>,
    ) -> Option<Stream> {
        let supported_config = device.default_output_config().ok()?;
        let sample_format = supported_config.sample_format();
        let mut config = supported_config.config();

        config.buffer_size = match supported_config.buffer_size() {
            SupportedBufferSize::Range { min, max } => BufferSize::Fixed(1024.clamp(*min, *max)),
            SupportedBufferSize::Unknown => BufferSize::Default,
        };

        match sample_format {
            SampleFormat::F32 => {
                Self::build_f32_stream(device, config, consumer, clock, v, needs_reconnect).ok()
            }
            SampleFormat::I16 => Self::build_converted_stream::<i16>(
                device,
                config,
                consumer,
                clock,
                v,
                needs_reconnect,
            )
            .ok(),
            SampleFormat::U16 => Self::build_converted_stream::<u16>(
                device,
                config,
                consumer,
                clock,
                v,
                needs_reconnect,
            )
            .ok(),
            _ => {
                eprintln!("Unsupported sample format: {:?}", sample_format);
                None
            }
        }
    }

    fn build_f32_stream(
        device: &Device,
        config: cpal::StreamConfig,
        consumer: Arc<Mutex<HeapCons<f32>>>,
        clock: MediaClock,
        v: Arc<AtomicU32>,
        needs_reconnect: Arc<AtomicBool>,
    ) -> Result<Stream, cpal::Error> {
        device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let Ok(mut cons) = consumer.try_lock() else {
                    data.fill(0.0);
                    return;
                };

                if clock.take_flush_audio() {
                    cons.clear();
                }

                if clock.is_paused() {
                    data.fill(0.0);
                    return;
                }

                let read_count = cons.pop_slice(data);

                if read_count > 0 {
                    let volume = f32::from_bits(v.load(Ordering::Relaxed));
                    for sample in &mut data[..read_count] {
                        *sample *= volume;
                    }
                    clock.advance_samples(read_count);
                }

                if read_count < data.len() {
                    data[read_count..].fill(0.0);
                }
            },
            move |err| {
                eprintln!("Audio error: {}", err);
                needs_reconnect.store(true, Ordering::Relaxed);
            },
            None,
        )
    }

    fn build_converted_stream<T>(
        device: &Device,
        config: cpal::StreamConfig,
        consumer: Arc<Mutex<HeapCons<f32>>>,
        clock: MediaClock,
        v: Arc<AtomicU32>,
        needs_reconnect: Arc<AtomicBool>,
    ) -> Result<Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32> + Send + 'static,
        f32: FromSample<T>,
    {
        let mut temp_buf = vec![0.0f32; 8192];

        device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let Ok(mut cons) = consumer.try_lock() else {
                    data.fill(T::EQUILIBRIUM);
                    return;
                };

                if clock.take_flush_audio() {
                    cons.clear();
                }

                if clock.is_paused() {
                    data.fill(T::EQUILIBRIUM);
                    return;
                }

                if temp_buf.len() < data.len() {
                    temp_buf.resize(data.len(), 0.0);
                }

                let read_count = cons.pop_slice(&mut temp_buf[..data.len()]);

                if read_count > 0 {
                    let volume = f32::from_bits(v.load(Ordering::Relaxed));
                    for i in 0..read_count {
                        let sample = (temp_buf[i] * volume)
                            .clamp(-1.0, 1.0);
                        data[i] = sample.to_sample();
                    }
                    clock.advance_samples(read_count);
                }

                if read_count < data.len() {
                    data[read_count..].fill(T::EQUILIBRIUM);
                }
            },
            move |err| {
                eprintln!("Audio error: {}", err);
                needs_reconnect.store(true, Ordering::Relaxed);
            },
            None,
        )
    }


    pub fn format(&self) -> &AudioFormat {
        &self.format
    }


    pub fn sample_rate(&self) -> usize {
        self.format.sample_rate()
    }


    pub fn channels(&self) -> usize {
        self.format.channels()
    }


    pub fn set_volume(&self, v: i32) {
        let v = i32_to_volume(v).to_bits();
        self.volume.store(v, Ordering::Relaxed);
    }
}
