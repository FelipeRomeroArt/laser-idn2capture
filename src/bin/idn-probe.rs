use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use laser_dac::receiver::{
    ChunkType, IdnServer, ReceivedChunk, SampleFormat, ServerBehavior, ServerConfig, Service,
    IDNFLG_STATUS_REALTIME,
};

const SUMMARY_INTERVAL: Duration = Duration::from_secs(2);

static WARNINGS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format(|buf, record| {
            let text = record.args().to_string();
            let mut warnings = WARNINGS.lock().expect("the warning registry is poisoned");
            let times = warnings.entry(text.clone()).or_insert(0);
            *times += 1;
            if *times == 1 {
                writeln!(buf, "[{} laser_dac] {text}", record.level())
            } else {
                Ok(())
            }
        })
        .init();

    let args = match Args::parse() {
        Ok(args) => args,
        Err(msg) => {
            eprintln!("error: {msg}\n");
            Args::help();
            std::process::exit(2);
        }
    };

    let bind = format!("0.0.0.0:{}", args.port);
    let (unit, unit_text) = unit_id(&args.hostname);
    let config = ServerConfig::new(&args.hostname)
        .with_unit_id(unit)
        .with_services(vec![
            Service::laser_projector(1, &args.service_name).with_dsid()
        ])
        .with_bind_address(bind.parse().expect("invalid bind address"));

    let server = match IdnServer::new(config, Probe::new(args.details)) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("could not open port {}: {e}", args.port);
            if e.kind() == std::io::ErrorKind::AddrInUse {
                eprintln!(
                    "  port 7255 is already taken. Is CloudLase's Virtual IDN running,\n  \
                     or an `idn-simulator`? Only one at a time."
                );
            }
            std::process::exit(1);
        }
    };

    println!("idn-probe — listening for IDN on {}", server.addr());
    println!("  host     : {}", args.hostname);
    println!("  service  : {} (id 1, laser projector)", args.service_name);
    println!("  unit     : {unit_text}");
    println!();
    println!("In Modulaser: Settings → IDN on, Add Laser → DAC → this host, then Arm.");
    println!("Waiting…\n");

    server.run();
}

