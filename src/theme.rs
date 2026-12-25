//! Colours of the interface: light, dark and the user's high contrast theme.

use windows::Win32::Foundation::{COLORREF, ERROR_SUCCESS};
use windows::Win32::Graphics::Gdi::{
    COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    GetSysColor, SYS_COLOR_INDEX,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{PCWSTR, w};

/// A colour as `0xRRGGBB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    /// GDI keeps red and blue the other way round.
    pub fn gdi(self) -> COLORREF {
        COLORREF(swap(self.0))
    }
}

fn swap(c: u32) -> u32 {
    (c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    /// The user's own high contrast colours are in use.
    pub contrast: bool,
    pub background: Color,
    pub surface: Color,
    pub hover: Color,
    pub pressed: Color,
    /// Quiet outline of cards.
    pub border: Color,
    /// Outline that has to be seen to recognise the control.
    pub edge: Color,
    pub text: Color,
    pub muted: Color,
    pub disabled: Color,
    pub primary: Color,
    pub primary_hover: Color,
    pub primary_pressed: Color,
    pub on_primary: Color,
    /// Something that is switched on.
    pub accent: Color,
    pub accent_tint: Color,
    pub on_accent: Color,
    /// The microphone is on.
    pub danger: Color,
    pub danger_tint: Color,
}

const LIGHT: Theme = Theme {
    dark: false,
    contrast: false,
    background: Color(0xF8FAFC),
    surface: Color(0xFFFFFF),
    hover: Color(0xEEF2F6),
    pressed: Color(0xE2E8F0),
    border: Color(0xD5DCE5),
    edge: Color(0x7C8798),
    text: Color(0x0F172A),
    muted: Color(0x475569),
    disabled: Color(0x8B95A5),
    primary: Color(0xDC2626),
    primary_hover: Color(0xB91C1C),
    primary_pressed: Color(0x991B1B),
    on_primary: Color(0xFFFFFF),
    accent: Color(0x2563EB),
    accent_tint: Color(0xEFF5FF),
    on_accent: Color(0xFFFFFF),
    danger: Color(0xC81E1E),
    danger_tint: Color(0xFEF1F1),
};

const DARK: Theme = Theme {
    dark: true,
    contrast: false,
    background: Color(0x111318),
    surface: Color(0x1B1E25),
    hover: Color(0x262A33),
    pressed: Color(0x30353F),
    border: Color(0x333945),
    edge: Color(0x7C8798),
    text: Color(0xF1F5F9),
    muted: Color(0xA8B2C1),
    disabled: Color(0x6B7484),
    primary: Color(0xDC2626),
    primary_hover: Color(0xC42020),
    primary_pressed: Color(0xA31B1B),
    on_primary: Color(0xFFFFFF),
    accent: Color(0x6BA6FF),
    accent_tint: Color(0x18243A),
    on_accent: Color(0x0B1220),
    danger: Color(0xFB8585),
    danger_tint: Color(0x351A1D),
};

impl Theme {
    /// The theme that matches the current Windows settings.
    pub fn current() -> Self {
        // Lets a developer look at both themes; not part of release builds.
        #[cfg(debug_assertions)]
        match std::env::var("UMT_THEME").as_deref() {
            Ok("light") => return LIGHT,
            Ok("dark") => return DARK,
            Ok("contrast") => return Self::high_contrast(),
            _ => {}
        }
        if is_high_contrast() {
            Self::high_contrast()
        } else if apps_are_dark() {
            DARK
        } else {
            LIGHT
        }
    }

    /// Only colours the user picked, in the pairs Windows defines.
    fn high_contrast() -> Self {
        let system = |index: SYS_COLOR_INDEX| {
            // SAFETY: plain query.
            Color(swap(unsafe { GetSysColor(index) }))
        };
        let background = system(COLOR_WINDOW);
        let text = system(COLOR_WINDOWTEXT);
        let highlight = system(COLOR_HIGHLIGHT);
        let on_highlight = system(COLOR_HIGHLIGHTTEXT);
        Self {
            dark: luminance(background) < 0.2,
            contrast: true,
            background,
            surface: background,
            hover: background,
            pressed: background,
            border: text,
            edge: text,
            text,
            muted: text,
            disabled: system(COLOR_GRAYTEXT),
            primary: highlight,
            primary_hover: highlight,
            primary_pressed: highlight,
            on_primary: on_highlight,
            accent: highlight,
            accent_tint: background,
            on_accent: on_highlight,
            danger: text,
            danger_tint: background,
        }
    }
}

fn is_high_contrast() -> bool {
    let mut info =
        HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    // SAFETY: `info` carries its size and outlives the call.
    let known = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            info.cbSize,
            Some(&mut info as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    known.is_ok() && info.dwFlags.contains(HCF_HIGHCONTRASTON)
}

fn apps_are_dark() -> bool {
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    user_number(key, w!("AppsUseLightTheme")) == Some(0)
}

/// The "Text size" accessibility setting in percent, 100 to 225.
pub fn text_size() -> u32 {
    let key = w!(r"Software\Microsoft\Accessibility");
    user_number(key, w!("TextScaleFactor")).unwrap_or(100).clamp(100, 225)
}

/// A number from the current user's Windows settings.
fn user_number(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: reads one DWORD into `value`; `size` says how large it is.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as _),
            Some(&mut size),
        )
    };
    (result == ERROR_SUCCESS).then_some(value)
}

/// Relative luminance as defined by WCAG.
fn luminance(c: Color) -> f64 {
    let channel = |shift: u32| {
        let v = f64::from(c.0 >> shift & 0xFF) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color, b: Color) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn contrast_is_measured_correctly() {
        assert!((contrast(Color(0), Color(0xFFFFFF)) - 21.0).abs() < 0.01);
        assert_eq!(Color(0x112233).gdi().0, 0x332211);
    }

    /// WCAG AA: 4.5 for text, 3 for shapes that carry meaning.
    #[test]
    fn colours_are_readable() {
        for t in [LIGHT, DARK] {
            let grounds =
                [t.background, t.surface, t.hover, t.pressed, t.accent_tint, t.danger_tint];
            for ground in grounds {
                for text in [t.text, t.muted] {
                    assert!(contrast(text, ground) >= 4.5, "{text:x?} on {ground:x?}");
                }
            }
            for (text, ground) in [
                (t.on_primary, t.primary),
                (t.on_primary, t.primary_hover),
                (t.on_primary, t.primary_pressed),
                (t.on_accent, t.accent),
                (t.danger, t.background),
                (t.danger, t.danger_tint),
            ] {
                assert!(contrast(text, ground) >= 4.5, "{text:x?} on {ground:x?}");
            }
            for shape in [t.edge, t.accent, t.danger] {
                for ground in [t.background, t.surface] {
                    assert!(contrast(shape, ground) >= 3.0, "{shape:x?} on {ground:x?}");
                }
            }
            assert!(contrast(t.primary, t.background) >= 3.0);
        }
    }
}
