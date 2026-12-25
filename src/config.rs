//! The few settings kept between runs, in `%APPDATA%\UMTRecorder\config.txt`
//! as `key=value` lines. Unknown or broken lines are ignored.

use crate::auto::{Mode, Overrides, Quality};
use std::path::{Path, PathBuf};

pub const FPS_CHOICES: [u32; 3] = [30, 60, 120];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// The mode to open with; `None` asks every time.
    pub remembered_mode: Option<Mode>,
    pub folder: Option<PathBuf>,
    pub overrides: Overrides,
    /// The user turned the microphone off in normal mode; keep it off next time.
    pub normal_mic_off: bool,
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for (key, value) in
            text.trim_start_matches('\u{feff}').lines().filter_map(|l| l.split_once('='))
        {
            let value = value.trim();
            match key.trim() {
                "mode" => {
                    c.remembered_mode = match value {
                        "game" => Some(Mode::Game),
                        "normal" => Some(Mode::Normal),
                        "general" => Some(Mode::General),
                        _ => None,
                    }
                }
                "folder" => {
                    c.folder = Some(PathBuf::from(value)).filter(|p| p.is_absolute());
                }
                "fps" => {
                    c.overrides.fps = value.parse().ok().filter(|f| FPS_CHOICES.contains(f));
                }
                "quality" => {
                    c.overrides.quality = match value {
                        "low" => Some(Quality::Low),
                        "medium" => Some(Quality::Medium),
                        "high" => Some(Quality::High),
                        _ => None,
                    }
                }
                "normal_mic" => c.normal_mic_off = value == "off",
                _ => {}
            }
        }
        c
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        let mut line = |key: &str, value: &str| {
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            out.push('\n');
        };
        match self.remembered_mode {
            Some(Mode::Game) => line("mode", "game"),
            Some(Mode::Normal) => line("mode", "normal"),
            Some(Mode::General) => line("mode", "general"),
            None => {}
        }
        if let Some(folder) = self.folder.as_deref().and_then(Path::to_str) {
            line("folder", folder);
        }
        if let Some(fps) = self.overrides.fps {
            line("fps", &fps.to_string());
        }
        match self.overrides.quality {
            Some(Quality::Low) => line("quality", "low"),
            Some(Quality::Medium) => line("quality", "medium"),
            Some(Quality::High) => line("quality", "high"),
            None => {}
        }
        if self.normal_mic_off {
            line("normal_mic", "off");
        }
        out
    }

    fn path() -> Option<PathBuf> {
        let dir = PathBuf::from(std::env::var_os("APPDATA")?);
        dir.is_absolute().then(|| dir.join("UMTRecorder").join("config.txt"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| Self::parse(&t))
            .unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path().ok_or(std::io::ErrorKind::NotFound)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.serialize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = Config {
            remembered_mode: Some(Mode::General),
            folder: Some(PathBuf::from(r"D:\Kayıtlar\a=b")),
            overrides: Overrides { fps: Some(120), quality: Some(Quality::High) },
            normal_mic_off: true,
        };
        assert_eq!(Config::parse(&c.serialize()), c);
        assert_eq!(Config::parse(&Config::default().serialize()), Config::default());
    }

    #[test]
    fn broken_values_fall_back_to_automatic() {
        let c = Config::parse("mode=???\nfps=99999\nquality=\nfolder=..\\x\ngarbage\n=\n");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn notepad_edits_are_accepted() {
        let c = Config::parse("\u{feff}mode = game\r\nfps = 60\r\n");
        assert_eq!(c.remembered_mode, Some(Mode::Game));
        assert_eq!(c.overrides.fps, Some(60));
    }
}
