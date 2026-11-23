use ffmpeg_next as ffmpeg;
use ffmpeg::format::Pixel;
use ffmpeg::software::scaling::{context::Context as SwsContext, flag::Flags};
use ffmpeg::util::frame;
use flume::{Receiver, Sender, Selector};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::media_clock::MediaClock;


pub struct VideoPacketMsg {
    pub packet: ffmpeg::Packet,
    pub generation: u64,
}

pub struct DecodedVideoFrame {
    pub frame: frame::Video,
    pub pts_us: i64,
}

pub enum VideoDecoderCommand {
    Open {
        params: ffmpeg::codec::Parameters,
        time_base: ffmpeg::Rational,
        width: u32,
        height: u32,
    },
    ChangeSize(u32, u32),
    Flush,
    Stop,
}

pub struct VideoDecoderHandler {
    cmd_tx: Sender<VideoDecoderCommand>,
    pkt_tx: Sender<VideoPacketMsg>,
    clock: MediaClock,
    join_handle: Option<JoinHandle<()>>,
}

impl VideoDecoderHandler {
    pub fn send_command(&self, cmd: VideoDecoderCommand) -> Result<(), flume::SendError<VideoDecoderCommand>> {
        self.cmd_tx.send(cmd)
    }

    pub fn send_packet(&self, packet: ffmpeg::Packet)
        -> Result<(), flume::SendError<VideoPacketMsg>>
    {
        let msg = VideoPacketMsg {
            packet,
            generation: self.clock.current_generation(),
        };
        self.pkt_tx.send(msg)
    }

    pub fn try_send_packet(&self, packet: ffmpeg::Packet) 
        -> Result<(), flume::TrySendError<VideoPacketMsg>>
    {
        let msg = VideoPacketMsg {
            packet,
            generation: self.clock.current_generation(),
        };
        self.pkt_tx.try_send(msg)
    }
}

impl Drop for VideoDecoderHandler {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(VideoDecoderCommand::Stop);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

struct DecoderState {
    decoder: ffmpeg::decoder::Video,
    scaler: SwsContext,
    time_base: ffmpeg::Rational,
    target_width: u32,
    target_height: u32,
}

pub struct VideoDecoder {
    cmd_rx: Receiver<VideoDecoderCommand>,
    pkt_rx: Receiver<VideoPacketMsg>,
    frame_tx: Sender<DecodedVideoFrame>,
    clock: MediaClock,
    state: Option<DecoderState>,
}

impl VideoDecoder {
    pub fn spawn(
        clock: MediaClock,
        packet_buffer: usize,
        frame_buffer: usize,
    ) -> (VideoDecoderHandler, Receiver<DecodedVideoFrame>) {
        let (cmd_tx, cmd_rx) = flume::unbounded();
        let (pkt_tx, pkt_rx) = flume::bounded(packet_buffer);
        let (frame_tx, frame_rx) = flume::bounded(frame_buffer);

        let worker_clock = clock.clone();
        let join_handle = thread::spawn(move || {
            let mut worker = Self {
                cmd_rx,
                pkt_rx,
                frame_tx,
                clock: worker_clock,
                state: None,
            };
            worker.run();
        });

        let handler = VideoDecoderHandler {
            cmd_tx,
            pkt_tx,
            clock,
            join_handle: Some(join_handle),
        };

        (handler, frame_rx)
    }

    fn init_state(
        params: ffmpeg::codec::Parameters,
        time_base: ffmpeg::Rational,
        width: u32,
        height: u32,
    ) -> Result<DecoderState, ffmpeg::Error> {
        let mut ctx = ffmpeg::codec::context::Context::from_parameters(params)?;
        ctx.set_threading(ffmpeg::threading::Config {
            kind: ffmpeg::threading::Type::Frame,
            count: 0,
        });

        let decoder = ctx.decoder().video()?;
        let target_width = if width == 0 { decoder.width() } else { width };
        let target_height = if height == 0 { decoder.height() } else { height };

        let scaler = SwsContext::get(
            decoder.format(),
            decoder.width(),
            decoder.height(),
            Pixel::RGBA,
            target_width,
            target_height,
            Flags::BILINEAR,
        )?;

        Ok(DecoderState {
            decoder,
            scaler,
            time_base,
            target_width,
            target_height,
        })
    }

