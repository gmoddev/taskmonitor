//! Per-user preferences and installation. Normal monitoring never writes startup settings.
use std::mem::zeroed;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const PREFERENCES_CHANGED: u32 = WM_APP + 70;
pub const EXIT_APP: u32 = WM_APP + 71;
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const UNINSTALL_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\TaskLensMonitor";
fn Wide(S: &str) -> Vec<u16> {
    S.encode_utf16().chain(Some(0)).collect()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Preferences {
    pub Background: bool,
    pub Updates: bool,
    pub AutoStart: bool,
}
impl Preferences {
    pub fn Parse(Text: &str) -> Self {
        let mut P = Self::default();
        for Line in Text.lines() {
            match Line.trim() {
                "Background=true" => P.Background = true,
                "Updates=true" => P.Updates = true,
                "AutoStart=true" => P.AutoStart = true,
                _ => {}
            }
        }
        P
    }
    pub fn Text(self) -> String {
        format!(
            "Background={}\nUpdates={}\nAutoStart={}\n",
            self.Background, self.Updates, self.AutoStart
        )
    }
    pub fn Load() -> Self {
        let P = crate::ui::DataDirectory().join("Preferences.ini");
        if std::fs::metadata(&P).is_ok_and(|M| M.len() <= 4096) {
            Self::Parse(&std::fs::read_to_string(P).unwrap_or_default())
        } else {
            Self::default()
        }
    }
    pub fn Save(self, Exe: &Path) -> Result<(), String> {
        let File = crate::ui::DataDirectory().join("Preferences.ini");
        let Previous = Self::Load();
        AtomicWrite(&File, self.Text().as_bytes())?;
        if let Err(E) = SetAutoStart(RUN_KEY, Exe, self.AutoStart) {
            let _ = AtomicWrite(&File, Previous.Text().as_bytes());
            return Err(E);
        }
        Ok(())
    }
}
pub fn AtomicWrite(Path: &Path, Bytes: &[u8]) -> Result<(), String> {
    let Parent = Path.parent().ok_or("Invalid settings directory")?;
    std::fs::create_dir_all(Parent).map_err(|E| E.to_string())?;
    let Pending = Path.with_extension(format!("{}.pending", std::process::id()));
    std::fs::write(&Pending, Bytes).map_err(|E| E.to_string())?;
    let Result = Move(&Pending, Path);
    if Result.is_err() {
        let _ = std::fs::remove_file(Pending);
    }
    Result
}
fn Move(Source: &Path, Destination: &Path) -> Result<(), String> {
    if unsafe {
        MoveFileExW(
            Wide(&Source.to_string_lossy()).as_ptr(),
            Wide(&Destination.to_string_lossy()).as_ptr(),
            1 | 8,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
fn Registry(Subkey: &str) -> Result<Key, String> {
    unsafe {
        let mut H = null_mut();
        let R = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            Wide(Subkey).as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut H,
            null_mut(),
        );
        if R != 0 {
            return Err(format!("Could not save per-user registration ({R})"));
        }
        Ok(Key(H))
    }
}
fn StringValue(RegistryKey: &Key, Name: &str, Value: &str) -> Result<(), String> {
    let Text = Wide(Value);
    let R = unsafe {
        RegSetValueExW(
            RegistryKey.0,
            Wide(Name).as_ptr(),
            0,
            REG_SZ,
            Text.as_ptr().cast(),
            (Text.len() * 2) as u32,
        )
    };
    if R != 0 {
        Err(format!("Could not save {Name} ({R})"))
    } else {
        Ok(())
    }
}
fn DwordValue(RegistryKey: &Key, Name: &str, Value: u32) -> Result<(), String> {
    let R = unsafe {
        RegSetValueExW(
            RegistryKey.0,
            Wide(Name).as_ptr(),
            0,
            REG_DWORD,
            (&Value as *const u32).cast(),
            4,
        )
    };
    if R != 0 {
        Err(format!("Could not save {Name} ({R})"))
    } else {
        Ok(())
    }
}
fn SetAutoStart(Subkey: &str, Exe: &Path, Enabled: bool) -> Result<(), String> {
    if Enabled {
        let K = Registry(Subkey)?;
        StringValue(
            &K,
            "TaskLensMonitor",
            &format!("\"{}\" --autostart", Exe.display()),
        )
    } else {
        unsafe {
            let mut H = null_mut();
            let R = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                Wide(Subkey).as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut H,
            );
            if R == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if R != 0 {
                return Err(format!("Could not update auto-start ({R})"));
            }
            let K = Key(H);
            let R = RegDeleteValueW(K.0, Wide("TaskLensMonitor").as_ptr());
            if R == 0 || R == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("Could not disable auto-start ({R})"))
            }
        }
    }
}
pub fn InstallDirectory() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(|P| PathBuf::from(P).join("Programs").join("TaskLensMonitor"))
        .ok_or("Local application directory is unavailable".into())
}
pub fn InstalledExe() -> Result<PathBuf, String> {
    Ok(InstallDirectory()?.join("TaskLensMonitor.exe"))
}
fn RegisterInstallation(Exe: &Path, Version: &str) -> Result<(), String> {
    let K = Registry(UNINSTALL_KEY)?;
    for (N, V) in [
        ("DisplayName", "TaskLens Monitor".to_string()),
        ("DisplayVersion", Version.trim_start_matches('v').into()),
        ("Publisher", "gmoddev".into()),
        (
            "InstallLocation",
            Exe.parent().unwrap().display().to_string(),
        ),
        ("DisplayIcon", Exe.display().to_string()),
        (
            "UninstallString",
            format!("\"{}\" --uninstall", Exe.display()),
        ),
    ] {
        StringValue(&K, N, &V)?;
    }
    DwordValue(&K, "NoModify", 1)?;
    DwordValue(&K, "NoRepair", 1)?;
    let K =
        Registry("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\TaskLensMonitor.exe")?;
    StringValue(&K, "", &Exe.display().to_string())
}
fn StartMenuLink() -> Result<PathBuf, String> {
    unsafe {
        use windows_sys::Win32::UI::Shell::{FOLDERID_Programs, SHGetKnownFolderPath};
        let mut Text = null_mut();
        if SHGetKnownFolderPath(&FOLDERID_Programs, 0, null_mut(), &mut Text) < 0 || Text.is_null()
        {
            return Err("Start menu directory is unavailable".into());
        }
        let mut N = 0;
        while N < 32768 && *Text.add(N) != 0 {
            N += 1;
        }
        let Path = PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(
            Text, N,
        )))
        .join("TaskLens Monitor.lnk");
        windows_sys::Win32::System::Com::CoTaskMemFree(Text.cast());
        Ok(Path)
    }
}
fn Shortcut(Link: &Path, Exe: &Path) -> Result<(), String> {
    unsafe {
        use std::ffi::c_void;
        use windows_sys::Win32::System::Com::*;
        use windows_sys::core::GUID;
        struct Object(*mut c_void);
        impl Drop for Object {
            fn drop(&mut self) {
                unsafe {
                    let V = *(self.0 as *const *const *const c_void);
                    let Release: unsafe extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(*V.add(2));
                    Release(self.0);
                }
            }
        }
        unsafe fn Method<T: Copy>(O: *mut c_void, I: usize) -> T {
            unsafe {
                let V = *(O as *const *const *const c_void);
                std::mem::transmute_copy(&*V.add(I))
            }
        }
        let Initialized = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let Result = (|| {
            let mut Raw = null_mut();
            let Class = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
            let Interface = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
            if CoCreateInstance(
                &Class,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &Interface,
                &mut Raw,
            ) < 0
            {
                return Err("Cannot create Start menu shortcut".into());
            }
            let Shell = Object(Raw);
            let SetPath: unsafe extern "system" fn(*mut c_void, *const u16) -> i32 =
                Method(Shell.0, 20);
            if SetPath(Shell.0, Wide(&Exe.to_string_lossy()).as_ptr()) < 0 {
                return Err("Cannot set shortcut destination".into());
            }
            let Query: unsafe extern "system" fn(
                *mut c_void,
                *const GUID,
                *mut *mut c_void,
            ) -> i32 = Method(Shell.0, 0);
            let PersistId = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);
            let mut Raw = null_mut();
            if Query(Shell.0, &PersistId, &mut Raw) < 0 {
                return Err("Cannot save shortcut".into());
            }
            let Persist = Object(Raw);
            let Save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32 =
                Method(Persist.0, 6);
            if let Some(Parent) = Link.parent() {
                std::fs::create_dir_all(Parent).map_err(|E| E.to_string())?;
            }
            if Save(Persist.0, Wide(&Link.to_string_lossy()).as_ptr(), 1) < 0 {
                return Err("Cannot write Start menu shortcut".into());
            }
            Ok(())
        })();
        if Initialized {
            CoUninitialize();
        }
        Result
    }
}
pub fn Install(P: Preferences) -> Result<PathBuf, String> {
    let Source = std::env::current_exe().map_err(|E| E.to_string())?;
    let Target = InstalledExe()?;
    std::fs::create_dir_all(Target.parent().unwrap()).map_err(|E| E.to_string())?;
    if Source.canonicalize().ok() != Target.canonicalize().ok() || !Target.exists() {
        let Pending = Target.with_extension("install.pending");
        std::fs::copy(&Source, &Pending).map_err(|E| E.to_string())?;
        if let Err(E) = Move(&Pending, &Target) {
            let _ = std::fs::remove_file(Pending);
            return Err(format!(
                "Close the installed copy of TaskLens and try again. {E}"
            ));
        }
    }
    P.Save(&Target)?;
    RegisterInstallation(&Target, env!("CARGO_PKG_VERSION"))?;
    if let Err(E) = StartMenuLink().and_then(|Link| Shortcut(&Link, &Target)) {
        crate::ui::Log(&format!("[TaskLens:Setup] {E}"));
    }
    Ok(Target)
}
pub fn Launch(Exe: &Path, Background: bool) -> Result<(), String> {
    let mut C = std::process::Command::new(Exe);
    C.creation_flags(CREATE_NO_WINDOW);
    if Background {
        C.arg("--background");
    }
    C.spawn().map(|_| ()).map_err(|E| E.to_string())
}
fn Creation(H: HANDLE) -> Option<u64> {
    unsafe {
        let (mut A, mut B, mut C, mut D) = (zeroed(), zeroed(), zeroed(), zeroed());
        if GetProcessTimes(H, &mut A, &mut B, &mut C, &mut D) == 0 {
            None
        } else {
            Some((A.dwHighDateTime as u64) << 32 | A.dwLowDateTime as u64)
        }
    }
}

