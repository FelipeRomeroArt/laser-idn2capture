# laser-idn2capture

idn2caex is a bridge between laser-show software and
[Capture](https://www.capture.se). It receives an ILDA Digital Network (IDN)
point stream and sends the same content to Capture as a CITP/CAEX laser feed.
CAEX is the published Capture extension of the CITP protocol. When you draw in
the laser software, the figure moves live in the Capture previsualization.

```text
IDN sender ──IDN-Stream, UDP 7255──▶ idn2caex ──CITP/CAEX──▶ Capture
```

The repository is called laser-idn2capture. The bridge binary is called
`idn2caex`, for the two protocols that it connects. The repository also builds
two diagnostic probes (see "The three binaries").

To the laser software, idn2caex is a laser DAC server: it answers network
scans, advertises a *Laser Projector Graphic* service and accepts the point
stream. To Capture, idn2caex is a content source: it finds Capture through
CITP multicast, opens the TCP session, announces one laser feed and sends
`LaserFeedFrame` messages at the rate that Capture requests.

We tested the bridge with two senders: [Modulaser](https://modulaser.app)
(continuous IDN stream) and CloudLase (discrete frames divided across
datagrams). We have not tested other IDN-Stream senders.

## What it handles

- **The two IDN graphic modes.** For continuous (`Wave`) streams, a pacemaker
  cuts the stream into frames. The frame size converges to *input rate /
  frame rate*, and the sender's declared timing is not used. The bridge
  assembles discrete frames (`Frame`, `FrameFirst`/`FrameSequel`) across
  datagrams and delivers them complete.
- **Frames for a stream that has no frames.** A continuous stream has no
  frame boundaries: the figure exists because the beam repeats the same path.
  The bridge sends an overlapping window of the most recent points. When a
  dotted figure has a repeating signature, the bridge locks onto the exact
  loop: it sends each drawn point one time and cuts the window in the middle
  of a blanked run.
- **Decimation that keeps the blanking boundaries.** When a frame has more
  points than the cap, the bridge removes points with a fractional stride.
  The boundaries between blanked and lit points are kept. Dots stay dots;
  they do not become dashes.
- **Session recovery.** When you close and open Capture again, the bridge
  continues: it discards stale discovery traffic, finds the new TCP port and
  connects again. The source key and the frame sequence continue across
  sessions. When the IDN link expires (1 s without traffic, per IDN-Hello),
  the bridge sends a blanked frame and stops: a laser must not continue to
  paint on a dead link.

## Requirements

- Rust **1.87** or newer (`rustup update stable`).
- Capture, with a laser fixture in the project.
- An IDN sender: Modulaser, CloudLase, or other software that sends
  IDN-Stream.

We developed and measured the bridge on macOS. Linux and Windows are not
tested. The code avoids platform-specific calls. One macOS limit is handled:
the default UDP send buffer is 9,216 bytes, and the bridge increases it.

## Quick start

```bash
# Select the multicast interface manually. With 0.0.0.0, the datagrams use
# the interface that the routing table selects. On a machine with Wi-Fi and
# virtual adapters, that interface is frequently the incorrect one, and no
# error shows.
# <your-lan-ip> is the address of your interface on the network where
# Capture operates. Find it with `ifconfig` or in the network settings.
# Use it also when Capture is on this same machine. Do not use 127.0.0.1:
# multicast group membership is per interface, and Capture joins the group
# on the real interface.
cargo run --bin idn2caex -- --iface <your-lan-ip>
```

Then:

1. In the laser software, enable IDN and add the DAC with the name
   `CaptureBridge`. Senders find the DAC with a scan of UDP port 7255, the
   standard IDN-Hello port.
2. In Capture, open the **Media** tab. The feed `Laser` shows under a CITP
   session. Assign the feed to the laser fixture.
3. Draw. The figure moves in the Capture room while you edit it.

`cargo build --release` puts a standalone binary in
`target/release/idn2caex`. Start it from a terminal with the same flags:

```bash
./target/release/idn2caex --iface <your-lan-ip>
```

## How it is put together

```text
┌────────────┐  logical frame  ┌────────────┐  Vec<LaserPoint>  ┌────────────┐
│  src/idn   │ ──────────────▶ │ src/bridge │ ────────────────▶ │  src/caex  │
│   input    │                 │ pacemaker  │                   │   output   │
└────────────┘                 └────────────┘                   └────────────┘
```

The bridge has three threads and one buffer. The IDN listener assembles
chunks into logical frames. The pacemaker wakes at the rate that Capture
requested and takes the points that are ready. The TCP session sets that
rate. The buffer absorbs the rate difference: one tested sender delivers
30,000 points each second without frame boundaries, the other delivers 224
complete frames each second, and Capture requests 25.

All coordinate and color arithmetic is in one function
(`src/conversion.rs`). Tests pin the three traps of the CAEX point format:
the 4093 coordinate ceiling, red in the low bits of the color word, and the
mandatory clamp. Without the clamp, a point out of range wraps to the
opposite side of the image.

## The three binaries

We built the bridge as three binaries. A failure then points to the half
that causes it:

| Binary | What it does |
|---|---|
| `idn-probe` | IDN listener only. It prints what arrives: chunk types, sample formats, rates and coordinate ranges. It shows a warning when the parser drops traffic, because those drops are silent without it. |
| `caex-probe` | CAEX sender only, without IDN. It sends a fixed four-point asymmetric figure to Capture. If the figure shows, then discovery, session, packing and color order are correct. |
| `idn2caex` | The bridge: the two halves, connected by the buffer and the pacemaker. |

The probes and the bridge use the same CAEX network code (`src/caex.rs`).
There are no duplicate implementations.

## Reading the summary lines

The bridge prints a two-line summary every two seconds. How to read it:

- A high `overwritten` count is normal in discrete mode. The pacemaker
  discards the frames that arrive faster than Capture requests them.
- `orphans` and `incomplete` must stay at zero. A different value shows
  datagram loss.
- `decimated` increases with each frame in continuous mode: the overlapping
  window is larger than the point cap. In discrete mode, a value above zero
  shows that the bridge changes the content. Examine that first when the
  output looks incorrect.
- `X … Y …` shows the coordinate range of the lit points, as they arrive
  from the sender. If the figure is smaller than the fixture frame, and
  these numbers do not come to ±1.00, then the small size is in the sender's
  data (for example, a projection zone that does not cover the full area).
  The bridge does not compensate scale; the coordinates go out as they came
  in.
- `[echo]` counts the bridge's own frames that come back from the multicast
  group. If frames are sent and no echo comes back, the datagrams use an
  incorrect interface: set `--iface`.

## Troubleshooting

- **The feed shows in the Media tab, but nothing draws.** The usual cause is
  the multicast interface: the frames go out through an incorrect interface,
  and `send_to` reports success. Look at the `[echo]` lines. Set `--iface`
  to the address of the interface on the Capture network.
- **`could not open port 7255`.** A different IDN server has the port (for
  example, the CloudLase Virtual IDN). Only one listener at a time is
  possible.
- **The figure is smaller than the fixture frame.** Read the `X … Y …`
  column first. If it does not come to ±1.00, the sender does not use its
  full output area (projection zone, output mapping). The bridge sends the
  coordinates unchanged.
- **Dots or beams disappear when you add more of them.** Examine the
  sender's point budget before you examine the bridge. Some senders blank
  the laser when the drawing does not fit their points-per-frame budget,
  while the geometry continues to arrive complete.
- **Capture does not request a rate.** The bridge sends only when Capture
  asks for frames. Start with `--forced-fps 25` to send without the request.
  25 is the rate that Capture requests when it does.
- **The figure shows mirrored.** Start with `--flip-y` to mirror the Y axis.
  In our tests this was not necessary: +1 is up on both sides.
- **You suspect that decimation changes the drawing.** Start with
  `--max-points 6000`. Frames up to that size then pass complete, and you
  can compare. Note: large frames use more IP fragments, and the loss of one
  fragment drops the full frame.

Run `idn2caex --help` for the full list of flags.

## Known limits

- **Calibration does not show in the preview.** In our tests, the
  calibration settings of the sender (anchor points, corner dwell, blank
  counts, channel shifts) were not visible in Capture. These settings only
  add blanked or repeated points to the stream. A preview that draws
  segments between points has nothing to draw for a repeated point or a
  blanked point.
- **Very slow figures show partial.** Each frame sent to Capture contains
  approximately the last 120 ms of the stream. A figure that takes more
  time for one lap (for example, a dense dotted figure at a low point rate)
  shows as a partial trace with gaps that turn. The bridge does not build a
  complete image from more than one lap.

## Dependency note

The `laser-dac` dependency points to
[a fork](https://github.com/FelipeRomeroArt/laser-dac-rs) that contains a
receiver fix. The published crate reads a sample-chunk header inside
`FrameSequel` fragments. Because of that, the channel stops for each
discrete-mode sender whose frames use more than one datagram. Two fixes are
proposed upstream. If upstream merges them, we will point the dependency
back to crates.io.

## License

[MIT](LICENSE).
