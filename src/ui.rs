//! The main window, tray icon and keyboard shortcuts, in plain Win32.
//!
//! All state lives in [`App`] behind `Cell`/`RefCell`. Windows calls back into
//! [`proc`] from inside many API calls, so no borrow is held across one.

use crate::auto::{Extras, Machine, Mode, Overrides, Quality, VideoPlan, plan as plan_for};
use crate::capture::Target;
use crate::config::{Config, FPS_CHOICES};
use crate::geometry::Rect;
use crate::i18n::{Texts, texts};
use crate::output::default_folder;
use crate::paint::Canvas;
use crate::recorder::{Event, Recorder, Request};
use crate::region;
use crate::system::{self, Monitor, Window};
use crate::theme::{self, Theme};
use crate::widgets::{Fonts, Kind, Look, State, icon};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CAccPropServices, IAccPropServices, LiveSetting_Property_GUID, NotifyWinEvent, Polite,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

const CLASS: PCWSTR = w!("UMTRecorderMain");
const TITLE: PCWSTR = w!("UMT Recorder");

const WM_EVENTS: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const WM_SHOW_EXISTING: u32 = WM_APP + 3;
const WM_RESTORE_FOCUS: u32 = WM_APP + 4;

const HOTKEY_RECORD: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;
const TIMER_CLOCK: usize = 1;
const TIMER_NOTICE: usize = 2;
/// How long the note at the start of a recording stays, in milliseconds.
const NOTICE_TIME: u32 = 6000;

// Static control styles from winuser.h.
const SS_RIGHT: i32 = 0x0002;
const SS_CENTER: i32 = 0x0001;
const SS_CENTERIMAGE: i32 = 0x0200;
const SS_NOPREFIX: i32 = 0x0080;
const SS_PATHELLIPSIS: i32 = 0x8000;
const SS_ENDELLIPSIS: i32 = 0x4000;
/// From dwmapi.h: let Windows choose the colour.
const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

/// Control ids; also used as tray menu commands.
mod id {
    pub const GAME: i32 = 100;
    pub const NORMAL: i32 = 101;
    pub const GENERAL: i32 = 102;
    pub const REMEMBER: i32 = 103;
    pub const CHANGE_MODE: i32 = 104;
    pub const SOURCE: i32 = 105;
    pub const SYSTEM_AUDIO: i32 = 106;
    pub const MICROPHONE: i32 = 107;
    pub const CURSOR: i32 = 108;
    pub const ADVANCED: i32 = 109;
    pub const FPS: i32 = 110;
    pub const QUALITY: i32 = 111;
    pub const CHANGE_FOLDER: i32 = 112;
    pub const OPEN_FOLDER: i32 = 113;
    pub const RECORD: i32 = 114;
    pub const PAUSE: i32 = 115;
    pub const SHOW: i32 = 116;
    pub const QUIT: i32 = 117;
    pub const PICK_REGION: i32 = 118;
    /// What Enter means when no button is the default one (IDOK).
    pub const ENTER: i32 = 1;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Chooser,
    Main,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Starting,
    Recording,
    Saving,
}

#[derive(Clone)]
enum Source {
    /// The screen the user is working on when the recording starts.
    Automatic,
    Monitor(Monitor),
    Window(Window),
    Region(Monitor, Rect),
}

impl Source {
    fn resolve(&self) -> Option<(Target, Option<Rect>)> {
        match self {
            Self::Automatic => system::foreground_monitor().map(|m| (m.target(), None)),
            Self::Monitor(m) => system::monitor_of(m.target()).map(|m| (m.target(), None)),
            Self::Window(w) => w.still_there().then_some((Target::Window(w.handle), None)),
            // After a change of resolution the same place shows something else.
            Self::Region(m, r) => system::monitor_of(m.target())
                .filter(|now| (now.area.w, now.area.h) == (m.area.w, m.area.h))
                .map(|now| (now.target(), Some(*r))),
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Automatic, Self::Automatic) => true,
            (Self::Monitor(a), Self::Monitor(b)) => a.handle == b.handle,
            (Self::Window(a), Self::Window(b)) => (a.handle, a.process) == (b.handle, b.process),
            (Self::Region(a, x), Self::Region(b, y)) => a.handle == b.handle && x == y,
            _ => false,
        }
    }
}

struct Controls {
    title: HWND,
    subtitle: HWND,
    game: HWND,
    normal: HWND,
    general: HWND,
    remember: HWND,
    change_mode: HWND,
    source_label: HWND,
    source: HWND,
    pick_region: HWND,
    system_audio: HWND,
    microphone: HWND,
    cursor: HWND,
    mic_state: HWND,
    summary: HWND,
    advanced: HWND,
    fps_label: HWND,
    fps: HWND,
    quality_label: HWND,
    quality: HWND,
    folder: HWND,
    change_folder: HWND,
    record: HWND,
    pause: HWND,
    clock: HWND,
    status: HWND,
    open_folder: HWND,
    shortcuts: HWND,
}

struct App {
    window: HWND,
    t: &'static Texts,
    machine: Machine,
    controls: Controls,
    fonts: Cell<Fonts>,
    theme: Cell<Theme>,
    /// The drop-down list under the mouse.
    hot_combo: Cell<HWND>,
    /// The choice that was active when a list was opened; Windows moves its own
    /// selection along with the mouse.
    current: Cell<usize>,
    /// The note on the screen after a recording started.
    notice: Cell<HWND>,
    /// Where the keyboard was when the window lost it.
    last_focus: Cell<HWND>,
    /// Size of the interface: display scaling and the user's text size.
    size: Cell<u32>,
    config: RefCell<Config>,
    page: Cell<Page>,
    mode: Cell<Mode>,
    advanced: Cell<bool>,
    sources: RefCell<Vec<Source>>,
    selected: RefCell<Source>,
    phase: Cell<Phase>,
    recorder: RefCell<Option<Recorder>>,
    paused: Cell<bool>,
    /// The stop came from the keyboard, so the user is probably in a game.
    stopped_by_key: Cell<bool>,
    quit_when_saved: Cell<bool>,
    /// The region overlay or the folder dialog is open.
    busy: Cell<bool>,
    has_hotkeys: Cell<bool>,
    /// A sound problem to show once the recording has started.
    audio_problem: Cell<Option<&'static str>>,
    events_in: Receiver<Event>,
    events_out: Sender<Event>,
    taskbar_created: u32,
}

thread_local! {
    static APP: OnceCell<App> = const { OnceCell::new() };
}

/// Runs `f` with the app; does nothing before it is set up.
fn with_app<R>(f: impl FnOnce(&App) -> R) -> Option<R> {
    APP.try_with(|a| a.get().map(f)).ok().flatten()
}

