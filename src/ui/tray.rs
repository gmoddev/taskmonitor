use super::*;
use windows_sys::Win32::UI::Shell::*;
pub(super) const CALLBACK: u32 = WM_APP + 73;
pub(super) const SHOW: i32 = 501;
pub(super) const PREFERENCES: i32 = 502;
pub(super) const QUIT: i32 = 503;
pub(super) fn Set(Window: HWND, Enabled: bool) -> bool {
    unsafe {
        let mut Data: NOTIFYICONDATAW = zeroed();
        Data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        Data.hWnd = Window;
        Data.uID = 1;
        if Enabled {
            Data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            Data.uCallbackMessage = CALLBACK;
            Data.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            let Tip = Wide("TaskLens Monitor · double-click to open");
            let N = Tip.len().min(Data.szTip.len());
            Data.szTip[..N].copy_from_slice(&Tip[..N]);
        }
        Shell_NotifyIconW(if Enabled { NIM_ADD } else { NIM_DELETE }, &Data) != 0
    }
}
pub(super) unsafe fn Menu(Window: HWND, C: &WindowContext) {
    unsafe {
        let Update = {
            let Ui = C.Ui.borrow();
            Ui.Preferences.Updates
                && Ui.Updater.as_ref().is_some_and(|U| {
                    matches!(
                        U.Snapshot(),
                        crate::updates::Status::Available(_) | crate::updates::Status::Failed(_, _)
                    )
                })
        };
        let Menu = CreatePopupMenu();
        if Menu.is_null() {
            return;
        }
        for (Id, Label) in [
            (SHOW, "Open TaskLens Monitor"),
            (PREFERENCES, "Preferences…"),
        ] {
            AppendMenuW(Menu, MF_STRING, Id as usize, Wide(Label).as_ptr());
        }
        if Update {
            AppendMenuW(
                Menu,
                MF_STRING,
                UPDATE as usize,
                Wide("Update available…").as_ptr(),
            );
        }
        AppendMenuW(Menu, MF_SEPARATOR, 0, null());
        AppendMenuW(
            Menu,
            MF_STRING,
            QUIT as usize,
            Wide("Quit TaskLens Monitor").as_ptr(),
        );
        let mut Point: POINT = zeroed();
        GetCursorPos(&mut Point);
        SetForegroundWindow(Window);
        let Id = TrackPopupMenu(
            Menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            Point.x,
            Point.y,
            0,
            Window,
            null(),
        );
        DestroyMenu(Menu);
        if Id == QUIT {
            PostMessageW(Window, crate::lifecycle::EXIT_APP, 0, 0);
        } else if Id > 0 {
            PostMessageW(Window, COMMAND, Id as usize, 0);
        }
        PostMessageW(Window, WM_NULL, 0, 0);
    }
}