fn unit_id(hostname: &str) -> ([u8; 16], String) {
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

struct Probe {
    start_time: Instant,
    last_summary: Instant,

    rt_packets: u64,
    chunks: u64,
    points: u64,

    total_rt_packets: u64,
    total_chunks: u64,

    seen: BTreeMap<(String, String, String), u64>,
    seen_commands: [bool; 256],

    reported_warnings: BTreeMap<String, u64>,

    x_min: f32,
    x_max: f32,
    y_min: f32,
    y_max: f32,
    lit_points: u64,

    details_left: u32,

    last_sequence: Option<u16>,
    sequence_errors: u64,
}

impl Probe {
    fn new(details: u32) -> Self {
        let now = Instant::now();
        Self {
            start_time: now,
            last_summary: now,
            rt_packets: 0,
            chunks: 0,
            points: 0,
            total_rt_packets: 0,
            total_chunks: 0,
            seen: BTreeMap::new(),
            seen_commands: [false; 256],
            reported_warnings: BTreeMap::new(),
            x_min: f32::INFINITY,
            x_max: f32::NEG_INFINITY,
            y_min: f32::INFINITY,
            y_max: f32::NEG_INFINITY,
            lit_points: 0,
            details_left: details,
            last_sequence: None,
            sequence_errors: 0,
        }
    }

    fn seconds(&self) -> f64 {
        self.start_time.elapsed().as_secs_f64()
    }

    fn summary(&mut self) {
        let elapsed = self.last_summary.elapsed();
        if elapsed < SUMMARY_INTERVAL {
            return;
        }
        self.last_summary = Instant::now();

        let s = elapsed.as_secs_f64();
        let kinds: Vec<String> = self
            .seen
            .iter()
            .map(|((sender, kind, format), n)| format!("{sender} {kind}/{format}×{n}"))
            .collect();

        let dropped = self.rt_packets.saturating_sub(self.chunks);

        println!(
            "[{:6.1}s] chunks {} ({:.0}/s)  points {} ({:.0}/s)  RT packets {}  dropped {}  sequence errors {}",
            self.seconds(),
            self.chunks,
            self.chunks as f64 / s,
            self.points,
            self.points as f64 / s,
            self.rt_packets,
            dropped,
            self.sequence_errors,
        );
        if !kinds.is_empty() {
            println!("          {}", kinds.join("   "));
        }

        if self.points > 0 && self.x_min.is_finite() {
            let width = self.x_max - self.x_min;
            let height = self.y_max - self.y_min;
            let percent = 100.0 * self.lit_points as f64 / self.points as f64;

            let note = if self.lit_points == 0 {
                "  ← ALL BLACK: points arrive and none of them paints"
            } else if width < 0.001 && height < 0.001 {
                "  ← STILL: every point in the same place"
            } else {
                ""
            };

            println!(
                "          x∈[{:+.3}, {:+.3}]  y∈[{:+.3}, {:+.3}]  lit {:.0}%{}",
                self.x_min, self.x_max, self.y_min, self.y_max, percent, note
            );
        }

        if dropped > 0 && dropped * 20 > self.rt_packets {
            println!(
                "\n!! WARNING: this interval saw {} channel messages come in and the parser\n\
                 !! only delivered {} chunks. {} were dropped. Three known causes:\n\
                 !!   · the SampleFormat is not one of the five laser-dac recognizes: Xy,\n\
                 !!     Xyrgb, Xyrgbi, XyrgbHighRes and Extended.\n\
                 !!   · the chunk header's \"service data match\" does not match the one the\n\
                 !!     channel configuration declared. This is the bad one: on mismatch,\n\
                 !!     laser-dac ERASES the channel configuration, and since that\n\
                 !!     configuration only travels in the first message, everything that\n\
                 !!     follows is dropped until the sender ships another one.\n\
                 !!   · they are discrete frames spread across several datagrams. laser-dac\n\
                 !!     delivers the first fragment and drops the rest, because it does not\n\
                 !!     reassemble: it reads a chunk header in every message and in a sequel\n\
                 !!     fragment those four bytes are already sample data.\n\
                 !! The laser_dac lines above say which of the three it is.\n\
                 !! And a harmless fourth: Void chunks are point-less keepalives, they yield\n\
                 !! no chunk and therefore also count as dropped here. If this warning shows\n\
                 !! with the sender idle, it is that and not a bug.\n\
                 !! (since start: {} channel messages, {} chunks delivered)\n",
                self.rt_packets,
                self.chunks,
                dropped,
                self.total_rt_packets,
                self.total_chunks
            );
        }

        let warnings = WARNINGS.lock().expect("the warning registry is poisoned");
        for (text, times) in warnings.iter() {
            let previous = self.reported_warnings.get(text).copied().unwrap_or(0);
            if *times > previous {
                println!(
                    "          laser_dac ×{} (+{} this interval): {text}",
                    times,
                    times - previous
                );
            }
        }
        let snapshot = warnings.clone();
        drop(warnings);
        self.reported_warnings = snapshot;

        self.rt_packets = 0;
        self.chunks = 0;
        self.points = 0;
        self.x_min = f32::INFINITY;
        self.x_max = f32::NEG_INFINITY;
        self.y_min = f32::INFINITY;
        self.y_max = f32::NEG_INFINITY;
        self.lit_points = 0;
    }
}

impl ServerBehavior for Probe {
    fn on_packet_received(&mut self, raw: &[u8]) {
        if let Some(&command) = raw.first() {
            if !self.seen_commands[command as usize] {
                self.seen_commands[command as usize] = true;
                println!(
                    "[{:6.1}s] command 0x{command:02X} for the first time — {}",
                    self.seconds(),
                    command_name(command)
                );
            }
        }
        self.summary();
    }

    fn on_frame_received(&mut self, _raw: &[u8]) {
        self.rt_packets += 1;
        self.total_rt_packets += 1;
    }

    fn on_chunk_received(&mut self, chunk: ReceivedChunk<'_>) {
        self.chunks += 1;
        self.total_chunks += 1;
        self.points += chunk.points.len() as u64;

        const BLACK: f32 = 1.0 / 512.0;
        for p in chunk.points {
            if p.x < self.x_min {
                self.x_min = p.x;
            }
            if p.x > self.x_max {
                self.x_max = p.x;
            }
            if p.y < self.y_min {
                self.y_min = p.y;
            }
            if p.y > self.y_max {
                self.y_max = p.y;
            }
            if p.r > BLACK || p.g > BLACK || p.b > BLACK {
                self.lit_points += 1;
            }
        }

        let key = (
            chunk.source_addr.to_string(),
            format!("{:?}", chunk.chunk_type),
            format!("{:?}", chunk.format),
        );
        let first_time = !self.seen.contains_key(&key);
        *self.seen.entry(key).or_insert(0) += 1;

        if first_time {
            println!();
            println!("╭─ NEW ────────────────────────────────────────────────");
            println!("│ sender     : {}", chunk.source_addr);
            println!("│ chunk type : {:?}", chunk.chunk_type);
            println!("│              {}", describe_chunk_type(chunk.chunk_type));
            println!("│ format     : {:?}", chunk.format);
            println!("│              {}", describe_format(chunk.format));
            println!("╰──────────────────────────────────────────────────────");
            println!();
        }

        if let Some(previous) = self.last_sequence {
            if chunk.sequence != previous.wrapping_add(1) {
                self.sequence_errors += 1;
            }
        }
        self.last_sequence = Some(chunk.sequence);

        if self.details_left > 0 {
            self.details_left -= 1;
            println!(
                "chunk  channel {:2}  {:?}/{:?}  points {:5}  t={}us  dur={}us  \
                 config={}  last fragment={}  seq={}",
                chunk.channel_id,
                chunk.chunk_type,
                chunk.format,
                chunk.points.len(),
                chunk.timestamp_us_u32,
                chunk.duration_us,
                yes_no(chunk.has_config),
                yes_no(chunk.is_last_fragment),
                chunk.sequence,
            );

            if let Some(p) = chunk.points.first() {
                println!(
                    "   first point: x={:+.3} y={:+.3}  rgb=({:.2}, {:.2}, {:.2})",
                    p.x, p.y, p.r, p.g, p.b
                );
            }
        }
    }

    fn on_client_connected(&mut self, addr: SocketAddr) {
        println!("[{:6.1}s] client connected from {addr}", self.seconds());
    }

    fn on_client_disconnected(&mut self) {
        println!(
            "[{:6.1}s] client disconnected — one second without news, which is the \
             standard's link timeout",
            self.seconds()
        );
        self.last_sequence = None;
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

fn describe_chunk_type(kind: ChunkType) -> &'static str {
    match kind {
        ChunkType::Void => "keepalive, no points: keeps the channel alive",
        ChunkType::Wave => "CONTINUOUS mode: a stream of samples, no frame boundaries",
        ChunkType::Frame => "DISCRETE mode: a whole frame in a single message",
        ChunkType::FrameFirst => "DISCRETE mode: first fragment of a split frame",
        ChunkType::FrameSequel => "DISCRETE mode: next fragment of the same frame",
        ChunkType::Other(_) => "type laser-dac does not recognize",
    }
}

fn describe_format(format: SampleFormat) -> &'static str {
    match format {
        SampleFormat::Xy => "16-bit X and Y — 4 bytes per sample, no color",
        SampleFormat::Xyrgb => "16-bit X and Y, 8-bit RGB — 7 bytes",
        SampleFormat::Xyrgbi => "16-bit X and Y, 8-bit RGB and intensity — 8 bytes",
        SampleFormat::XyrgbHighRes => "X, Y and RGB, all 16-bit — 10 bytes",
        SampleFormat::Extended => "all 16-bit plus 4 user channels — 20 bytes",
    }
}

fn command_name(command: u8) -> &'static str {
    match command {
        0x00 => "void / reserved",
        0x08 => "ping, request",
        0x09 => "ping, reply",
        0x0C => "client group, request",
        0x0D => "client group, reply",
        0x10 => "network SCAN: someone is looking for us",
        0x11 => "network scan, reply",
        0x12 => "SERVICE MAP: they ask what we offer",
        0x13 => "service map, reply",
        0x20..=0x29 => "parameters (empty chapter in the 2022 draft)",
        0x40 => "STREAM: channel message",
        0x41 => "STREAM: channel message with acknowledgement request",
        0x44 => "stream: graceful close",
        0x45 => "stream: graceful close with acknowledgement",
        0x46 => "stream: abort",
        0x47 => "stream: acknowledgement",
        _ => "unknown",
    }
}

