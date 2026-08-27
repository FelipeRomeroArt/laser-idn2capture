use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use citp::protocol::caex::LaserPoint;
use idn2caex::caex;
use idn2caex::conversion::pack;

const FIGURE: [(f32, f32, f32, f32, f32); 4] = [
    (-0.8, 0.8, 0.0, 0.0, 0.0),
    (0.8, 0.8, 1.0, 0.0, 0.0),
    (0.8, -0.6, 0.0, 0.0, 1.0),
    (-0.8, -0.6, 0.0, 0.0, 0.0),
];

fn main() {
    let args = match Args::parse() {
        Ok(args) => args,
        Err(msg) => {
            eprintln!("error: {msg}\n");
            Args::help();
            std::process::exit(2);
        }
    };

    let source_key: u32 = rand::random();

    println!("caex-probe — blind sender, no IDN");
    println!("  feed          : {}", args.feed);
    println!("  source key    : 0x{source_key:08X}");
    println!("  interface     : {}", args.iface);
    println!(
        "  Y direction   : {}",
        if args.flip_y {
            "flipped (--flip-y)"
        } else {
            "as is, +1 up like in IDN"
        }
    );
    if args.forced_fps > 0 {
        println!(
            "  rate          : {} fps FORCED, without waiting for Capture to ask",
            args.forced_fps
        );
    }
    println!();

    if let Err(e) = run(&args, source_key) {
        eprintln!("\nstopped: {e}");
        std::process::exit(1);
    }
}

fn run(args: &Args, source_key: u32) -> io::Result<()> {
    let listener = caex::listen_multicast(args.iface)?;

    let destination = match args.tcp_port {
        Some(port) => {
            let addr = SocketAddr::from((args.capture, port));
            println!("skipping discovery: --tcp {addr} was given");
            addr
        }
        None => caex::discover(&listener)?,
    };

    println!("\nconnecting over TCP to {destination}…");
    let mut stream = TcpStream::connect(destination)?;
    stream.set_nodelay(true)?;
    println!("connected from {}", stream.local_addr()?);

    let output = caex::output_socket(args.iface)?;
    let groups = caex::groups();

    let state = Arc::new(Mutex::new(caex::State::new(args.forced_fps)));

    {
        let listener = listener.try_clone()?;
        let state = Arc::clone(&state);
        std::thread::spawn(move || caex::watch_echo(listener, source_key, state));
    }

    let session = caex::Session {
        source_key,
        feed: args.feed.clone(),
        feed_index: args.feed_index,
        forced_fps: args.forced_fps,
    };

    println!("waiting for Capture to request the feed list…");

    {
        let state = Arc::clone(&state);
        let points = figure(args.interpolation, args.flip_y);
        let index = args.feed_index;
        std::thread::spawn(move || {
            caex::emit(output, groups, source_key, index, state, move |_fps| {
                Some(points.clone())
            })
        });
    }

    caex::listen(&mut stream, &state, &session)
}

fn figure(interpolation: u32, flip_y: bool) -> Vec<LaserPoint> {
    let mut points = Vec::new();
    for (i, &(x, y, r, g, b)) in FIGURE.iter().enumerate() {
        points.push(pack(x, y, r, g, b, flip_y));

        if interpolation > 0 && i + 1 < FIGURE.len() {
            let (x2, y2, r2, g2, b2) = FIGURE[i + 1];
            for k in 1..=interpolation {
                let t = k as f32 / (interpolation + 1) as f32;
                points.push(pack(
                    x + (x2 - x) * t,
                    y + (y2 - y) * t,
                    r2,
                    g2,
                    b2,
                    flip_y,
                ));
            }
        }
    }
    points
}

struct Args {
    feed: String,
    feed_index: u8,
    iface: Ipv4Addr,
    capture: Ipv4Addr,
    tcp_port: Option<u16>,
    flip_y: bool,
    interpolation: u32,
    forced_fps: u8,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Args {
            feed: "Test".to_string(),
            feed_index: 0,
            iface: Ipv4Addr::UNSPECIFIED,
            capture: Ipv4Addr::LOCALHOST,
            tcp_port: None,
            flip_y: false,
            interpolation: 0,
            forced_fps: 0,
        };

        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    Args::help();
                    std::process::exit(0);
                }
                "-f" | "--feed" => args.feed = next_value(&mut it, &arg)?,
                "--feed-index" => args.feed_index = number(&mut it, &arg)?,
                "-i" | "--iface" => args.iface = address(&mut it, &arg)?,
                "--capture" => args.capture = address(&mut it, &arg)?,
                "-t" | "--tcp" => args.tcp_port = Some(number(&mut it, &arg)?),
                "--flip-y" => args.flip_y = true,
                "--interpolate" => args.interpolation = number(&mut it, &arg)?,
                "--forced-fps" => args.forced_fps = number(&mut it, &arg)?,
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(args)
    }

    fn help() {
        eprintln!(
            "caex-probe — sends a four-point figure to Capture, no IDN\n\n\
             OPTIONS\n  \
             -f, --feed <name>        feed name in the Media tab [Test]\n      \
             --feed-index <n>         feed index [0]\n  \
             -i, --iface <ip>         interface for multicast [0.0.0.0, whichever the system picks]\n  \
             -t, --tcp <port>         skip discovery and connect to this port\n      \
             --capture <ip>           which IP to use with --tcp [127.0.0.1]\n      \
             --flip-y                 mirror the Y, in case Capture counts it the other way\n      \
             --interpolate <n>        intermediate points per segment, if you see dots [0]\n      \
             --forced-fps <n>         emit at this rate without waiting for LaserFeedControl [0]\n  \
             -h, --help               this help"
        );
    }
}

fn next_value(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("missing value for {flag}"))
}

fn number<T: FromStr>(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<T, String> {
    next_value(it, flag)?
        .parse()
        .map_err(|_| format!("{flag} needs a number"))
}

fn address(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<Ipv4Addr, String> {
    next_value(it, flag)?
        .parse()
        .map_err(|_| format!("{flag} needs an IPv4 address"))
}
