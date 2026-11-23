use ffmpeg_next as ffmpeg;
use ffmpeg::format::sample::{Sample, Type as SampleType};
use ffmpeg::software::resampling::Context as SwrContext;
use ffmpeg::util::frame;
use ffmpeg::ChannelLayout;
use flume::{Receiver, Selector, Sender};
use ringbuf::HeapProd;
use ringbuf::traits::Producer;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::media_clock::MediaClock;

pub struct AudioPacketMsg {
    pub packet: ffmpeg::Packet,
    pub generation: u64,
}

pub struct DecodedAudioFrame {
    pub samples: Vec<f32>,
    pub pts_us: i64,
    pub sample_rate: u32,
    pub channels: u16,
}

pub enum AudioDecoderCommand {
    Open {
        params: ffmpeg::codec::Parameters,
        time_base: ffmpeg::Rational,
        target_sample_rate: u32,
    },
    Flush,
    Stop,
}

pub struct AudioDecoderHandler {
    cmd_tx: Sender<AudioDecoderCommand>,
    pkt_tx: Sender<AudioPacketMsg>,
    clock: MediaClock,
    join_handle: Option<JoinHandle<()>>,
}

impl AudioDecoderHandler {
    pub fn send_command(
        &self,
        cmd: AudioDecoderCommand,
    ) -> Result<(), flume::SendError<AudioDecoderCommand>> {
        self.cmd_tx.send(cmd)
    }

    pub fn send_packet(&self, packet: ffmpeg::Packet) 
        -> Result<(), flume::SendError<AudioPacketMsg>>
    {
        let msg = AudioPacketMsg {
            packet,
            generation: self.clock.current_generation(),
        };
        self.pkt_tx.send(msg)
    }

    pub fn try_send_packet(&self, packet: ffmpeg::Packet) 
        -> Result<(), flume::TrySendError<AudioPacketMsg>> 
    {
        let msg = AudioPacketMsg {
            packet,
            generation: self.clock.current_generation(),
        };
        self.pkt_tx.try_send(msg)
    }
}

impl Drop for AudioDecoderHandler {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(AudioDecoderCommand::Stop);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

struct AudioDecoderState {
    decoder: ffmpeg::decoder::Audio,
    resampler: SwrContext,
    time_base: ffmpeg::Rational,
    target_sample_rate: u32,
}

pub struct AudioDecoder {
    cmd_rx: Receiver<AudioDecoderCommand>,
    pkt_rx: Receiver<AudioPacketMsg>,
    clock: MediaClock,
    state: Option<AudioDecoderState>,
    prod: HeapProd<f32>,
}

impl AudioDecoder {
    pub fn spawn(
        clock: MediaClock,
        prod: HeapProd<f32>,
        packet_buffer: usize,
    ) -> AudioDecoderHandler {
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (pkt_tx, pkt_rx) = flume::bounded(packet_buffer);

        let worker_clock = clock.clone();
        let join_handle = thread::spawn(move || {
            let mut worker = Self {
                cmd_rx,
                pkt_rx,
                clock: worker_clock,
                state: None,
                prod,
            };
            worker.run();
        });

        let handler = AudioDecoderHandler {
            cmd_tx,
            pkt_tx,
            clock,
            join_handle: Some(join_handle),
        };

        handler
    }

    fn init_state(
        params: ffmpeg::codec::Parameters,
        time_base: ffmpeg::Rational,
        target_sample_rate: u32,
    ) -> Result<AudioDecoderState, ffmpeg::Error> {
        let ctx = ffmpeg::codec::context::Context::from_parameters(params)?;
        let decoder = ctx.decoder().audio()?;

        println!("{:?}", target_sample_rate);
        let out_rate = if target_sample_rate == 0 {
            decoder.rate()
        } else {
            target_sample_rate
        };

        println!("{:?}", decoder.channel_layout());
        let in_layout = if decoder.channel_layout().is_empty() {
            ChannelLayout::default(decoder.channels() as i32)
        } else {
            decoder.channel_layout()
        };

        let resampler = SwrContext::get(
            decoder.format(),
            in_layout,
            decoder.rate(),
            Sample::F32(SampleType::Packed),
            ChannelLayout::STEREO,
            out_rate,
        )?;

        Ok(AudioDecoderState {
            decoder,
            resampler,
            time_base,
            target_sample_rate: out_rate,
        })
    }

