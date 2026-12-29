//! Runs a recording from start to finished file on its own thread.

use crate::audio::{self, AudioKind, AudioShared};
use crate::auto::{Extras, Machine, Mode, Overrides, VideoPlan, plan};
use crate::capture::{Capture, Frame, Target};
use crate::clock::{MILLISECOND, Pacer, SECOND, Throttle, Timeline, now};
use crate::encoder::{Encoder, MediaFoundation};
use crate::geometry::{Rect, clip, trim};
use crate::gpu::{Converter, Gpu, missing};
use crate::mixer::{Mixer, RATE};
use crate::output::{self, MIN_FREE_BYTES};
use crate::system::monitor_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread,
    SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_ABOVE_NORMAL, TIMER_ALL_ACCESS,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

#[derive(Clone, Debug)]
pub struct Request {
    pub target: Target,
    /// Part of the target to record, relative to its top left corner.
    pub region: Option<Rect>,
    pub mode: Mode,
    pub extras: Extras,
    pub overrides: Overrides,
    pub machine: Machine,
    pub folder: PathBuf,
}

#[derive(Debug)]
pub enum Error {
    /// The output folder cannot be written.
    Folder(std::io::Error),
    DiskFull,
    /// The drive cannot hold a larger file (FAT32).
    FileLimit,
    /// The window or monitor is gone or shows nothing.
    SourceGone,
    Capture(windows::core::Error),
    Encoder(windows::core::Error),
    /// The file could not be completed and may not play; it is left in place.
    Unfinished(windows::core::Error),
    /// A bug: the recording thread stopped unexpectedly.
    Crashed,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Folder(e) => write!(f, "output folder: {e}"),
            Self::DiskFull => write!(f, "not enough disk space"),
            Self::FileLimit => write!(f, "the drive cannot hold a larger file"),
            Self::Unfinished(e) => write!(f, "the file is incomplete: {}", e.message()),
            Self::SourceGone => write!(f, "the recorded window or screen is gone"),
            Self::Capture(e) => write!(f, "capture: {} (0x{:08X})", e.message(), e.code().0),
            Self::Encoder(e) => write!(f, "encoder: {} (0x{:08X})", e.message(), e.code().0),
            Self::Crashed => write!(f, "the recording thread stopped unexpectedly"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug)]
pub enum Event {
    Started(VideoPlan),
    /// The machine could not keep up; recording goes on with fewer frames.
    FpsLowered(u32),
    /// Recording goes on without this sound source until it comes back.
    AudioProblem(AudioKind),
    /// Always the last event. `file` is set when there is a playable video,
    /// even if an error ended the recording early.
    Finished {
        file: Option<PathBuf>,
        error: Option<Error>,
    },
}

type SharedTimeline = Arc<Mutex<Option<Timeline>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running recording. Dropping it stops the recording and waits for the file.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    timeline: SharedTimeline,
    thread: Option<JoinHandle<()>>,
}

impl Recorder {
    /// `notify` is called on background threads.
    pub fn start(
        request: Request,
        notify: impl Fn(Event) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mic_muted = Arc::new(AtomicBool::new(false));
        let timeline = SharedTimeline::default();
        let job = Job {
            request,
            stop: stop.clone(),
            mic_muted: mic_muted.clone(),
            timeline: timeline.clone(),
            notify: Arc::new(notify),
        };
        let thread = thread::Builder::new().name("recorder".into()).spawn(move || {
            let notify = job.notify.clone();
            let (file, error) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run()))
                    .unwrap_or((None, Some(Error::Crashed)));
            notify(Event::Finished { file, error });
        })?;
        Ok(Self { stop, mic_muted, timeline, thread: Some(thread) })
    }

    /// Asks the recording to end; [`Event::Finished`] follows.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Pauses or resumes; returns whether it is paused now.
    pub fn toggle_pause(&self) -> bool {
        let mut guard = lock(&self.timeline);
        let Some(t) = guard.as_mut() else { return false };
        if t.is_paused() {
            t.resume(now())
        } else {
            t.pause(now())
        }
        t.is_paused()
    }

    pub fn mute_microphone(&self, mute: bool) {
        self.mic_muted.store(mute, Ordering::Relaxed);
    }

    pub fn elapsed(&self) -> Duration {
        let ticks = lock(&self.timeline).as_ref().map_or(0, |t| t.elapsed(now()));
        Duration::from_nanos(ticks.max(0) as u64 * 100)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Job {
    request: Request,
    stop: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    timeline: SharedTimeline,
    notify: Arc<dyn Fn(Event) + Send + Sync>,
}

/// COM for this thread, plus "do not sleep while recording".
struct ThreadSetup {
    com: bool,
}

impl ThreadSetup {
    fn new() -> Self {
        // SAFETY: undone on the same thread in Drop.
        unsafe {
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            Self { com }
        }
    }
}

impl Drop for ThreadSetup {
    fn drop(&mut self) {
        // SAFETY: see `new`.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
            if self.com {
                CoUninitialize();
            }
        }
    }
}

