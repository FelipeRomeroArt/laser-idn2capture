use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use idn2caex::bridge::Buffer;
use idn2caex::caex;
use idn2caex::idn::{unit_id, Input};
use laser_dac::receiver::{IdnServer, ServerConfig, Service};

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

    let buffer = Arc::new(Mutex::new(Buffer::new(args.max_points, args.flip_y)));

    println!("idn2caex — the bridge");
    println!("  IDN host      : {}", args.hostname);
    println!("  IDN service   : {} (id 1, laser projector)", args.service_name);
    println!("  CAEX feed     : {}", args.feed);
    println!("  source key    : 0x{source_key:08X}");
    println!("  interface     : {}", args.iface);
    println!("  max points    : {} per frame", args.max_points);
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

    start_idn(&args, Arc::clone(&buffer));

    if let Err(e) = run(&args, source_key, buffer) {
        eprintln!("\nstopped: {e}");
        std::process::exit(1);
    }
}

fn start_idn(args: &Args, buffer: Arc<Mutex<Buffer>>) {
    let (unit, unit_text) = unit_id(&args.hostname);
    let bind = format!("0.0.0.0:{}", args.idn_port);

    let config = ServerConfig::new(&args.hostname)
        .with_unit_id(unit)
        .with_services(vec![
            Service::laser_projector(1, &args.service_name).with_dsid()
        ])
        .with_bind_address(bind.parse().expect("invalid bind address"));

    let server = match IdnServer::new(config, Input::new(buffer)) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("could not open port {}: {e}", args.idn_port);
            if e.kind() == io::ErrorKind::AddrInUse {
                eprintln!(
                    "  port 7255 is already taken. Is CloudLase's Virtual IDN running,\n  \
                     or an `idn-simulator`? Only one at a time."
                );
            }
            std::process::exit(1);
        }
    };

    println!("[idn] listening on {}", server.addr());
    println!("[idn] unit {unit_text}");
    println!("[idn] In Modulaser: Settings → IDN on, Add Laser → DAC → this host, then Arm.\n");

    std::thread::spawn(move || server.run());
}

fn run(args: &Args, source_key: u32, buffer: Arc<Mutex<Buffer>>) -> io::Result<()> {
    let listener = caex::listen_multicast(args.iface)?;
    let output = caex::output_socket(args.iface)?;
    let groups = caex::groups();

    let state = Arc::new(Mutex::new(caex::State::new(args.forced_fps)));

    {
        let echo = caex::listen_multicast(args.iface)?;
        let state = Arc::clone(&state);
        std::thread::spawn(move || caex::watch_echo(echo, source_key, state));
    }

    let session = caex::Session {
        source_key,
        feed: args.feed.clone(),
        feed_index: args.feed_index,
        forced_fps: args.forced_fps,
    };

    {
        let state = Arc::clone(&state);
        let index = args.feed_index;
        std::thread::spawn(move || {
            caex::emit(output, groups, source_key, index, state, move |fps| {
                let mut b = buffer.lock().expect("buffer poisoned");
                let target = b.target(fps);
                b.take(target)
            })
        });
    }

    let mut first_session = true;
    loop {
        let destination = match args.tcp_port {
            Some(port) if first_session => {
                let addr = SocketAddr::from((args.capture, port));
                println!("skipping discovery: --tcp {addr} was given");
                addr
            }
            _ => {
                caex::drain(&listener);
                caex::discover(&listener)?
            }
        };
        first_session = false;

        println!("\n[caex] connecting over TCP to {destination}…");
        let mut stream = match TcpStream::connect(destination) {
            Ok(stream) => stream,
            Err(e) => {
                println!("[caex] could not connect: {e}. Back to SEARCHING.");
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        match stream.local_addr() {
            Ok(local) => println!("[caex] connected from {local}"),
            Err(_) => println!("[caex] connected"),
        }

        match caex::listen(&mut stream, &state, &session) {
            Ok(()) => {}
            Err(e) => println!("[caex] the session dropped: {e}"),
        }

        if args.forced_fps == 0 {
            state.lock().expect("state poisoned").fps = 0;
        }
        println!("[caex] session over; back to SEARCHING…\n");
    }
}

struct Args {
    hostname: String,
    service_name: String,
    idn_port: u16,
    feed: String,
    feed_index: u8,
    iface: Ipv4Addr,
    capture: Ipv4Addr,
    tcp_port: Option<u16>,
    flip_y: bool,
    forced_fps: u8,
    max_points: usize,
}

impl Args {
    fn parse() -> Result<Self, String> {
        let mut args = Args {
            hostname: "CaptureBridge".to_string(),
            service_name: "graphics".to_string(),
            idn_port: 7255,
            feed: "Laser".to_string(),
            feed_index: 0,
            iface: Ipv4Addr::UNSPECIFIED,
            capture: Ipv4Addr::LOCALHOST,
            tcp_port: None,
            flip_y: false,
            forced_fps: 0,
            max_points: 2000,
        };

        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    Args::help();
                    std::process::exit(0);
                }
                "--hostname" => args.hostname = next_value(&mut it, &arg)?,
                "--service-name" => args.service_name = next_value(&mut it, &arg)?,
                "--idn-port" => args.idn_port = number(&mut it, &arg)?,
                "-f" | "--feed" => args.feed = next_value(&mut it, &arg)?,
                "--feed-index" => args.feed_index = number(&mut it, &arg)?,
                "-i" | "--iface" => args.iface = address(&mut it, &arg)?,
                "--capture" => args.capture = address(&mut it, &arg)?,
                "-t" | "--tcp" => args.tcp_port = Some(number(&mut it, &arg)?),
                "--flip-y" => args.flip_y = true,
                "--forced-fps" => args.forced_fps = number(&mut it, &arg)?,
                "--max-points" => args.max_points = number(&mut it, &arg)?,
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(args)
    }

    fn help() {
        eprintln!(
            "idn2caex — the bridge: IDN in, CITP/CAEX out\n\n\
             OPTIONS\n      \
             --hostname <n>           name of the virtual DAC in Modulaser [CaptureBridge]\n      \
             --service-name <n>       name of the laser service [graphics]\n      \
             --idn-port <p>           UDP port to listen for IDN on [7255]\n  \
             -f, --feed <name>        feed name in Capture's Media tab [Laser]\n      \
             --feed-index <n>         feed index [0]\n  \
             -i, --iface <ip>         interface for multicast [0.0.0.0, whichever the system picks]\n  \
             -t, --tcp <port>         skip discovery and connect to this port\n      \
             --capture <ip>           which IP to use with --tcp [127.0.0.1]\n      \
             --flip-y                 mirror the Y, in case Capture counts it the other way\n      \
             --forced-fps <n>         emit at this rate without waiting for LaserFeedControl [0]\n      \
             --max-points <n>         cap of points per frame; above it, frames are decimated [2000]\n  \
             -h, --help               this help\n\n\
             NOTICE\n  \
             With --iface 0.0.0.0 datagrams leave through whatever the routing table says, and\n  \
             on a Mac with Wi-Fi and virtual adapters that is usually the wrong interface,\n  \
             without a single error. Set the right IP."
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
