use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const fn Rgb(R: u32, G: u32, B: u32) -> u32 {
    R | (G << 8) | (B << 16)
}

/// Invalidate descendants explicitly, including hidden controls. Parent paint
/// regions exclude WS_CLIPCHILDREN, and RedrawWindow skips hidden descendants.
/// Queue painting so callbacks run after the controller borrow is released.
pub fn Invalidate(Window: HWND) {
    unsafe {
        if Window.is_null() || IsWindow(Window) == 0 {
            return;
        }
        unsafe extern "system" fn Child(Window: HWND, _Data: isize) -> i32 {
            unsafe {
                InvalidateRect(Window, null(), 1);
                1
            }
        }
        InvalidateRect(Window, null(), 1);
        EnumChildWindows(Window, Some(Child), 0);
        RedrawWindow(
            Window,
            null(),
            null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
        );
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}
#[derive(Clone, Copy)]
pub struct Palette {
    pub Background: u32,
    pub Surface: u32,
    pub Text: u32,
    pub Muted: u32,
    pub Accent: u32,
    pub Green: u32,
    pub Warning: u32,
    pub Border: u32,
    pub Selection: u32,
    pub SelectionText: u32,
    pub HighContrast: bool,
    pub Dark: bool,
}
impl Palette {
    pub fn Resolve(Mode: ThemeMode) -> Self {
        unsafe {
            let mut Contrast: HIGHCONTRASTW = zeroed();
            Contrast.cbSize = size_of::<HIGHCONTRASTW>() as u32;
            if SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                Contrast.cbSize,
                (&mut Contrast as *mut HIGHCONTRASTW).cast(),
                0,
            ) != 0
                && Contrast.dwFlags & HCF_HIGHCONTRASTON != 0
            {
                return Self {
                    Background: GetSysColor(COLOR_WINDOW),
                    Surface: GetSysColor(COLOR_BTNFACE),
                    Text: GetSysColor(COLOR_WINDOWTEXT),
                    Muted: GetSysColor(COLOR_WINDOWTEXT),
                    Accent: GetSysColor(COLOR_HIGHLIGHT),
                    Green: GetSysColor(COLOR_WINDOWTEXT),
                    Warning: GetSysColor(COLOR_WINDOWTEXT),
                    Border: GetSysColor(COLOR_WINDOWTEXT),
                    Selection: GetSysColor(COLOR_HIGHLIGHT),
                    SelectionText: GetSysColor(COLOR_HIGHLIGHTTEXT),
                    HighContrast: true,
                    Dark: false,
                };
            }
        }
        let Dark = match Mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::System => {
                let Key = super::Wide(
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
                );
                let Name = super::Wide("AppsUseLightTheme");
                let mut Value: u32 = 1;
                let mut Length = 4;
                unsafe {
                    RegGetValueW(
                        HKEY_CURRENT_USER,
                        Key.as_ptr(),
                        Name.as_ptr(),
                        RRF_RT_REG_DWORD,
                        null_mut(),
                        (&mut Value as *mut u32).cast(),
                        &mut Length,
                    );
                }
                Value == 0
            }
        };
        if Dark {
            Self {
                Background: Rgb(19, 22, 25),
                Surface: Rgb(30, 34, 39),
                Text: Rgb(233, 237, 242),
                Muted: Rgb(155, 165, 176),
                Accent: Rgb(108, 183, 255),
                Green: Rgb(113, 202, 163),
                Warning: Rgb(243, 183, 91),
                Border: Rgb(48, 54, 62),
                Selection: Rgb(36, 57, 76),
                SelectionText: Rgb(233, 237, 242),
                HighContrast: false,
                Dark,
            }
        } else {
            Self {
                Background: Rgb(245, 247, 250),
                Surface: Rgb(255, 255, 255),
                Text: Rgb(31, 39, 49),
                Muted: Rgb(95, 108, 121),
                Accent: Rgb(17, 103, 181),
                Green: Rgb(25, 130, 89),
                Warning: Rgb(157, 91, 10),
                Border: Rgb(220, 226, 233),
                Selection: Rgb(220, 236, 251),
                SelectionText: Rgb(31, 39, 49),
                HighContrast: false,
                Dark,
            }
        }
    }
}
pub unsafe fn Fill(Dc: HDC, Rect: &RECT, Color: u32) {
    unsafe {
        SetDCBrushColor(Dc, Color);
        FillRect(Dc, Rect, GetStockObject(DC_BRUSH) as HBRUSH);
    }
}
pub unsafe fn Rounded(Dc: HDC, Rect: &RECT, Color: u32, Radius: i32) {
    unsafe {
        let Brush = SelectObject(Dc, GetStockObject(DC_BRUSH));
        let Pen = SelectObject(Dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(Dc, Color);
        RoundRect(
            Dc,
            Rect.left,
            Rect.top,
            Rect.right,
            Rect.bottom,
            Radius,
            Radius,
        );
        SelectObject(Dc, Pen);
        SelectObject(Dc, Brush);
    }
}
pub unsafe fn Text(Dc: HDC, Font: HFONT, Color: u32, Content: &str, mut Rect: RECT, Flags: u32) {
    unsafe {
        let Old = SelectObject(Dc, Font);
        SetBkMode(Dc, TRANSPARENT as i32);
        SetTextColor(Dc, Color);
        let Wide = super::Wide(Content);
        DrawTextW(Dc, Wide.as_ptr(), Wide.len() as i32 - 1, &mut Rect, Flags);
        SelectObject(Dc, Old);
    }
}
