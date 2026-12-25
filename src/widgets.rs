//! How the controls look. The controls themselves stay native Windows buttons
//! and lists, so the keyboard and screen readers keep working; only their
//! picture comes from here.

use crate::geometry::Rect;
use crate::paint::{Canvas, inset};
use crate::theme::{Color, Theme};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS};

/// Characters of the Windows icon font (the same in Windows 10 and 11).
pub mod icon {
    pub const GAME: &str = "\u{E7FC}";
    pub const NORMAL: &str = "\u{E7BE}";
    pub const GENERAL: &str = "\u{E7F4}";
    pub const SOUND: &str = "\u{E767}";
    pub const NO_SOUND: &str = "\u{E74F}";
    pub const MICROPHONE: &str = "\u{E720}";
    pub const CURSOR: &str = "\u{E8B0}";
    pub const DOWN: &str = "\u{E70D}";
    pub const UP: &str = "\u{E70E}";
    pub const NEXT: &str = "\u{E76C}";
    pub const CHECK: &str = "\u{E73E}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const BACK: &str = "\u{E72B}";
    pub const PAUSE: &str = "\u{E769}";
    pub const REGION: &str = "\u{E7A8}";
    pub const PLAY: &str = "\u{E768}";
}

const CENTER: DRAW_TEXT_FORMAT =
    DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0);
const LEFT: DRAW_TEXT_FORMAT =
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0);
const WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_WORDBREAK.0 | DT_END_ELLIPSIS.0);

#[derive(Clone, Copy, Default)]
pub struct Fonts {
    pub body: HFONT,
    pub small: HFONT,
    pub strong: HFONT,
    pub title: HFONT,
    pub icon: HFONT,
    pub icon_big: HFONT,
}

impl Fonts {
    /// The user's Windows font in the sizes used here.
    pub fn new(window: HWND, dpi: u32) -> Self {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: `metrics` carries its size; `LOGFONTW` is plain data.
        unsafe {
            let _ = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some(&mut metrics as *mut _ as _),
                0,
                dpi,
            );
            let font = |size: i32, weight: i32| {
                let height = -(size * dpi as i32 / 96);
                let f = LOGFONTW { lfHeight: height, lfWeight: weight, ..metrics.lfMessageFont };
                CreateFontIndirectW(&f)
            };
            let face = icon_face(window);
            let icon = |size: i32| {
                let height = -(size * dpi as i32 / 96);
                CreateFontIndirectW(&LOGFONTW {
                    lfHeight: height,
                    lfCharSet: DEFAULT_CHARSET,
                    lfQuality: ANTIALIASED_QUALITY,
                    lfFaceName: face,
                    ..Default::default()
                })
            };
            Self {
                body: font(14, 400),
                small: font(12, 400),
                strong: font(14, 600),
                title: font(20, 600),
                icon: icon(16),
                icon_big: icon(22),
            }
        }
    }

    pub fn delete(self) {
        for font in [self.body, self.small, self.strong, self.title, self.icon, self.icon_big] {
            if !font.is_invalid() {
                // SAFETY: created in `new`; the caller no longer uses it.
                let _ = unsafe { DeleteObject(font.into()) };
            }
        }
    }
}

/// Windows 11 has Segoe Fluent Icons, Windows 10 only the older set.
fn icon_face(window: HWND) -> [u16; 32] {
    let name = |text: &str| {
        let mut face = [0u16; 32];
        for (to, from) in face.iter_mut().zip(text.encode_utf16()) {
            *to = from;
        }
        face
    };
    let fluent = name("Segoe Fluent Icons");
    let mut got = [0u16; 32];
    // SAFETY: the device context is released and the font deleted after use.
    unsafe {
        let dc = GetDC(Some(window));
        let font = CreateFontIndirectW(&LOGFONTW { lfFaceName: fluent, ..Default::default() });
        let previous = SelectObject(dc, font.into());
        GetTextFaceW(dc, Some(&mut got));
        SelectObject(dc, previous);
        let _ = DeleteObject(font.into());
        ReleaseDC(Some(window), dc);
    }
    if got == fluent { fluent } else { name("Segoe MDL2 Assets") }
}

#[derive(Clone, Copy, Default)]
pub struct State {
    pub hot: bool,
    pub pressed: bool,
    /// Focused, and the user is working with the keyboard.
    pub focused: bool,
    pub disabled: bool,
    pub checked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    /// Text only until the mouse is over it.
    Quiet,
}