/// One current-version monitor per user's data directory. Setup and tests bypass it.
pub struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
impl Instance {
    pub fn Open() -> Result<Option<Self>, String> {
        unsafe {
            let Hash = crate::ui::DataDirectory()
                .to_string_lossy()
                .bytes()
                .fold(1469598103934665603u64, |H, B| {
                    (H ^ B as u64).wrapping_mul(1099511628211)
                });
            let Name = Wide(&format!("Local\\TaskLensMonitor-{Hash:x}"));
            let H = CreateMutexW(null(), 0, Name.as_ptr());
            if H.is_null() {
                return Err("Cannot reserve monitor instance".into());
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(H);
                return Ok(None);
            }
            Ok(Some(Self(H)))
        }
    }
}
pub fn ShowExisting() {
    unsafe {
        let H = FindWindowW(Wide("TaskLensMonitor").as_ptr(), null());
        if !H.is_null() {
            ShowWindow(H, SW_RESTORE);
            SetForegroundWindow(H);
        }
    }
}

/// Receipts are fixed-size local instructions for a short-lived copy of this EXE.
/// A helper waits for the exact original process, verifies both images, and only
/// then replaces that original executable. It has no network or elevated rights.
fn MaintenanceDirectory() -> PathBuf {
    crate::ui::DataDirectory().join("Maintenance")
}
pub fn StageUpdate(
    Release: &crate::updates::Release,
    Bytes: &[u8],
    Background: bool,
) -> Result<(), String> {
    crate::updates::VerifyImage(Bytes, &Release.Digest, Release.Size)?;
    let Target = std::env::current_exe().map_err(|E| E.to_string())?;
    let Old = std::fs::read(&Target).map_err(|E| E.to_string())?;
    let Directory = MaintenanceDirectory();
    std::fs::create_dir_all(&Directory).map_err(|E| E.to_string())?;
    AtomicWrite(&Directory.join("Update.exe"), Bytes)?;
    let Receipt = serde_json::json!({"Mode":"Update","Target":Target.to_string_lossy(),"OldDigest":crate::updates::Digest(&Old)?,"Digest":Release.Digest,"Size":Release.Size,"Version":Release.Version,"Background":Background});
    PrepareMaintenance(Receipt)
}
pub fn BeginUninstall() -> Result<(), String> {
    let Target = InstalledExe()?;
    let Old = std::fs::read(&Target).map_err(|E| E.to_string())?;
    unsafe {
        let Main = FindWindowW(Wide("TaskLensMonitor").as_ptr(), null());
        if !Main.is_null() {
            let mut Pid = 0;
            GetWindowThreadProcessId(Main, &mut Pid);
            let H = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, Pid);
            if !H.is_null() {
                let mut Path = vec![0u16; 32768];
                let mut N = Path.len() as u32;
                if QueryFullProcessImageNameW(H, 0, Path.as_mut_ptr(), &mut N) != 0
                    && PathBuf::from(String::from_utf16_lossy(&Path[..N as usize]))
                        .canonicalize()
                        .ok()
                        == Target.canonicalize().ok()
                {
                    PostMessageW(Main, EXIT_APP, 0, 0);
                    PostMessageW(Main, WM_CLOSE, 0, 0);
                }
                CloseHandle(H);
            }
        }
    }
    let Receipt = serde_json::json!({"Mode":"Uninstall","Target":Target.to_string_lossy(),"OldDigest":crate::updates::Digest(&Old)?});
    PrepareMaintenance(Receipt)?;
    StartMaintenance()
}
fn PrepareMaintenance(mut Receipt: serde_json::Value) -> Result<(), String> {
    unsafe {
        let Directory = MaintenanceDirectory();
        std::fs::create_dir_all(&Directory).map_err(|E| E.to_string())?;
        Receipt["Pid"] = serde_json::json!(std::process::id());
        Receipt["Creation"] = serde_json::json!(
            Creation(GetCurrentProcess()).ok_or("Cannot validate maintenance owner")?
        );
        let Helper = Directory.join("TaskLensMaintenance.exe");
        std::fs::copy(std::env::current_exe().map_err(|E| E.to_string())?, &Helper)
            .map_err(|E| format!("Maintenance is already active or unavailable: {E}"))?;
        AtomicWrite(
            &Directory.join("Receipt.json"),
            serde_json::to_string(&Receipt)
                .map_err(|E| E.to_string())?
                .as_bytes(),
        )?;
        Ok(())
    }
}
pub fn StartMaintenance() -> Result<(), String> {
    unsafe {
        let Token = format!(
            "{}-{}",
            std::process::id(),
            Creation(GetCurrentProcess()).ok_or("Cannot validate maintenance owner")?
        );
        std::process::Command::new(MaintenanceDirectory().join("TaskLensMaintenance.exe"))
            .arg("--apply-maintenance")
            .arg(Token)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|E| E.to_string())?;
        Ok(())
    }
}
pub fn ApplyMaintenance() -> Result<(), String> {
    let Directory = MaintenanceDirectory();
    let ReceiptFile = Directory.join("Receipt.json");
    if std::fs::metadata(&ReceiptFile)
        .map_err(|E| E.to_string())?
        .len()
        > 16384
    {
        return Err("Invalid maintenance receipt".into());
    }
    let R: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ReceiptFile).map_err(|E| E.to_string())?)
            .map_err(|E| E.to_string())?;
    let Pid = u32::try_from(R["Pid"].as_u64().ok_or("Invalid maintenance owner")?)
        .map_err(|_| "Invalid process ID")?;
    let Token = std::env::args()
        .skip_while(|A| A != "--apply-maintenance")
        .nth(1)
        .ok_or("Missing maintenance token")?;
    if Token
        != format!(
            "{Pid}-{}",
            R["Creation"].as_u64().ok_or("Invalid owner identity")?
        )
    {
        return Err("Maintenance receipt was superseded; retry the operation".into());
    }
    unsafe {
        let H = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            Pid,
        );
        if !H.is_null() {
            let Same = Creation(H) == R["Creation"].as_u64();
            let Wait = if Same {
                WaitForSingleObject(H, 30_000)
            } else {
                0
            };
            CloseHandle(H);
            if Same && Wait != 0 {
                return Err("Maintenance postponed: TaskLens is still closing".into());
            }
        } else if GetLastError() != ERROR_INVALID_PARAMETER {
            return Err("Cannot validate the closing process".into());
        }
    }
    let Target = PathBuf::from(R["Target"].as_str().ok_or("Invalid update target")?);
    if !Target.is_absolute() || Target == std::env::current_exe().map_err(|E| E.to_string())? {
        return Err("Invalid maintenance target".into());
    }
    let Old = ReadImage(&Target)?;
    if crate::updates::Digest(&Old)? != R["OldDigest"].as_str().unwrap_or("") {
        return Err("The installed image changed; maintenance was cancelled".into());
    }
    match R["Mode"].as_str() {
        Some("Update") => {
            let Version = R["Version"].as_str().ok_or("Missing update version")?;
            if !crate::updates::Newer(Version, env!("CARGO_PKG_VERSION")) {
                return Err("Update is no longer newer than this build".into());
            }
            let Staged = Directory.join("Update.exe");
            let New = ReadImage(&Staged)?;
            crate::updates::VerifyImage(
                &New,
                R["Digest"].as_str().unwrap_or(""),
                R["Size"].as_u64().unwrap_or(0),
            )?;
            let Backup = Target.with_extension("previous.exe");
            std::fs::copy(&Target, &Backup).map_err(|E| E.to_string())?;
            Move(&Staged, &Target)?;
            if let Err(E) = Launch(&Target, R["Background"].as_bool().unwrap_or(true)) {
                let _ = Move(&Backup, &Target);
                return Err(format!(
                    "Update could not launch; previous image restored: {E}"
                ));
            }
            if Target.canonicalize().ok() == InstalledExe().ok().and_then(|P| P.canonicalize().ok())
            {
                let _ = RegisterInstallation(&Target, Version);
            }
        }
        Some("Uninstall") => {
            if Target.canonicalize().ok() != InstalledExe()?.canonicalize().ok() {
                return Err("Uninstall target is not the per-user installation".into());
            }
            // Give the explicitly closed monitor time to release its image. No
            // process is terminated; a busy image leaves registration intact.
            let Start = std::time::Instant::now();
            loop {
                match std::fs::remove_file(&Target) {
                    Ok(()) => break,
                    Err(E) => {
                        if Start.elapsed().as_secs() >= 15 {
                            return Err(format!("Close TaskLens and retry uninstall: {E}"));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                }
            }
            SetAutoStart(RUN_KEY, &Target, false)?;
            unsafe {
                RegDeleteKeyW(HKEY_CURRENT_USER, Wide(UNINSTALL_KEY).as_ptr());
                RegDeleteKeyW(HKEY_CURRENT_USER,Wide("Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\TaskLensMonitor.exe").as_ptr());
            }
            let _ = std::fs::remove_file(Target.with_extension("previous.exe"));
            if let Ok(Link) = StartMenuLink() {
                let _ = std::fs::remove_file(Link);
            }
            let _ = std::fs::remove_dir(Target.parent().unwrap());
            let mut P = Preferences::Load();
            P.AutoStart = false;
            let _ = AtomicWrite(
                &crate::ui::DataDirectory().join("Preferences.ini"),
                P.Text().as_bytes(),
            );
        }
        _ => return Err("Unknown maintenance mode".into()),
    }
    let _ = std::fs::remove_file(ReceiptFile);
    Ok(())
}
fn ReadImage(Path: &Path) -> Result<Vec<u8>, String> {
    let N = std::fs::metadata(Path).map_err(|E| E.to_string())?.len();
    if N == 0 || N > crate::updates::MAX_IMAGE_BYTES {
        return Err("Executable size is outside the update budget".into());
    }
    std::fs::read(Path).map_err(|E| E.to_string())
}

#[cfg(test)]
mod Tests {
    use super::*;
    #[test]
    fn PreferencesAreExplicitAndRoundTrip() {
        assert_eq!(Preferences::Parse(""), Preferences::default());
        let P = Preferences {
            Background: true,
            Updates: true,
            AutoStart: false,
        };
        assert_eq!(Preferences::Parse(&P.Text()), P);
        assert!(!Preferences::Parse("Updates=yes\nAutoStart=1").Updates);
    }
    #[test]
    fn StartupRegistrationOnlyTouchesItsNamedValue() {
        let Subkey = format!("Software\\TaskLensMonitor\\Tests-{}", std::process::id());
        let Exe = Path::new("C:\\A folder\\TaskLensMonitor.exe");
        SetAutoStart(&Subkey, Exe, true).unwrap();
        let mut Buffer = vec![0u16; 1024];
        let mut N = (Buffer.len() * 2) as u32;
        unsafe {
            assert_eq!(
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    Wide(&Subkey).as_ptr(),
                    Wide("TaskLensMonitor").as_ptr(),
                    RRF_RT_REG_SZ,
                    null_mut(),
                    Buffer.as_mut_ptr().cast(),
                    &mut N
                ),
                0
            );
        }
        assert!(
            String::from_utf16_lossy(&Buffer[..N as usize / 2 - 1])
                .starts_with("\"C:\\A folder\\TaskLensMonitor.exe\" --autostart")
        );
        SetAutoStart(&Subkey, Exe, false).unwrap();
        unsafe {
            RegDeleteKeyW(HKEY_CURRENT_USER, Wide(&Subkey).as_ptr());
        }
    }
    #[test]
    fn ShortcutCreationIsNativeAndDoesNotLaunchAnything() {
        let Directory =
            std::env::temp_dir().join(format!("TaskLens-ShortcutTest-{}", std::process::id()));
        let Link = Directory.join("Test.lnk");
        Shortcut(&Link, &std::env::current_exe().unwrap()).unwrap();
        let Bytes = std::fs::read(&Link).unwrap();
        assert!(Bytes.len() > 76);
        assert_eq!(&Bytes[..4], &76u32.to_le_bytes());
        std::fs::remove_file(Link).unwrap();
        std::fs::remove_dir(Directory).unwrap();
    }
}
