use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use laser_dac::receiver::{ChunkType, ReceivedChunk, ServerBehavior, IDNFLG_STATUS_REALTIME};

use crate::bridge::{Buffer, Point};

pub struct Input {
    buffer: Arc<Mutex<Buffer>>,

    accumulator: Vec<Point>,
    in_frame: bool,

    start_time: Instant,
    last_summary: Instant,
    seen_messages: BTreeSet<String>,

    chunks: u64,

    lit: u64,
    sum_r: f64,
    sum_g: f64,
    sum_b: f64,

    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,

    pub orphan_fragments: u64,
    pub incomplete_frames: u64,
}

impl Input {
    pub fn new(buffer: Arc<Mutex<Buffer>>) -> Self {
        Input {
            buffer,
            accumulator: Vec::new(),
            in_frame: false,
            start_time: Instant::now(),
            last_summary: Instant::now(),
            seen_messages: BTreeSet::new(),
            chunks: 0,
            lit: 0,
            sum_r: 0.0,
            sum_g: 0.0,
            sum_b: 0.0,
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
            orphan_fragments: 0,
            incomplete_frames: 0,
        }
    }

    fn record_color(&mut self, points: &[Point]) {
        for p in points {
            if p.r > 0.0 || p.g > 0.0 || p.b > 0.0 {
                self.lit += 1;
                self.sum_r += p.r as f64;
                self.sum_g += p.g as f64;
                self.sum_b += p.b as f64;
                self.min_x = self.min_x.min(p.x);
                self.max_x = self.max_x.max(p.x);
                self.min_y = self.min_y.min(p.y);
                self.max_y = self.max_y.max(p.y);
            }
        }
    }

    fn seconds(&self) -> f64 {
        self.start_time.elapsed().as_secs_f64()
    }

    fn announce_once(&mut self, text: String) {
        if self.seen_messages.insert(text.clone()) {
            println!("[{:6.1}s] [idn] {text}", self.seconds());
        }
    }

    fn push_frame(&mut self, points: Vec<Point>) {
        self.buffer
            .lock()
            .expect("buffer poisoned")
            .push_frame(points);
    }
}

fn points_of(chunk: &ReceivedChunk<'_>) -> Vec<Point> {
    chunk
        .points
        .iter()
        .map(|p| Point {
            x: p.x,
            y: p.y,
            r: p.r,
            g: p.g,
            b: p.b,
        })
        .collect()
}

impl ServerBehavior for Input {
    fn on_chunk_received(&mut self, chunk: ReceivedChunk<'_>) {
        self.chunks += 1;

        let text = format!(
            "channel {} — {:?} / {:?}",
            chunk.channel_id, chunk.chunk_type, chunk.format
        );
        self.announce_once(text);

        let points = points_of(&chunk);
        self.record_color(&points);

        match chunk.chunk_type {
            ChunkType::Wave => {
                self.buffer
                    .lock()
                    .expect("buffer poisoned")
                    .push_stream(&points);
            }

            ChunkType::Frame => {
                self.push_frame(points);
            }

            ChunkType::FrameFirst => {
                if self.in_frame && !self.accumulator.is_empty() {
                    self.incomplete_frames += 1;
                }
                self.accumulator = points;
                self.in_frame = true;
            }

            ChunkType::FrameSequel => {
                if !self.in_frame {
                    self.orphan_fragments += 1;
                    return;
                }
                self.accumulator.extend_from_slice(&points);
                if chunk.is_last_fragment {
                    let frame = std::mem::take(&mut self.accumulator);
                    self.in_frame = false;
                    self.push_frame(frame);
                }
            }

            ChunkType::Void => {}

            ChunkType::Other(_) => {}
        }

        if self.last_summary.elapsed().as_secs() >= 2 {
            self.last_summary = Instant::now();

            let color = if self.lit == 0 {
                "all black".to_string()
            } else {
                let n = self.lit as f64;
                format!(
                    "avg rgb ({:.2}, {:.2}, {:.2}) over {} lit points  ·  \
                     X {:+.2}..{:+.2}  Y {:+.2}..{:+.2} (the frame is ±1.00)",
                    self.sum_r / n,
                    self.sum_g / n,
                    self.sum_b / n,
                    self.lit,
                    self.min_x,
                    self.max_x,
                    self.min_y,
                    self.max_y
                )
            };
            self.lit = 0;
            self.sum_r = 0.0;
            self.sum_g = 0.0;
            self.sum_b = 0.0;
            self.min_x = f32::INFINITY;
            self.max_x = f32::NEG_INFINITY;
            self.min_y = f32::INFINITY;
            self.max_y = f32::NEG_INFINITY;

            let b = self.buffer.lock().expect("buffer poisoned");
            println!(
                "[{:6.1}s] [idn] {:?}  chunks {}  frames {}  overwritten {}  points {}  \
                 orphans {}  incomplete {}  decimated {}",
                self.seconds(),
                b.mode(),
                self.chunks,
                b.frames_received,
                b.frames_overwritten,
                b.points_received,
                self.orphan_fragments,
                self.incomplete_frames,
                b.frames_decimated,
            );
            println!(
                "[{:6.1}s] [idn] {color}  ·  measured rate {:.0} points/s  ·  \
                 queued {}  ·  exact loops {}  ·  unlocks {}  ·  \
                 loop {} strokes",
                self.seconds(),
                b.measured_pps(),
                b.backlog(),
                b.exact_loop_frames,
                b.unlocks,
                b.loop_runs
            );
        }
    }

    fn on_client_connected(&mut self, addr: SocketAddr) {
        println!("[{:6.1}s] [idn] client connected from {addr}", self.seconds());
    }

    fn on_client_disconnected(&mut self) {
        println!(
            "[{:6.1}s] [idn] client disconnected — one second without news, which is the \
             standard's link timeout",
            self.seconds()
        );
        self.accumulator.clear();
        self.in_frame = false;
        self.buffer.lock().expect("buffer poisoned").blackout();
    }

    fn should_respond(&self, _command: u8) -> bool {
        true
    }

    fn get_status_byte(&self) -> u8 {
        IDNFLG_STATUS_REALTIME
    }

    fn get_ack_result_code(&self) -> u8 {
        0x00
    }
}

pub fn unit_id(hostname: &str) -> ([u8; 16], String) {
    let mut id = [0u8; 16];

    if let Ok(Some(mac)) = mac_address::get_mac_address() {
        let bytes = mac.bytes();
        id[0] = 7;
        id[1] = 0x01;
        id[2..8].copy_from_slice(&bytes);
        return (id, format!("01-{}", to_hex(&bytes)));
    }

    let bytes = hostname.as_bytes();
    let n = bytes.len().min(14);
    id[0] = (n + 1) as u8;
    id[1] = 0x7F;
    id[2..2 + n].copy_from_slice(&bytes[..n]);
    println!("warning: could not read any MAC address; falling back to a vendor identifier");
    (id, format!("7F-{}", to_hex(&bytes[..n])))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
