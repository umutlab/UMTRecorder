//! Full screen overlay to drag out the area to record.

use crate::geometry::{MIN_SIDE, Rect, from_corners, nudge};
use crate::system::{Monitor, monitors};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result, w};

/// Painted where the selection is and made see-through by the layered window.
const HOLE: COLORREF = COLORREF(0x00FF00FF);
const SHADE: COLORREF = COLORREF(0x00201810);
const EDGE: COLORREF = COLORREF(0x004444EF);

#[derive(Default)]
struct State {
    help: Vec<u16>,
    monitors: Vec<Monitor>,
    /// Monitor index and start point of the drag.
    start: Cell<Option<(usize, (i32, i32))>>,
    selection: Cell<Option<Rect>>,
    done: Cell<bool>,
}

thread_local! {
    static STATE: RefCell<Option<std::rc::Rc<State>>> = const { RefCell::new(None) };
}

fn state() -> Option<std::rc::Rc<State>> {
    STATE.with(|s| s.borrow().clone())
}

/// Lets the user select an area. Returns its monitor and the area relative to
/// that monitor, or `None` if cancelled. Runs its own message loop.
pub fn pick(help: &str) -> Result<Option<(Monitor, Rect)>> {
    let new = std::rc::Rc::new(State {
        help: help.encode_utf16().collect(),
        monitors: monitors(),
        ..Default::default()
    });
    STATE.with(|s| *s.borrow_mut() = Some(new.clone()));
    let shown = show(&new);
    STATE.with(|s| *s.borrow_mut() = None);
    shown?;

    let picked = new.start.get().zip(new.selection.get());
    Ok(picked.and_then(|((index, _), r)| {
        let monitor = new.monitors.get(index)?.clone();
        // A click without a real drag is not a selection.
        if r.w < MIN_SIDE || r.h < MIN_SIDE {
            return None;
        }
        let area = Rect { x: r.x - monitor.area.x, y: r.y - monitor.area.y, ..r };
        Some((monitor, area))
    }))
}

fn show(state: &State) -> Result<()> {
    // SAFETY: standard window creation; the window is destroyed before returning.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS)?,
            lpszClassName: w!("UMTRecorderRegion"),
            ..Default::default()
        };
        RegisterClassW(&class); // fails harmlessly when already registered
        let title = HSTRING::from_wide(&state.help);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class.lpszClassName,
            &title, // read aloud by screen readers
            WS_POPUP,
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let _ = SetLayeredWindowAttributes(window, HOLE, 150, LWA_ALPHA | LWA_COLORKEY);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));

        let mut message = MSG::default();
        while !state.done.get() {
            let got = GetMessageW(&mut message, None, 0, 0).0;
            if got <= 0 {
                if got == 0 {
                    // Pass the quit request on to the main loop.
                    PostQuitMessage(message.wParam.0 as i32);
                }
                state.selection.set(None);
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = DestroyWindow(window);
    }
    Ok(())
}

/// Desktop position of a mouse message sent to the overlay.
fn position(lp: LPARAM) -> (i32, i32) {
    let (x, y) = (lp.0 as i16, (lp.0 >> 16) as i16);
    // SAFETY: plain queries.
    let origin =
        unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
    (i32::from(x) + origin.0, i32::from(y) + origin.1)
}

/// Keeps the drag on the monitor it started on.
fn clamp_to(m: &Rect, (x, y): (i32, i32)) -> (i32, i32) {
    (x.clamp(m.x, m.x + m.w as i32), y.clamp(m.y, m.y + m.h as i32))
}

fn contains(m: &Rect, (x, y): (i32, i32)) -> bool {
    x >= m.x && y >= m.y && x < m.x + m.w as i32 && y < m.y + m.h as i32
}

unsafe extern "system" fn proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = state() else {
        // SAFETY: default handling with the unchanged arguments.
        return unsafe { DefWindowProcW(window, msg, wp, lp) };
    };
    // SAFETY: `window` is the live window this message is for.
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                let at = position(lp);
                if let Some(i) = s.monitors.iter().position(|m| contains(&m.area, at)) {
                    s.start.set(Some((i, at)));
                    s.selection.set(None);
                    SetCapture(window);
                }
            }
            WM_MOUSEMOVE if wp.0 & 1 != 0 => {
                if let Some((i, from)) = s.start.get() {
                    let to = clamp_to(&s.monitors[i].area, position(lp));
                    s.selection.set(Some(from_corners(from, to)));
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
            WM_LBUTTONUP if s.start.get().is_some() => {
                let _ = ReleaseCapture();
                s.done.set(true);
            }
            WM_RBUTTONDOWN | WM_CLOSE => cancel(&s),
            WM_KEYDOWN if wp.0 == usize::from(VK_ESCAPE.0) => cancel(&s),
            WM_KEYDOWN => key(window, &s, VIRTUAL_KEY(wp.0 as u16)),
            // Alt+Tab or the Windows key: do not leave the screen covered.
            WM_ACTIVATE if wp.0 & 0xFFFF == WA_INACTIVE as usize => cancel(&s),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => paint(window, &s),
            _ => return DefWindowProcW(window, msg, wp, lp),
        }
    }
    LRESULT(0)
}