/// Shows the app until the user quits.
pub fn run() -> Result<()> {
    // SAFETY: standard start-up of a single-threaded UI; handles live until exit.
    unsafe {
        let _mutex = CreateMutexW(None, false, w!("Local\\UMTRecorder"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(existing) = FindWindowW(CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(Some(existing), WM_SHOW_EXISTING, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let classes = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&classes);

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            TITLE,
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            500,
            400,
            None,
            None,
            Some(instance),
            None,
        )?;
        APP.with(|a| {
            let _ = a.set(App::new(window, instance));
        });
        with_app(App::begin);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if !IsDialogMessageW(window, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

fn control(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: i32,
    id: i32,
) -> HWND {
    let style = WS_CHILD | WINDOW_STYLE(style as u32);
    // SAFETY: creates a child of a live window. For child windows the menu
    // argument is the control id, not a handle.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &HSTRING::from(text),
            style,
            0,
            0,
            10,
            10,
            Some(parent),
            Some(HMENU(id as usize as _)),
            Some(instance),
            None,
        )
    }
    .unwrap_or_default()
}

fn text_of(control: HWND) -> String {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer outlives the call, which writes at most its length.
    let length = unsafe { GetWindowTextW(control, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

/// Changes a text only when needed, so that an unchanged one does not flicker.
fn set_text(control: HWND, text: &str) {
    if text_of(control) == text {
        return;
    }
    // SAFETY: the string outlives the call.
    let _ = unsafe { SetWindowTextW(control, &HSTRING::from(text)) };
}

fn send(control: HWND, message: u32, w: usize, l: isize) -> isize {
    // SAFETY: only used with messages whose arguments are plain numbers or
    // pointers that outlive this synchronous call.
    unsafe { SendMessageW(control, message, Some(WPARAM(w)), Some(LPARAM(l))) }.0
}

fn is_checked(control: HWND) -> bool {
    send(control, BM_GETCHECK, 0, 0) == 1
}

fn set_checked(control: HWND, on: bool) {
    send(control, BM_SETCHECK, on.into(), 0);
}

fn enable(control: HWND, on: bool) {
    // SAFETY: plain call on a live control.
    let _ = unsafe { EnableWindow(control, on) };
}

fn fill_combo(combo: HWND, items: &[String], selected: usize) {
    send(combo, CB_RESETCONTENT, 0, 0);
    for item in items {
        let item = HSTRING::from(item);
        send(combo, CB_ADDSTRING, 0, item.as_ptr() as isize);
    }
    send(combo, CB_SETCURSEL, selected, 0);
}

fn selection(combo: HWND) -> usize {
    send(combo, CB_GETCURSEL, 0, 0).max(0) as usize
}

impl App {
    fn new(window: HWND, instance: HINSTANCE) -> Self {
        let t = texts();
        let config = Config::load();
        let label = |text: &str, style: i32| {
            control(window, instance, w!("STATIC"), text, style | SS_NOPREFIX, -1)
        };
        let tab = WS_TABSTOP.0 as i32;
        let button = |text: &str, style: i32, id: i32| {
            control(window, instance, w!("BUTTON"), text, style | tab, id)
        };
        let combo = |id: i32| {
            let drawn = CBS_OWNERDRAWFIXED | CBS_HASSTRINGS;
            let style = CBS_DROPDOWNLIST | drawn | WS_VSCROLL.0 as i32 | tab;
            let combo = control(window, instance, w!("COMBOBOX"), "", style, id);
            // SAFETY: `combo_proc` is a plain function; it removes itself when
            // the control is destroyed.
            let _ = unsafe { SetWindowSubclass(combo, Some(combo_proc), 1, 0) };
            combo
        };
        let choice = |text: &str, note: &str, id: i32| {
            let b = button(text, BS_COMMANDLINK, id);
            let note = HSTRING::from(note);
            send(b, BCM_SETNOTE, 0, note.as_ptr() as isize);
            b
        };
        let ellipsis = SS_PATHELLIPSIS;
        let controls = Controls {
            title: label(t.question, 0),
            subtitle: label(t.question_note, 0),
            game: choice(t.game, t.game_note, id::GAME),
            normal: choice(t.normal, t.normal_note, id::NORMAL),
            general: choice(t.general, t.general_note, id::GENERAL),
            remember: button(t.remember, BS_AUTOCHECKBOX, id::REMEMBER),
            change_mode: button(t.change_mode, BS_PUSHBUTTON, id::CHANGE_MODE),
            source_label: label(t.source, 0),
            source: combo(id::SOURCE),
            pick_region: button(t.pick_region, BS_PUSHBUTTON, id::PICK_REGION),
            system_audio: button(t.system_audio, BS_AUTOCHECKBOX, id::SYSTEM_AUDIO),
            microphone: button(t.microphone, BS_AUTOCHECKBOX, id::MICROPHONE),
            cursor: button(t.cursor, BS_AUTOCHECKBOX, id::CURSOR),
            mic_state: label("", SS_ENDELLIPSIS),
            summary: label("", SS_ENDELLIPSIS),
            advanced: button(t.advanced_show, BS_PUSHBUTTON, id::ADVANCED),
            fps_label: label(t.fps, 0),
            fps: combo(id::FPS),
            quality_label: label(t.quality, 0),
            quality: combo(id::QUALITY),
            folder: label("", ellipsis),
            change_folder: button(t.change, BS_PUSHBUTTON, id::CHANGE_FOLDER),
            record: button(t.record, BS_DEFPUSHBUTTON, id::RECORD),
            pause: button(t.pause, BS_PUSHBUTTON, id::PAUSE),
            clock: label("00:00", SS_RIGHT),
            status: label("", 0),
            open_folder: button(t.open_folder, BS_PUSHBUTTON, id::OPEN_FOLDER),
            shortcuts: label(t.shortcuts, 0),
        };
        let (events_out, events_in) = channel();
        Self {
            window,
            t,
            machine: system::machine(),
            controls,
            fonts: Cell::default(),
            theme: Cell::new(Theme::current()),
            hot_combo: Cell::default(),
            current: Cell::new(0),
            notice: Cell::default(),
            last_focus: Cell::default(),
            size: Cell::new(96),
            page: Cell::new(Page::Chooser),
            mode: Cell::new(config.remembered_mode.unwrap_or(Mode::General)),
            config: RefCell::new(config),
            advanced: Cell::new(false),
            sources: RefCell::default(),
            selected: RefCell::new(Source::Automatic),
            phase: Cell::new(Phase::Idle),
            recorder: RefCell::new(None),
            paused: Cell::new(false),
            stopped_by_key: Cell::new(false),
            quit_when_saved: Cell::new(false),
            busy: Cell::new(false),
            has_hotkeys: Cell::new(true),
            audio_problem: Cell::new(None),
            events_in,
            events_out,
            // SAFETY: registers a well-known message name.
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        }
    }

    fn begin(&self) {
        let c = &self.controls;
        let t = self.t;
        let overrides = self.config.borrow().overrides;
        let mut fps = vec![t.auto_choice.to_string()];
        fps.extend(FPS_CHOICES.iter().map(u32::to_string));
        let chosen = overrides.fps.and_then(|f| FPS_CHOICES.iter().position(|c| *c == f));
        fill_combo(c.fps, &fps, chosen.map_or(0, |i| i + 1));
        let quality = [t.auto_choice, t.low, t.medium, t.high].map(String::from);
        let chosen = match overrides.quality {
            None => 0,
            Some(Quality::Low) => 1,
            Some(Quality::Medium) => 2,
            Some(Quality::High) => 3,
        };
        fill_combo(c.quality, &quality, chosen);
        self.show_folder();

        self.apply_theme();
        // Without it everything still works, only less talkative.
        let _ = self.announce_status();
        self.make_fonts();
        let remembered = self.config.borrow().remembered_mode;
        set_checked(c.remember, remembered.is_some());
        match remembered {
            Some(mode) => self.choose(mode),
            None => self.go_to(Page::Chooser),
        }
        self.tray(NIM_ADD);
        let keys = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
        // SAFETY: the window lives until exit; Windows removes the hotkeys with it.
        unsafe {
            let record = RegisterHotKey(Some(self.window), HOTKEY_RECORD, keys, VK_F9.0.into());
            let pause = RegisterHotKey(Some(self.window), HOTKEY_PAUSE, keys, VK_F10.0.into());
            if record.is_err() || pause.is_err() {
                set_text(c.shortcuts, t.shortcuts_taken);
                self.has_hotkeys.set(false);
            }
            let _ = ShowWindow(self.window, SW_SHOW);
        }
        self.focus_first();
    }

    fn focus_first(&self) {
        let c = &self.controls;
        let first = if self.page.get() == Page::Chooser { c.game } else { c.record };
        // SAFETY: a live control of this thread.
        let _ = unsafe { SetFocus(Some(first)) };
    }

    // ---- Pages and layout ----

    fn choose(&self, mode: Mode) {
        if self.phase.get() != Phase::Idle {
            return;
        }
        self.mode.set(mode);
        {
            let mut config = self.config.borrow_mut();
            config.remembered_mode = is_checked(self.controls.remember).then_some(mode);
        }
        self.save_config();
        let Extras { system_audio, microphone, cursor } = mode.extras();
        let c = &self.controls;
        set_checked(c.system_audio, system_audio);
        let muted = mode == Mode::Normal && self.config.borrow().normal_mic_off;
        set_checked(c.microphone, microphone && !muted);
        set_checked(c.cursor, cursor);
        let source = match mode {
            Mode::Game => Source::Automatic,
            Mode::Normal | Mode::General => {
                system::monitors().into_iter().next().map_or(Source::Automatic, Source::Monitor)
            }
        };
        *self.selected.borrow_mut() = source;
        self.refresh_sources();
        self.go_to(Page::Main);
    }

    fn go_to(&self, page: Page) {
        self.page.set(page);
        self.refresh();
        self.layout();
        self.focus_first();
    }

    /// Pixels per 96 units, never so large that the window outgrows the screen.
    fn wanted_size(&self) -> u32 {
        // Lets a developer look at other sizes; not part of release builds.
        #[cfg(debug_assertions)]
        if let Some(size) = std::env::var("UMT_DPI").ok().and_then(|v| v.parse().ok()) {
            return size;
        }
        // SAFETY: plain query on the live window.
        let dpi = unsafe { GetDpiForWindow(self.window) }.max(96);
        let size = dpi * theme::text_size() / 100;
        let area = self.work_area();
        // The tallest page with its title bar, and the width.
        let most = ((area.bottom - area.top) * 96 / 500).min((area.right - area.left) * 96 / 520);
        size.min(most.max(72) as u32)
    }

    /// The screen without the taskbar.
    fn work_area(&self) -> RECT {
        let mut info =
            MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `info` carries its size and outlives the call.
        unsafe {
            let monitor = MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST);
            let _ = GetMonitorInfoW(monitor, &mut info);
        }
        info.rcWork
    }

    fn scale(&self, v: i32) -> i32 {
        v * self.size.get() as i32 / 96
    }

    fn make_fonts(&self) {
        self.size.set(self.wanted_size());
        let new = Fonts::new(self.window, self.size.get());
        let c = &self.controls;
        for (control, _) in self.placements().0 {
            let font = if control == c.title || control == c.clock {
                new.title
            } else if [c.mic_state, c.summary, c.shortcuts, c.folder].contains(&control) {
                new.small
            } else {
                new.body
            };
            send(control, WM_SETFONT, font.0 as usize, 1);
        }
        for combo in [c.source, c.fps, c.quality] {
            send(combo, CB_SETITEMHEIGHT, 0, self.scale(32) as isize);
            send(combo, CB_SETMINVISIBLE, 10, 0);
        }
        // Every control uses the new fonts now, so the old ones can go.
        self.fonts.replace(new).delete();
    }

    /// Position of every control at 96 DPI (`None` = hidden) and the client size.
    #[allow(clippy::type_complexity)]
    fn placements(&self) -> (Vec<(HWND, Option<[i32; 4]>)>, (i32, i32)) {
        const W: i32 = 500;
        const M: i32 = 20;
        const IN: i32 = W - 2 * M;
        const TILE: i32 = (IN - 2 * 8) / 3;
        let c = &self.controls;
        let chooser = self.page.get() == Page::Chooser;
        let main = !chooser;
        let more = main && self.advanced.get();
        // Stop, pause and the clock only take up space during a recording.
        let active = main && self.phase.get() != Phase::Idle;
        let mut list = Vec::new();
        let mut put = |control: HWND, visible: bool, area: [i32; 4]| {
            list.push((control, visible.then_some(area)));
        };

        put(c.title, true, if main { [M + 44, 18, 236, 28] } else { [M, 18, IN, 28] });
        put(c.subtitle, chooser, [M, 48, IN, 20]);
        put(c.game, chooser, [M, 80, IN, 72]);
        put(c.normal, chooser, [M, 160, IN, 72]);
        put(c.general, chooser, [M, 240, IN, 72]);
        put(c.remember, chooser, [M, 322, 220, 30]);

        put(c.change_mode, main, [W - M - 150, 16, 150, 32]);
        put(c.source_label, main, [M, 56, IN, 18]);
        put(c.source, main, [M, 76, IN - 138, 36]);
        put(c.pick_region, main, [W - M - 130, 76, 130, 36]);
        put(c.system_audio, main, [M, 120, TILE, 56]);
        put(c.microphone, main, [M + TILE + 8, 120, TILE, 56]);
        put(c.cursor, main, [M + 2 * (TILE + 8), 120, TILE, 56]);
        put(c.mic_state, main, [M, 189, IN - 178, 18]);
        put(c.advanced, main, [W - M - 170, 182, 170, 30]);
        put(c.summary, main, [M, 213, IN, 18]);
        let mut y = 240;
        put(c.fps_label, more, [M, y + 8, 36, 20]);
        put(c.fps, more, [M + 40, y, 150, 36]);
        put(c.quality_label, more, [M + 214, y + 8, 56, 20]);
        put(c.quality, more, [M + 274, y, IN - 274, 36]);
        put(c.folder, more, [M, y + 51, IN - 168, 18]);
        put(c.change_folder, more, [W - M - 160, y + 44, 160, 32]);
        if more {
            y += 86;
        }
        put(c.clock, active, [M, y + 8, 96, 28]);
        put(c.record, main, if active { [M + 104, y, 190, 44] } else { [M, y, IN, 44] });
        put(c.pause, active, [M + 302, y, IN - 302, 44]);
        // Two lines, so that a long message can say what to do.
        put(c.status, main, [M, y + 50, IN, 38]);
        put(c.open_folder, main, [W - M - 140, y + 88, 140, 32]);
        let end = if chooser { 360 } else { y + 96 };
        put(c.shortcuts, true, [M, end, if main { IN - 148 } else { IN }, 18]);
        (list, (W, end + 32))
    }

    fn layout(&self) {
        let (list, (w, h)) = self.placements();
        // SAFETY: plain window calls on live handles.
        unsafe {
            for (control, area) in list {
                if let Some([x, y, w, h]) = area {
                    let s = |v| self.scale(v);
                    let _ = MoveWindow(control, s(x), s(y), s(w), s(h), true);
                    if self.is_combo(control) {
                        fit_combo(control, s(h));
                    }
                } else if GetFocus() == control {
                    // Never leave the keyboard on something that disappears.
                    let _ = SetFocus(Some(self.controls.record));
                }
                let _ = ShowWindow(control, if area.is_some() { SW_SHOWNA } else { SW_HIDE });
            }
            let mut r = RECT { left: 0, top: 0, right: self.scale(w), bottom: self.scale(h) };
            let style = WINDOW_STYLE(GetWindowLongPtrW(self.window, GWL_STYLE) as u32);
            let dpi = GetDpiForWindow(self.window).max(96);
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_CONTROLPARENT, dpi);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            // A window that grows must not reach below the taskbar.
            let (mut at, area) = (RECT::default(), self.work_area());
            let _ = GetWindowRect(self.window, &mut at);
            let y = at.top.min(area.bottom - h).max(area.top);
            let still = if y == at.top || IsIconic(self.window).as_bool() {
                SWP_NOMOVE
            } else {
                SET_WINDOW_POS_FLAGS(0)
            };
            let flags = still | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(self.window, None, at.left, y, w, h, flags);
            let _ = InvalidateRect(Some(self.window), None, true);
        }
    }

    fn is_combo(&self, control: HWND) -> bool {
        let c = &self.controls;
        [c.source, c.fps, c.quality].contains(&control)
    }

    // ---- Look ----

    /// Follows the light, dark or high contrast setting of Windows.
    fn apply_theme(&self) {
        let theme = Theme::current();
        self.theme.set(theme);
        let dark = windows::core::BOOL::from(theme.dark);
        let caption = if theme.contrast { DWMWA_COLOR_DEFAULT } else { theme.background.gdi().0 };
        let c = &self.controls;
        // SAFETY: each value outlives its call and is passed with its size.
        // Older Windows versions refuse the attributes, which is harmless.
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.window,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as _,
                size_of_val(&dark) as u32,
            );
            let _ = DwmSetWindowAttribute(
                self.window,
                DWMWA_CAPTION_COLOR,
                &caption as *const _ as _,
                size_of_val(&caption) as u32,
            );
            for combo in [c.source, c.fps, c.quality] {
                let mut info =
                    COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..Default::default() };
                if GetComboBoxInfo(combo, &mut info).is_ok() {
                    // Only affects the scroll bar of the open list.
                    let name = if theme.dark && !theme.contrast {
                        w!("DarkMode_Explorer")
                    } else {
                        w!("Explorer")
                    };
                    let _ = SetWindowTheme(info.hwndList, name, None);
                }
            }
            let flags = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN;
            let _ = RedrawWindow(Some(self.window), None, None, flags);
        }
    }

    fn look(&self, area: &RECT, state: State) -> Look {
        Look {
            theme: self.theme.get(),
            fonts: self.fonts.get(),
            dpi: self.scale(96),
            w: area.right - area.left,
            h: area.bottom - area.top,
            state,
        }
    }

    /// Draws a button in place of Windows. Returns `false` to let Windows do it.
    fn draw_button(&self, id: i32, draw: &NMCUSTOMDRAW) -> bool {
        let button = draw.hdr.hwndFrom;
        let has = |flag: NMCUSTOMDRAW_DRAW_STATE_FLAGS| draw.uItemState.0 & flag.0 != 0;
        let keyboard = send(button, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
        let look = self.look(
            &draw.rc,
            State {
                hot: has(CDIS_HOT),
                pressed: has(CDIS_SELECTED),
                focused: has(CDIS_FOCUS) && keyboard,
                disabled: has(CDIS_DISABLED),
                checked: is_checked(button),
            },
        );
        let Some(mut canvas) = Canvas::new(draw.hdc, look.w, look.h, look.theme.background) else {
            return false;
        };
        let (c, t) = (&mut canvas, self.t);
        let text = text_of(button);
        match id {
            id::GAME => look.card(c, icon::GAME, &text, t.game_note),
            id::NORMAL => look.card(c, icon::NORMAL, &text, t.normal_note),
            id::GENERAL => look.card(c, icon::GENERAL, &text, t.general_note),
            id::REMEMBER => look.check(c, &text),
            id::SYSTEM_AUDIO => {
                let symbol = if look.state.checked { icon::SOUND } else { icon::NO_SOUND };
                look.tile(c, symbol, &text, false);
            }
            id::MICROPHONE => look.tile(c, icon::MICROPHONE, &text, true),
            id::CURSOR => look.tile(c, icon::CURSOR, &text, false),
            id::RECORD => look.button(c, Kind::Primary, "", &text, false),
            id::PAUSE => {
                let symbol = if self.paused.get() { icon::PLAY } else { icon::PAUSE };
                look.button(c, Kind::Secondary, symbol, &text, false);
            }
            id::PICK_REGION => look.button(c, Kind::Secondary, icon::REGION, &text, false),
            id::CHANGE_FOLDER => look.button(c, Kind::Secondary, "", &text, false),
            id::CHANGE_MODE => look.button(c, Kind::Quiet, icon::BACK, &text, false),
            id::OPEN_FOLDER => look.button(c, Kind::Quiet, icon::FOLDER, &text, false),
            id::ADVANCED => {
                let symbol = if self.advanced.get() { icon::UP } else { icon::DOWN };
                look.button(c, Kind::Quiet, symbol, &text, true);
            }
            _ => return false,
        }
        canvas.copy_to(draw.hdc, draw.rc.left, draw.rc.top);
        true
    }

    /// Draws a closed drop-down list.
    fn draw_combo(&self, combo: HWND, dc: HDC) {
        let mut area = RECT::default();
        // SAFETY: plain queries on a live control.
        let (focused, enabled) = unsafe {
            let _ = GetClientRect(combo, &mut area);
            (GetFocus() == combo, IsWindowEnabled(combo).as_bool())
        };
        let keyboard = send(combo, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
        let look = self.look(
            &area,
            State {
                hot: self.hot_combo.get() == combo,
                focused: focused && keyboard,
                disabled: !enabled,
                ..Default::default()
            },
        );
        if let Some(mut canvas) = Canvas::new(dc, look.w, look.h, look.theme.background) {
            look.combo(&mut canvas, &text_of(combo));
            canvas.copy_to(dc, 0, 0);
        }
    }

    /// Draws one line of an open drop-down list.
    fn draw_item(&self, draw: &DRAWITEMSTRUCT) {
        let (combo, index) = (draw.hwndItem, draw.itemID as usize);
        // The closed part is drawn by `draw_combo`.
        if draw.itemState.0 & ODS_COMBOBOXEDIT.0 != 0 || draw.itemID == u32::MAX {
            return;
        }
        let length = send(combo, CB_GETLBTEXTLEN, index, 0);
        if length < 0 {
            return;
        }
        let mut text = vec![0u16; length as usize + 1];
        let got = send(combo, CB_GETLBTEXT, index, text.as_mut_ptr() as isize);
        text.truncate(got.clamp(0, length) as usize);
        let state = State {
            hot: draw.itemState.0 & ODS_SELECTED.0 != 0,
            checked: index == self.current.get(),
            ..Default::default()
        };
        let look = self.look(&draw.rcItem, state);
        if let Some(mut canvas) = Canvas::new(draw.hDC, look.w, look.h, look.theme.surface) {
            look.item(&mut canvas, &String::from_utf16_lossy(&text));
            canvas.copy_to(draw.hDC, draw.rcItem.left, draw.rcItem.top);
        }
    }

    /// The window itself: only the symbol of the mode, next to its name.
    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: BeginPaint and EndPaint are paired on our own window.
        unsafe {
            let dc = BeginPaint(self.window, &mut ps);
            if self.page.get() == Page::Main {
                let area = RECT { left: 0, top: 0, right: self.scale(32), bottom: self.scale(32) };
                let look = self.look(&area, State::default());
                if let Some(mut c) = Canvas::new(dc, look.w, look.h, look.theme.background) {
                    let symbol = match self.mode.get() {
                        Mode::Game => icon::GAME,
                        Mode::Normal => icon::NORMAL,
                        Mode::General => icon::GENERAL,
                    };
                    look.badge(&mut c, symbol);
                    c.copy_to(dc, self.scale(20), self.scale(16));
                }
            }
            let _ = EndPaint(self.window, &ps);
        }
    }

    /// Brings texts and enabled states in line with the current state.
    fn refresh(&self) {
        let (c, t) = (&self.controls, self.t);
        let phase = self.phase.get();
        let idle = phase == Phase::Idle;
        let running = phase == Phase::Recording;
        let title =
            if self.page.get() == Page::Chooser { t.question } else { t.mode(self.mode.get()) };
        set_text(c.title, title);
        for control in [
            c.change_mode,
            c.source,
            c.pick_region,
            c.system_audio,
            c.cursor,
            c.fps,
            c.quality,
            c.change_folder,
        ] {
            enable(control, idle);
        }
        // While recording, the microphone can be muted if it is being recorded.
        if idle {
            enable(c.microphone, true);
        }
        enable(c.record, idle || running);
        set_text(c.record, if idle { t.record } else { t.stop });
        enable(c.pause, running);
        set_text(c.pause, if self.paused.get() { t.resume } else { t.pause });
        set_text(c.advanced, if self.advanced.get() { t.advanced_hide } else { t.advanced_show });
        let mic = is_checked(c.microphone);
        set_text(c.mic_state, if mic { t.mic_on } else { t.mic_off });
        if idle {
            self.show_summary(self.expected_plan());
        }
        // SAFETY: plain calls on live controls of this thread.
        unsafe {
            // Its colour shows whether the recording is running.
            let _ = InvalidateRect(Some(c.clock), None, true);
            let focus = GetFocus();
            if IsChild(self.window, focus).as_bool() && !IsWindowEnabled(focus).as_bool() {
                // A disabled control would swallow the keyboard.
                let next =
                    if IsWindowEnabled(c.record).as_bool() { c.record } else { c.open_folder };
                let _ = SetFocus(Some(next));
            }
        }
    }

    fn show_summary(&self, plan: Option<VideoPlan>) {
        let t = self.t;
        let text = plan.map(|p| {
            let overrides = self.config.borrow().overrides;
            let custom = overrides != Default::default();
            let (width, height) = p.size();
            let slower = Overrides { fps: Some(60), ..overrides };
            let hint = p.fps > 60
                && !p.sharp
                && plan_for(self.mode.get(), &self.machine, (width, height), 60, slower).sharp;
            format!(
                "{}: {}×{} · {} FPS · {:.0} Mbps · {}",
                if custom { t.custom } else { t.automatic },
                width,
                height,
                p.fps,
                f64::from(p.bitrate) / 1e6,
                match (p.sharp, self.machine.hardware_encoder) {
                    _ if hint => t.sharper_at_60,
                    (true, _) => t.sharp,
                    (false, true) => t.by_gpu,
                    (false, false) => t.by_cpu,
                },
            )
        });
        set_text(self.controls.summary, &text.unwrap_or_default());
    }

    /// What would be recorded if the user pressed Record now.
    fn expected_plan(&self) -> Option<VideoPlan> {
        let source = self.selected.borrow().clone();
        let (target, region) = source.resolve()?;
        let refresh = system::monitor_of(target)?.refresh_hz;
        let size = match region {
            Some(r) => (r.w, r.h),
            None => system::size_of_target(target)?,
        };
        let overrides = self.config.borrow().overrides;
        Some(plan_for(self.mode.get(), &self.machine, size, refresh, overrides))
    }

    fn status(&self, text: &str) {
        let status = self.controls.status;
        set_text(status, text);
        if !text.is_empty() {
            // SAFETY: tells screen readers to read the new text.
            unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_LIVEREGIONCHANGED,
                    status,
                    OBJID_CLIENT.0,
                    CHILDID_SELF as i32,
                );
            }
        }
    }

    /// Marks the status line as text that screen readers announce on change.
    fn announce_status(&self) -> Result<()> {
        // SAFETY: COM is initialised on this thread; the control is live.
        unsafe {
            let services: IAccPropServices =
                CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER)?;
            services.SetHwndProp(
                self.controls.status,
                OBJID_CLIENT.0 as u32,
                CHILDID_SELF,
                LiveSetting_Property_GUID,
                &VARIANT::from(Polite.0),
            )
        }
    }

    /// Puts the keyboard back where it was before the user left the window.
    fn restore_focus(&self) {
        let last = self.last_focus.get();
        // SAFETY: plain calls; a stale handle just fails the checks.
        unsafe {
            let usable = IsChild(self.window, last).as_bool()
                && IsWindowVisible(last).as_bool()
                && IsWindowEnabled(last).as_bool();
            if usable {
                let _ = SetFocus(Some(last));
            } else {
                self.focus_first();
            }
        }
    }

    // ---- Settings ----

    fn save_config(&self) {
        let saved = self.config.borrow().save();
        if saved.is_err() {
            self.status(self.t.settings_not_saved);
        }
    }

    fn folder(&self) -> PathBuf {
        self.config.borrow().folder.clone().unwrap_or_else(default_folder)
    }

    fn show_folder(&self) {
        set_text(self.controls.folder, &format!("{}: {}", self.t.folder, self.folder().display()));
    }

    fn change_folder(&self) {
        self.busy.set(true);
        // SAFETY: COM calls on objects created here; the path is copied, then freed.
        let picked: Result<PathBuf> = unsafe {
            (|| {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
                let options = dialog.GetOptions()?;
                dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
                dialog.Show(Some(self.window))?;
                let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = name.to_hstring();
                CoTaskMemFree(Some(name.as_ptr() as _));
                Ok(PathBuf::from(path.to_os_string()))
            })()
        };
        self.busy.set(false);
        if let Ok(path) = picked {
            self.config.borrow_mut().folder = Some(path);
            self.save_config();
            self.show_folder();
        }
    }

    fn open_folder(&self) {
        let folder = self.folder();
        // Only ever open a real directory, never a file the shell would run.
        if std::fs::create_dir_all(&folder).is_err() || !folder.is_dir() {
            self.status(
                &self.t.error(&crate::recorder::Error::Folder(std::io::ErrorKind::NotFound.into())),
            );
            return;
        }
        // SAFETY: all strings outlive the call.
        unsafe {
            ShellExecuteW(
                Some(self.window),
                w!("explore"),
                &HSTRING::from(folder.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }

    fn overrides_changed(&self) {
        let c = &self.controls;
        {
            let mut config = self.config.borrow_mut();
            config.overrides.fps =
                selection(c.fps).checked_sub(1).and_then(|i| FPS_CHOICES.get(i).copied());
            config.overrides.quality = match selection(c.quality) {
                1 => Some(Quality::Low),
                2 => Some(Quality::Medium),
                3 => Some(Quality::High),
                _ => None,
            };
        }
        self.save_config();
        self.refresh();
    }

    // ---- Sources ----

    fn refresh_sources(&self) {
        let monitors = system::monitors();
        let mut list = vec![Source::Automatic];
        list.extend(monitors.into_iter().map(Source::Monitor));
        let current = self.selected.borrow().clone();
        if matches!(current, Source::Region(..)) {
            list.push(current.clone());
        }
        list.extend(system::windows().into_iter().map(Source::Window));

        // The recorded window may be closed by now; fall back to the first entry.
        let index = list.iter().position(|s| s.same(&current)).unwrap_or(0);
        let names: Vec<String> = list.iter().enumerate().map(|(i, s)| self.name(i, s)).collect();
        *self.selected.borrow_mut() = list[index].clone();
        *self.sources.borrow_mut() = list;
        fill_combo(self.controls.source, &names, index);
    }

    fn name(&self, index: usize, source: &Source) -> String {
        let t = self.t;
        match source {
            Source::Automatic => t.source_auto.into(),
            Source::Monitor(m) => {
                let primary = if m.primary { format!(", {}", t.primary) } else { String::new() };
                format!("{} {index} ({}×{}{primary})", t.screen, m.area.w, m.area.h)
            }
            Source::Window(w) => format!("{}: {}", t.window, w.title),
            Source::Region(_, r) => format!("{}: {}×{}", t.region, r.w, r.h),
        }
    }

    fn source_selected(&self) {
        let picked = self.sources.borrow().get(selection(self.controls.source)).cloned();
        if let Some(source) = picked {
            *self.selected.borrow_mut() = source;
        }
        self.refresh();
    }

    fn pick_region(&self) {
        if self.phase.get() != Phase::Idle || self.busy.get() {
            return;
        }
        // SAFETY: hides our own window while the overlay is open.
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
        self.busy.set(true);
        let region = region::pick(self.t.region_help);
        self.busy.set(false);
        self.show_window();
        if let Ok(Some((monitor, area))) = region {
            *self.selected.borrow_mut() = Source::Region(monitor, area);
        }
        self.refresh_sources();
        self.refresh();
    }

    // ---- Recording ----

    fn toggle_record(&self, by_key: bool) {
        if self.busy.get() {
            return;
        }
        match self.phase.get() {
            Phase::Idle if self.page.get() == Page::Chooser => self.show_window(),
            Phase::Idle => self.start(),
            Phase::Recording => self.stop(by_key),
            Phase::Starting | Phase::Saving => {}
        }
    }

    fn start(&self) {
        let source = self.selected.borrow().clone();
        let Some((target, region)) = source.resolve() else {
            self.refresh_sources();
            return self.status(&self.t.error(&crate::recorder::Error::SourceGone));
        };
        let c = &self.controls;
        let extras = Extras {
            system_audio: is_checked(c.system_audio),
            microphone: is_checked(c.microphone),
            cursor: is_checked(c.cursor),
        };
        let request = Request {
            target,
            region,
            mode: self.mode.get(),
            extras,
            overrides: self.config.borrow().overrides,
            machine: self.machine,
            folder: self.folder(),
        };
        // An empty text takes away the last notification, or it would be recorded.
        self.balloon("");
        let events = self.events_out.clone();
        let window = self.window.0 as isize;
        let recorder = Recorder::start(request, move |event| {
            let _ = events.send(event);
            // The message only says "look at the channel": other programs can
            // post messages too, so it must not carry a pointer.
            // SAFETY: posting to a window that is gone just fails.
            let _ =
                unsafe { PostMessageW(Some(HWND(window as _)), WM_EVENTS, WPARAM(0), LPARAM(0)) };
        });
        match recorder {
            Ok(r) => {
                *self.recorder.borrow_mut() = Some(r);
                self.phase.set(Phase::Starting);
                self.paused.set(false);
                self.stopped_by_key.set(false);
                self.audio_problem.set(None);
                enable(c.microphone, extras.microphone);
                set_text(c.clock, "00:00");
                self.status(self.t.starting);
                self.refresh();
                self.layout();
                // SAFETY: our own window; keeps it out of the video when it is shown.
                let _ = unsafe { SetWindowDisplayAffinity(self.window, WDA_EXCLUDEFROMCAPTURE) };
            }
            Err(_) => self.status(&self.t.error(&crate::recorder::Error::Crashed)),
        }
    }

    fn stop(&self, by_key: bool) {
        if self.phase.get() != Phase::Recording {
            return;
        }
        self.stopped_by_key.set(by_key);
        self.phase.set(Phase::Saving);
        if let Some(r) = &*self.recorder.borrow() {
            r.stop();
        }
        self.status(self.t.saving);
        self.refresh();
        self.tray(NIM_MODIFY);
    }

    fn toggle_pause(&self) {
        if self.phase.get() != Phase::Recording {
            return;
        }
        let paused = self.recorder.borrow().as_ref().is_some_and(Recorder::toggle_pause);
        self.paused.set(paused);
        self.status(if paused { self.t.paused } else { self.t.recording });
        self.refresh();
        self.tray(NIM_MODIFY);
    }

    fn handle_events(&self) {
        while let Ok(event) = self.events_in.try_recv() {
            match event {
                Event::Started(plan) => self.started(plan),
                Event::FpsLowered(fps) => self.status(&format!("{} {fps}", self.t.fps_lowered)),
                Event::AudioProblem(kind) => {
                    let text = self.t.audio_problem(kind);
                    if self.phase.get() == Phase::Starting {
                        self.audio_problem.set(Some(text));
                        continue;
                    }
                    self.status(text);
                    self.balloon(text);
                }
                Event::Finished { file, error } => self.finished(file, error),
            }
        }
    }

    fn started(&self, plan: VideoPlan) {
        self.phase.set(Phase::Recording);
        let problem = self.audio_problem.take();
        self.status(problem.unwrap_or(self.t.recording));
        self.refresh();
        self.show_summary(Some(plan));
        // SAFETY: timer and visibility of our own window.
        unsafe {
            SetTimer(Some(self.window), TIMER_CLOCK, 250, None);
            // Asks Windows to wait for the file if the user shuts down now.
            let _ = ShutdownBlockReasonCreate(self.window, &HSTRING::from(self.t.saving));
            let _ = ShowWindow(self.window, SW_HIDE);
        }
        self.tray(NIM_MODIFY);
        let how = if self.has_hotkeys.get() { self.t.how_to_stop } else { self.t.how_to_stop_icon };
        let mic = is_checked(self.controls.microphone).then_some(self.t.mic_recorded);
        let text = [problem, mic, Some(how)].into_iter().flatten().collect::<Vec<_>>().join(" ");
        if self.show_notice(&text).is_err() {
            self.close_notice();
            self.balloon(&text);
        }
        if self.quit_when_saved.get() {
            self.stop(false);
        }
    }

    /// Says how to stop, and that the microphone is on, in a small window that
    /// the video does not contain. A Windows notification would be recorded.
    fn show_notice(&self, text: &str) -> Result<()> {
        self.close_notice();
        let area = self.work_area();
        let font = self.fonts.get().body;
        let gap = self.scale(16);
        let style = WS_POPUP.0 | WS_BORDER.0 | (SS_CENTER | SS_CENTERIMAGE | SS_NOPREFIX) as u32;
        // SAFETY: a child-like popup of our own window; it is destroyed by
        // `close_notice` or together with the main window. The device context
        // is released before the block ends.
        unsafe {
            let notice = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                &HSTRING::from(text),
                WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(self.window),
                None,
                None,
                None,
            )?;
            self.notice.set(notice);
            SetWindowDisplayAffinity(notice, WDA_EXCLUDEFROMCAPTURE)?;
            send(notice, WM_SETFONT, font.0 as usize, 0);
            let mut size = SIZE::default();
            let dc = GetDC(Some(notice));
            let old = SelectObject(dc, font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old);
            ReleaseDC(Some(notice), dc);
            let width = (size.cx + 2 * gap).min(area.right - area.left);
            let height = size.cy + 2 * self.scale(10);
            SetWindowPos(
                notice,
                None,
                area.right - width - gap.min((area.right - area.left - width) / 2),
                area.bottom - height - gap,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            SetTimer(Some(self.window), TIMER_NOTICE, NOTICE_TIME, None);
        }
        Ok(())
    }

    fn close_notice(&self) {
        let notice = self.notice.replace(HWND::default());
        // SAFETY: our own timer and window; destroyed once because the cell is emptied.
        unsafe {
            let _ = KillTimer(Some(self.window), TIMER_NOTICE);
            if !notice.is_invalid() {
                let _ = DestroyWindow(notice);
            }
        }
    }

    fn finished(&self, file: Option<PathBuf>, error: Option<crate::recorder::Error>) {
        let recorder = self.recorder.borrow_mut().take();
        drop(recorder);
        self.phase.set(Phase::Idle);
        self.paused.set(false);
        // SAFETY: our own window and timer.
        unsafe {
            let _ = KillTimer(Some(self.window), TIMER_CLOCK);
            let _ = ShutdownBlockReasonDestroy(self.window);
            let _ = SetWindowDisplayAffinity(self.window, WDA_NONE);
        }
        self.close_notice();
        // Leave as the user asked, unless there is a problem to tell about.
        if self.quit_when_saved.replace(false) && error.is_none() {
            // SAFETY: ends the message loop through WM_DESTROY.
            let _ = unsafe { DestroyWindow(self.window) };
            return;
        }
        let name = file
            .as_deref()
            .and_then(|f| f.file_name())
            .map(|n| format!("{}: {}", self.t.saved, n.to_string_lossy()));
        let text = [error.map(|e| self.t.error(&e)), name]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        self.status(&text);
        self.refresh();
        self.layout();
        self.focus_first();
        self.tray(NIM_MODIFY);
        if self.stopped_by_key.get() {
            // Do not pull the user out of a game: taskbar button and balloon only.
            // SAFETY: our own window.
            let _ = unsafe { ShowWindow(self.window, SW_SHOWMINNOACTIVE) };
        } else {
            // The window shows the result itself.
            return self.show_window();
        }
        self.balloon(&text);
    }

    fn update_clock(&self) {
        let time = self.time();
        set_text(self.controls.clock, &time);
        self.tray(NIM_MODIFY);
    }

    fn time(&self) -> String {
        let s = self.recorder.borrow().as_ref().map_or(0, |r| r.elapsed().as_secs());
        if s >= 3600 {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{:02}:{:02}", s / 60, s % 60)
        }
    }

    // ---- Window and tray ----

    fn show_window(&self) {
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(self.window, SW_SHOW);
            let _ = ShowWindow(self.window, SW_RESTORE);
            let _ = SetForegroundWindow(self.window);
        }
    }

    fn close(&self) {
        if self.phase.get() != Phase::Idle {
            // Already being saved: nothing to ask, just leave afterwards.
            if self.quit_when_saved.get() || self.phase.get() == Phase::Saving {
                self.quit_when_saved.set(true);
                return;
            }
            // SAFETY: a modal message box; the string outlives it.
            let answer = unsafe {
                MessageBoxW(
                    Some(self.window),
                    &HSTRING::from(self.t.quit_question),
                    TITLE,
                    MB_YESNO | MB_ICONQUESTION,
                )
            };
            if answer != IDYES {
                return;
            }
            // The recording may have ended while the question was open.
            if self.phase.get() != Phase::Idle {
                self.quit_when_saved.set(true);
                self.stop(false);
                return;
            }
        }
        // SAFETY: ends the message loop through WM_DESTROY.
        let _ = unsafe { DestroyWindow(self.window) };
    }

    fn icon_data(&self) -> NOTIFYICONDATAW {
        // SAFETY: loads the shared icon embedded in this exe.
        let icon = unsafe {
            GetModuleHandleW(None)
                .and_then(|m| LoadIconW(Some(m.into()), PCWSTR(1 as _)))
                .unwrap_or_default()
        };
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let state = match self.phase.get() {
            Phase::Recording if self.paused.get() => {
                format!(" · {} {}", self.t.paused, self.time())
            }
            Phase::Recording => format!(" · {} {}", self.t.recording, self.time()),
            Phase::Saving => format!(" · {}", self.t.saving),
            Phase::Idle | Phase::Starting => String::new(),
        };
        let recording = matches!(self.phase.get(), Phase::Recording);
        let mic = if recording && is_checked(self.controls.microphone) {
            format!(" · {}", self.t.mic_recorded)
        } else {
            String::new()
        };
        copy_text(&mut data.szTip, &format!("UMT Recorder{state}{mic}"));
        data
    }

    fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        // SAFETY: the structure outlives the call. Failing (Explorer is
        // restarting) is fine: TaskbarCreated adds the icon again.
        let _ = unsafe { Shell_NotifyIconW(action, &self.icon_data()) };
    }

    fn balloon(&self, text: &str) {
        let mut data = self.icon_data();
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_USER | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME;
        copy_text(&mut data.szInfoTitle, "UMT Recorder");
        copy_text(&mut data.szInfo, text);
        // SAFETY: see `tray`.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn tray_menu(&self) {
        let t = self.t;
        let recording = self.phase.get() == Phase::Recording;
        // SAFETY: the menu is destroyed after use; strings outlive the calls.
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let add = |id: i32, text: &str| {
                let _ = AppendMenuW(menu, MF_STRING, id as usize, &HSTRING::from(text));
            };
            if recording {
                add(id::RECORD, t.stop);
                add(id::PAUSE, if self.paused.get() { t.resume } else { t.pause });
            } else if self.page.get() == Page::Main && self.phase.get() == Phase::Idle {
                add(id::RECORD, t.record);
            }
            add(id::SHOW, t.show);
            add(id::OPEN_FOLDER, t.open_folder);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            add(id::QUIT, t.quit);
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            // Needed so that the menu closes when the user clicks elsewhere.
            let _ = SetForegroundWindow(self.window);
            let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, at.x, at.y, None, self.window, None);
            let _ = DestroyMenu(menu);
        }
    }

    fn command(&self, id: i32, code: u32) {
        match id {
            id::GAME => self.choose(Mode::Game),
            id::NORMAL => self.choose(Mode::Normal),
            id::GENERAL => self.choose(Mode::General),
            id::CHANGE_MODE if self.phase.get() == Phase::Idle => self.go_to(Page::Chooser),
            id::SOURCE | id::FPS | id::QUALITY if code == CBN_DROPDOWN => {
                let c = &self.controls;
                let combo = match id {
                    id::SOURCE => {
                        self.refresh_sources();
                        c.source
                    }
                    id::FPS => c.fps,
                    _ => c.quality,
                };
                self.current.set(selection(combo));
            }
            id::PICK_REGION => self.pick_region(),
            id::ENTER => {
                // SAFETY: plain query.
                let focus = unsafe { GetFocus() };
                let kind = send(focus, WM_GETDLGCODE, 0, 0) as u32;
                if kind & (DLGC_DEFPUSHBUTTON | DLGC_UNDEFPUSHBUTTON) != 0 {
                    send(focus, BM_CLICK, 0, 0);
                }
            }
            id::SOURCE if code == CBN_SELCHANGE => self.source_selected(),
            id::FPS | id::QUALITY if code == CBN_SELCHANGE => self.overrides_changed(),
            id::MICROPHONE => {
                let on = is_checked(self.controls.microphone);
                if let Some(r) = &*self.recorder.borrow() {
                    r.mute_microphone(!on);
                }
                if self.phase.get() == Phase::Idle && self.mode.get() == Mode::Normal {
                    self.config.borrow_mut().normal_mic_off = !on;
                    self.save_config();
                }
                self.refresh();
            }
            id::ADVANCED => {
                self.advanced.set(!self.advanced.get());
                self.refresh();
                self.layout();
            }
            id::CHANGE_FOLDER => self.change_folder(),
            id::OPEN_FOLDER => self.open_folder(),
            id::RECORD => self.toggle_record(false),
            id::PAUSE => self.toggle_pause(),
            id::SHOW => self.show_window(),
            id::QUIT => self.close(),
            _ => {}
        }
    }

    /// Returns `None` for messages Windows should handle itself.
    fn message(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_COMMAND => {
                self.command((wp.0 & 0xFFFF) as i32, (wp.0 >> 16) as u32 & 0xFFFF);
            }
            WM_HOTKEY => match wp.0 as i32 {
                HOTKEY_RECORD => self.toggle_record(true),
                HOTKEY_PAUSE => self.toggle_pause(),
                _ => {}
            },
            WM_EVENTS => self.handle_events(),
            WM_TIMER if wp.0 == TIMER_CLOCK => self.update_clock(),
            WM_TIMER if wp.0 == TIMER_NOTICE => self.close_notice(),
            WM_TRAY => match lp.0 as u32 {
                WM_LBUTTONUP => self.show_window(),
                WM_RBUTTONUP => self.tray_menu(),
                _ => {}
            },
            WM_SHOW_EXISTING => self.show_window(),
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
                return Some(self.color(msg, HDC(wp.0 as _), HWND(lp.0 as _)));
            }
            WM_NOTIFY => {
                // SAFETY: Windows delivers WM_NOTIFY only from this process, with
                // a pointer to a structure that starts with NMHDR.
                let header = unsafe { &*(lp.0 as *const NMHDR) };
                if header.code != NM_CUSTOMDRAW {
                    return None;
                }
                // SAFETY: NM_CUSTOMDRAW from a button always carries NMCUSTOMDRAW.
                let draw = unsafe { &*(lp.0 as *const NMCUSTOMDRAW) };
                let ours = draw.dwDrawStage == CDDS_PREPAINT
                    && self.draw_button(header.idFrom as i32, draw);
                return ours.then_some(LRESULT(CDRF_SKIPDEFAULT as isize));
            }
            WM_DRAWITEM => {
                // SAFETY: Windows passes a valid DRAWITEMSTRUCT with this message.
                let draw = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
                if !self.is_combo(draw.hwndItem) {
                    return None;
                }
                self.draw_item(draw);
                return Some(LRESULT(1));
            }
            WM_ERASEBKGND => {
                let mut area = RECT::default();
                // SAFETY: `wp` is the device context to erase; the brush is a stock object.
                unsafe {
                    let dc = HDC(wp.0 as _);
                    let _ = GetClientRect(self.window, &mut area);
                    SetDCBrushColor(dc, self.theme.get().background.gdi());
                    FillRect(dc, &area, HBRUSH(GetStockObject(DC_BRUSH).0));
                }
                return Some(LRESULT(1));
            }
            WM_ACTIVATE => {
                if wp.0 & 0xFFFF == WA_INACTIVE as usize {
                    // SAFETY: plain query.
                    self.last_focus.set(unsafe { GetFocus() });
                }
                return None;
            }
            WM_SETFOCUS => {
                // Later, not now: Windows also passes through here while a click
                // moves the focus to a button, and that click must not be lost.
                // SAFETY: posts to our own window.
                let _ = unsafe {
                    PostMessageW(Some(self.window), WM_RESTORE_FOCUS, WPARAM(0), LPARAM(0))
                };
            }
            WM_RESTORE_FOCUS => {
                // SAFETY: plain query.
                if unsafe { GetFocus() } == self.window {
                    self.restore_focus();
                }
            }
            WM_PAINT => self.paint(),
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                if Theme::current() != self.theme.get() {
                    self.apply_theme();
                }
                if self.wanted_size() != self.size.get() {
                    self.make_fonts();
                    self.layout();
                }
                return None;
            }
            WM_DPICHANGED => {
                self.make_fonts();
                self.layout();
            }
            WM_CLOSE => self.close(),
            // Windows is shutting down: finish the file before the process ends.
            WM_ENDSESSION if wp.0 != 0 => {
                let recorder = self.recorder.borrow_mut().take();
                drop(recorder);
            }
            WM_DESTROY => {
                self.tray(NIM_DELETE);
                // SAFETY: ends the loop in `run`.
                unsafe { PostQuitMessage(0) };
            }
            m if m == self.taskbar_created && m != 0 => self.tray(NIM_ADD),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn color(&self, msg: u32, dc: HDC, control: HWND) -> LRESULT {
        let c = &self.controls;
        let t = self.theme.get();
        let quiet = [c.subtitle, c.source_label, c.fps_label, c.quality_label, c.mic_state];
        let small = [c.summary, c.shortcuts, c.folder];
        let recording = self.phase.get() == Phase::Recording && !self.paused.get();
        let text = if (control == c.mic_state && is_checked(c.microphone))
            || (control == c.clock && recording)
        {
            t.danger
        } else if quiet.contains(&control) || small.contains(&control) {
            t.muted
        } else {
            t.text
        };
        let ground = if msg == WM_CTLCOLORLISTBOX { t.surface } else { t.background };
        // SAFETY: `dc` is the device context Windows passed with this message;
        // the brush is a stock object that takes its colour from `dc`.
        unsafe {
            SetTextColor(dc, text.gdi());
            SetBkColor(dc, ground.gdi());
            SetDCBrushColor(dc, ground.gdi());
            LRESULT(GetStockObject(DC_BRUSH).0 as isize)
        }
    }
}

