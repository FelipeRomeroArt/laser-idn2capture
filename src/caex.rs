use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use citp::protocol::caex::LaserPoint;
use citp::protocol::{caex as wire, pinf, Header, Kind, ReadFromBytes, Ucs2, WriteToBytes};
use socket2::{Domain, Protocol, Socket, Type};

pub const CITP_PORT: u16 = 4809;

pub fn listen_multicast(interface: Ipv4Addr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    s.set_reuse_port(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, CITP_PORT)).into())?;

    for group in [pinf::MULTICAST_ADDR, pinf::OLD_MULTICAST_ADDR] {
        let g = Ipv4Addr::from(group);
        match s.join_multicast_v4(&g, &interface) {
            Ok(()) => println!("joined multicast group {g}"),
            Err(e) => println!("warning: could not join {g}: {e}"),
        }
    }

    let socket: UdpSocket = s.into();
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    Ok(socket)
}

pub fn output_socket(interface: Ipv4Addr) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_multicast_if_v4(&interface)?;
    s.set_multicast_loop_v4(true)?;

    if let Err(e) = s.set_send_buffer_size(1 << 20) {
        println!("warning: could not grow the send buffer: {e}");
        println!("  frames over ~1,800 points will fail with \"Message too long\".");
    }

    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())?;
    Ok(s.into())
}

pub fn drain(socket: &UdpSocket) {
    let mut buf = [0u8; 2048];
    if socket.set_nonblocking(true).is_err() {
        return;
    }
    while socket.recv_from(&mut buf).is_ok() {}
    let _ = socket.set_nonblocking(false);
}

pub fn groups() -> Vec<SocketAddr> {
    [pinf::MULTICAST_ADDR, pinf::OLD_MULTICAST_ADDR]
        .iter()
        .map(|g| SocketAddr::from((Ipv4Addr::from(*g), CITP_PORT)))
        .collect()
}

