use citp::protocol::caex::LaserPoint;

pub const MAX_COORDINATE: u16 = 4093;

pub fn pack(x: f32, y: f32, r: f32, g: f32, b: f32, flip_y: bool) -> LaserPoint {
    let max = MAX_COORDINATE as f32;

    let xc = (((x + 1.0) / 2.0).clamp(0.0, 1.0) * max).round() as u16;
    let mut yc = (((y + 1.0) / 2.0).clamp(0.0, 1.0) * max).round() as u16;
    if flip_y {
        yc = MAX_COORDINATE - yc;
    }

    let r5 = (r.clamp(0.0, 1.0) * 31.0).round() as u16;
    let g6 = (g.clamp(0.0, 1.0) * 63.0).round() as u16;
    let b5 = (b.clamp(0.0, 1.0) * 31.0).round() as u16;

    LaserPoint {
        x_low_byte: (xc & 0xff) as u8,
        y_low_byte: (yc & 0xff) as u8,
        xy_high_nibbles: (((yc >> 4) & 0xf0) | ((xc >> 8) & 0x0f)) as u8,
        color: r5 | (g6 << 5) | (b5 << 11),
    }
}

pub fn unpack(p: &LaserPoint) -> (u16, u16, u8, u8, u8) {
    let x = p.x_low_byte as u16 + (((p.xy_high_nibbles & 0x0f) as u16) << 8);
    let y = p.y_low_byte as u16 + (((p.xy_high_nibbles & 0xf0) as u16) << 4);
    let r = (p.color & 0x001f) as u8;
    let g = ((p.color & 0x07e0) >> 5) as u8;
    let b = ((p.color & 0xf800) >> 11) as u8;
    (x, y, r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(x: f32, y: f32, r: f32, g: f32, b: f32) -> (u16, u16, u8, u8, u8) {
        unpack(&pack(x, y, r, g, b, false))
    }

    #[test]
    fn extremes_land_where_they_should() {
        let (x, y, ..) = round_trip(-1.0, -1.0, 0.0, 0.0, 0.0);
        assert_eq!((x, y), (0, 0));

        let (x, y, ..) = round_trip(1.0, 1.0, 0.0, 0.0, 0.0);
        assert_eq!((x, y), (4093, 4093), "the ceiling is 4093, not 4095");
    }

    #[test]
    fn center_lands_in_the_center() {
        let (x, y, ..) = round_trip(0.0, 0.0, 0.0, 0.0, 0.0);
        assert_eq!((x, y), (2047, 2047));
    }

    #[test]
    fn out_of_range_clamps_to_the_edge_without_wrapping() {
        let (x, y, ..) = round_trip(5.0, -5.0, 0.0, 0.0, 0.0);
        assert_eq!((x, y), (4093, 0));
    }

    #[test]
    fn red_lives_in_the_low_bits() {
        let red = pack(0.0, 0.0, 1.0, 0.0, 0.0, false);
        assert_eq!(red.color, 0x001f, "pure red is the five low bits");

        let green = pack(0.0, 0.0, 0.0, 1.0, 0.0, false);
        assert_eq!(green.color, 0x07e0);

        let blue = pack(0.0, 0.0, 0.0, 0.0, 1.0, false);
        assert_eq!(blue.color, 0xf800, "pure blue is the five high bits");
    }

    #[test]
    fn black_is_all_zeros() {
        let p = pack(0.3, -0.4, 0.0, 0.0, 0.0, false);
        assert_eq!(p.color, 0);
    }

    #[test]
    fn high_nibbles_are_split_correctly() {
        let p = pack(-0.5, 0.5, 0.0, 0.0, 0.0, false);
        let (x, y, ..) = unpack(&p);
        assert_eq!(x, 1023);
        assert_eq!(y, 3070);
        assert_ne!(x, y, "if they come out equal, both came from the same field");
    }

    #[test]
    fn flipping_y_is_a_reflection_and_leaves_x_alone() {
        let straight = pack(0.25, 0.5, 0.0, 0.0, 0.0, false);
        let flipped = pack(0.25, 0.5, 0.0, 0.0, 0.0, true);

        let (xs, ys, ..) = unpack(&straight);
        let (xf, yf, ..) = unpack(&flipped);

        assert_eq!(xs, xf, "flipping Y must not move X");
        assert_eq!(yf, MAX_COORDINATE - ys);
    }

    #[test]
    fn full_sweep_stays_within_range() {
        let mut v = -1.5_f32;
        while v <= 1.5 {
            let (x, y, ..) = round_trip(v, v, 0.0, 0.0, 0.0);
            assert!(x <= MAX_COORDINATE, "x out of range at v={v}");
            assert!(y <= MAX_COORDINATE, "y out of range at v={v}");
            v += 0.01;
        }
    }
}
