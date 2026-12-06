//! A small native installer/preferences window. It never displays error dialogs.
use crate::lifecycle::{self, Preferences};
use std::cell::Cell;
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const BACKGROUND: i32 = 401;
pub const UPDATES: i32 = 402;
pub const AUTOSTART: i32 = 403;
const ACTION: i32 = 404;
const STATUS: i32 = 405;
const CANCEL: i32 = 406;
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Install,
    Preferences,
    Uninstall,
}
struct Context {
    Mode: Mode,
    Parent: HWND,
    Font: Cell<HFONT>,
    Installed: Cell<bool>,
    Busy: Cell<bool>,
    Claimed: Arc<AtomicBool>,
}
fn Wide(S: &str) -> Vec<u16> {
    S.encode_utf16().chain(Some(0)).collect()
}
unsafe fn ContextOf(Window: HWND) -> Option<&'static Context> {
    unsafe { (GetWindowLongPtrW(Window, GWLP_USERDATA) as *const Context).as_ref() }
}
unsafe extern "system" fn Proc(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        Dispatch(Window, Message, W, L)
    })) {
        Ok(R) => R,
        Err(_) => {
            crate::ui::Log("[TaskLens:Setup] Installer callback failed");
            unsafe {
                SetWindowTextW(
                    GetDlgItem(Window, STATUS),
                    Wide("Could not complete setup. Close this window and try again.").as_ptr(),
                );
            }
            0
        }
    }
}
unsafe fn Dispatch(Window: HWND, Message: u32, W: usize, L: isize) -> isize {
    unsafe {
        if Message == WM_NCCREATE {
            let Create = &*(L as *const CREATESTRUCTW);
            SetWindowLongPtrW(Window, GWLP_USERDATA, Create.lpCreateParams as isize);
            if let Some(C) = ContextOf(Window) {
                C.Claimed.store(true, Ordering::Release);
            }
        }
        let Some(C) = ContextOf(Window) else {
            return DefWindowProcW(Window, Message, W, L);
        };
        match Message {
            WM_CREATE => {
                let Dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(Window).max(96) as i32;
                let Scale = |V: i32| V * Dpi / 96;
                let Font = CreateFontW(
                    -Scale(16),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    0,
                    0,
                    CLEARTYPE_QUALITY as u32,
                    0,
                    Wide("Segoe UI").as_ptr(),
                );
                C.Font.set(Font);
                let Make = |Class: &str, Text: &str, Style: u32, Id: i32, X, Y, Width, Height| {
                    let H = CreateWindowExW(
                        0,
                        Wide(Class).as_ptr(),
                        Wide(Text).as_ptr(),
                        WS_CHILD | WS_VISIBLE | Style,
                        Scale(X),
                        Scale(Y),
                        Scale(Width),
                        Scale(Height),
                        Window,
                        Id as usize as HMENU,
                        GetModuleHandleW(null()),
                        null(),
                    );
                    SendMessageW(H, WM_SETFONT, Font as usize, 0);
                    H
                };
                let Title = match C.Mode {
                    Mode::Install => "Install TaskLens Monitor",
                    Mode::Preferences => "TaskLens preferences",
                    Mode::Uninstall => "Uninstall TaskLens Monitor",
                };
                Make("STATIC", Title, 0, 0, 24, 20, 480, 28);
                let P = Preferences::Load();
                if C.Mode != Mode::Uninstall {
                    for (Id, Text, Checked, Y) in [
                        (
                            BACKGROUND,
                            "Want this to run in the background?",
                            P.Background,
                            64,
                        ),
                        (UPDATES, "Do you want updates?", P.Updates, 106),
                        (
                            AUTOSTART,
                            "Do you want this to auto-start?",
                            P.AutoStart,
                            148,
                        ),
                    ] {
                        let H = Make(
                            "BUTTON",
                            Text,
                            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                            Id,
                            24,
                            Y,
                            480,
                            28,
                        );
                        SendMessageW(
                            H,
                            BM_SETCHECK,
                            if Checked {
                                BST_CHECKED as usize
                            } else {
                                BST_UNCHECKED as usize
                            },
                            0,
                        );
                    }
                }
                let Note = if C.Mode == Mode::Uninstall {
                    "Your saved history and preferences will be kept."
                } else {
                    "Background: keep monitoring in the tray when closed. Updates: check GitHub once at launch. Auto-start: launch quietly at sign-in."
                };
                Make("STATIC", Note, 0, 0, 24, 192, 480, 52);
                Make(
                    "STATIC",
                    if C.Mode == Mode::Install {
                        "Installs for your Windows account. No administrator prompt."
                    } else {
                        "Changes apply when saved. Enabling updates starts checking next launch."
                    },
                    0,
                    STATUS,
                    24,
                    250,
                    480,
                    64,
                );
                Make(
                    "BUTTON",
                    match C.Mode {
                        Mode::Install => "Install",
                        Mode::Preferences => "Save",
                        Mode::Uninstall => "Uninstall",
                    },
                    WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
                    ACTION,
                    304,
                    330,
                    100,
                    32,
                );
                Make(
                    "BUTTON",
                    "Cancel",
                    WS_TABSTOP | BS_PUSHBUTTON as u32,
                    CANCEL,
                    414,
                    330,
                    90,
                    32,
                );
                0
            }
            WM_COMMAND => {
                let Id = (W & 0xffff) as i32;
                if Id == CANCEL {
                    DestroyWindow(Window);
                    return 0;
                }
                if Id != ACTION || C.Busy.replace(true) {
                    return 0;
                }
                EnableWindow(GetDlgItem(Window, ACTION), 0);
                if C.Installed.get() {
                    let R = lifecycle::InstalledExe().and_then(|P| lifecycle::Launch(&P, false));
                    C.Busy.set(false);
                    EnableWindow(GetDlgItem(Window, ACTION), 1);
                    if let Err(E) = R {
                        SetWindowTextW(GetDlgItem(Window, STATUS), Wide(&E).as_ptr());
                    } else {
                        DestroyWindow(Window);
                    }
                    return 0;
                }
                let P = Preferences {
                    Background: SendMessageW(GetDlgItem(Window, BACKGROUND), BM_GETCHECK, 0, 0)
                        == BST_CHECKED as isize,
                    Updates: SendMessageW(GetDlgItem(Window, UPDATES), BM_GETCHECK, 0, 0)
                        == BST_CHECKED as isize,
                    AutoStart: SendMessageW(GetDlgItem(Window, AUTOSTART), BM_GETCHECK, 0, 0)
                        == BST_CHECKED as isize,
                };
                let Result = match C.Mode {
                    Mode::Install => lifecycle::Install(P).map(|_| ()),
                    Mode::Preferences => std::env::current_exe()
                        .map_err(|E| E.to_string())
                        .and_then(|Exe| P.Save(&Exe)),
                    Mode::Uninstall => lifecycle::BeginUninstall(),
                };
                C.Busy.set(false);
                EnableWindow(GetDlgItem(Window, ACTION), 1);
                match Result {
                    Ok(()) => {
                        if C.Mode == Mode::Install {
                            C.Installed.set(true);
                            SetWindowTextW(
                                GetDlgItem(Window, STATUS),
                                Wide("Installed. Your choices have been saved.").as_ptr(),
                            );
                            SetWindowTextW(
                                GetDlgItem(Window, ACTION),
                                Wide("Open TaskLens").as_ptr(),
                            );
                            SetWindowTextW(GetDlgItem(Window, CANCEL), Wide("Close").as_ptr());
                        } else {
                            if !C.Parent.is_null() {
                                PostMessageW(C.Parent, lifecycle::PREFERENCES_CHANGED, 0, 0);
                            }
                            DestroyWindow(Window);
                        }
                    }
                    Err(E) => {
                        crate::ui::Log(&format!("[TaskLens:Setup] {E}"));
                        SetWindowTextW(GetDlgItem(Window, STATUS), Wide(&E).as_ptr());
                    }
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(Window);
                0
            }
            WM_NCDESTROY => {
                let Pointer = GetWindowLongPtrW(Window, GWLP_USERDATA) as *mut Context;
                SetWindowLongPtrW(Window, GWLP_USERDATA, 0);
                let Root = C.Parent.is_null();
                let Font = C.Font.get();
                if !Font.is_null() {
                    DeleteObject(Font);
                }
                drop(Box::from_raw(Pointer));
                if Root {
                    PostQuitMessage(0);
                }
                DefWindowProcW(Window, Message, W, L)
            }
            _ => DefWindowProcW(Window, Message, W, L),
        }
    }
}
pub fn Open(Parent: HWND, Mode: Mode) -> Result<HWND, String> {
    unsafe {
        let ClassName = Wide("TaskLensSetup");
        let Class = WNDCLASSW {
            lpfnWndProc: Some(Proc),
            hInstance: GetModuleHandleW(null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as HBRUSH,
            lpszClassName: ClassName.as_ptr(),
            ..zeroed()
        };
        if RegisterClassW(&Class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err("Cannot create setup controls".into());
        }
        let Claimed = Arc::new(AtomicBool::new(false));
        let Context = Box::new(Context {
            Mode,
            Parent,
            Font: Cell::new(null_mut()),
            Installed: Cell::new(false),
            Busy: Cell::new(false),
            Claimed: Arc::clone(&Claimed),
        });
        let Pointer = Box::into_raw(Context);
        let Window = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            ClassName.as_ptr(),
            Wide("TaskLens Monitor").as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            550,
            420,
            Parent,
            null_mut(),
            GetModuleHandleW(null()),
            Pointer.cast(),
        );
        if Window.is_null() {
            // WM_NCDESTROY releases the context if creation reached it.
            if !Claimed.load(Ordering::Acquire) {
                drop(Box::from_raw(Pointer));
            }
            return Err("Cannot open setup window".into());
        }
        let Dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(Window).max(96) as i32;
        SetWindowPos(
            Window,
            null_mut(),
            0,
            0,
            550 * Dpi / 96,
            420 * Dpi / 96,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        ShowWindow(Window, SW_SHOWNORMAL);
        Ok(Window)
    }
}
pub fn Run(Mode: Mode) -> Result<(), String> {
    unsafe {
        let Window = Open(null_mut(), Mode)?;
        let mut Message: MSG = zeroed();
        while IsWindow(Window) != 0 {
            let Result = GetMessageW(&mut Message, null_mut(), 0, 0);
            if Result < 0 {
                return Err("Setup message loop failed".into());
            }
            if Result == 0 {
                break;
            }
            if IsDialogMessageW(Window, &Message) == 0 {
                TranslateMessage(&Message);
                DispatchMessageW(&Message);
            }
        }
        Ok(())
    }
}
pub fn Route() -> Result<bool, String> {
    let Args = std::env::args().collect::<Vec<_>>();
    if Args.iter().any(|A| A == "--apply-maintenance") {
        lifecycle::ApplyMaintenance()?;
        return Ok(true);
    }
    if Args.iter().any(|A| A == "--uninstall") {
        Run(Mode::Uninstall)?;
        return Ok(true);
    }
    let Setup = std::env::current_exe()
        .ok()
        .and_then(|P| {
            P.file_stem()
                .map(|S| S.to_string_lossy().to_ascii_lowercase())
        })
        .is_some_and(|S| S == "tasklenssetup" || S.starts_with("tasklenssetup-"));
    if Setup || Args.iter().any(|A| A == "--install") {
        Run(Mode::Install)?;
        return Ok(true);
    }
    Ok(false)
}