pub fn discover(socket: &UdpSocket) -> io::Result<SocketAddr> {
    println!("\nwaiting for Capture's PLoc on port {CITP_PORT}…");
    println!("In Capture: the window must be open with a project loaded.\n");

    let start = Instant::now();
    let mut buf = [0u8; 2048];
    let mut hinted = false;

    loop {
        match socket.recv_from(&mut buf) {
            Ok((n, origin)) => {
                let Some(header) = BaseHeader::read(&buf[..n]) else {
                    continue;
                };
                if &header.content_type != pinf::Header::CONTENT_TYPE {
                    continue;
                }
                let end = n.min(header.size).max(20);
                let body = &buf[20..end];
                if body.len() < 4 || &body[0..4] != pinf::PLoc::CONTENT_TYPE.as_slice() {
                    continue;
                }
                let Ok(ploc) = pinf::PLoc::read_from_bytes(&body[4..]) else {
                    continue;
                };

                let kind = ploc.kind.to_string_lossy().into_owned();
                let name = ploc.name.to_string_lossy().into_owned();
                let state = ploc.state.to_string_lossy().into_owned();
                println!(
                    "PLoc from {} — kind \"{kind}\", name \"{name}\", state \"{state}\", TCP port {}",
                    origin.ip(),
                    ploc.listening_tcp_port
                );

                if ploc.listening_tcp_port != 0 {
                    let SocketAddr::V4(v4) = origin else { continue };
                    return Ok(SocketAddr::from((*v4.ip(), ploc.listening_tcp_port)));
                }
                println!("  …but it advertises port 0, so it is not listening. Still waiting.");
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                if start.elapsed() > Duration::from_secs(10) && !hinted {
                    hinted = true;
                    println!(
                        "ten seconds without hearing anything. If Capture is open, the multicast\n\
                         may be leaving through another interface: try --iface with the right IP,\n\
                         or skip discovery with --tcp <port>."
                    );
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn watch_echo(socket: UdpSocket, source_key: u32, state: Arc<Mutex<State>>) {
    let mut buf = [0u8; 65536];
    let mut echoes = 0u64;
    let mut foreign = 0u64;
    let mut last = Instant::now();
    let mut first = true;
    let mut echoes_printed = u64::MAX;

    loop {
        if let Ok((n, _)) = socket.recv_from(&mut buf) {
            if let Some(header) = BaseHeader::read(&buf[..n]) {
                if header.content_type == *wire::Header::CONTENT_TYPE && n >= 28 {
                    let kind = u32::from_le_bytes(buf[20..24].try_into().unwrap());
                    if kind == wire::LaserFeedFrame::CONTENT_TYPE {
                        let key = u32::from_le_bytes(buf[24..28].try_into().unwrap());
                        if key == source_key {
                            echoes += 1;
                            if first {
                                first = false;
                                println!(
                                    "[echo] our first frame came back from the multicast group: \
                                     {n} bytes. Datagrams are going out."
                                );
                            }
                        } else {
                            foreign += 1;
                        }
                    }
                }
            }
        }

        if last.elapsed() >= Duration::from_secs(4) {
            last = Instant::now();
            let sent = state.lock().expect("state poisoned").sequence;
            if echoes == 0 {
                if sent > 0 {
                    println!(
                        "[echo] WARNING: not one of our frames has come back. Either they are not\n\
                         [echo] leaving the machine, or they leave through an interface that is not\n\
                         [echo] the group's. Try --iface with the right interface IP."
                    );
                }
            } else if echoes != echoes_printed {
                println!("[echo] {echoes} of our frames back, {foreign} from other senders");
                echoes_printed = echoes;
            }
        }
    }
}

pub struct State {
    pub fps: u8,
    pub sequence: u32,
    pub frames: u64,
    pub points_per_frame: usize,
    pub empty_ticks: u64,
}

impl State {
    pub fn new(initial_fps: u8) -> Self {
        State {
            fps: initial_fps,
            sequence: 0,
            frames: 0,
            points_per_frame: 0,
            empty_ticks: 0,
        }
    }
}

pub fn emit<F>(
    output: UdpSocket,
    groups: Vec<SocketAddr>,
    source_key: u32,
    feed_index: u8,
    state: Arc<Mutex<State>>,
    mut source: F,
) where
    F: FnMut(u8) -> Option<Vec<LaserPoint>>,
{
    let mut first = true;
    let mut last_summary = Instant::now();
    let mut previous_fps = u8::MAX;
    let mut send_failures: u64 = 0;
    let mut failure_reported = false;
    let mut next = Instant::now();

    loop {
        let fps = state.lock().expect("state poisoned").fps;

        if fps != previous_fps {
            previous_fps = fps;
            if fps == 0 {
                println!("[emit] stopped: the requested rate is 0");
            } else {
                println!("[emit] at {fps} fps");
            }
        }

        if fps == 0 {
            std::thread::sleep(Duration::from_millis(50));
            next = Instant::now();
            continue;
        }

        let period = Duration::from_secs_f64(1.0 / fps as f64);

        let Some(points) = source(fps) else {
            state.lock().expect("state poisoned").empty_ticks += 1;
            wait_until(&mut next, period);
            continue;
        };

        let sequence = {
            let mut s = state.lock().expect("state poisoned");
            let seq = s.sequence;
            s.sequence = s.sequence.wrapping_add(1);
            s.frames += 1;
            s.points_per_frame = points.len();
            seq
        };

        match frame_message(source_key, feed_index, sequence, &points) {
            Ok(packet) => {
                if first {
                    first = false;
                    dump(&packet);
                }
                for group in &groups {
                    if let Err(e) = output.send_to(&packet, group) {
                        send_failures += 1;
                        if !failure_reported {
                            failure_reported = true;
                            println!(
                                "[emit] failed to send to {group}: {e}\n\
                                 [emit]   the datagram is {} bytes, {} points.\n\
                                 [emit]   If it says \"Message too long\", lower --max-points.",
                                packet.len(),
                                points.len()
                            );
                        }
                    }
                }
            }
            Err(e) => println!("[emit] failed to build the frame: {e}"),
        }

        if last_summary.elapsed() >= Duration::from_secs(2) {
            last_summary = Instant::now();
            let s = state.lock().expect("state poisoned");
            println!(
                "[emit] {} frames sent, sequence at {}, {} points per frame, \
                 {} empty ticks, {} send failures",
                s.frames, s.sequence, s.points_per_frame, s.empty_ticks, send_failures
            );
        }

        wait_until(&mut next, period);
    }
}

fn wait_until(next: &mut Instant, period: Duration) {
    *next += period;
    let now = Instant::now();
    if *next > now {
        std::thread::sleep(*next - now);
    } else {
        *next = now;
    }
}

pub struct Session {
    pub source_key: u32,
    pub feed: String,
    pub feed_index: u8,
    pub forced_fps: u8,
}

pub fn listen(
    stream: &mut TcpStream,
    state: &Arc<Mutex<State>>,
    session: &Session,
) -> io::Result<()> {
    println!("\nlistening on the CAEX session…\n");

    loop {
        let message = match read_message(stream) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                println!("Capture closed the connection.");
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let Some(header) = BaseHeader::read(&message) else {
            println!(
                "message with unreadable header, {} bytes; ignored",
                message.len()
            );
            continue;
        };

        if &header.content_type != wire::Header::CONTENT_TYPE {
            println!(
                "layer {:?}, {} bytes: not CAEX, skipped whole",
                String::from_utf8_lossy(&header.content_type),
                header.size
            );
            continue;
        }

        if message.len() < 24 {
            println!("CAEX message without a content code; ignored");
            continue;
        }
        let kind = u32::from_le_bytes(message[20..24].try_into().unwrap());
        let body = &message[24..];

        match kind {
            wire::GetLaserFeedList::CONTENT_TYPE => {
                println!("← GetLaserFeedList: Capture understands laser feeds.");
                let list = feed_list_message(session.source_key, &session.feed)?;
                write(stream, &list)?;
                println!("→ LaserFeedList with the feed \"{}\"", session.feed);
            }

            wire::LaserFeedControl::CONTENT_TYPE => {
                match wire::LaserFeedControl::read_from_bytes(body) {
                    Ok(control) => {
                        println!(
                            "← LaserFeedControl: feed {}, rate {} fps",
                            control.feed_index, control.frame_rate
                        );
                        if control.feed_index != session.feed_index {
                            println!(
                                "  …it is for feed {}, and ours is {}. Noted, nothing else.",
                                control.feed_index, session.feed_index
                            );
                            continue;
                        }
                        if session.forced_fps > 0 {
                            println!(
                                "  …but --forced-fps {} rules, so the rate is left alone.",
                                session.forced_fps
                            );
                            continue;
                        }
                        state.lock().expect("state poisoned").fps = control.frame_rate;
                    }
                    Err(e) => println!("← unreadable LaserFeedControl: {e}"),
                }
            }

            other => {
                println!("← unknown CAEX message 0x{other:08X}; replying NACK");
                let nack = caex_envelope(
                    wire::Nack::CONTENT_TYPE,
                    header.request_index,
                    &[wire::NackReason::UnknownRequest as u8],
                );
                write(stream, &nack)?;
            }
        }
    }
}

pub struct BaseHeader {
    pub size: usize,
    pub request_index: u16,
    pub content_type: [u8; 4],
}

impl BaseHeader {
    pub fn read(buf: &[u8]) -> Option<Self> {
        if buf.len() < 20 || &buf[0..4] != b"CITP" {
            return None;
        }
        Some(BaseHeader {
            request_index: u16::from_le_bytes(buf[6..8].try_into().ok()?),
            size: u32::from_le_bytes(buf[8..12].try_into().ok()?) as usize,
            content_type: buf[16..20].try_into().ok()?,
        })
    }
}

pub fn read_message(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 20];
    stream.read_exact(&mut header)?;

    if &header[0..4] != b"CITP" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the stream lost sync: no CITP cookie where one was expected",
        ));
    }

    let size = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if size < 20 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("MessageSize says {size}, and the header alone is 20"),
        ));
    }

    let mut message = Vec::with_capacity(size);
    message.extend_from_slice(&header);
    message.resize(size, 0);
    stream.read_exact(&mut message[20..])?;
    Ok(message)
}

