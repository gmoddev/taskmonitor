//! Demand-driven, identity-validated details. No VM_READ, injected code, or shell handlers.
use crate::model::ProcessIdentity;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx};

#[derive(Clone, Debug, Default)]
pub struct ImageDetails {
    pub FriendlyName: String,
    pub Company: String,
    pub Version: String,
    pub Pixels: Arc<Vec<u8>>,
}
#[derive(Clone, Debug)]
pub struct ProcessDetails {
    pub Identity: ProcessIdentity,
    pub CommandLine: String,
    pub Image: ImageDetails,
    pub Status: String,
}
fn Wide(Text: &str) -> Vec<u16> {
    Text.encode_utf16().chain(Some(0)).collect()
}
fn Creation(Handle: HANDLE) -> Option<u64> {
    unsafe {
        let (mut A, mut B, mut C, mut D) = (zeroed(), zeroed(), zeroed(), zeroed());
        (GetProcessTimes(Handle, &mut A, &mut B, &mut C, &mut D) != 0)
            .then_some((A.dwHighDateTime as u64) << 32 | A.dwLowDateTime as u64)
    }
}

pub fn Inspect(Identity: ProcessIdentity, Path: &str) -> ProcessDetails {
    let mut Result = ProcessDetails {
        Identity,
        CommandLine: "Unavailable".into(),
        Image: ImageDetails::default(),
        Status: "Limited-query inspection".into(),
    };
    if !Identity.IsStable() {
        Result.Status =
            "Creation time unavailable; details cannot be bound safely to this process".into();
        return Result;
    }
    unsafe {
        let Handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, Identity.Pid);
        if Handle.is_null() {
            Result.Status = "Access denied or process exited. Protected processes may remain inaccessible even with elevation.".into();
            return Result;
        }
        if Creation(Handle) != Some(Identity.CreationTime) {
            CloseHandle(Handle);
            Result.Status = "Process identity changed; stale inspection rejected".into();
            return Result;
        }
        Result.CommandLine = CommandLine(Handle)
            .unwrap_or_else(|| "Unavailable (process access or native query not supported)".into());
        if Creation(Handle) != Some(Identity.CreationTime) {
            Result.CommandLine = "Unavailable (identity changed)".into();
        }
        CloseHandle(Handle);
    }
    Result.Image = ReadImage(Path);
    Result
}

unsafe fn CommandLine(Handle: HANDLE) -> Option<String> {
    #[repr(C)]
    struct UnicodeString {
        Length: u16,
        MaximumLength: u16,
        Buffer: *const u16,
    }
    type QueryType = unsafe extern "system" fn(HANDLE, i32, *mut c_void, u32, *mut u32) -> i32;
    unsafe {
        let Module = GetModuleHandleW(Wide("ntdll.dll").as_ptr());
        let Function = GetProcAddress(Module, b"NtQueryInformationProcess\0".as_ptr())?;
        let Query: QueryType = std::mem::transmute(Function);
        let mut Required = 0;
        Query(Handle, 60, null_mut(), 0, &mut Required);
        if !(size_of::<UnicodeString>() as u32..=65536).contains(&Required) {
            return None;
        }
        // Aligned backing for the native UNICODE_STRING and returned UTF-16 data.
        let mut Data = vec![0usize; (Required as usize).div_ceil(size_of::<usize>())];
        if Query(
            Handle,
            60,
            Data.as_mut_ptr().cast(),
            Required,
            &mut Required,
        ) < 0
        {
            return None;
        }
        let Text = &*(Data.as_ptr() as *const UnicodeString);
        let Start = Text.Buffer as usize;
        let Base = Data.as_ptr() as usize;
        let End = Base.checked_add(Data.len() * size_of::<usize>())?;
        if Text.Length % 2 != 0
            || Start % 2 != 0
            || Start < Base
            || Start.checked_add(Text.Length as usize)? > End
        {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(
            Text.Buffer,
            Text.Length as usize / 2,
        )))
    }
}

