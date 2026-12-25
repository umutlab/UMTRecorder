//! Command line check of the recording engine, without the user interface.
//!
//! ```text
//! cargo run --release --example record -- [game|normal|general] [options]
//!   --seconds N     length (default 5)
//!   --software      use the software encoder
//!   --fps N         fixed frame rate
//!   --window TEXT   record the window whose title contains TEXT
//!   --region X,Y,W,H
//!   --pause         pause for two seconds in the middle
//!   --out DIR       output folder (default: temp folder)
//! cargo run --release --example record -- probe FILE
//! cargo run --release --example record -- frame FILE SECOND OUT.bmp
//!                                               (or OUT.nv12: the stored planes)
//! cargo run --release --example record -- big DIR    writes a file over 4 GB
//! ```

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use umt_recorder::auto::{Mode, Overrides, VideoPlan};
use umt_recorder::encoder::{Encoder, MediaFoundation};
use umt_recorder::geometry::Rect;
use umt_recorder::gpu::Gpu;
use umt_recorder::recorder::{Event, Recorder, Request};
use umt_recorder::system;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::HSTRING;

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn main() -> Outcome {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(Path::new(args.get(1).ok_or("probe needs a file")?)),
        Some("frame") => {
            let [_, file, second, out] = &args[..] else {
                return Err("frame FILE SECOND OUT".into());
            };
            save_frame(Path::new(file), second.parse()?, Path::new(out))
        }
        Some("big") => big(Path::new(args.get(1).ok_or("big needs a folder")?)),
        _ => record(&args),
    }
}

fn record(args: &[String]) -> Outcome {
    let value = |name: &str| {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
    };
    let flag = |name: &str| args.iter().any(|a| a == name);
    let mode = match args.first().map(String::as_str) {
        Some("game") => Mode::Game,
        Some("normal") => Mode::Normal,
        _ => Mode::General,
    };
    let seconds: u64 = value("--seconds").unwrap_or("5").parse()?;
    let mut machine = system::machine();
    if flag("--software") {
        machine.hardware_encoder = false;
    }
    println!("{machine:?}");
    let target = match value("--window") {
        Some(text) => {
            let w = system::windows().into_iter().find(|w| w.title.contains(text));
            umt_recorder::capture::Target::Window(w.ok_or("no such window")?.handle)
        }
        None => system::monitors().first().ok_or("no monitor")?.target(),
    };
    let region = match value("--region") {
        Some(text) => {
            let n = text.split(',').map(str::parse).collect::<Result<Vec<i32>, _>>()?;
            let [x, y, w, h] = n[..] else { return Err("--region X,Y,W,H".into()) };
            Some(Rect { x, y, w: w.try_into()?, h: h.try_into()? })
        }
        None => None,
    };
    let fps = value("--fps").map(str::parse).transpose()?;
    let request = Request {
        target,
        region,
        mode,
        extras: mode.extras(),
        overrides: Overrides { fps, quality: None },
        machine,
        folder: value("--out")
            .map_or_else(|| std::env::temp_dir().join("umt-check"), PathBuf::from),
    };

    let (tx, rx) = mpsc::channel();
    let recorder = Recorder::start(request, move |e| {
        let _ = tx.send(e);
    })?;
    let mut deadline = None;
    let mut paused = !flag("--pause");
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Event::Finished { file, error }) => {
                if let Some(e) = &error {
                    println!("ended by: {e}");
                }
                return probe(&file.ok_or("no file")?);
            }
            Ok(event) => {
                println!("{event:?}");
                if matches!(event, Event::Started(_)) {
                    deadline = Some(Instant::now() + Duration::from_secs(seconds));
                }
            }
            Err(_) if recorder.elapsed() > Duration::from_secs(seconds / 2) && !paused => {
                paused = true;
                recorder.toggle_pause();
                std::thread::sleep(Duration::from_secs(2));
                recorder.toggle_pause();
                deadline = deadline.map(|d| d + Duration::from_secs(2));
            }
            Err(_) if deadline.is_some_and(|d| Instant::now() > d) => recorder.stop(),
            Err(_) => {}
        }
    }
}