pub fn write(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(data)?;
    stream.flush()
}

pub fn caex_envelope(kind: u32, request_index: u16, body: &[u8]) -> Vec<u8> {
    let size = 20 + 4 + body.len();

    let header = wire::Header {
        citp_header: Header {
            cookie: u32::from_le_bytes(*b"CITP"),
            version_major: 1,
            version_minor: 0,
            kind: Kind { request_index },
            message_size: size as u32,
            message_part_count: 1,
            message_part: 0,
            content_type: u32::from_le_bytes(*wire::Header::CONTENT_TYPE),
        },
        content_type: kind,
    };

    let mut buf = Vec::with_capacity(size);
    header
        .write_to_bytes(&mut buf)
        .expect("writing into a Vec cannot fail");
    buf.extend_from_slice(body);
    buf
}

pub fn feed_list_message(source_key: u32, name: &str) -> io::Result<Vec<u8>> {
    let name = Ucs2::from_str(name).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the feed name does not fit in UCS-2: {e:?}"),
        )
    })?;

    let list = wire::LaserFeedList {
        source_key,
        feed_count: 1,
        feed_names: Cow::Owned(vec![name]),
    };

    let mut body = Vec::new();
    list.write_to_bytes(&mut body)?;
    Ok(caex_envelope(wire::LaserFeedList::CONTENT_TYPE, 0, &body))
}

