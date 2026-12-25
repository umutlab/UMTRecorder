#![windows_subsystem = "windows"]

use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, w};

fn main() {
    // Load DLLs from System32 only, so that nothing planted next to the exe
    // (say, in the Downloads folder) is picked up.
    // SAFETY: no preconditions; failing leaves the Windows default in place.
    let _ = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if let Err(e) = umt_recorder::ui::run() {
        let text = HSTRING::from(format!("{} (0x{:08X})", e.message(), e.code().0));
        // SAFETY: the strings outlive the call.
        unsafe { MessageBoxW(None, &text, w!("UMT Recorder"), MB_OK | MB_ICONERROR) };
    }
}
