//! Time keeping. All times are in 100 ns ticks, the unit Media Foundation,
//! WASAPI and Windows Graphics Capture share.

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const SECOND: i64 = 10_000_000;
pub const MILLISECOND: i64 = 10_000;

/// The current performance counter in ticks.
pub fn now() -> i64 {
    let (mut count, mut freq) = (0i64, 0i64);
    // SAFETY: both pointers are valid; these calls cannot fail since Windows XP.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    (i128::from(count) * i128::from(SECOND) / i128::from(freq.max(1))) as i64
}

/// Maps clock time to time in the video, cutting out the pauses.
#[derive(Debug)]
pub struct Timeline {
    start: i64,
    pauses: Vec<(i64, i64)>,
    paused_at: Option<i64>,
}

impl Timeline {
    pub fn new(start: i64) -> Self {
        Self { start, pauses: Vec::new(), paused_at: None }
    }

    pub fn pause(&mut self, at: i64) {
        self.paused_at.get_or_insert(at);
    }

    pub fn resume(&mut self, at: i64) {
        if let Some(from) = self.paused_at.take() {
            self.pauses.push((from, at.max(from)));
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Video length at clock time `at`; stands still while paused.
    pub fn elapsed(&self, at: i64) -> i64 {
        let at = self.paused_at.map_or(at, |p| at.min(p));
        let cut: i64 = self.pauses.iter().map(|&(from, to)| (at.min(to) - from).max(0)).sum();
        (at - self.start - cut).max(0)
    }

    /// Video time of something that happened at `at`, or `None` if it was not recorded.
    pub fn to_media(&self, at: i64) -> Option<i64> {
        let hidden = at < self.start
            || self.paused_at.is_some_and(|p| at >= p)
            || self.pauses.iter().any(|&(from, to)| at >= from && at < to);
        (!hidden).then(|| self.elapsed(at))
    }
}

/// Hands out evenly spaced frame times and skips the ones that were missed.
#[derive(Debug)]
pub struct Pacer {
    base: i64,
    index: i64,
    fps: u32,
}

impl Pacer {
    pub fn new(fps: u32) -> Self {
        Self { base: 0, index: 0, fps: fps.max(1) }
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Video time of the next frame. Computed from the index so that 1/60 s
    /// does not accumulate rounding errors.
    pub fn next(&self) -> i64 {
        self.base + self.index * SECOND / i64::from(self.fps)
    }

    pub fn frame_len(&self) -> i64 {
        SECOND / i64::from(self.fps)
    }

    /// Moves past the current frame. Frames already over by `elapsed` are
    /// skipped; returns how many.
    pub fn advance(&mut self, elapsed: i64) -> u32 {
        self.index += 1;
        let late = (elapsed - self.next()) / self.frame_len();
        let skipped = late.clamp(0, i64::from(u32::MAX));
        self.index += skipped;
        skipped as u32
    }

    pub fn set_fps(&mut self, fps: u32) {
        *self = Self { base: self.next(), index: 0, fps: fps.max(1) };
    }
}

/// Lowers the frame rate when the machine keeps missing frames.
#[derive(Debug)]
pub struct Throttle {
    fps: u32,
    good: u32,
    missed: u32,
}

impl Throttle {
    const WINDOW_SECONDS: u32 = 2;
    const MIN_FPS: u32 = 15;

    pub fn new(fps: u32) -> Self {
        Self { fps, good: 0, missed: 0 }
    }

    /// Reports one encoded frame and the frames missed around it. Returns the
    /// new frame rate when more than 10 % of the last two seconds was missed.
    pub fn report(&mut self, encoded: u32, missed: u32) -> Option<u32> {
        self.good = self.good.saturating_add(encoded);
        self.missed = self.missed.saturating_add(missed);
        let total = self.good.saturating_add(self.missed);
        if total < self.fps * Self::WINDOW_SECONDS {
            return None;
        }
        let overloaded = self.missed > total / 10;
        (self.good, self.missed) = (0, 0);
        if !overloaded || self.fps <= Self::MIN_FPS {
            return None;
        }
        self.fps = (self.fps / 2).max(Self::MIN_FPS);
        Some(self.fps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_moves_forward() {
        let a = now();
        assert!(a > 0 && now() >= a);
    }

    #[test]
    fn pauses_are_cut_out() {
        let mut t = Timeline::new(100);
        assert_eq!(t.to_media(99), None);
        assert_eq!(t.to_media(150), Some(50));
        t.pause(200);
        t.pause(210); // pressing pause twice changes nothing
        assert!(t.is_paused());
        assert_eq!(t.elapsed(500), 100);
        assert_eq!(t.to_media(250), None);
        t.resume(300);
        assert_eq!(t.to_media(300), Some(100));
        assert_eq!(t.to_media(350), Some(150));
        // Late audio from before the pause still lands in the right place.
        assert_eq!(t.to_media(190), Some(90));
        assert_eq!(t.to_media(250), None);
    }

    #[test]
    fn resume_without_pause_is_harmless() {
        let mut t = Timeline::new(0);
        t.resume(50);
        assert_eq!(t.elapsed(80), 80);
    }

    #[test]
    fn pacer_does_not_drift() {
        let mut p = Pacer::new(60);
        for _ in 0..60 * 3600 {
            assert_eq!(p.advance(0), 0);
        }
        assert_eq!(p.next(), 3600 * SECOND);
    }

    #[test]
    fn pacer_skips_missed_frames() {
        let mut p = Pacer::new(10);
        assert_eq!(p.advance(SECOND), 9);
        assert_eq!(p.next(), SECOND);
        p.set_fps(5);
        assert_eq!(p.next(), SECOND);
        p.advance(SECOND);
        assert_eq!(p.next(), SECOND + SECOND / 5);
    }

    #[test]
    fn throttle_halves_under_load_and_stops_at_the_minimum() {
        let mut t = Throttle::new(120);
        let mut seen = Vec::new();
        for _ in 0..2000 {
            seen.extend(t.report(1, 1));
        }
        assert_eq!(seen, [60, 30, 15]);
    }

    #[test]
    fn throttle_ignores_a_short_hiccup() {
        let mut t = Throttle::new(60);
        assert_eq!(t.report(1, 5), None);
        for _ in 0..1000 {
            assert_eq!(t.report(1, 0), None);
        }
    }
}