/// Decodes the file and prints what is really in it.
fn probe(file: &Path) -> Outcome {
    // SAFETY: COM calls on objects created here.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _mf = MediaFoundation::start()?;
        println!("{} ({} bytes)", file.display(), std::fs::metadata(file)?.len());
        for (name, stream) in [
            ("video", MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32),
            ("audio", MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32),
        ] {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file.as_os_str()), None)?;
            let Ok(kind) = reader.GetCurrentMediaType(stream) else {
                println!("{name}: none");
                continue;
            };
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream, true)?;
            let is_audio = name == "audio";
            if is_audio {
                let pcm = MFCreateMediaType()?;
                pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                reader.SetCurrentMediaType(stream, None, &pcm)?;
            }
            let mut loud: Vec<(i64, i16)> = Vec::new();
            let (mut count, mut first, mut last, mut max_gap, mut keys) =
                (0u64, None, 0i64, 0i64, 0);
            loop {
                let (mut flags, mut time, mut sample) = (0, 0, None);
                reader.ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
                if let Some(sample) = sample {
                    if first.is_none() {
                        first = Some(time);
                    } else {
                        max_gap = max_gap.max(time - last);
                    }
                    keys += u32::from(sample.GetUINT32(&MFSampleExtension_CleanPoint) == Ok(1));
                    last = time;
                    count += 1;
                    if is_audio {
                        let buffer = sample.ConvertToContiguousBuffer()?;
                        let (mut data, mut len) = (std::ptr::null_mut(), 0);
                        buffer.Lock(&mut data, None, Some(&mut len))?;
                        let pcm = std::slice::from_raw_parts(data.cast::<i16>(), len as usize / 2);
                        let peak = pcm.iter().map(|s| s.saturating_abs()).max().unwrap_or(0);
                        buffer.Unlock()?;
                        if peak > 300 {
                            loud.push((time, peak));
                        }
                    }
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
            let first = first.unwrap_or(0);
            let span = (last - first) as f64 / 1e7;
            print!(
                "{name}: {count} samples, {first} to {last} ({span:.3} s), {:.2}/s, longest gap {:.1} ms",
                (count.max(1) - 1) as f64 / span.max(0.001),
                max_gap as f64 / 1e4
            );
            if let Ok(size) = kind.GetUINT64(&MF_MT_FRAME_SIZE) {
                print!(", {}x{}, {keys} key frames", size >> 32, size as u32);
            }
            if let (Some(a), Some(b)) = (loud.first(), loud.last()) {
                let peak = loud.iter().map(|l| l.1).max().unwrap_or(0);
                print!(
                    ", sound from {:.2} s to {:.2} s, peak {peak}",
                    a.0 as f64 / 1e7,
                    b.0 as f64 / 1e7
                );
            }
            println!();
        }
    }
    Ok(())
}

/// Saves one picture as a BMP so that a person can look at it, or as the plain
/// NV12 planes when `out` ends in `.nv12`.
fn save_frame(file: &Path, second: f64, out: &Path) -> Outcome {
    // SAFETY: COM calls on objects created here; the buffer is read while locked.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _mf = MediaFoundation::start()?;
        let mut options = None;
        MFCreateAttributes(&mut options, 1)?;
        let options = options.ok_or("no attributes")?;
        options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file.as_os_str()), &options)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let rgb = MFCreateMediaType()?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        let planes = out.extension().is_some_and(|e| e == "nv12");
        let format = if planes { &MFVideoFormat_NV12 } else { &MFVideoFormat_RGB32 };
        rgb.SetGUID(&MF_MT_SUBTYPE, format)?;
        reader.SetCurrentMediaType(stream, None, &rgb)?;
        let size = reader.GetCurrentMediaType(stream)?.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        loop {
            let (mut flags, mut time, mut sample) = (0, 0, None);
            reader.ReadSample(
                stream,
                0,
                None,
                Some(&mut flags),
                Some(&mut time),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Err("the video is shorter than that".into());
            }
            let Some(sample) = sample.filter(|_| time as f64 / 1e7 >= second) else { continue };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let pixels = std::slice::from_raw_parts(data, len as usize);
            if planes {
                std::fs::write(out, pixels)?;
                buffer.Unlock()?;
                return Ok(());
            }
            let mut bmp = Vec::with_capacity(pixels.len() + 54);
            bmp.extend_from_slice(b"BM");
            for v in [
                pixels.len() as u32 + 54,
                0,
                54,
                40,
                w,
                h.wrapping_neg(),
                32 << 16 | 1,
                0,
                0,
                0,
                0,
                0,
                0,
            ] {
                bmp.extend_from_slice(&v.to_le_bytes());
            }
            bmp.extend_from_slice(pixels);
            buffer.Unlock()?;
            std::fs::write(out, bmp)?;
            return Ok(());
        }
    }
}

/// Encodes noise faster than real time until the file is larger than 4 GB.
fn big(folder: &Path) -> Outcome {
    std::fs::create_dir_all(folder)?;
    let file = folder.join("big.mp4");
    // SAFETY: COM for this thread; the process ends right after.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mf = MediaFoundation::start()?;
    let gpu = Gpu::new()?;
    let plan = VideoPlan { width: 1920, height: 1080, fps: 60, bitrate: 400_000_000, sharp: false };
    let encoder = Encoder::create(&file, &plan, &gpu, true, false)?;
    let mut noise = vec![0u8; 1920 * 1080 * 3 / 2 + 4096 * 64];
    let mut seed = 1u64;
    for b in &mut noise {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *b = seed as u8;
    }
    let length = 10_000_000 / 60;
    let mut frame = 0i64;
    while std::fs::metadata(&file)?.len() < (4 << 30) + (200 << 20) {
        let Some(picture) = encoder.picture()? else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        let start = (frame as usize * 7919) % (4096 * 64);
        // SAFETY: the source holds a full NV12 picture from `start` on.
        unsafe {
            gpu.context.UpdateSubresource(
                &picture.texture,
                picture.slice,
                None,
                noise[start..].as_ptr().cast(),
                1920,
                0,
            );
        }
        encoder.write_video(picture, frame * length, length)?;
        frame += 1;
    }
    encoder.finish()?;
    println!("wrote {frame} frames");
    drop(mf);
    probe(&file)
}
