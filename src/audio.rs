//! System sound and microphone capture with WASAPI.

use crate::clock::{MILLISECOND, SECOND, Timeline, now};
use crate::mixer::{CHANNELS, Mixer, RATE};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioKind {
    System,
    Microphone,
}

/// State the audio threads share with the recorder.
pub struct AudioShared {
    pub mixer: Mutex<Mixer>,
    /// `None` until the first picture is recorded; audio before that is dropped.
    pub timeline: Arc<Mutex<Option<Timeline>>>,
    pub stop: AtomicBool,
    pub mic_muted: Arc<AtomicBool>,
}

const POLL: Duration = Duration::from_millis(15);
const RETRY: Duration = Duration::from_secs(1);
const DEVICE_CHECK: Duration = Duration::from_secs(2);

/// Records `kind` into mixer source `index` until `shared.stop`. Survives
/// unplugged and changed devices. `on_problem` runs once if the device cannot be used.
pub fn spawn(
    kind: AudioKind,
    index: usize,
    shared: Arc<AudioShared>,
    on_problem: impl Fn(AudioKind) + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new().name(format!("audio-{kind:?}")).spawn(move || {
        // SAFETY: balanced with CoUninitialize below; no COM object outlives `run`.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut reported = false;
        while !shared.stop.load(Ordering::Relaxed) {
            if run(kind, index, &shared).is_err() {
                if !reported {
                    reported = true;
                    on_problem(kind);
                }
                let until = Instant::now() + RETRY;
                while Instant::now() < until && !shared.stop.load(Ordering::Relaxed) {
                    thread::sleep(POLL);
                }
            }
        }
        if com.is_ok() {
            // SAFETY: see above.
            unsafe { CoUninitialize() };
        }
    })
}

fn default_device(kind: AudioKind, all: &IMMDeviceEnumerator) -> Result<(IMMDevice, String)> {
    let flow = match kind {
        AudioKind::System => eRender,
        AudioKind::Microphone => eCapture,
    };
    // SAFETY: the id string is copied and then freed exactly once.
    unsafe {
        let device = all.GetDefaultAudioEndpoint(flow, eConsole)?;
        let raw = device.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.as_ptr() as _));
        Ok((device, id))
    }
}

/// Returns `Ok` when asked to stop or when the default device changed.
fn run(kind: AudioKind, index: usize, shared: &AudioShared) -> Result<()> {
    let block = (CHANNELS * size_of::<f32>()) as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * u32::from(block),
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    // Windows converts from whatever the device uses to 48 kHz stereo float.
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if kind == AudioKind::System {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    // SAFETY: `format` outlives Initialize.
    let (all, id, client, capture) = unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let (device, id) = default_device(kind, &all)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200 * MILLISECOND, 0, &format, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        (all, id, client, capture)
    };

    let mut last_check = Instant::now();
    let result = loop {
        if shared.stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        if let Err(e) = drain(kind, index, shared, &capture) {
            break Err(e);
        }
        if last_check.elapsed() > DEVICE_CHECK {
            last_check = Instant::now();
            match default_device(kind, &all) {
                Ok((_, current)) if current == id => {}
                Ok(_) => break Ok(()),
                Err(e) => break Err(e),
            }
        }
        thread::sleep(POLL);
    };
    // SAFETY: plain COM call.
    let _ = unsafe { client.Stop() };
    result
}

fn drain(
    kind: AudioKind,
    index: usize,
    shared: &AudioShared,
    capture: &IAudioCaptureClient,
) -> Result<()> {
    // SAFETY: GetBuffer returns `frames` frames in the format given to
    // Initialize; they are only read before the matching ReleaseBuffer.
    unsafe {
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags, mut time) = (std::ptr::null_mut(), 0, 0, 0u64);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut time))?;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let muted = kind == AudioKind::Microphone && shared.mic_muted.load(Ordering::Relaxed);
            if !silent && !muted && !data.is_null() && frames > 0 {
                let bad_time = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0;
                let at = if bad_time || time == 0 {
                    now() - i64::from(frames) * SECOND / i64::from(RATE)
                } else {
                    time as i64
                };
                let media = shared
                    .timeline
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .and_then(|t| t.to_media(at));
                if let Some(media) = media {
                    let samples =
                        std::slice::from_raw_parts(data as *const f32, frames as usize * CHANNELS);
                    let position = media * i64::from(RATE) / SECOND;
                    shared
                        .mixer
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(index, position, samples);
                }
            }
            capture.ReleaseBuffer(frames)?;
        }
    }
    Ok(())
}
