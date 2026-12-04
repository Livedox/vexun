use cpal::{DeviceType, ErrorKind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, Device, FromSample, Sample, SampleFormat, SizedSample, Stream, SupportedBufferSize,
};
use flume::{Receiver, RecvTimeoutError, Sender};
use ringbuf::traits::{Consumer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::media_clock::MediaClock;

fn get_device_key(device: &Device) -> String {
    if let Ok(id) = device.id() {
        return id.to_string();
    }
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_default()
}

fn device_priority(device: &Device) -> u8 {
    let Ok(desc) = device.description() else {
        return 10;
    };
    let name = desc.name().to_lowercase();

    if name.contains("hands-free") || name.contains("ag audio") {
        return 20;
    }

    match desc.device_type() {
        DeviceType::Headphones | DeviceType::Headset => 0,
        DeviceType::Speaker => 1,
        _ => 5,
    }
}


// It is necessary because of: https://github.com/RustAudio/cpal/issues/1402
fn pick_best_output_device() -> Option<(Device, u8, String)> {
    let host = cpal::default_host();

    if let Some(def) = host.default_output_device() {
        let prio = device_priority(&def);
        if prio < 20 && def.default_output_config().is_ok() {
            let key = get_device_key(&def);
            return Some((def, prio, key));
        }
    }

    let devices = host.output_devices().ok()?;
    devices
        .filter(|d| d.default_output_config().is_ok())
        .map(|d| {
            let prio = device_priority(&d);
            let key = get_device_key(&d);
            (d, prio, key)
        })
        .min_by_key(|(_, prio, _)| *prio)
}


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

enum AudioThreadCmd {
    Reconnect,
    Shutdown,
}

pub struct AudioEngine {
    format: AudioFormat,
    volume: Arc<AtomicU32>,
    needs_reconnect: Arc<AtomicBool>,
    cmd_tx: Sender<AudioThreadCmd>,
    last_retry: Instant,
    _join_handle: Option<JoinHandle<()>>,
}

impl AudioEngine {
    pub fn new(volume: i32) -> (HeapProd<f32>, MediaClock, AudioFormat, Self) {
        let initial_volume = i32_to_volume(volume);
        let volume_atomic = Arc::new(AtomicU32::new(initial_volume.to_bits()));
        let needs_reconnect = Arc::new(AtomicBool::new(false));

        let rb = HeapRb::<f32>::new(192_000 * 2);
        let (producer, consumer) = rb.split();
        let consumer = Arc::new(Mutex::new(consumer));

        let media_clock = MediaClock::new(48_000, 2);
        let format = AudioFormat::new(48_000, 2);

        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (init_tx, init_rx) = flume::bounded::<(u32, u32)>(1);

        let t_consumer = Arc::clone(&consumer);
        let t_clock = media_clock.clone();
        let t_volume = Arc::clone(&volume_atomic);
        let t_reconnect = Arc::clone(&needs_reconnect);
        let t_format = format.clone();

        let join_handle = thread::spawn(move || {
            run_cpal_manager(
                cmd_rx,
                Some(init_tx),
                t_consumer,
                t_clock,
                t_volume,
                t_reconnect,
                t_format,
            );
        });

        if let Ok((sr, ch)) = init_rx.recv_timeout(Duration::from_secs(2)) {
            format.update(sr as usize, ch as usize);
            let _ = format.take_changed();
            media_clock.reanchor_audio_on_reconnect(sr, ch);
        } else {
            needs_reconnect.store(true, Ordering::Relaxed);
        }

        (
            producer,
            media_clock,
            format.clone(),
            Self {
                format,
                volume: volume_atomic,
                needs_reconnect,
                cmd_tx,
                last_retry: Instant::now() - Duration::from_secs(1),
                _join_handle: Some(join_handle),
            },
        )
    }

    pub fn reconnect_on_error(&mut self) -> bool {
        if !self.needs_reconnect.load(Ordering::Relaxed) {
            return false;
        }
        if self.last_retry.elapsed() < Duration::from_millis(250) {
            return false;
        }
        self.last_retry = Instant::now();
        let _ = self.cmd_tx.send(AudioThreadCmd::Reconnect);
        true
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

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(AudioThreadCmd::Shutdown);
    }
}

fn run_cpal_manager(
    cmd_rx: Receiver<AudioThreadCmd>,
    mut init_tx: Option<Sender<(u32, u32)>>,
    consumer: Arc<Mutex<HeapCons<f32>>>,
    clock: MediaClock,
    volume: Arc<AtomicU32>,
    needs_reconnect: Arc<AtomicBool>,
    format: AudioFormat,
) {
    let mut stream: Option<Stream> = None;
    let mut current_name = String::default();

    if let Some((s, sr, ch, name)) = try_open_stream(&consumer, &clock, &volume, &needs_reconnect) {
        stream = Some(s);
        current_name = name;
        if let Some(tx) = init_tx.take() {
            let _ = tx.send((sr, ch));
        }
    } else {
        needs_reconnect.store(true, Ordering::Relaxed);
        if let Some(tx) = init_tx.take() {
            let _ = tx.send((48_000, 2));
        }
    }

    loop {
        let should_reconnect = match cmd_rx.recv_timeout(Duration::from_millis(2000)) {
            Ok(AudioThreadCmd::Reconnect) => true,
            Ok(AudioThreadCmd::Shutdown) |
                Err(RecvTimeoutError::Disconnected) => {
                stream.take();
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                pick_best_output_device()
                    .is_some_and(|(_, _, name)| name != current_name)
            }
        };
        
        if should_reconnect {
            stream.take();
            if let Ok(mut cons) = consumer.lock() {
                cons.clear();
            }

            thread::sleep(Duration::from_millis(300));
            if let Some((new_stream, new_sr, new_ch, name)) =
                try_open_stream(&consumer, &clock, &volume, &needs_reconnect)
            {
                current_name = name;
                format.update(new_sr as usize, new_ch as usize);
                clock.reanchor_audio_on_reconnect(new_sr, new_ch);
                needs_reconnect.store(false, Ordering::Relaxed);
                stream = Some(new_stream);
            }
        }
    }
}


fn try_open_stream(
    consumer: &Arc<Mutex<HeapCons<f32>>>,
    clock: &MediaClock,
    volume: &Arc<AtomicU32>,
    needs_reconnect: &Arc<AtomicBool>,
) -> Option<(Stream, u32, u32, String)> {
    let (device, _prio, name) = pick_best_output_device()?;
    let supported_config = device.default_output_config().ok()?;
    let sr = supported_config.sample_rate();
    let ch = supported_config.channels() as u32;

    let stream = create_stream_for_device(
        &device,
        Arc::clone(consumer),
        clock.clone(),
        Arc::clone(volume),
        Arc::clone(needs_reconnect),
    )?;

    stream.play().ok()?;

    return Some((stream, sr, ch, name));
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
            build_f32_stream(device, config, consumer, clock, v, needs_reconnect).ok()
        }
        SampleFormat::I16 => {
            build_converted_stream::<i16>(device, config, consumer, clock, v, needs_reconnect).ok()
        }
        SampleFormat::U16 => {
            build_converted_stream::<u16>(device, config, consumer, clock, v, needs_reconnect).ok()
        }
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
    let mut last_gen = u64::MAX;

    device.build_output_stream(
        config,
        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let Ok(mut cons) = consumer.try_lock() else {
                data.fill(0.0);
                return;
            };

            let cur_gen = clock.current_generation();
            if !clock.is_flushed(cur_gen) {
                cons.clear();
                clock.ack_flush(cur_gen);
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
            match err.kind() {
                ErrorKind::DeviceNotAvailable 
                | ErrorKind::StreamInvalidated => {
                    needs_reconnect.store(true, Ordering::Relaxed);
                }
                _ => {eprintln!("Audio Error {:?}", err);}
            }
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

            let cur_gen = clock.current_generation();
            if !clock.is_flushed(cur_gen) {
                cons.clear();
                clock.ack_flush(cur_gen);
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
                    let sample = (temp_buf[i] * volume).clamp(-1.0, 1.0);
                    data[i] = sample.to_sample();
                }
                clock.advance_samples(read_count);
            }
            if read_count < data.len() {
                data[read_count..].fill(T::EQUILIBRIUM);
            }
        },
        move |err| {
            match err.kind() {
                ErrorKind::DeviceNotAvailable 
                | ErrorKind::StreamInvalidated => {
                    needs_reconnect.store(true, Ordering::Relaxed);
                }
                _ => {eprintln!("Audio Error {:?}", err);}
            }
        },
        None,
    )
}


