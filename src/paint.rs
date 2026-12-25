//! Small drawing surface: smooth rounded shapes and text, without extra DLLs.

use crate::geometry::Rect;
use crate::theme::Color;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;

/// An off-screen picture, copied to the window in one step so nothing flickers.
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl Canvas {
    pub fn new(target: HDC, width: i32, height: i32, background: Color) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top row first
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        // SAFETY: everything created here is released in `drop`, or right away on failure.
        let mut canvas = unsafe {
            let dc = CreateCompatibleDC(Some(target));
            if dc.is_invalid() {
                return None;
            }
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(bitmap) if !bits.is_null() => bitmap,
                _ => {
                    let _ = DeleteDC(dc);
                    return None;
                }
            };
            let previous = SelectObject(dc, bitmap.into());
            SetBkMode(dc, TRANSPARENT);
            Self { dc, bitmap, previous, bits: bits.cast(), width, height }
        };
        canvas.pixels().fill(background.0);
        Some(canvas)
    }

    fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the bitmap has exactly width * height 32-bit pixels and lives
        // as long as `self`. GdiFlush finishes pending text drawing first.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.width * self.height) as usize)
        }
    }

    /// Fills a rectangle with rounded corners.
    pub fn fill(&mut self, area: Rect, radius: i32, color: Color) {
        let width = self.width as usize;
        fill_rounded(self.pixels(), width, area, radius as f32, color);
    }

    /// A filled shape with an outline inside its edge.
    pub fn outlined(&mut self, area: Rect, radius: i32, line: i32, edge: Color, inside: Color) {
        self.fill(area, radius, edge);
        self.fill(inset(area, line), (radius - line).max(0), inside);
    }

    pub fn text(
        &mut self,
        text: &str,
        area: Rect,
        font: HFONT,
        color: Color,
        format: DRAW_TEXT_FORMAT,
    ) {
        let mut text: Vec<u16> = text.encode_utf16().collect();
        if text.is_empty() {
            return;
        }
        let mut r = RECT {
            left: area.x,
            top: area.y,
            right: area.x + area.w as i32,
            bottom: area.y + area.h as i32,
        };
        // SAFETY: `text` and `r` outlive the call. The format never contains
        // DT_MODIFYSTRING, so the buffer is not written past its end.
        unsafe {
            let previous = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, color.gdi());
            DrawTextW(self.dc, &mut text, &mut r, format | DT_NOPREFIX);
            SelectObject(self.dc, previous);
        }
    }

    /// Width of one line of text.
    pub fn text_width(&self, text: &str, font: HFONT) -> i32 {
        let mut text: Vec<u16> = text.encode_utf16().collect();
        if text.is_empty() {
            return 0;
        }
        let mut r = RECT::default();
        // SAFETY: as in `text`; DT_CALCRECT only measures.
        unsafe {
            let previous = SelectObject(self.dc, font.into());
            let format = DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX;
            DrawTextW(self.dc, &mut text, &mut r, format);
            SelectObject(self.dc, previous);
        }
        r.right
    }

    pub fn copy_to(&self, target: HDC, x: i32, y: i32) {
        // SAFETY: both device contexts are live.
        let _ =
            unsafe { BitBlt(target, x, y, self.width, self.height, Some(self.dc), 0, 0, SRCCOPY) };
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: releases what `new` created, after deselecting the bitmap.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn inset(r: Rect, by: i32) -> Rect {
    let shrink = |side: u32| (side as i32 - 2 * by).max(0) as u32;
    Rect { x: r.x + by, y: r.y + by, w: shrink(r.w), h: shrink(r.h) }
}

/// Blends the shape into the picture. Edge pixels are covered partly, which
/// makes the corners smooth.
fn fill_rounded(pixels: &mut [u32], width: usize, r: Rect, radius: f32, color: Color) {
    if width == 0 || r.w == 0 || r.h == 0 {
        return;
    }
    let height = pixels.len() / width;
    let (half_w, half_h) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    let radius = radius.clamp(0.0, half_w.min(half_h));
    let (cx, cy) = (r.x as f32 + half_w, r.y as f32 + half_h);
    let span = |start: i32, side: u32, limit: usize| {
        let end = (i64::from(start) + i64::from(side)).clamp(0, limit as i64);
        start.max(0) as usize..end as usize
    };
    for y in span(r.y, r.h, height) {
        for x in span(r.x, r.w, width) {
            // Distance from the pixel centre to the outline; negative inside.
            let qx = (x as f32 + 0.5 - cx).abs() - (half_w - radius);
            let qy = (y as f32 + 0.5 - cy).abs() - (half_h - radius);
            let distance = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let cover = (0.5 - distance).clamp(0.0, 1.0);
            let pixel = &mut pixels[y * width + x];
            *pixel = blend(*pixel, color.0, (cover * 256.0) as u32);
        }
    }
}

/// `amount` of 256 parts `new`, the rest `old`.
fn blend(old: u32, new: u32, amount: u32) -> u32 {
    let mix = |shift: u32| {
        let (a, b) = (old >> shift & 0xFF, new >> shift & 0xFF);
        ((a * (256 - amount) + b * amount) >> 8) << shift
    };
    mix(16) | mix(8) | mix(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: Color = Color(0xFFFFFF);

    #[test]
    fn corners_are_cut_and_the_middle_is_solid() {
        let mut p = vec![0u32; 20 * 20];
        fill_rounded(&mut p, 20, Rect { x: 0, y: 0, w: 20, h: 20 }, 8.0, INK);
        assert_eq!(p[0], 0);
        assert_eq!(p[10 * 20 + 10], INK.0);
        assert_eq!(p[10], INK.0, "straight edges are sharp");
        assert!(p.iter().any(|c| *c != 0 && *c != INK.0), "corners are smooth");
    }

    #[test]
    fn shapes_outside_the_picture_are_clipped() {
        let mut p = vec![0u32; 10 * 10];
        for r in [
            Rect { x: -5, y: -5, w: 8, h: 8 },
            Rect { x: 8, y: 8, w: 50, h: 50 },
            Rect { x: 40, y: 40, w: 5, h: 5 },
            Rect { x: -40, y: -40, w: 5, h: 5 },
            Rect { x: 0, y: 0, w: 0, h: 5 },
        ] {
            fill_rounded(&mut p, 10, r, 2.0, INK);
        }
        assert_eq!(p[0], INK.0);
        assert_eq!(p[5 * 10 + 5], 0);
        assert_eq!(p[99], INK.0);
    }

    #[test]
    fn blending_reaches_both_ends() {
        assert_eq!(blend(0x102030, 0xA0B0C0, 0), 0x102030);
        assert_eq!(blend(0x102030, 0xA0B0C0, 256), 0xA0B0C0);
    }

    #[test]
    fn inset_never_goes_negative() {
        assert_eq!(inset(Rect { x: 0, y: 0, w: 3, h: 9 }, 2), Rect { x: 2, y: 2, w: 0, h: 5 });
    }
}