pub fn frame_message(
    source_key: u32,
    feed_index: u8,
    sequence: u32,
    points: &[LaserPoint],
) -> io::Result<Vec<u8>> {
    let frame = wire::LaserFeedFrame {
        source_key,
        feed_index,
        frame_sequence: sequence,
        point_count: points.len() as u16,
        points: Cow::Borrowed(points),
    };

    let mut body = Vec::new();
    frame.write_to_bytes(&mut body)?;
    Ok(caex_envelope(wire::LaserFeedFrame::CONTENT_TYPE, 0, &body))
}

pub fn dump(p: &[u8]) {
    println!("[emit] first frame, {} bytes:", p.len());
    if p.len() < 40 {
        println!("  …too short to break down: {p:02X?}");
        return;
    }

    let hex = |from: usize, to: usize| -> String {
        p[from..to]
            .iter()
            .map(|b| format!("{b:02X} "))
            .collect::<String>()
    };
    let u32le = |from: usize| u32::from_le_bytes(p[from..from + 4].try_into().unwrap());

    println!(
        "  cookie          {} \"{}\"",
        hex(0, 4),
        String::from_utf8_lossy(&p[0..4])
    );
    println!("  version         {} (major, minor)", hex(4, 6));
    println!("  request index   {}", hex(6, 8));
    println!("  message size    {} = {}", hex(8, 12), u32le(8));
    println!("  parts           {} (how many, which)", hex(12, 16));
    println!(
        "  layer           {} \"{}\"",
        hex(16, 20),
        String::from_utf8_lossy(&p[16..20])
    );
    println!("  CAEX message    {} = 0x{:08X}", hex(20, 24), u32le(20));
    println!("  source key      {} = 0x{:08X}", hex(24, 28), u32le(24));
    println!("  feed index      {}", hex(28, 29));
    println!("  sequence no     {} = {}", hex(29, 33), u32le(29));
    println!(
        "  point count     {} = {}",
        hex(33, 35),
        u16::from_le_bytes(p[33..35].try_into().unwrap())
    );
    println!(
        "  first point     {} (xLow, yLow, nibbles, color)",
        hex(35, 40)
    );
}