fn yes_no(v: bool) -> &'static str {
    if v {
        "yes"
    } else {
        "no"
    }
}

struct Args {
    hostname: String,
    service_name: String,
    port: u16,
    details: u32,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Args {
            hostname: "CaptureBridge".to_string(),
            service_name: "graphics".to_string(),
            port: 7255,
            details: 5,
        };

        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    Args::help();
                    std::process::exit(0);
                }
                "-n" | "--hostname" => args.hostname = next_value(&mut it, &arg)?,
                "-s" | "--service-name" => args.service_name = next_value(&mut it, &arg)?,
                "-p" | "--port" => {
                    args.port = next_value(&mut it, &arg)?
                        .parse()
                        .map_err(|_| format!("{arg} needs a port number"))?
                }
                "-d" | "--details" => {
                    args.details = next_value(&mut it, &arg)?
                        .parse()
                        .map_err(|_| format!("{arg} needs a number"))?
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(args)
    }

    fn help() {
        eprintln!(
            "idn-probe — listens for IDN and prints what arrives\n\n\
             OPTIONS\n  \
             -n, --hostname <name>      name used in scan replies [CaptureBridge]\n  \
             -s, --service-name <name>  service name in the map [graphics]\n  \
             -p, --port <port>          UDP port to listen on [7255]\n  \
             -d, --details <n>          how many chunks to print in detail [5]\n  \
             -h, --help                 this help"
        );
    }
}

fn next_value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("missing value for {flag}"))
}