/// Everything needed to draw one control of `w` x `h` pixels.
pub struct Look {
    pub theme: Theme,
    pub fonts: Fonts,
    pub dpi: i32,
    pub w: i32,
    pub h: i32,
    pub state: State,
}

impl Look {
    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }

    fn all(&self) -> Rect {
        Rect { x: 0, y: 0, w: self.w as u32, h: self.h as u32 }
    }

    /// Area in unscaled units, from the top left corner.
    fn at(&self, x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x: self.s(x), y: self.s(y), w: self.s(w) as u32, h: self.s(h) as u32 }
    }

    /// Full height between `left` pixels and `right` pixels from the right edge.
    fn row(&self, left: i32, right: i32) -> Rect {
        Rect { x: left, y: 0, w: (self.w - left - right).max(0) as u32, h: self.h as u32 }
    }

    /// Background of a card or list for the current state.
    fn ground(&self) -> Color {
        let (t, s) = (&self.theme, self.state);
        match s {
            State { disabled: true, .. } => t.background,
            State { pressed: true, .. } => t.pressed,
            State { hot: true, .. } => t.hover,
            _ => t.surface,
        }
    }

    fn ink(&self, normal: Color) -> Color {
        if self.state.disabled { self.theme.disabled } else { normal }
    }

    /// Outline of a control; the focus ring is thicker and never colour only.
    fn frame(&self, c: &mut Canvas, edge: Color, inside: Color) {
        let radius = self.s(8);
        if self.state.focused {
            c.outlined(self.all(), radius, self.s(2).max(2), self.theme.text, inside);
        } else {
            let line = self.s(1).max(1);
            // High contrast has no hover colours, so the outline shows it.
            let (line, edge) = if self.theme.contrast && self.state.hot {
                (line * 2, self.theme.accent)
            } else {
                (line, edge)
            };
            c.outlined(self.all(), radius, line, edge, inside);
        }
    }

    /// One of the three recording modes.
    pub fn card(&self, c: &mut Canvas, icon: &str, title: &str, note: &str) {
        let t = &self.theme;
        let edge = if self.state.hot { t.edge } else { t.border };
        self.frame(c, edge, self.ground());
        c.fill(self.at(14, 14, 44, 44), self.s(8), t.primary);
        c.text(icon, self.at(14, 14, 44, 44), self.fonts.icon_big, t.on_primary, CENTER);
        let width = self.w * 96 / self.dpi - 72 - 40;
        c.text(title, self.at(72, 9, width, 22), self.fonts.strong, self.ink(t.text), LEFT);
        c.text(note, self.at(72, 32, width, 34), self.fonts.small, self.ink(t.muted), WRAP);
        let arrow = self.row(self.w - self.s(36), self.s(12));
        c.text(icon::NEXT, arrow, self.fonts.icon, self.ink(t.muted), CENTER);
    }

    pub fn check(&self, c: &mut Canvas, text: &str) {
        let t = &self.theme;
        let side = self.s(18);
        let mark = Rect { x: self.s(4), y: (self.h - side) / 2, w: side as u32, h: side as u32 };
        let line = self.s(1).max(1);
        if self.state.focused {
            c.outlined(self.all(), self.s(6), line * 2, t.text, t.background);
        }
        if self.state.checked {
            c.fill(mark, self.s(4), t.accent);
            c.text(icon::CHECK, mark, self.fonts.icon, t.on_accent, CENTER);
        } else {
            let edge = if self.state.hot { t.text } else { t.edge };
            c.outlined(mark, self.s(4), line, edge, self.ground());
        }
        let area = self.row(self.s(30), self.s(4));
        c.text(text, area, self.fonts.body, self.ink(t.text), LEFT);
    }

    /// A switch with an icon; `alert` marks the microphone.
    pub fn tile(&self, c: &mut Canvas, icon: &str, text: &str, alert: bool) {
        let t = &self.theme;
        let on = self.state.checked;
        let (strong, tint) =
            if alert { (t.danger, t.danger_tint) } else { (t.accent, t.accent_tint) };
        let calm = !self.state.hot && !self.state.pressed && !self.state.disabled;
        let inside = if on && calm { tint } else { self.ground() };
        let edge = match (on, self.state.hot) {
            _ if self.state.disabled => t.border,
            (true, _) => strong,
            (false, true) => t.edge,
            (false, false) => t.border,
        };
        self.frame(c, edge, inside);
        let ink = self.ink(if on { strong } else { t.muted });
        c.text(icon, self.at(12, 7, 24, 22), self.fonts.icon, ink, CENTER);

        // The knob's side shows the state without relying on colour.
        let (w, h) = (self.s(34), self.s(18));
        let track = Rect { x: self.w - self.s(12) - w, y: self.s(9), w: w as u32, h: h as u32 };
        let line = self.s(1).max(1);
        let knob = |x: i32| Rect { x, y: track.y, w: h as u32, h: h as u32 };
        if on {
            c.fill(track, h / 2, ink);
            let spot = if alert { t.danger_tint } else { t.on_accent };
            let spot = if t.contrast || self.state.disabled { t.background } else { spot };
            c.fill(inset(knob(track.x + w - h), self.s(4)), h, spot);
        } else {
            let edge = self.ink(t.edge);
            c.outlined(track, h / 2, line, edge, inside);
            c.fill(inset(knob(track.x), self.s(5)), h, edge);
        }
        let label = Rect {
            x: self.s(14),
            y: self.s(31),
            w: (self.w - self.s(22)).max(0) as u32,
            h: self.s(20) as u32,
        };
        c.text(text, label, self.fonts.body, self.ink(t.text), LEFT);
    }

    /// A button with an optional icon before or after its text.
    pub fn button(&self, c: &mut Canvas, kind: Kind, icon: &str, text: &str, icon_last: bool) {
        let (t, s) = (&self.theme, self.state);
        let primary = kind == Kind::Primary && !s.disabled;
        let ink = if primary { t.on_primary } else { self.ink(t.text) };
        match kind {
            Kind::Primary if primary => {
                let inside = match s {
                    State { pressed: true, .. } => t.primary_pressed,
                    State { hot: true, .. } => t.primary_hover,
                    _ => t.primary,
                };
                c.fill(self.all(), self.s(8), inside);
                if s.focused {
                    // A gap keeps the ring visible against the red.
                    let line = self.s(2).max(2);
                    c.outlined(self.all(), self.s(8), line, t.text, t.background);
                    c.fill(inset(self.all(), 2 * line), self.s(5), inside);
                }
            }
            Kind::Primary => self.frame(c, t.border, t.background),
            Kind::Secondary => {
                self.frame(c, if s.disabled { t.border } else { t.edge }, self.ground());
            }
            Kind::Quiet => {
                let inside = if s.hot || s.pressed { self.ground() } else { t.background };
                let edge = if s.hot && t.contrast { t.edge } else { inside };
                self.frame(c, edge, inside);
            }
        }

        let font = if kind == Kind::Primary { self.fonts.strong } else { self.fonts.body };
        if icon.is_empty() {
            return c.text(text, self.all(), font, ink, CENTER);
        }
        let (gap, sign) = (self.s(8), self.s(16));
        let room = (self.w - sign - gap - self.s(12)).max(0);
        let width = (c.text_width(text, font) + 2).min(room);
        let start = (self.w - width - gap - sign) / 2;
        let (icon_x, text_x) =
            if icon_last { (start + width + gap, start) } else { (start, start + sign + gap) };
        let part = |x: i32, w: i32| Rect { x, y: 0, w: w as u32, h: self.h as u32 };
        c.text(icon, part(icon_x, sign), self.fonts.icon, ink, CENTER);
        c.text(text, part(text_x, width), font, ink, LEFT);
    }

    /// A closed drop-down list.
    pub fn combo(&self, c: &mut Canvas, text: &str) {
        let t = &self.theme;
        self.frame(c, if self.state.disabled { t.border } else { t.edge }, self.ground());
        let area = self.row(self.s(12), self.s(38));
        c.text(text, area, self.fonts.body, self.ink(t.text), LEFT);
        let arrow = self.row(self.w - self.s(32), self.s(12));
        c.text(icon::DOWN, arrow, self.fonts.icon, self.ink(t.muted), CENTER);
    }

    /// One line of an open drop-down list; `checked` is the current choice.
    pub fn item(&self, c: &mut Canvas, text: &str) {
        let t = &self.theme;
        let ink = if self.state.hot { t.on_accent } else { t.text };
        c.fill(self.all(), 0, if self.state.hot { t.accent } else { t.surface });
        if self.state.checked {
            c.text(icon::CHECK, self.at(8, 0, 20, 32), self.fonts.icon, ink, CENTER);
        }
        c.text(text, self.row(self.s(34), self.s(8)), self.fonts.body, ink, LEFT);
    }

    /// The symbol of the current mode next to the title.
    pub fn badge(&self, c: &mut Canvas, icon: &str) {
        c.fill(self.all(), self.s(8), self.theme.primary);
        c.text(icon, self.all(), self.fonts.icon, self.theme.on_primary, CENTER);
    }
}
