# UMT Recorder

A very light screen recorder for Windows, written in Rust. **[Türkçe](README.tr.md)**

Open it, say what you are recording, press Record. It picks the resolution, frame rate and bitrate for your computer.

**[Download the installer](https://github.com/umutlab/UMTRecorder/releases/latest/download/UMTRecorder-Setup.exe)** · [Portable exe](https://github.com/umutlab/UMTRecorder/releases/latest/download/UMTRecorder.exe) · [All releases](https://github.com/umutlab/UMTRecorder/releases)

The installer and the program are not signed, so Windows may warn about an unknown publisher the first time.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/en-dark.png">
  <img alt="UMT Recorder: choosing what to record, and the recording page with source, sound, microphone and the Record button" src="assets/screenshots/en-light.png">
</picture>

| | Game | Normal | General |
|---|---|---|---|
| For | games | lessons, demos, meetings | everything else |
| Source | the game's screen | main screen | main screen |
| Frame rate | 60, up to 120 on strong systems | 30 | 60, or 30 on weak systems |
| Sound | system | system + microphone | system |
| Cursor | hidden | shown | shown |

Every mode can also record another screen, a single window or a region you draw.

## Features

- Installs for your account only, without administrator rights. The portable exe runs without installing.
- MP4 (H.264 + AAC), encoded on the graphics card when possible.
- Full colour: H.264 stores colour at half the resolution, which smears icons and small text. With a hardware encoder, screens up to about 1920×1080 at up to 60 FPS are therefore saved at twice the size (3840×2160), so every pixel keeps its own colour. Above 60 FPS or on larger screens the size stays the same and a filter reduces the smearing.
- Lowers the frame rate by itself if the computer cannot keep up.
- Pause and resume without a gap. Mute the microphone while recording.
- Ctrl+Shift+F9 starts and stops, Ctrl+Shift+F10 pauses.
- Never overwrites a recording. Stops safely when the disk is nearly full or the recorded window closes.
- Follows the light, dark and high contrast themes and the text size of Windows. Every control works with the keyboard and has a name for screen readers.
- English and Turkish, following the Windows display language.

## Privacy

UMT Recorder has no network code, collects nothing and sends nothing. Recordings go to `Videos\UMTRecorder`, or the folder you choose. The only other file it writes is `%APPDATA%\UMTRecorder\config.txt` with your settings. Uninstalling keeps both. The window shows in red when the microphone is on, and a note on the screen says so when a recording starts. The note is not in the video.

## How light is it?

Measured with the release build on Windows 11, a 12-thread CPU and an RTX 3050, recording a 1920×1080 desktop for a few seconds per mode:

| | |
|---|---|
| Program size | 514 KB |
| Memory, idle | 24 MB |
| Memory, recording | about 110 MB |
| CPU, recording | about 0.5 to 2 % of the whole processor |

The desktop was mostly still. Expect other numbers on other computers, and much more CPU use without a hardware encoder.

## Requirements

64-bit Windows 10 version 2004 or later, or Windows 11. On Windows 10 a yellow border may appear around the recorded area; Windows draws it and it is not in the video.

## Build

Install [Rust](https://rustup.rs) with the MSVC toolchain, then:

```
cargo build --release
```

The program is `target\release\UMTRecorder.exe`.

To build the installer, install [Inno Setup](https://jrsoftware.org/isinfo.php) 6.6 or later, then:

```
& "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe" installer.iss
```

It is written to `target\release\UMTRecorder-Setup.exe`. If Inno Setup was installed for your account only, `ISCC.exe` is in `%LOCALAPPDATA%\Programs\Inno Setup 6`.

To check the engine without the interface, make a short recording and read it back:

```
cargo run --release --example record -- general --seconds 5
```

## Known limits

- If the computer loses power while recording, that file cannot be played: MP4 is completed when recording stops.
- FAT32 drives cannot hold files over 4 GB; recording ends shortly before that.
- HDR screens are recorded in standard colours.
- Some copy-protected windows appear black. Windows does this on purpose.

## License

[MIT](LICENSE)