/// Selecting without a mouse: arrows move, Shift+arrows resize, Ctrl makes the
/// steps fine, Enter confirms.
fn key(window: HWND, s: &State, key: VIRTUAL_KEY) {
    // SAFETY: plain query.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0.into()) } < 0;
    let step = if down(VK_CONTROL) { 1 } else { 20 };
    let by = match key {
        VK_LEFT => (-step, 0),
        VK_RIGHT => (step, 0),
        VK_UP => (0, -step),
        VK_DOWN => (0, step),
        VK_RETURN => (0, 0),
        _ => return,
    };
    let selection = match (s.start.get(), s.selection.get()) {
        (Some((index, _)), Some(r)) => {
            if key == VK_RETURN {
                s.done.set(true);
                return;
            }
            nudge(r, by, down(VK_SHIFT), s.monitors[index].area)
        }
        _ => {
            // The first key puts an area in the middle of the main screen.
            let Some(m) = s.monitors.first().map(|m| m.area) else { return };
            s.start.set(Some((0, (m.x, m.y))));
            let (w, h) = (m.w / 2, m.h / 2);
            Rect { x: m.x + (w / 2) as i32, y: m.y + (h / 2) as i32, w, h }
        }
    };
    s.selection.set(Some(selection));
    // SAFETY: repaints our own live window.
    let _ = unsafe { InvalidateRect(Some(window), None, false) };
}

fn cancel(s: &State) {
    if !s.done.get() {
        s.selection.set(None);
        s.done.set(true);
        // SAFETY: wakes the loop in `show`, which then sees `done`.
        let _ = unsafe { PostMessageW(None, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

fn paint(window: HWND, s: &State) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: BeginPaint/EndPaint are paired; every GDI object is deleted.
    unsafe {
        let dc = BeginPaint(window, &mut ps);
        let mut all = RECT::default();
        let _ = GetClientRect(window, &mut all);
        let (ox, oy) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let fill = |r: RECT, color: COLORREF| {
            let brush = CreateSolidBrush(color);
            FillRect(dc, &r, brush);
            let _ = DeleteObject(brush.into());
        };
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FFFFFF));

        if let Some(sel) = s.selection.get() {
            let (l, t) = (sel.x - ox, sel.y - oy);
            let (r, b) = (l + sel.w as i32, t + sel.h as i32);
            // Four bands around the selection, so nothing is painted twice (no flicker).
            fill(RECT { bottom: t, ..all }, SHADE);
            fill(RECT { top: b, ..all }, SHADE);
            fill(RECT { left: all.left, top: t, right: l, bottom: b }, SHADE);
            fill(RECT { left: r, top: t, right: all.right, bottom: b }, SHADE);
            let hole = RECT { left: l, top: t, right: r, bottom: b };
            fill(hole, HOLE);
            let edge = CreateSolidBrush(EDGE);
            FrameRect(dc, &hole, edge);
            let _ = DeleteObject(edge.into());
            let size: Vec<u16> = format!("{} × {}", sel.w, sel.h).encode_utf16().collect();
            let _ = TextOutW(dc, l, if t >= 24 { t - 22 } else { b + 4 }, &size);
        } else {
            fill(all, SHADE);
            for m in &s.monitors {
                let mut r = RECT {
                    left: m.area.x - ox,
                    top: m.area.y - oy,
                    right: m.area.x - ox + m.area.w as i32,
                    bottom: m.area.y - oy + m.area.h as i32,
                };
                let height = -(m.area.h as i32 / 36).max(18);
                let font = CreateFontW(
                    height,
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                let old = SelectObject(dc, font.into());
                let mut text = s.help.clone();
                DrawTextW(dc, &mut text, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
            }
        }
        let _ = EndPaint(window, &ps);
    }
}
