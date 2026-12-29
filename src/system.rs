//! What can be recorded and what the machine is capable of.

use crate::auto::Machine;
use crate::capture::Target;
use crate::encoder::{MediaFoundation, has_hardware_encoder};
use crate::geometry::Rect;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR};

pub fn machine() -> Machine {
    let hardware_encoder = MediaFoundation::start().is_ok_and(|_mf| has_hardware_encoder());
    let cpu_threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    Machine { hardware_encoder, cpu_threads }
}

#[derive(Clone, Debug)]
pub struct Monitor {
    pub handle: isize,
    /// Position on the virtual desktop, in physical pixels.
    pub area: Rect,
    pub primary: bool,
    pub refresh_hz: u32,
}

impl Monitor {
    pub fn target(&self) -> Target {
        Target::Monitor(self.handle)
    }
}

/// All monitors, the primary one first.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector passed below, alive for the whole enumeration.
        let list = unsafe { &mut *(list.0 as *mut Vec<Monitor>) };
        list.extend(monitor(m));
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only runs during this call.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut list as *mut _ as isize)) };
    list.sort_by_key(|m| (!m.primary, m.area.x, m.area.y));
    list
}

fn monitor(handle: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: both structures carry their size and outlive the calls.
    unsafe {
        if !GetMonitorInfoW(handle, &mut info as *mut _ as *mut MONITORINFO).as_bool() {
            return None;
        }
        let name = PCWSTR(info.szDevice.as_ptr());
        if !EnumDisplaySettingsW(name, ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
            mode.dmDisplayFrequency = 0;
        }
    }
    let r = info.monitorInfo.rcMonitor;
    Some(Monitor {
        handle: handle.0 as isize,
        area: Rect {
            x: r.left,
            y: r.top,
            w: (r.right - r.left).max(0) as u32,
            h: (r.bottom - r.top).max(0) as u32,
        },
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        // 0 and 1 mean "hardware default".
        refresh_hz: if mode.dmDisplayFrequency > 1 { mode.dmDisplayFrequency } else { 60 },
    })
}

/// The monitor `target` is on.
pub fn monitor_of(target: Target) -> Option<Monitor> {
    match target {
        Target::Monitor(h) => monitor(HMONITOR(h as _)),
        Target::Window(h) => {
            // SAFETY: a stale window handle just yields the nearest monitor.
            monitor(unsafe { MonitorFromWindow(HWND(h as _), MONITOR_DEFAULTTONEAREST) })
        }
    }
}

/// Size of `target` in pixels as it will be captured.
pub fn size_of_target(target: Target) -> Option<(u32, u32)> {
    match target {
        Target::Monitor(_) => monitor_of(target).map(|m| (m.area.w, m.area.h)),
        Target::Window(h) => {
            let mut r = RECT::default();
            // SAFETY: `r` is a valid out pointer of the given size.
            unsafe {
                DwmGetWindowAttribute(
                    HWND(h as _),
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    &mut r as *mut _ as _,
                    size_of::<RECT>() as u32,
                )
            }
            .ok()?;
            Some(((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32))
        }
    }
}

/// The monitor showing the window the user is working in, usually the game.
pub fn foreground_monitor() -> Option<Monitor> {
    // SAFETY: no preconditions; a null window falls back to the primary monitor.
    monitor(unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY) })
}

#[derive(Clone, Debug)]
pub struct Window {
    pub handle: isize,
    pub process: u32,
    pub title: String,
}

impl Window {
    /// Windows reuses handles: after a window closed, its handle may belong to
    /// a window of another program, which nobody asked to record.
    pub fn still_there(&self) -> bool {
        let mut process = 0;
        // SAFETY: a stale handle only yields zero.
        unsafe { GetWindowThreadProcessId(HWND(self.handle as _), Some(&mut process)) };
        process == self.process
    }
}

/// Windows a person would recognise: visible, titled and not ours.
pub fn windows() -> Vec<Window> {
    unsafe extern "system" fn add(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector passed below, alive for the whole enumeration.
        let list = unsafe { &mut *(list.0 as *mut Vec<Window>) };
        list.extend(window(hwnd));
        true.into()
    }
    let mut list: Vec<Window> = Vec::new();
    // SAFETY: the callback only runs during this call.
    let _ = unsafe { EnumWindows(Some(add), LPARAM(&mut list as *mut _ as isize)) };
    list
}

fn window(hwnd: HWND) -> Option<Window> {
    // SAFETY: plain queries on a handle; all buffers are live locals.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut process));
        if process == GetCurrentProcessId() {
            return None;
        }
        // Suspended store apps are "visible" but cloaked.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        if cloaked != 0 {
            return None;
        }
        let mut title = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut title).max(0) as usize;
        (len > 0).then(|| Window {
            handle: hwnd.0 as isize,
            process,
            title: String::from_utf16_lossy(&title[..len]),
        })
    }
}
