use std::sync::Arc;

use cpal::{Data, FromSample, Sample, SampleFormat, Stream};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::storage::Heap;
use ringbuf::{HeapProd, HeapRb, SharedRb};
use ringbuf::traits::{Consumer, Split};
use ringbuf::wrap::caching::Caching;

use crate::media_clock::MediaClock;


pub struct AudioEngine {
    sample_rate: usize,
    channels: usize,
    stream: Stream,
}

impl AudioEngine {
    pub fn new() -> (HeapProd<f32>, MediaClock, Self) {
        let host = cpal::default_host();
        let device = host.default_output_device()
            .expect("no output device available");

        let supported_config = device
            .default_output_config()
            .expect("no default output config");

        assert_eq!(
            supported_config.sample_format(),
            SampleFormat::F32,
        );

        let config = supported_config.config();


        let sample_rate = config.sample_rate as usize;
        let channels = config.channels as usize;

        let rb = HeapRb::<f32>::new(sample_rate * channels);
        let (producer, mut consumer) = rb.split();

        let media_clock = MediaClock::new(sample_rate as u32, channels as u32);
        let clock = media_clock.clone();

        println!("{:?}", supported_config);

        let sample_format = supported_config.sample_format();
        let config = supported_config.into();
        let stream = device.build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                if clock.take_flush_audio() {
                    consumer.clear();
                }

                if clock.is_paused() {
                    data.fill(0.0);
                    return;
                }

                let read_count = consumer.pop_slice(data);

                if read_count > 0 {
                    clock.advance_samples(read_count);
                }

                if read_count < data.len() {
                    data[read_count..].fill(0.0);
                }
            },

            |err| eprintln!("Audio error: {}", err),
            None,
        ).unwrap();
        stream.play().unwrap();

        (producer, media_clock, Self {sample_rate, channels, stream})
    }

    pub fn sample_rate(&self) -> usize {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }
}