pub fn ReadImage(Path: &str) -> ImageDetails {
    let mut Result = ImageDetails::default();
    if Path.is_empty() || Path.starts_with("\\\\") {
        return Result;
    }
    unsafe {
        let Filename = Wide(Path);
        let mut Ignored = 0;
        let Length = GetFileVersionInfoSizeW(Filename.as_ptr(), &mut Ignored);
        if Length > 0 && Length <= 512 * 1024 {
            let mut Data = vec![0u8; Length as usize];
            if GetFileVersionInfoW(Filename.as_ptr(), 0, Length, Data.as_mut_ptr().cast()) != 0 {
                let mut Pointer = null_mut();
                let mut Size = 0;
                let Translation = if VerQueryValueW(
                    Data.as_ptr().cast(),
                    Wide("\\VarFileInfo\\Translation").as_ptr(),
                    &mut Pointer,
                    &mut Size,
                ) != 0
                    && Size >= 4
                    && !Pointer.is_null()
                    && Pointer as usize % 2 == 0
                    && Pointer as usize >= Data.as_ptr() as usize
                    && (Pointer as usize).saturating_add(4) <= Data.as_ptr() as usize + Data.len()
                {
                    let Values = std::slice::from_raw_parts(Pointer as *const u16, 2);
                    (Values[0], Values[1])
                } else {
                    (0x0409, 0x04b0)
                };
                for (Field, Output) in [
                    ("FileDescription", &mut Result.FriendlyName),
                    ("CompanyName", &mut Result.Company),
                    ("FileVersion", &mut Result.Version),
                ] {
                    if VerQueryValueW(
                        Data.as_ptr().cast(),
                        Wide(&format!(
                            "\\StringFileInfo\\{:04x}{:04x}\\{Field}",
                            Translation.0, Translation.1
                        ))
                        .as_ptr(),
                        &mut Pointer,
                        &mut Size,
                    ) != 0
                        && !Pointer.is_null()
                        && Size <= 4096
                    {
                        let Start = Pointer as usize;
                        let Base = Data.as_ptr() as usize;
                        if Start % 2 == 0
                            && Start >= Base
                            && Start.saturating_add(Size as usize * 2) <= Base + Data.len()
                        {
                            let Text =
                                std::slice::from_raw_parts(Pointer as *const u16, Size as usize);
                            let Count = Text.iter().position(|C| *C == 0).unwrap_or(Text.len());
                            *Output = String::from_utf16_lossy(&Text[..Count]);
                        }
                    }
                }
            }
        }
        let mut Icon = null_mut();
        if ExtractIconExW(Filename.as_ptr(), 0, null_mut(), &mut Icon, 1) > 0 && !Icon.is_null() {
            let Dc = CreateCompatibleDC(null_mut());
            let mut Info: BITMAPINFO = zeroed();
            Info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            Info.bmiHeader.biWidth = 24;
            Info.bmiHeader.biHeight = -24;
            Info.bmiHeader.biPlanes = 1;
            Info.bmiHeader.biBitCount = 32;
            let mut Pixels = null_mut();
            let Bitmap = CreateDIBSection(Dc, &Info, DIB_RGB_COLORS, &mut Pixels, null_mut(), 0);
            if !Dc.is_null() && !Bitmap.is_null() && !Pixels.is_null() {
                let Previous = SelectObject(Dc, Bitmap);
                std::ptr::write_bytes(Pixels, 0, 24 * 24 * 4);
                DrawIconEx(Dc, 0, 0, Icon, 24, 24, 0, null_mut(), DI_NORMAL);
                Result.Pixels =
                    Arc::new(std::slice::from_raw_parts(Pixels as *const u8, 24 * 24 * 4).to_vec());
                SelectObject(Dc, Previous);
            }
            if !Bitmap.is_null() {
                DeleteObject(Bitmap);
            }
            if !Dc.is_null() {
                DeleteDC(Dc);
            }
            DestroyIcon(Icon);
        }
    }
    Result
}

#[cfg(test)]
mod Tests {
    use super::*;
    #[test]
    fn InspectionRejectsReusedIdentityAndQueriesOnlyTheSelectedProcess() {
        let Pid = std::process::id();
        let Handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, Pid) };
        let Time = Creation(Handle).unwrap();
        unsafe {
            CloseHandle(Handle);
        }
        let Result = Inspect(
            ProcessIdentity {
                Pid,
                CreationTime: Time,
                Observation: 0,
            },
            "",
        );
        assert!(Result.CommandLine.contains("tasklens"));
        let Stale = Inspect(
            ProcessIdentity {
                Pid,
                CreationTime: Time + 1,
                Observation: 0,
            },
            "",
        );
        assert!(Stale.Status.contains("identity changed"));
    }
}
