//! Rectangle maths for cropping and letterboxing.

/// H.264 encoders reject very small pictures.
pub const MIN_SIDE: u32 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Rounds down to an even number (NV12 needs it) but not below [`MIN_SIDE`].
pub fn even(v: u32) -> u32 {
    (v & !1).max(MIN_SIDE)
}

/// Leaves out the last column or row of an odd size. Videos have even sides, and
/// squeezing the picture by one pixel would blur all of it.
pub fn trim(r: Rect) -> Rect {
    let side = |v: u32| if v > MIN_SIDE { v & !1 } else { v };
    Rect { w: side(r.w), h: side(r.h), ..r }
}

/// The largest rectangle with the aspect ratio of `src`, centred in `dst`.
pub fn fit(src: (u32, u32), dst: (u32, u32)) -> Rect {
    let (sw, sh) = (u64::from(src.0.max(1)), u64::from(src.1.max(1)));
    let (dw, dh) = (u64::from(dst.0), u64::from(dst.1));
    let (w, h) =
        if sw * dh >= sh * dw { (dw, (dw * sh / sw).max(1)) } else { ((dh * sw / sh).max(1), dh) };
    Rect { x: ((dw - w) / 2) as i32, y: ((dh - h) / 2) as i32, w: w as u32, h: h as u32 }
}

/// The rectangle spanned by two points, in any order.
pub fn from_corners(a: (i32, i32), b: (i32, i32)) -> Rect {
    Rect { x: a.0.min(b.0), y: a.1.min(b.1), w: a.0.abs_diff(b.0), h: a.1.abs_diff(b.1) }
}

/// Moves `r` by a step, or changes its size, without leaving `bounds`.
pub fn nudge(r: Rect, (dx, dy): (i32, i32), resize: bool, bounds: Rect) -> Rect {
    let axis = |start: i32, side: u32, step: i32, from: i32, room: u32| {
        let room = room as i32;
        let side = side as i32;
        if resize {
            let largest = (from + room - start).max(1);
            (start, (side + step).clamp((MIN_SIDE as i32).min(largest), largest) as u32)
        } else {
            ((start + step).clamp(from, (from + room - side).max(from)), side as u32)
        }
    };
    let (x, w) = axis(r.x, r.w, dx, bounds.x, bounds.w);
    let (y, h) = axis(r.y, r.h, dy, bounds.y, bounds.h);
    Rect { x, y, w, h }
}

/// The part of `r` inside a `w`x`h` picture, or `None` when nothing is left.
pub fn clip(r: Rect, (w, h): (u32, u32)) -> Option<Rect> {
    let x0 = i64::from(r.x).clamp(0, i64::from(w));
    let y0 = i64::from(r.y).clamp(0, i64::from(h));
    let x1 = (i64::from(r.x) + i64::from(r.w)).clamp(0, i64::from(w));
    let y1 = (i64::from(r.y) + i64::from(r.h)).clamp(0, i64::from(h));
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: (x1 - x0) as u32,
        h: (y1 - y0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_steps_stay_on_the_screen() {
        let screen = Rect { x: -1080, y: -100, w: 1080, h: 600 };
        let r = Rect { x: -500, y: 0, w: 200, h: 100 };
        assert_eq!(nudge(r, (10, -10), false, screen), Rect { x: -490, y: -10, ..r });
        assert_eq!(nudge(r, (9000, 9000), false, screen), Rect { x: -200, y: 400, ..r });
        assert_eq!(nudge(r, (-9000, -9000), false, screen), Rect { x: -1080, y: -100, ..r });
        assert_eq!(nudge(r, (9000, -9000), true, screen), Rect { w: 500, h: MIN_SIDE, ..r });
    }

    #[test]
    fn odd_sizes_lose_one_pixel_instead_of_being_squeezed() {
        let r = Rect { x: 3, y: 5, w: 501, h: 301 };
        assert_eq!(trim(r), Rect { w: 500, h: 300, ..r });
        assert_eq!((even(r.w), even(r.h)), (500, 300));
        assert_eq!(trim(Rect { w: 33, h: 64, ..r }), Rect { w: 33, h: 64, ..r });
    }

    #[test]
    fn same_aspect_fills_everything() {
        assert_eq!(fit((3840, 2160), (1920, 1080)), Rect { x: 0, y: 0, w: 1920, h: 1080 });
    }

    #[test]
    fn different_aspect_is_letterboxed() {
        assert_eq!(fit((1000, 1000), (1920, 1080)), Rect { x: 420, y: 0, w: 1080, h: 1080 });
        assert_eq!(fit((4000, 1000), (1920, 1080)), Rect { x: 0, y: 300, w: 1920, h: 480 });
    }

    #[test]
    fn degenerate_sizes_do_not_panic() {
        for src in [(0, 0), (1, 100_000), (100_000, 1)] {
            let r = fit(src, (1920, 1080));
            assert!(r.w >= 1 && r.h >= 1 && r.w <= 1920 && r.h <= 1080);
        }
    }

    #[test]
    fn corners_in_any_order() {
        let r = Rect { x: -10, y: 5, w: 30, h: 15 };
        assert_eq!(from_corners((20, 5), (-10, 20)), r);
        assert_eq!(from_corners((-10, 20), (20, 5)), r);
    }

    #[test]
    fn clip_keeps_only_the_visible_part() {
        let r = Rect { x: -50, y: 1000, w: 200, h: 200 };
        assert_eq!(clip(r, (1920, 1080)), Some(Rect { x: 0, y: 1000, w: 150, h: 80 }));
        assert_eq!(clip(Rect { x: 5000, y: 0, w: 10, h: 10 }, (1920, 1080)), None);
        assert_eq!(clip(Rect { x: i32::MAX, y: 0, w: u32::MAX, h: 10 }, (1920, 1080)), None);
    }
}
