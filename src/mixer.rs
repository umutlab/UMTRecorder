//! Mixes the audio sources into one 48 kHz stereo track.
//!
//! Every packet carries its position in the video. Sources may stay silent
//! (Windows sends nothing while no sound is playing); the gaps become silence.

use std::collections::VecDeque;

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

/// Packets this close to the expected position are treated as continuous, so
/// small timestamp jitter does not cause clicks.
const JITTER: i64 = RATE as i64 / 20;
/// Bounds the memory a source with broken timestamps can use.
const MAX_AHEAD: i64 = RATE as i64 * 5;

#[derive(Default)]
struct Source {
    /// Interleaved samples; the front is at `Mixer::cursor`.
    samples: VecDeque<f32>,
    expected: Option<i64>,
}

pub struct Mixer {
    sources: Vec<Source>,
    /// Frames already handed out.
    cursor: i64,
}

impl Mixer {
    pub fn new(sources: usize) -> Self {
        Self { sources: (0..sources).map(|_| Source::default()).collect(), cursor: 0 }
    }

    /// Adds interleaved stereo samples that start at frame `position`.
    pub fn push(&mut self, source: usize, position: i64, samples: &[f32]) {
        let cursor = self.cursor;
        let Some(source) = self.sources.get_mut(source) else { return };
        let frames = (samples.len() / CHANNELS) as i64;
        let start = match source.expected {
            Some(e) if (e - position).abs() <= JITTER => e,
            _ => position,
        };
        if start - cursor > MAX_AHEAD {
            return;
        }
        source.expected = Some(start + frames);

        // Whatever is before the cursor was already written; too late for it.
        let skip = (cursor - start).clamp(0, frames);
        let at = (start + skip - cursor).max(0) as usize * CHANNELS;
        let samples = &samples[skip as usize * CHANNELS..frames as usize * CHANNELS];
        let end = at + samples.len();
        if source.samples.len() < end {
            source.samples.resize(end, 0.0);
        }
        for (slot, s) in source.samples.range_mut(at..end).zip(samples) {
            *slot = if s.is_finite() { *s } else { 0.0 };
        }
    }

    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    /// Takes everything up to frame `until` as 16-bit samples.
    pub fn pop(&mut self, until: i64) -> Vec<i16> {
        let len = (until - self.cursor).max(0) as usize * CHANNELS;
        let mut mix = vec![0f32; len];
        for source in &mut self.sources {
            let n = source.samples.len().min(len);
            for (m, s) in mix.iter_mut().zip(source.samples.drain(..n)) {
                *m += s;
            }
        }
        self.cursor = self.cursor.max(until);
        mix.into_iter().map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(value: f32, frames: usize) -> Vec<f32> {
        vec![value; frames * CHANNELS]
    }

    #[test]
    fn silence_when_nothing_arrives() {
        let mut m = Mixer::new(1);
        assert_eq!(m.pop(100), vec![0; 200]);
        assert_eq!(m.cursor(), 100);
        assert!(m.pop(50).is_empty());
        assert_eq!(m.cursor(), 100);
    }

    #[test]
    fn gaps_become_silence() {
        let mut m = Mixer::new(1);
        m.push(0, 10_000, &stereo(0.5, 10));
        let out = m.pop(10_010);
        assert!(out[..20_000].iter().all(|&s| s == 0));
        assert!(out[20_000..].iter().all(|&s| s > 16_000));
    }

    #[test]
    fn small_jitter_stays_continuous() {
        let mut m = Mixer::new(1);
        m.push(0, 0, &stereo(0.5, 480));
        m.push(0, 500, &stereo(0.5, 480)); // 20 frames late by its timestamp
        m.push(0, 940, &stereo(0.5, 480)); // 20 frames early
        assert!(m.pop(1440).iter().all(|&s| s > 16_000));
    }

    #[test]
    fn sources_add_up_and_clip() {
        let mut m = Mixer::new(2);
        m.push(0, 0, &stereo(0.8, 10));
        m.push(1, 0, &stereo(0.8, 10));
        assert!(m.pop(10).iter().all(|&s| s == i16::MAX));
        m.push(0, 10, &stereo(-0.8, 10));
        m.push(1, 10, &stereo(-0.8, 10));
        assert!(m.pop(20).iter().all(|&s| s == -i16::MAX));
    }

    #[test]
    fn late_samples_are_dropped_not_shifted() {
        let mut m = Mixer::new(1);
        m.pop(100);
        m.push(0, 90, &stereo(0.5, 20));
        let out = m.pop(120);
        assert!(out[..20].iter().all(|&s| s > 16_000));
        assert!(out[20..].iter().all(|&s| s == 0));
    }

    #[test]
    fn hostile_input_is_harmless() {
        let mut m = Mixer::new(1);
        m.push(7, 0, &stereo(1.0, 1));
        m.push(0, i64::MAX / 4, &stereo(1.0, 1));
        m.push(0, -500, &stereo(1.0, 1));
        m.push(0, 0, &[f32::NAN, f32::INFINITY, 0.1]);
        assert_eq!(m.pop(2), vec![0; 4]);
    }
}
