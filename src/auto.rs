//! Automatic recording settings: turns "what are you recording?" plus what the
//! machine can do into a resolution, frame rate and bitrate.

use crate::geometry::even;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Game,
    Normal,
    General,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Low,
    Medium,
    High,
}

/// What the machine can do, measured once at startup.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub hardware_encoder: bool,
    pub cpu_threads: usize,
}

impl Machine {
    /// Without a hardware encoder the CPU does the work, so 60 FPS needs many cores.
    fn handles_60(&self) -> bool {
        self.hardware_encoder || self.cpu_threads >= 12
    }
}

/// Values the user picked in the advanced section; `None` means automatic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overrides {
    pub fps: Option<u32>,
    pub quality: Option<Quality>,
}

/// Which extras a mode records unless the user changes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extras {
    pub system_audio: bool,
    pub microphone: bool,
    pub cursor: bool,
}

impl Mode {
    pub fn extras(self) -> Extras {
        Extras { system_audio: true, microphone: self == Mode::Normal, cursor: self != Mode::Game }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoPlan {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Average bits per second.
    pub bitrate: u32,
    /// Every pixel is stored as 2×2 pixels. H.264 keeps only one colour per
    /// 2×2 pixels, which smears icons and small text; doubled, each pixel of
    /// the screen has its own.
    pub sharp: bool,
}

impl VideoPlan {
    /// The size of the picture before doubling.
    pub fn size(&self) -> (u32, u32) {
        let n = if self.sharp { 2 } else { 1 };
        (self.width / n, self.height / n)
    }

    /// The same recording without doubled pixels.
    pub fn plain(self) -> Self {
        let (width, height) = self.size();
        let bitrate =
            if self.sharp { scale_rate(self.bitrate, 1.0 / SHARP_RATE) } else { self.bitrate };
        Self { width, height, bitrate, sharp: false, ..self }
    }
}

/// Doubled pixels are easy to compress: four times as many cost little more.
const SHARP_RATE: f64 = 1.6;

fn scale_rate(rate: u32, by: f64) -> u32 {
    (f64::from(rate) * by).min(MAX_RATE) as u32
}

const MAX_RATE: f64 = 100_000_000.0;

/// How many pictures of this size per second H.264 allows (level 5.2, the
/// highest that players and encoders commonly support).
fn max_fps((w, h): (u32, u32)) -> u32 {
    let blocks = w.div_ceil(16) * h.div_ceil(16);
    if blocks > 36_864 { 0 } else { 2_073_600 / blocks.max(1) }
}

/// H.264 hardware encoders stop at 4096 pixels per side.
const HARDWARE_MAX: (u32, u32) = (4096, 4096);
const SOFTWARE_MAX: (u32, u32) = (1920, 1088);
const PIXELS_1440P: u64 = 2560 * 1440;

pub fn plan(
    mode: Mode,
    machine: &Machine,
    source: (u32, u32),
    refresh_hz: u32,
    overrides: Overrides,
) -> VideoPlan {
    let max = if machine.hardware_encoder { HARDWARE_MAX } else { SOFTWARE_MAX };
    let (mut width, mut height) = shrink_to(source, max);
    // Very large screens: leave room for 60 pictures per second.
    while max_fps((width, height)) < 60 {
        (width, height) = shrink_to((width, height), (width.max(height) * 99 / 100, u32::MAX));
    }
    let pixels = u64::from(width) * u64::from(height);

    let automatic_fps = match mode {
        Mode::Normal => 30,
        Mode::Game | Mode::General if !machine.handles_60() || refresh_hz < 50 => 30,
        Mode::Game
            if machine.hardware_encoder
                && machine.cpu_threads >= 8
                && refresh_hz >= 119
                && pixels <= PIXELS_1440P =>
        {
            120
        }
        Mode::Game | Mode::General => 60,
    };
    let fps = overrides.fps.unwrap_or(automatic_fps).clamp(10, 120);
    let fps = if fps > max_fps((width, height)) { 60 } else { fps };

    let quality = overrides.quality.unwrap_or(match mode {
        Mode::Game => Quality::High,
        Mode::General | Mode::Normal => Quality::Medium,
    });
    let plan =
        VideoPlan { width, height, fps, bitrate: bitrate(pixels, fps, quality), sharp: false };
    let double = (width * 2, height * 2);
    if machine.hardware_encoder
        && (fps <= 30 || machine.cpu_threads >= 8)
        && double.0.max(double.1) <= HARDWARE_MAX.0
        && fps <= max_fps(double)
    {
        let bitrate = scale_rate(plan.bitrate, SHARP_RATE);
        return VideoPlan { width: double.0, height: double.1, bitrate, sharp: true, ..plan };
    }
    plan
}

/// Scales down to fit `max` in either orientation, keeping the aspect ratio.
fn shrink_to((w, h): (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    let (max_w, max_h) = if w >= h { max } else { (max.1, max.0) };
    let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h)).min(1.0);
    let fit = |v: u32| even((f64::from(v) * scale).round() as u32);
    (fit(w), fit(h))
}

fn bitrate(pixels: u64, fps: u32, quality: Quality) -> u32 {
    // Bits per pixel at 30 FPS. Extra frames are similar to their neighbours,
    // so they cost less than the first 30: the rate grows with fps^0.7.
    let bits_per_pixel = match quality {
        Quality::Low => 0.05,
        Quality::Medium => 0.10,
        Quality::High => 0.16,
    };
    let frames = 30.0 * (f64::from(fps) / 30.0).powf(0.7);
    (pixels as f64 * frames * bits_per_pixel).clamp(1_000_000.0, MAX_RATE) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRONG: Machine = Machine { hardware_encoder: true, cpu_threads: 12 };
    const WEAK: Machine = Machine { hardware_encoder: false, cpu_threads: 4 };
    const FHD: (u32, u32) = (1920, 1080);

    fn auto(mode: Mode, machine: &Machine, source: (u32, u32), hz: u32) -> VideoPlan {
        plan(mode, machine, source, hz, Overrides::default())
    }

    #[test]
    fn fps_follows_the_mode_on_a_strong_machine() {
        assert_eq!(auto(Mode::Game, &STRONG, FHD, 200).fps, 120);
        assert_eq!(auto(Mode::Game, &STRONG, FHD, 60).fps, 60);
        assert_eq!(auto(Mode::Game, &STRONG, (3840, 2160), 144).fps, 60);
        assert_eq!(auto(Mode::Normal, &STRONG, FHD, 200).fps, 30);
        assert_eq!(auto(Mode::General, &STRONG, FHD, 200).fps, 60);
    }

    #[test]
    fn weak_machine_gets_30_fps_and_at_most_1080p() {
        for mode in [Mode::Game, Mode::Normal, Mode::General] {
            let p = auto(mode, &WEAK, (3840, 2160), 144);
            assert_eq!((p.width, p.height, p.fps), (1920, 1080, 30));
        }
    }

    #[test]
    fn extras_match_the_mode() {
        assert_eq!(
            Mode::Normal.extras(),
            Extras { system_audio: true, microphone: true, cursor: true }
        );
        assert_eq!(
            Mode::Game.extras(),
            Extras { system_audio: true, microphone: false, cursor: false }
        );
        assert!(!Mode::General.extras().microphone && Mode::General.extras().cursor);
    }

    #[test]
    fn size_is_even_and_never_zero() {
        for source in [(1, 1), (333, 77), (1919, 1079), (0, 0)] {
            let p = auto(Mode::Normal, &STRONG, source, 60);
            assert!(p.size().0 >= 64 && p.size().1 >= 64, "{p:?}");
            assert_eq!((p.width % 2, p.height % 2), (0, 0));
        }
    }

    #[test]
    fn ultrawide_and_portrait_are_scaled_with_their_aspect() {
        let p = auto(Mode::Game, &STRONG, (5120, 1440), 60);
        assert_eq!((p.width, p.height), (4096, 1152));
        let p = auto(Mode::Normal, &WEAK, (2160, 3840), 60);
        assert_eq!((p.width, p.height), (1080, 1920));
    }

    #[test]
    fn desktop_recordings_keep_every_colour() {
        for mode in [Mode::General, Mode::Normal] {
            let p = auto(mode, &STRONG, FHD, 200);
            assert!(p.sharp);
            assert_eq!(((p.width, p.height), p.size()), ((3840, 2160), FHD));
            let plain = p.plain();
            assert_eq!((plain.width, plain.height, plain.sharp), (1920, 1080, false));
            assert!(plain.bitrate < p.bitrate);
        }
        // Too large, too fast, or too much work for the machine.
        assert!(!auto(Mode::General, &STRONG, (2560, 1440), 60).sharp);
        assert!(!auto(Mode::Game, &STRONG, FHD, 144).sharp);
        assert!(!auto(Mode::Normal, &WEAK, FHD, 60).sharp);
    }

    #[test]
    fn every_plan_stays_within_h264_limits() {
        let sizes = [FHD, (1920, 1200), (2560, 1440), (3840, 2160), (5120, 2880), (8000, 8000)];
        for (w, h) in sizes {
            for source in [(w, h), (h, w)] {
                for fps in [30, 60, 120] {
                    let o = Overrides { fps: Some(fps), quality: None };
                    let p = plan(Mode::General, &STRONG, source, 60, o);
                    assert!(p.fps <= max_fps((p.width, p.height)), "{source:?} {p:?}");
                    assert!(p.width.max(p.height) <= 4096, "{source:?} {p:?}");
                    assert!(p.fps == fps || (fps, p.fps) == (120, 60), "{source:?} {p:?}");
                }
            }
        }
    }

    #[test]
    fn overrides_win() {
        let o = Overrides { fps: Some(60), quality: Some(Quality::Low) };
        let p = plan(Mode::Normal, &STRONG, FHD, 60, o);
        assert_eq!(p.fps, 60);
        assert!(p.bitrate < auto(Mode::General, &STRONG, FHD, 60).bitrate);
    }

    #[test]
    fn bitrate_is_sensible_for_1080p() {
        let game = auto(Mode::Game, &STRONG, FHD, 144).bitrate;
        assert!((20_000_000..35_000_000).contains(&game), "{game}");
        let normal = auto(Mode::Normal, &STRONG, FHD, 144).plain().bitrate;
        assert!((4_000_000..9_000_000).contains(&normal), "{normal}");
    }
}
