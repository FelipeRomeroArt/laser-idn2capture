use std::time::Instant;

use citp::protocol::caex::LaserPoint;

use crate::conversion::pack;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Point {
    pub const BLACK_CENTER: Point = Point {
        x: 0.0,
        y: 0.0,
        r: 0.0,
        g: 0.0,
        b: 0.0,
    };

    pub fn is_lit(&self) -> bool {
        self.r > 0.0 || self.g > 0.0 || self.b > 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    None,
    Continuous,
    Discrete,
}

const SLACK: usize = 8;

const DELAY_TICKS: usize = 3;

const WINDOW_TICKS: usize = 3;

const MAX_HISTORY: usize = 24_000;

const INHERITANCE_TICKS: u32 = 25;

struct Run {
    start: usize,
    end: usize,
    qx: u16,
    qy: u16,
}

fn grid(v: f32) -> u16 {
    (((v + 1.0) / 2.0).clamp(0.0, 1.0) * 4093.0).round() as u16
}

fn similar(a: (u16, u16), b: (u16, u16)) -> bool {
    a.0.abs_diff(b.0) <= 1 && a.1.abs_diff(b.1) <= 1
}

pub struct Buffer {
    flip_y: bool,
    max_points: usize,
    mode: Mode,

    frame: Option<Vec<Point>>,
    stream: Vec<Point>,
    history: Vec<Point>,
    continuous_window: Option<usize>,
    blackout_pending: bool,

    start_time: Instant,

    pub frames_received: u64,
    pub frames_overwritten: u64,
    pub points_received: u64,
    pub points_dropped: u64,
    pub frames_decimated: u64,
    pub exact_loop_frames: u64,
    pub unlocks: u64,
    pub loop_runs: usize,
    locked: bool,
    ticks_without_lock: u32,
}

impl Buffer {
    pub fn new(max_points: usize, flip_y: bool) -> Self {
        Buffer {
            flip_y,
            max_points: max_points.max(2),
            mode: Mode::None,
            frame: None,
            stream: Vec::new(),
            history: Vec::new(),
            continuous_window: None,
            blackout_pending: false,
            start_time: Instant::now(),
            frames_received: 0,
            frames_overwritten: 0,
            points_received: 0,
            points_dropped: 0,
            frames_decimated: 0,
            exact_loop_frames: 0,
            unlocks: 0,
            loop_runs: 0,
            locked: false,
            ticks_without_lock: 0,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn backlog(&self) -> usize {
        self.stream.len()
    }

    pub fn push_frame(&mut self, points: Vec<Point>) {
        self.mode = Mode::Discrete;
        self.history.clear();
        self.continuous_window = None;
        self.locked = false;
        self.ticks_without_lock = 0;
        self.frames_received += 1;
        self.points_received += points.len() as u64;
        if self.frame.is_some() {
            self.frames_overwritten += 1;
        }
        self.frame = Some(points);
    }

    pub fn push_stream(&mut self, points: &[Point]) {
        self.mode = Mode::Continuous;
        self.points_received += points.len() as u64;
        self.stream.extend_from_slice(points);

        let cap = self.max_points * SLACK;
        if self.stream.len() > cap {
            let excess = self.stream.len() - cap;
            self.stream.drain(..excess);
            self.points_dropped += excess as u64;
        }
    }

    pub fn blackout(&mut self) {
        self.frame = None;
        self.stream.clear();
        self.history.clear();
        self.continuous_window = None;
        self.locked = false;
        self.ticks_without_lock = 0;
        self.blackout_pending = true;
    }

    pub fn measured_pps(&self) -> f64 {
        let s = self.start_time.elapsed().as_secs_f64();
        if s < 0.5 {
            return 0.0;
        }
        self.points_received as f64 / s
    }

    pub fn target(&self, _fps: u8) -> usize {
        let n = self.stream.len() / DELAY_TICKS;
        if n < 2 {
            0
        } else {
            n.min(self.max_points)
        }
    }

    pub fn take(&mut self, continuous_target: usize) -> Option<Vec<LaserPoint>> {
        if self.blackout_pending {
            self.blackout_pending = false;
            let p = Point::BLACK_CENTER;
            return Some(vec![
                pack(p.x, p.y, p.r, p.g, p.b, self.flip_y),
                pack(p.x, p.y, p.r, p.g, p.b, self.flip_y),
            ]);
        }

        let points = match self.mode {
            Mode::Discrete => self.frame.take()?,
            Mode::Continuous => {
                if continuous_target == 0 || self.stream.len() < continuous_target {
                    return None;
                }
                self.history.extend(self.stream.drain(..continuous_target));
                if self.history.len() > MAX_HISTORY {
                    let excess = self.history.len() - MAX_HISTORY;
                    self.history.drain(..excess);
                }
                let (start, end) = self.window(continuous_target);
                self.history[start..end].to_vec()
            }
            Mode::None => return None,
        };
        Some(self.pack_frame(points))
    }

    fn window(&mut self, target: usize) -> (usize, usize) {
        if let Some((start, end, runs)) = self.exact_loop_start(target) {
            self.exact_loop_frames += 1;
            self.loop_runs = runs;
            self.locked = true;
            self.ticks_without_lock = 0;
            self.continuous_window = Some(end - start);
            return (start, end);
        }
        if self.locked {
            self.locked = false;
            self.unlocks += 1;
        }
        self.ticks_without_lock = self.ticks_without_lock.saturating_add(1);
        if self.ticks_without_lock >= INHERITANCE_TICKS {
            self.continuous_window = None;
        }

        let window = self.continuous_window.unwrap_or(target * WINDOW_TICKS);
        let mut start = self.history.len().saturating_sub(window);
        let mut end = self.history.len();

        let margin = (window / 4).max(1);
        if let Some(d) = self.history[start..end]
            .iter()
            .take(margin)
            .position(|p| !p.is_lit())
        {
            start += d;
        }
        if let Some(d) = self.history[start..end]
            .iter()
            .rev()
            .take(margin)
            .position(|p| !p.is_lit())
        {
            end -= d;
        }
        (start, end)
    }

    fn exact_loop_start(&self, end_slack: usize) -> Option<(usize, usize, usize)> {
        let mut runs = self.lit_runs();

        let mut end = self.history.len();
        if runs
            .last()
            .is_some_and(|u| u.end + 1 == self.history.len())
        {
            let open = runs.pop().expect("just checked it exists");
            let prev = runs.last()?;
            end = (prev.end + 1 + open.start) / 2;
        }

        let n = runs.len();
        if n < 2 {
            return None;
        }

        let pos: Vec<(u16, u16)> = runs.iter().map(|r| (r.qx, r.qy)).collect();
        let last = pos[n - 1];
        let mut period = None;
        'candidate: for p in 2..=n / 2 {
            if !similar(pos[n - 1 - p], last) {
                continue;
            }
            let from = if 3 * p >= n { p } else { n - 2 * p };
            for i in from..n {
                if !similar(pos[i], pos[i - p]) {
                    continue 'candidate;
                }
            }
            period = Some(p);
            break;
        }
        let p = period?;

        let prev = &runs[n - p - 1];
        let first = &runs[n - p];
        let start = (prev.end + 1 + first.start) / 2;

        let fresh = self.history.len() <= end + end_slack;
        (fresh && end.saturating_sub(start) >= 2).then_some((start, end, p))
    }

    fn lit_runs(&self) -> Vec<Run> {
        let mut runs = Vec::new();
        let mut open: Option<usize> = None;
        for (i, p) in self.history.iter().enumerate() {
            match (open, p.is_lit()) {
                (None, true) => open = Some(i),
                (Some(start), false) => {
                    runs.push(Run {
                        start,
                        end: i - 1,
                        qx: grid(self.history[start].x),
                        qy: grid(self.history[start].y),
                    });
                    open = None;
                }
                _ => {}
            }
        }
        if let Some(start) = open {
            runs.push(Run {
                start,
                end: self.history.len() - 1,
                qx: grid(self.history[start].x),
                qy: grid(self.history[start].y),
            });
        }
        if runs.first().is_some_and(|r| r.start == 0) {
            runs.remove(0);
        }
        runs
    }

    fn pack_frame(&mut self, points: Vec<Point>) -> Vec<LaserPoint> {
        let points = self.decimate(points);

        points
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let (r, g, b) = if i == 0 { (0.0, 0.0, 0.0) } else { (p.r, p.g, p.b) };
                pack(p.x, p.y, r, g, b, self.flip_y)
            })
            .collect()
    }

    fn decimate(&mut self, points: Vec<Point>) -> Vec<Point> {
        if points.len() <= self.max_points {
            return points;
        }
        self.frames_decimated += 1;

        let n = points.len();
        let m = self.max_points;

        let mut chosen = vec![false; n];
        chosen[0] = true;
        chosen[n - 1] = true;
        for i in 1..n {
            if points[i].is_lit() != points[i - 1].is_lit() {
                chosen[i] = true;
                chosen[i - 1] = true;
            }
        }

        let protected = chosen.iter().filter(|&&e| e).count();
        if protected > m {
            return (0..m).map(|i| points[i * (n - 1) / (m - 1)]).collect();
        }

        let free = m - protected;
        if free > 0 {
            let rest: Vec<usize> = (0..n).filter(|&i| !chosen[i]).collect();
            if free == 1 {
                chosen[rest[rest.len() / 2]] = true;
            } else {
                for j in 0..free {
                    chosen[rest[j * (rest.len() - 1) / (free - 1)]] = true;
                }
            }
        }

        (0..n).filter(|&i| chosen[i]).map(|i| points[i]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversion::unpack;

    fn point(x: f32, y: f32) -> Point {
        Point {
            x,
            y,
            r: 1.0,
            g: 1.0,
            b: 1.0,
        }
    }

    #[test]
    fn with_nothing_buffered_the_pacemaker_sends_nothing() {
        let mut b = Buffer::new(100, false);
        assert!(b.take(0).is_none());
        assert_eq!(b.mode(), Mode::None);
    }

    #[test]
    fn the_first_point_of_every_frame_goes_out_black() {
        let mut b = Buffer::new(100, false);
        b.push_frame(vec![point(-0.5, 0.5), point(0.5, 0.5), point(0.5, -0.5)]);

        let frame = b.take(0).expect("a frame is waiting");
        assert_eq!(frame.len(), 3);

        let (_, _, r, g, bl) = unpack(&frame[0]);
        assert_eq!((r, g, bl), (0, 0, 0), "the first one must blank");

        let (_, _, r, g, bl) = unpack(&frame[1]);
        assert!(r > 0 && g > 0 && bl > 0, "the second one must paint");
    }

    #[test]
    fn a_consumed_frame_is_not_sent_twice() {
        let mut b = Buffer::new(100, false);
        b.push_frame(vec![point(0.0, 0.0), point(0.1, 0.1)]);

        assert!(b.take(0).is_some());
        assert!(
            b.take(0).is_none(),
            "the second tick has nothing new to send"
        );
    }

    #[test]
    fn in_discrete_mode_a_new_frame_overwrites_the_waiting_one() {
        let mut b = Buffer::new(100, false);
        b.push_frame(vec![point(-0.9, -0.9), point(-0.8, -0.8)]);
        b.push_frame(vec![point(0.9, 0.9), point(0.8, 0.8)]);

        assert_eq!(b.frames_received, 2);
        assert_eq!(b.frames_overwritten, 1, "the first one never went out");

        let frame = b.take(0).expect("there is a frame");
        let (x, y, ..) = unpack(&frame[1]);
        let expected = pack(0.8, 0.8, 1.0, 1.0, 1.0, false);
        let (xe, ye, ..) = unpack(&expected);
        assert_eq!((x, y), (xe, ye));
    }

    #[test]
    fn in_continuous_mode_a_tick_cuts_the_requested_size() {
        let mut b = Buffer::new(1000, false);
        b.push_stream(&[point(0.0, 0.0), point(0.1, 0.1)]);
        b.push_stream(&[point(0.2, 0.2), point(0.3, 0.3)]);
        b.push_stream(&[point(0.4, 0.4), point(0.5, 0.5)]);

        assert_eq!(b.mode(), Mode::Continuous);

        let frame = b.take(4).expect("plenty of stream available");
        assert_eq!(frame.len(), 4);

        assert!(b.take(4).is_none(), "two points are not enough for four");
        assert!(b.take(2).is_some(), "but they are for two");
    }

    #[test]
    fn the_target_converges_to_rate_divided_by_fps() {
        let mut b = Buffer::new(10_000, false);

        let slice: Vec<Point> = (0..1200).map(|_| point(0.0, 0.0)).collect();

        let mut last = 0;
        for _ in 0..40 {
            b.push_stream(&slice);
            last = b.target(25);
            if last > 0 {
                b.take(last);
            }
        }

        let error = (last as i64 - 1200).abs();
        assert!(
            error < 60,
            "settled at {last} points per frame, should hover around 1200"
        );
    }

    #[test]
    fn starting_empty_the_target_waits_until_there_is_plenty() {
        let mut b = Buffer::new(1000, false);
        assert_eq!(b.target(25), 0, "no stream, no frame");

        b.push_stream(&[point(0.0, 0.0), point(0.1, 0.1)]);
        assert_eq!(b.target(25), 0, "two points are not enough either");
    }

    #[test]
    fn in_continuous_mode_it_waits_for_a_full_slice() {
        let mut b = Buffer::new(1000, false);
        b.push_stream(&[point(0.0, 0.0), point(0.1, 0.1)]);

        assert!(
            b.take(10).is_none(),
            "sending a short slice would draw half a figure"
        );
        assert!(b.take(0).is_none(), "and with no target nothing is sent");
    }

    #[test]
    fn the_overlapping_window_covers_the_full_loop_wherever_the_cut_falls() {
        let mut b = Buffer::new(10_000, false);

        let lap: Vec<Point> = (0..6).map(|i| point(i as f32 / 10.0, 0.0)).collect();
        for _ in 0..10 {
            b.push_stream(&lap);
        }

        b.take(4);
        b.take(4);

        for tick in 0..5 {
            let frame = b.take(4).expect("plenty of stream available");
            assert_eq!(frame.len(), 4 * WINDOW_TICKS, "the window is three ticks");

            for i in 0..6 {
                let (xe, ..) = unpack(&pack(
                    i as f32 / 10.0,
                    0.0,
                    1.0,
                    1.0,
                    1.0,
                    false,
                ));
                assert!(
                    frame.iter().any(|p| unpack(p).0 == xe),
                    "tick {tick} is missing point {i} of the loop: that is the wedge"
                );
            }
        }
    }

    #[test]
    fn the_window_advances_one_tick_per_frame_repeating_previous_ones() {
        let mut b = Buffer::new(10_000, false);
        let points: Vec<Point> = (0..40).map(|i| point(i as f32 / 100.0, 0.0)).collect();
        b.push_stream(&points);

        let x_of = |i: usize| {
            let (x, ..) = unpack(&pack(i as f32 / 100.0, 0.0, 1.0, 1.0, 1.0, false));
            x
        };

        let f1 = b.take(4).expect("stream available");
        let f2 = b.take(4).expect("stream available");
        let f3 = b.take(4).expect("stream available");
        let f4 = b.take(4).expect("stream available");

        assert_eq!(f1.len(), 4, "the first frame is just the first tick");
        assert_eq!(f2.len(), 8, "the second already repeats the first");
        assert_eq!(f3.len(), 12, "the third completes the window");
        assert_eq!(f4.len(), 12, "and from then on the window stops growing");

        let (x_first, ..) = unpack(&f4[0]);
        let (x_last, ..) = unpack(f4.last().unwrap());
        assert_eq!(x_first, x_of(4), "the oldest point in the window is point 4");
        assert_eq!(x_last, x_of(15), "and the newest is point 15");
    }

    #[test]
    fn with_a_periodic_dotted_figure_each_dot_is_sent_exactly_once() {
        let mut b = Buffer::new(10_000, false);

        let mut lap = Vec::new();
        for d in 0..5 {
            let x = -0.8 + d as f32 * 0.4;
            for v in 0..12 {
                lap.push(Point {
                    x: x - 0.05 + v as f32 * 0.004,
                    y: 0.5,
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                });
            }
            for _ in 0..2 {
                lap.push(Point { x, y: 0.5, r: 0.0, g: 0.0, b: 0.0 });
            }
            for _ in 0..3 {
                lap.push(Point { x, y: 0.5, r: 1.0, g: 1.0, b: 1.0 });
            }
        }
        assert_eq!(lap.len(), 85);
        for _ in 0..8 {
            b.push_stream(&lap);
        }

        for _ in 0..6 {
            b.take(37);
        }

        for tick in 0..5 {
            let frame = b.take(37).expect("plenty of stream available");

            let mut runs = 0;
            let mut inside = false;
            for p in &frame {
                let (_, _, r, g, bl) = unpack(p);
                let lit = r > 0 || g > 0 || bl > 0;
                if lit && !inside {
                    runs += 1;
                }
                inside = lit;
            }
            assert_eq!(
                runs, 5,
                "tick {tick}: each dot drawn once — no wedge, no repaint"
            );
        }
        assert!(
            b.exact_loop_frames >= 5,
            "the detector must have locked during the measured ticks"
        );
        assert_eq!(
            b.unlocks, 0,
            "with a still figure the lock must not oscillate"
        );
        assert_eq!(b.loop_runs, 5, "the locked loop is the 5 dots");
    }

    #[test]
    fn a_locked_window_never_cuts_a_stroke_midway() {
        let mut b = Buffer::new(10_000, false);

        let mut lap = Vec::new();
        for (base_x, base_y) in [(-0.6_f32, -0.3_f32), (0.2, 0.4)] {
            for i in 0..10 {
                lap.push(Point {
                    x: base_x - 0.05 + i as f32 * 0.005,
                    y: base_y,
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                });
            }
            for i in 0..30 {
                lap.push(Point {
                    x: base_x + i as f32 * 0.01,
                    y: base_y,
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                });
            }
        }
        assert_eq!(lap.len(), 80);
        for _ in 0..12 {
            b.push_stream(&lap);
        }

        for _ in 0..5 {
            b.take(37);
        }
        let locked_before = b.exact_loop_frames;
        for tick in 0..8 {
            let frame = b.take(37).expect("stream available");
            let (_, _, r, g, bl) = unpack(frame.last().unwrap());
            assert_eq!(
                (r, g, bl),
                (0, 0, 0),
                "tick {tick}: the window must end in black, not mid-stroke"
            );
        }
        assert!(
            b.exact_loop_frames >= locked_before + 8,
            "and all eight measured ticks must have gone out locked"
        );
    }

    #[test]
    fn the_lock_survives_one_cell_of_jitter() {
        let mut b = Buffer::new(10_000, false);

        let cell = 2.0 / 4093.0;
        let lap_with = |offset: f32| {
            let mut v = Vec::new();
            for d in 0..3 {
                let x = -0.5 + d as f32 * 0.5 + offset;
                for i in 0..10 {
                    v.push(Point {
                        x: x - 0.02 + i as f32 * 0.002,
                        y: 0.0,
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                    });
                }
                for _ in 0..3 {
                    v.push(Point { x, y: 0.0, r: 1.0, g: 1.0, b: 1.0 });
                }
            }
            v
        };
        for i in 0..12 {
            b.push_stream(&lap_with(if i % 2 == 0 { 0.0 } else { cell }));
        }

        for _ in 0..6 {
            b.take(29);
        }
        assert!(
            b.exact_loop_frames > 0,
            "one cell of jitter must not break the lock"
        );
    }

    #[test]
    fn on_figure_change_the_fallback_window_is_the_last_loop() {
        let mut b = Buffer::new(10_000, false);

        let lap_of = |dots: usize, base: f32| {
            let mut v = Vec::new();
            for d in 0..dots {
                let x = base + d as f32 * 0.1;
                for i in 0..10 {
                    v.push(Point {
                        x: x - 0.02 + i as f32 * 0.002,
                        y: 0.0,
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                    });
                }
                for _ in 0..3 {
                    v.push(Point { x, y: 0.0, r: 1.0, g: 1.0, b: 1.0 });
                }
            }
            v
        };

        let old = lap_of(5, -0.8);
        for _ in 0..10 {
            b.push_stream(&old);
        }
        for _ in 0..3 {
            b.take(200);
        }
        assert!(
            b.exact_loop_frames > 0,
            "it must lock onto the old figure first"
        );

        let new = lap_of(7, 0.1);
        for _ in 0..16 {
            b.push_stream(&new);
        }

        let frame = b.take(200).expect("stream available");
        assert!(
            frame.len() < 200,
            "the fallback window is the old loop, not three ticks: {}",
            frame.len()
        );
        assert!(
            b.unlocks >= 1,
            "dropping the lock on the change must be counted"
        );

        let mut relocked = false;
        for _ in 0..6 {
            let frame = b.take(200).expect("stream available");
            let mut runs = 0;
            let mut inside = false;
            for p in &frame {
                let (_, _, r, g, bl) = unpack(p);
                let lit = r > 0 || g > 0 || bl > 0;
                if lit && !inside {
                    runs += 1;
                }
                inside = lit;
            }
            if runs == 7 {
                relocked = true;
            }
        }
        assert!(
            relocked,
            "the new pattern seen two or three times must relock"
        );
    }

    #[test]
    fn the_inherited_window_expires_if_the_new_figure_has_no_signature() {
        let mut b = Buffer::new(10_000, false);

        let mut lap = Vec::new();
        for d in 0..5 {
            let x = -0.8 + d as f32 * 0.1;
            for i in 0..10 {
                lap.push(Point {
                    x: x - 0.02 + i as f32 * 0.002,
                    y: 0.0,
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                });
            }
            for _ in 0..3 {
                lap.push(Point { x, y: 0.0, r: 1.0, g: 1.0, b: 1.0 });
            }
        }
        for _ in 0..8 {
            b.push_stream(&lap);
        }
        for _ in 0..3 {
            b.take(100);
        }
        assert!(b.exact_loop_frames > 0, "it locks onto the dotted figure first");

        let solid: Vec<Point> = (0..4000)
            .map(|i| Point {
                x: (i % 100) as f32 / 100.0,
                y: 0.5,
                r: 1.0,
                g: 1.0,
                b: 1.0,
            })
            .collect();
        b.push_stream(&solid);

        let mut locked = b.exact_loop_frames;
        let mut last = 0;
        for tick in 0..30 {
            let frame = b.take(100).expect("stream available");
            last = frame.len();
            if tick < 3 {
                locked = b.exact_loop_frames;
            } else {
                assert_eq!(
                    b.exact_loop_frames, locked,
                    "tick {tick}: locking onto the old runs is broadcasting the past"
                );
            }
        }
        assert_eq!(
            last,
            100 * WINDOW_TICKS,
            "with the inheritance expired, the window falls back to three ticks"
        );
        assert!(b.unlocks >= 1, "the drop is counted");
    }

    #[test]
    fn losing_the_link_also_forgets_the_window_history() {
        let mut b = Buffer::new(100, false);
        let points: Vec<Point> = (0..12).map(|i| point(i as f32 / 100.0, 0.0)).collect();
        b.push_stream(&points);
        b.take(4);

        b.blackout();
        let blank = b.take(0).expect("the blackout frame always goes out");
        assert_eq!(blank.len(), 2);

        b.push_stream(&points[..8]);
        let frame = b.take(4).expect("stream is back");
        assert_eq!(frame.len(), 4, "only the new tick, no old history");
    }

    #[test]
    fn switching_to_discrete_forgets_continuous_history() {
        let mut b = Buffer::new(100, false);
        let stream: Vec<Point> = (0..8).map(|i| point(i as f32 / 100.0, 0.0)).collect();
        b.push_stream(&stream);
        b.take(4);

        b.push_frame(vec![point(0.9, 0.9), point(0.8, 0.8)]);
        assert_eq!(b.take(0).expect("there is a frame").len(), 2);

        b.push_stream(&stream);
        let frame = b.take(4).expect("stream available");
        assert_eq!(
            frame.len(),
            4,
            "history from before the mode switch must not reappear"
        );
    }

    #[test]
    fn the_stream_is_bounded_and_keeps_the_most_recent() {
        let max = 10;
        let mut b = Buffer::new(max, false);
        let cap = max * SLACK;

        let many: Vec<Point> = (0..cap * 2)
            .map(|i| point(i as f32 / (cap * 2) as f32, 0.0))
            .collect();
        b.push_stream(&many);

        assert_eq!(b.points_dropped, cap as u64);

        let frame = b.take(cap).expect("stream available");
        let (x_last, ..) = unpack(frame.last().unwrap());
        let (x_expected, ..) = unpack(&pack(
            many.last().unwrap().x,
            0.0,
            1.0,
            1.0,
            1.0,
            false,
        ));
        assert_eq!(x_last, x_expected);
    }

    #[test]
    fn an_oversized_frame_is_decimated_without_losing_the_last_point() {
        let max = 10;
        let mut b = Buffer::new(max, false);

        let points: Vec<Point> = (0..95).map(|i| point(i as f32 / 100.0, 0.0)).collect();
        let last_x = points.last().unwrap().x;
        b.push_frame(points);

        let frame = b.take(0).expect("there is a frame");
        assert_eq!(b.frames_decimated, 1);
        assert_eq!(frame.len(), max, "the fractional spread yields the exact maximum");

        let (x_last, ..) = unpack(frame.last().unwrap());
        let (x_expected, ..) = unpack(&pack(last_x, 0.0, 1.0, 1.0, 1.0, false));
        assert_eq!(x_last, x_expected, "the final point must survive");
    }

    #[test]
    fn barely_exceeding_the_maximum_costs_little() {
        let max = 2000;

        let mut fits = Buffer::new(max, false);
        fits.push_frame((0..1999).map(|i| point(i as f32 / 2000.0, 0.0)).collect());
        let a = fits.take(0).expect("there is a frame");

        let mut over = Buffer::new(max, false);
        over.push_frame((0..2001).map(|i| point(i as f32 / 2000.0, 0.0)).collect());
        let b = over.take(0).expect("there is a frame");

        assert_eq!(a.len(), 1999, "the one that fits passes whole");
        assert_eq!(b.len(), 2000, "and two points over barely loses anything");
    }

    #[test]
    fn decimation_does_not_turn_dots_into_dashes() {
        let max = 40;
        let mut b = Buffer::new(max, false);

        let mut points = Vec::new();
        for d in 0..8 {
            let x = d as f32 / 10.0;
            for v in 0..12 {
                points.push(Point {
                    x: x - 0.05 + v as f32 * 0.004,
                    y: 0.0,
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                });
            }
            for _ in 0..2 {
                points.push(Point { x, y: 0.0, r: 0.0, g: 0.0, b: 0.0 });
            }
            for _ in 0..3 {
                points.push(Point { x, y: 0.0, r: 1.0, g: 1.0, b: 1.0 });
            }
        }
        assert!(points.len() > max, "the frame must need decimation");

        let frame = b.decimate(points);
        assert_eq!(frame.len(), max, "the budget is still met exactly");

        for pair in frame.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            if to.is_lit() {
                assert_eq!(
                    (from.x, from.y),
                    (to.x, to.y),
                    "a segment entering a lit sample starts far away"
                );
            }
        }
    }

    #[test]
    fn with_more_boundaries_than_budget_decimation_does_not_overflow() {
        let max = 10;
        let mut b = Buffer::new(max, false);

        let points: Vec<Point> = (0..100)
            .map(|i| Point {
                x: i as f32 / 100.0,
                y: 0.0,
                r: if i % 2 == 0 { 1.0 } else { 0.0 },
                g: 0.0,
                b: 0.0,
            })
            .collect();

        let frame = b.decimate(points);
        assert_eq!(frame.len(), max, "the budget rules here too");
    }

    #[test]
    fn a_frame_that_fits_is_left_untouched() {
        let mut b = Buffer::new(100, false);
        let points: Vec<Point> = (0..40).map(|i| point(i as f32 / 100.0, 0.0)).collect();
        b.push_frame(points);

        let frame = b.take(0).expect("there is a frame");
        assert_eq!(frame.len(), 40);
        assert_eq!(b.frames_decimated, 0);
    }

    #[test]
    fn losing_the_link_sends_a_blackout_frame_and_drops_pending_data() {
        let mut b = Buffer::new(100, false);
        b.push_frame(vec![point(0.5, 0.5), point(-0.5, -0.5)]);
        b.blackout();

        let frame = b.take(0).expect("the blackout frame must go out");
        assert_eq!(
            frame.len(),
            2,
            "two points: a single one is a polyline with no segment, and the \
             standard forbids it"
        );
        for p in &frame {
            let (_, _, r, g, bl) = unpack(p);
            assert_eq!((r, g, bl), (0, 0, 0), "and both blanked");
        }

        assert!(
            b.take(0).is_none(),
            "the waiting frame was dropped, it does not go out afterwards"
        );
    }

    #[test]
    fn flipping_y_reaches_the_packed_point() {
        let mut straight = Buffer::new(100, false);
        let mut flipped = Buffer::new(100, true);

        straight.push_frame(vec![point(0.0, 0.0), point(0.0, 0.8)]);
        flipped.push_frame(vec![point(0.0, 0.0), point(0.0, 0.8)]);

        let a = straight.take(0).unwrap();
        let b = flipped.take(0).unwrap();

        let (xa, ya, ..) = unpack(&a[1]);
        let (xb, yb, ..) = unpack(&b[1]);
        assert_eq!(xa, xb, "X is untouched");
        assert_ne!(ya, yb, "Y is not");
    }
}