/// Makes the closed list exactly `height` pixels tall. Windows adds its own
/// borders to the height it is given, so measure and correct.
fn fit_combo(combo: HWND, height: i32) {
    let mut area = RECT::default();
    send(combo, CB_SETITEMHEIGHT, usize::MAX, height as isize);
    // SAFETY: plain query on a live control.
    let _ = unsafe { GetWindowRect(combo, &mut area) };
    let extra = area.bottom - area.top - height;
    send(combo, CB_SETITEMHEIGHT, usize::MAX, (height - extra).max(1) as isize);
}

/// Draws the closed drop-down lists; everything else stays with Windows.
unsafe extern "system" fn combo_proc(
    combo: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: `combo` is the live control this message is for; BeginPaint and
    // EndPaint are paired; unhandled messages go on unchanged.
    unsafe {
        let redraw = || {
            let _ = InvalidateRect(Some(combo), None, false);
        };
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(combo, &mut ps);
                with_app(|a| a.draw_combo(combo, dc));
                let _ = EndPaint(combo, &ps);
                return LRESULT(0);
            }
            WM_PRINTCLIENT => {
                with_app(|a| a.draw_combo(combo, HDC(wp.0 as _)));
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE => {
                let entered = with_app(|a| a.hot_combo.replace(combo) != combo);
                if entered == Some(true) {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: combo,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut track);
                    redraw();
                }
            }
            WM_MOUSELEAVE => {
                with_app(|a| a.hot_combo.set(HWND::default()));
                redraw();
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(combo, Some(combo_proc), id);
            }
            _ => {}
        }
        let result = DefSubclassProc(combo, msg, wp, lp);
        // Windows paints directly after these; put our picture back.
        if matches!(
            msg,
            WM_SETFOCUS
                | WM_KILLFOCUS
                | WM_ENABLE
                | WM_LBUTTONDOWN
                | WM_LBUTTONUP
                | WM_KEYDOWN
                | WM_CAPTURECHANGED
                | WM_UPDATEUISTATE
                | WM_COMMAND
                | CB_SETCURSEL
                | CB_SHOWDROPDOWN
        ) {
            redraw();
        }
        result
    }
}

fn copy_text(target: &mut [u16], text: &str) {
    let room = target.len() - 1;
    let mut used = 0;
    for ch in text.chars() {
        let mut units = [0u16; 2];
        let units = ch.encode_utf16(&mut units);
        if used + units.len() > room {
            break;
        }
        target[used..used + units.len()].copy_from_slice(units);
        used += units.len();
    }
    target[used] = 0;
}

unsafe extern "system" fn proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    with_app(|app| app.message(msg, wp, lp))
        .flatten()
        // SAFETY: default handling with the unchanged arguments.
        .unwrap_or_else(|| unsafe { DefWindowProcW(window, msg, wp, lp) })
}

#[cfg(test)]
mod tests {
    use super::copy_text;

    #[test]
    fn long_text_is_cut_at_a_character() {
        let mut buffer = [7u16; 4];
        copy_text(&mut buffer, "ab😀");
        assert_eq!(buffer[..3], [u16::from(b'a'), u16::from(b'b'), 0]);
        copy_text(&mut buffer, "a😀b");
        assert_eq!(String::from_utf16(&buffer[..3]).unwrap(), "a😀");
        assert_eq!(buffer[3], 0);
    }
}