    #[inline]
    fn pts_to_us(pts: i64, tb: ffmpeg::Rational) -> i64 {
        (pts as i128 * tb.numerator() as i128 * 1_000_000 / tb.denominator() as i128) as i64
    }

    fn run(&mut self) {
        let mut raw_audio = frame::Audio::empty();

        enum Event {
            Cmd(Result<AudioDecoderCommand, flume::RecvError>),
            Pkt(Result<AudioPacketMsg, flume::RecvError>),
        }

        loop {
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if !self.handle_command(cmd) {
                    return;
                }
            }

            let event = Selector::new()
                .recv(&self.cmd_rx, Event::Cmd)
                .recv(&self.pkt_rx, Event::Pkt)
                .wait();

            match event {
                Event::Cmd(Ok(cmd)) => {
                    if !self.handle_command(cmd) {
                        return;
                    }
                }
                Event::Cmd(Err(_)) => return,
                Event::Pkt(Ok(msg)) => {
                    if msg.generation != self.clock.current_generation() {
                        continue;
                    }
                    if !self.process_packet(msg.packet, msg.generation, &mut raw_audio) {
                        return;
                    }
                }
                Event::Pkt(Err(_)) => return,
            }
        }
    }

    fn handle_command(&mut self, cmd: AudioDecoderCommand) -> bool {
        match cmd {
            AudioDecoderCommand::Open {
                params,
                time_base,
                target_sample_rate,
            } => match Self::init_state(params, time_base, target_sample_rate) {
                Ok(st) => self.state = Some(st),
                Err(e) => eprintln!("AudioDecoder Open error: {e}"),
            },
            AudioDecoderCommand::Flush => {
                if let Some(st) = &mut self.state {
                    st.decoder.flush();
                    let mut dummy = frame::Audio::empty();
                    while st.resampler.flush(&mut dummy)
                        .map(|m| m.is_some()).unwrap_or(false) {}
                }
            }
            AudioDecoderCommand::Stop => return false,
        }
        true
    }

    fn process_packet(
        &mut self,
        packet: ffmpeg::Packet,
        packet_gen: u64,
        raw_audio: &mut frame::Audio
    ) -> bool {
        let Some(st) = &mut self.state else {
            return true;
        };

        if st.decoder.send_packet(&packet).is_ok() {
            while st.decoder.receive_frame(raw_audio).is_ok() {
                let raw_pts = raw_audio
                    .pts()
                    .or_else(|| raw_audio.timestamp())
                    .unwrap_or(0);
                let pts_us = Self::pts_to_us(raw_pts, st.time_base);

                if pts_us < self.clock.seek_target_us() {
                    continue;
                }

                let mut resampled = frame::Audio::empty();
                if let Ok(delay) = st.resampler.run(raw_audio, &mut resampled) {
                    Self::push_resampled_frame(
                        &mut self.prod, &self.clock, &resampled, pts_us, packet_gen);

                    if delay.is_some() {
                        while let Ok(more) = st.resampler.flush(&mut resampled) {
                            if resampled.samples() == 0 {break;}
                            Self::push_resampled_frame(
                                &mut self.prod, &self.clock, &resampled, pts_us, packet_gen);
                            if more.is_none() {break;}
                        }
                    }
                }
            }
        }
        true
    }

    fn push_resampled_frame(
        prod: &mut HeapProd<f32>,
        clock: &MediaClock,
        resampled: &frame::Audio,
        pts_us: i64,
        packet_gen: u64,
    ) {
        let samples_count = resampled.samples();
        if samples_count == 0 {
            return;
        }

        let byte_len = samples_count * 2 * std::mem::size_of::<f32>();
        let raw_bytes = &resampled.data(0)[..byte_len];

        let samples: Vec<f32> = raw_bytes
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();

        clock.anchor_audio_pts(pts_us);

        let mut written = 0;
        while written < samples.len() {
            if clock.current_generation() != packet_gen {
                return;
            }
            let n = prod.push_slice(&samples[written..]);
            written += n;
            if written < samples.len() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}
