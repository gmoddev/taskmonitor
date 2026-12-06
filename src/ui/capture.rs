use std::io::Write;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::StationsAndDesktops::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Test-only desktop: never switched to the input desktop. Real visible-window
/// painting can be checked here without displaying anything to the user.
pub(super) struct TestDesktop {
    Original: HDESK,
    Isolated: HDESK,
}
impl TestDesktop {
    pub fn Open() -> Result<Self, String> {
        unsafe {
            let Original =
                GetThreadDesktop(windows_sys::Win32::System::Threading::GetCurrentThreadId());
            let Name = super::Wide(&format!("TaskLens-UI-Test-{}", std::process::id()));
            let Isolated = CreateDesktopW(
                Name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                DESKTOP_CREATEWINDOW
                    | DESKTOP_READOBJECTS
                    | DESKTOP_WRITEOBJECTS
                    | DESKTOP_ENUMERATE,
                std::ptr::null(),
            );
            if Isolated.is_null() {
                return Err("Isolated UI test desktop unavailable; no windows were shown".into());
            }
            if SetThreadDesktop(Isolated) == 0 {
                CloseDesktop(Isolated);
                return Err(
                    "Cannot attach UI test thread to isolated desktop; no windows were shown"
                        .into(),
                );
            }
            Ok(Self { Original, Isolated })
        }
    }
}
impl Drop for TestDesktop {
    fn drop(&mut self) {
        unsafe {
            SetThreadDesktop(self.Original);
            CloseDesktop(self.Isolated);
        }
    }
}

pub(super) unsafe fn CaptureWindow(Window: HWND, Path: &std::path::Path) -> Result<(), String> {
    unsafe {
        let mut Rect: RECT = zeroed();
        GetWindowRect(Window, &mut Rect);
        let Width = Rect.right - Rect.left;
        let Height = Rect.bottom - Rect.top;
        if Width <= 0 || Height <= 0 {
            return Err("Invalid capture dimensions".to_string());
        }
        let WindowDc = GetWindowDC(Window);
        let Dc = CreateCompatibleDC(WindowDc);
        let mut Info: BITMAPINFO = zeroed();
        Info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        Info.bmiHeader.biWidth = Width;
        Info.bmiHeader.biHeight = -Height;
        Info.bmiHeader.biPlanes = 1;
        Info.bmiHeader.biBitCount = 32;
        let mut Pixels = null_mut();
        let Bitmap = CreateDIBSection(WindowDc, &Info, DIB_RGB_COLORS, &mut Pixels, null_mut(), 0);
        if Bitmap.is_null() || Dc.is_null() {
            if !Bitmap.is_null() {
                DeleteObject(Bitmap);
            }
            if !Dc.is_null() {
                DeleteDC(Dc);
            }
            ReleaseDC(Window, WindowDc);
            return Err("Capture allocation failed".to_string());
        }
        let Previous = SelectObject(Dc, Bitmap);
        SendMessageW(
            Window,
            WM_PRINT,
            Dc as usize,
            (PRF_CLIENT | PRF_NONCLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize,
        );
        let Length = Width as usize * Height as usize * 4;
        let Pixels = std::slice::from_raw_parts(Pixels as *const u8, Length);
        let mut Header = vec![0u8; 54];
        Header[0..2].copy_from_slice(b"BM");
        Header[2..6].copy_from_slice(&((Length + 54) as u32).to_le_bytes());
        Header[10..14].copy_from_slice(&54u32.to_le_bytes());
        Header[14..18].copy_from_slice(&40u32.to_le_bytes());
        Header[18..22].copy_from_slice(&Width.to_le_bytes());
        Header[22..26].copy_from_slice(&(-Height).to_le_bytes());
        Header[26..28].copy_from_slice(&1u16.to_le_bytes());
        Header[28..30].copy_from_slice(&32u16.to_le_bytes());
        let Result = (|| {
            let mut File = std::fs::File::create(Path)?;
            File.write_all(&Header)?;
            File.write_all(Pixels)
        })();
        SelectObject(Dc, Previous);
        DeleteObject(Bitmap);
        DeleteDC(Dc);
        ReleaseDC(Window, WindowDc);
        Result.map_err(|Error: std::io::Error| Error.to_string())
    }
}