    #[inline]
    fn pts_to_us(pts: i64, tb: ffmpeg::Rational) -> i64 {
        (pts as i128 * tb.numerator() as i128 * 1_000_000 /
            tb.denominator() as i128) as i64
    }

    fn run(&mut self) {
        let mut raw_frame = frame::Video::empty();

        enum Event {
            Cmd(Result<VideoDecoderCommand, flume::RecvError>),
            Pkt(Result<VideoPacketMsg, flume::RecvError>),
        }

        loop {
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if !self.handle_command(cmd) {return;}
            }

            let event = Selector::new()
                .recv(&self.cmd_rx, Event::Cmd)
                .recv(&self.pkt_rx, Event::Pkt)
                .wait();

            match event {
                Event::Cmd(Ok(cmd)) => {
                    if !self.handle_command(cmd) {return;}
                }
                Event::Cmd(Err(_)) => return,
                Event::Pkt(Ok(msg)) => {
                    if msg.generation != self.clock.current_generation() {
                        continue;
                    }
                    if !self.process_packet(msg.packet, &mut raw_frame) {
                        return;
                    }
                }
                Event::Pkt(Err(_)) => return,
            }
        }
    }

    fn handle_command(&mut self, cmd: VideoDecoderCommand) -> bool {
        match cmd {
            VideoDecoderCommand::Open { params, time_base, width, height } => {
                match Self::init_state(params, time_base, width, height) {
                    Ok(st) => self.state = Some(st),
                    Err(e) => eprintln!("VideoDecoder Open error: {e}"),
                }
            }
            VideoDecoderCommand::ChangeSize(w, h) => {
                if let Some(st) = &mut self.state {
                    if w > 0 && h > 0 && (st.target_width != w || st.target_height != h) {
                        st.target_width = w;
                        st.target_height = h;
                        st.scaler.cached(
                            st.decoder.format(),
                            st.decoder.width(),
                            st.decoder.height(),
                            Pixel::RGBA, w, h, Flags::BILINEAR
                        );
                    }
                }
            }
            VideoDecoderCommand::Flush => {
                if let Some(st) = &mut self.state {
                    st.decoder.flush();
                }
            }
            VideoDecoderCommand::Stop => return false,
        }
        true
    }

    fn process_packet(&mut self, packet: ffmpeg::Packet, raw_frame: &mut frame::Video) -> bool {
        let Some(st) = &mut self.state else { return true };

        if st.decoder.send_packet(&packet).is_ok() {
            while st.decoder.receive_frame(raw_frame).is_ok() {
                let raw_pts = raw_frame.pts().or_else(|| raw_frame.timestamp()).unwrap_or(0);
                let video_pts_us = Self::pts_to_us(raw_pts, st.time_base);
                if video_pts_us < self.clock.seek_target_us() {
                    continue;
                }

                self.clock.anchor_video_pts_if_no_audio(video_pts_us);

                if !self.clock.is_paused() {
                    let current_time_us = self.clock.time_us();
                    if current_time_us >= 0 {
                        let diff_us = video_pts_us - current_time_us;
                        if diff_us < -40_000 {
                            continue;
                        }
                        if diff_us > 2_000 && diff_us < 5_000_000 {
                            let target_sleep = Duration::from_micros(diff_us as u64);
                            let start_sleep = std::time::Instant::now();
                            while start_sleep.elapsed() < target_sleep {
                                if self.clock.is_paused() || !self.cmd_rx.is_empty() {
                                    break;
                                }
                                let remaining = target_sleep.saturating_sub(start_sleep.elapsed());
                                thread::sleep(remaining.min(Duration::from_millis(5)));
                            }
                        }
                    }
                }

                let mut rgba_frame = frame::Video::empty();
                if st.scaler.run(raw_frame, &mut rgba_frame).is_ok() {
                    let out = DecodedVideoFrame {
                        frame: rgba_frame,
                        pts_us: video_pts_us,
                    };
                    if self.frame_tx.send(out).is_err() {
                        return false;
                    }
                }

                while self.clock.is_paused() {
                    thread::sleep(Duration::from_millis(10));
                    if !self.cmd_rx.is_empty() {
                        return true;
                    }
                }
            }
        }
        true
    }
}