/// Sleeps with sub-millisecond precision where Windows supports it.
struct Timer(Option<HANDLE>);

impl Timer {
    fn new() -> Self {
        // SAFETY: an unnamed timer without special security.
        Self(unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()
        })
    }

    fn sleep(&self, ticks: i64) {
        let ticks = ticks.clamp(1, SECOND / 10);
        if let Some(h) = self.0 {
            // SAFETY: the handle is valid until Drop. Negative means relative time.
            unsafe {
                if SetWaitableTimer(h, &-ticks, 0, None, None, false).is_ok() {
                    WaitForSingleObject(h, 200);
                    return;
                }
            }
        }
        thread::sleep(Duration::from_nanos(ticks as u64 * 100));
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: closed exactly once.
            let _ = unsafe { CloseHandle(h) };
        }
    }
}

/// Audio threads; stopped and joined on drop.
struct AudioThreads {
    shared: Arc<AudioShared>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for AudioThreads {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// How long audio may arrive late before its place in the file is written.
const AUDIO_DELAY: i64 = 300 * MILLISECOND;
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
/// A longer gap means the computer was asleep; it is cut out of the video.
const SLEEP_GAP: i64 = 5 * SECOND;

/// What to try, best first, and whether it needs a hardware encoder.
fn plans(r: &Request, source: (u32, u32), refresh: u32) -> Vec<(VideoPlan, bool)> {
    let make = |machine: &Machine| plan(r.mode, machine, source, refresh, r.overrides);
    let mut list = Vec::new();
    if r.machine.hardware_encoder {
        let best = make(&r.machine);
        list.push((best, true));
        if best.sharp {
            list.push((best.plain(), true));
        }
    }
    list.push((make(&Machine { hardware_encoder: false, ..r.machine }), false));
    list
}

fn audio_frames(ticks: i64) -> i64 {
    (i128::from(ticks) * i128::from(RATE) / i128::from(SECOND)) as i64
}

impl Job {
    fn run(self) -> (Option<PathBuf>, Option<Error>) {
        let _setup = ThreadSetup::new();
        let path = match output::reserve(&self.request.folder, &output::file_stem()) {
            Ok(p) => p,
            Err(e) => return (None, Some(Error::Folder(e))),
        };
        match self.record(&path) {
            Ok(None) => (Some(path), None),
            Ok(Some(ended_by)) => (Some(path), Some(ended_by)),
            Err(e) => {
                // Clean up after a failed start. Once pictures were written the file
                // stays, because repair tools may still rescue it.
                if lock(&self.timeline).is_none() {
                    let _ = std::fs::remove_file(&path);
                }
                (None, Some(e))
            }
        }
    }

    /// `Ok(Some(error))` means: ended early, but the file is fine.
    fn record(&self, path: &Path) -> Result<Option<Error>, Error> {
        let r = &self.request;
        if output::free_space(&r.folder).is_some_and(|b| b < MIN_FREE_BYTES) {
            return Err(Error::DiskFull);
        }
        let _mf = MediaFoundation::start().map_err(Error::Encoder)?;
        let gpu = Gpu::new().map_err(Error::Capture)?;
        let refresh = monitor_of(r.target).map_or(60, |m| m.refresh_hz);

        let settings = |source| plans(r, source, refresh);
        // The rate does not depend on the exact size, so a guess is fine for the capture.
        let capture =
            Capture::start(&gpu, r.target, r.extras.cursor, settings((1920, 1080))[0].0.fps)
                .map_err(Error::Capture)?;
        let area = match r.region {
            Some(region) => clip(region, capture.size()).ok_or(Error::SourceGone)?,
            None => Rect { x: 0, y: 0, w: capture.size().0, h: capture.size().1 },
        };

        let sources: Vec<AudioKind> = [
            (r.extras.system_audio, AudioKind::System),
            (r.extras.microphone, AudioKind::Microphone),
        ]
        .into_iter()
        .filter_map(|(wanted, kind)| wanted.then_some(kind))
        .collect();
        let mut opened = Err(missing());
        for (plan, hardware) in settings((area.w, area.h)) {
            if plan.sharp && !gpu.can_paint() {
                continue;
            }
            opened = Encoder::create(path, &plan, &gpu, hardware, !sources.is_empty())
                .map(|encoder| (encoder, plan));
            if opened.is_ok() {
                break;
            }
        }
        let (encoder, plan) = opened.map_err(Error::Encoder)?;
        let converter = Converter::new(&gpu, &plan).map_err(Error::Capture)?;
        let audio = self.start_audio(&sources);
        let first = self.first_frame(&capture)?;

        *lock(&self.timeline) = Some(Timeline::new(now()));
        (self.notify)(Event::Started(plan));
        let pacer = Pacer::new(plan.fps);
        let mut session = Session { job: self, capture, encoder, converter, audio, pacer };
        let ended_by = session.run(first, path, plan.fps).err();
        let finished = session.finish();
        // The timeline stops so that `elapsed` does not run on.
        if let Some(t) = lock(&self.timeline).as_mut() {
            t.pause(now());
        }
        match (finished, ended_by) {
            (Ok(()), ended_by) => Ok(ended_by),
            (Err(e), _) => Err(Error::Unfinished(e)),
        }
    }

    fn start_audio(&self, sources: &[AudioKind]) -> Option<AudioThreads> {
        if sources.is_empty() {
            return None;
        }
        let shared = Arc::new(AudioShared {
            mixer: Mutex::new(Mixer::new(sources.len())),
            timeline: self.timeline.clone(),
            stop: AtomicBool::new(false),
            mic_muted: self.mic_muted.clone(),
        });
        let mut threads = Vec::new();
        for (index, &kind) in sources.iter().enumerate() {
            let notify = self.notify.clone();
            let report = move |kind| notify(Event::AudioProblem(kind));
            match audio::spawn(kind, index, shared.clone(), report) {
                Ok(t) => threads.push(t),
                Err(_) => (self.notify)(Event::AudioProblem(kind)),
            }
        }
        Some(AudioThreads { shared, threads })
    }

    fn first_frame(&self, capture: &Capture) -> Result<Frame, Error> {
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        loop {
            if let Some(f) = capture.take() {
                return Ok(f);
            }
            if capture.is_closed() || Instant::now() > deadline {
                return Err(Error::SourceGone);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

struct Session<'a> {
    job: &'a Job,
    capture: Capture,
    encoder: Encoder,
    converter: Converter,
    audio: Option<AudioThreads>,
    pacer: Pacer,
}

impl Session<'_> {
    /// Records until stopped. An error means the recording had to end early.
    fn run(&mut self, first: Frame, path: &Path, fps: u32) -> Result<(), Error> {
        let timer = Timer::new();
        let size_limit = output::size_limit(&self.job.request.folder);
        let mut frame = first;
        let mut throttle = Throttle::new(fps);
        let mut last_check = Instant::now();

        while !self.job.stop.load(Ordering::Relaxed) {
            if last_check.elapsed() > Duration::from_millis(500) {
                last_check = Instant::now();
                if self.capture.is_closed() {
                    return Err(Error::SourceGone);
                }
                let size = || std::fs::metadata(path).map_or(0, |m| m.len());
                if size_limit.is_some_and(|limit| size() > limit) {
                    return Err(Error::FileLimit);
                }
                let free = output::free_space(&self.job.request.folder);
                if free.is_some_and(|b| b < MIN_FREE_BYTES) {
                    return Err(Error::DiskFull);
                }
            }
            let Some(elapsed) = self.elapsed() else {
                timer.sleep(20 * MILLISECOND);
                continue;
            };
            let wait = self.pacer.next() - elapsed;
            if wait > 0 {
                timer.sleep(wait);
                continue;
            }

            if let Some(newer) = self.capture.take() {
                frame = newer;
            }
            // Without a new picture the last one is written again: a constant
            // frame rate keeps video editors happy.
            let encoded = self.write_frame(&frame)?;
            let missed = self.pacer.advance(elapsed) + u32::from(!encoded);
            if let Some(fps) = throttle.report(encoded.into(), missed) {
                self.pacer.set_fps(fps);
                (self.job.notify)(Event::FpsLowered(fps));
            }
            self.write_audio(elapsed - AUDIO_DELAY)?;
        }
        Ok(())
    }

    /// Video length so far, or `None` while paused.
    fn elapsed(&self) -> Option<i64> {
        let mut guard = lock(&self.job.timeline);
        let t = guard.as_mut()?;
        if t.is_paused() {
            return None;
        }
        let at = now();
        let gap = t.elapsed(at) - self.pacer.next();
        if gap > SLEEP_GAP {
            t.pause(at - gap);
            t.resume(at);
        }
        Some(t.elapsed(at))
    }

    /// Returns false when the encoder is too far behind to take the picture.
    fn write_frame(&mut self, frame: &Frame) -> Result<bool, Error> {
        let Some(picture) = self.encoder.picture().map_err(Error::Encoder)? else {
            return Ok(false);
        };
        let area = match self.job.request.region {
            // Never fall back to the whole screen: the user chose what may be seen.
            // After a change of resolution the same place shows something else.
            Some(region) => clip(region, frame.size)
                .filter(|_| frame.size == self.capture.size())
                .ok_or(Error::SourceGone)?,
            None => Rect { x: 0, y: 0, w: frame.size.0.max(1), h: frame.size.1.max(1) },
        };
        let texture = frame.texture().map_err(Error::Capture)?;
        self.converter
            .convert(&texture, trim(area), &picture.texture, picture.slice)
            .map_err(Error::Capture)?;
        self.encoder
            .write_video(picture, self.pacer.next(), self.pacer.frame_len())
            .map_err(Error::Encoder)?;
        Ok(true)
    }

    fn write_audio(&self, until: i64) -> Result<(), Error> {
        let Some(audio) = &self.audio else { return Ok(()) };
        let (position, samples) = {
            let mut mixer = lock(&audio.shared.mixer);
            (mixer.cursor(), mixer.pop(audio_frames(until)))
        };
        self.encoder.write_audio(position, &samples).map_err(Error::Encoder)
    }

    fn finish(self) -> windows::core::Result<()> {
        let elapsed = lock(&self.job.timeline).as_ref().map_or(0, |t| t.elapsed(now()));
        // The computer may just have woken up: without the limit, the time asleep
        // would be written as hours of silence, all of it held in memory.
        let end = elapsed.min(self.pacer.next());
        if self.audio.is_some() {
            // Let the last sounds arrive.
            thread::sleep(Duration::from_millis(60));
            let _ = self.write_audio(end);
        }
        let Self { capture, encoder, audio, .. } = self;
        drop(audio);
        drop(capture);
        encoder.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(hardware_encoder: bool) -> Request {
        Request {
            target: Target::Monitor(0),
            region: None,
            mode: Mode::General,
            extras: Mode::General.extras(),
            overrides: Overrides::default(),
            machine: Machine { hardware_encoder, cpu_threads: 12 },
            folder: PathBuf::new(),
        }
    }

    #[test]
    fn the_software_encoder_never_gets_a_plan_made_for_the_graphics_card() {
        let list = plans(&request(true), (3840, 2160), 60);
        let sizes: Vec<_> = list.iter().map(|(p, hw)| (p.width, p.height, *hw)).collect();
        assert_eq!(sizes, [(3840, 2160, true), (1920, 1080, false)]);

        let list = plans(&request(true), (1920, 1080), 60);
        let kinds: Vec<_> = list.iter().map(|(p, hw)| (p.width, p.sharp, *hw)).collect();
        assert_eq!(kinds, [(3840, true, true), (1920, false, true), (1920, false, false)]);

        assert!(plans(&request(false), (1920, 1080), 60).iter().all(|(p, hw)| !hw && !p.sharp));
    }
}
