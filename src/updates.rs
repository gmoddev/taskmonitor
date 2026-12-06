//! One opt-in startup check, with a user-triggered, bounded HTTPS download.
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const REPOSITORY: &str = "gmoddev/taskmonitor";
pub const READY: u32 = WM_APP + 72;
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_METADATA: usize = 1024 * 1024;
fn Wide(S: &str) -> Vec<u16> {
    S.encode_utf16().chain(Some(0)).collect()
}

#[derive(Clone, Debug)]
pub struct Release {
    pub Version: String,
    pub Url: String,
    pub Digest: String,
    pub Size: u64,
}
#[derive(Clone, Debug)]
pub enum Status {
    Idle,
    Checking,
    Current,
    Available(Release),
    Downloading,
    Staged,
    Unavailable(String),
    Failed(Release, String),
}
pub struct Client {
    pub State: Arc<Mutex<Status>>,
    Window: Arc<AtomicUsize>,
    Started: AtomicBool,
    Cancelled: Arc<AtomicBool>,
}
impl Client {
    pub fn New(Window: HWND) -> Self {
        Self {
            State: Arc::new(Mutex::new(Status::Idle)),
            Window: Arc::new(AtomicUsize::new(Window as usize)),
            Started: AtomicBool::new(false),
            Cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn Start(&self, Enabled: bool) {
        if !Enabled || self.Started.swap(true, Ordering::AcqRel) {
            return;
        }
        *self.State.lock().unwrap_or_else(|E| E.into_inner()) = Status::Checking;
        let (State, Window, Cancelled) = (
            Arc::clone(&self.State),
            Arc::clone(&self.Window),
            Arc::clone(&self.Cancelled),
        );
        let Result = std::thread::Builder::new()
            .name("TaskLensReleaseCheck".into())
            .spawn(move || {
                let Result = Check(&Cancelled);
                *State.lock().unwrap_or_else(|E| E.into_inner()) = match Result {
                    Ok(Some(R)) => Status::Available(R),
                    Ok(None) => Status::Current,
                    Err(E) => Status::Unavailable(E),
                };
                Notify(&Window);
            });
        if let Err(E) = Result {
            *self.State.lock().unwrap_or_else(|E| E.into_inner()) =
                Status::Unavailable(E.to_string());
        }
    }
    pub fn Snapshot(&self) -> Status {
        self.State.lock().unwrap_or_else(|E| E.into_inner()).clone()
    }
    pub fn Cancel(&self) {
        self.Cancelled.store(true, Ordering::Release);
        *self.State.lock().unwrap_or_else(|E| E.into_inner()) =
            Status::Unavailable("Updates disabled for this session".into());
    }
    pub fn Download(&self, Background: bool) -> Result<(), String> {
        if self.Cancelled.load(Ordering::Acquire) {
            return Err("Updates are disabled for this session".into());
        }
        let Release = {
            let mut S = self.State.lock().unwrap_or_else(|E| E.into_inner());
            let R = match &*S {
                Status::Available(R) | Status::Failed(R, _) => R.clone(),
                _ => return Err("No update is ready to download".into()),
            };
            *S = Status::Downloading;
            R
        };
        let FailureRelease = Release.clone();
        let (State, Window, Cancelled) = (
            Arc::clone(&self.State),
            Arc::clone(&self.Window),
            Arc::clone(&self.Cancelled),
        );
        let Result = std::thread::Builder::new()
            .name("TaskLensUpdateDownload".into())
            .spawn(move || {
                let Result = (|| {
                    let Bytes = GetHttps(
                        &Release.Url,
                        Release.Size as usize,
                        Duration::from_secs(120),
                        &Cancelled,
                    )?;
                    if Cancelled.load(Ordering::Acquire) {
                        return Err("Update cancelled".into());
                    }
                    crate::lifecycle::StageUpdate(&Release, &Bytes, Background)
                })();
                *State.lock().unwrap_or_else(|E| E.into_inner()) =
                    if Cancelled.load(Ordering::Acquire) {
                        Status::Unavailable("Update cancelled".into())
                    } else {
                        match Result {
                            Ok(()) => Status::Staged,
                            Err(E) => Status::Failed(Release, E),
                        }
                    };
                Notify(&Window);
            });
        Result.map(|_| ()).map_err(|E| {
            let E = E.to_string();
            *self.State.lock().unwrap_or_else(|P| P.into_inner()) =
                Status::Failed(FailureRelease, E.clone());
            E
        })
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.Cancel();
        self.Window.store(0, Ordering::Release);
    }
}
fn Notify(Window: &AtomicUsize) {
    let H = Window.load(Ordering::Acquire);
    if H != 0 {
        unsafe {
            PostMessageW(H as HWND, READY, 0, 0);
        }
    }
}
fn Version(Text: &str) -> Option<[u32; 3]> {
    let mut V = Text.strip_prefix('v').unwrap_or(Text).split('.');
    let mut R = [0; 3];
    for N in &mut R {
        let S = V.next()?;
        if S.is_empty()
            || S.len() > 10
            || !S.bytes().all(|C| C.is_ascii_digit())
            || S.len() > 1 && S.starts_with('0')
        {
            return None;
        }
        *N = S.parse().ok()?;
    }
    V.next().is_none().then_some(R)
}
pub fn Newer(Candidate: &str, Current: &str) -> bool {
    Version(Candidate)
        .zip(Version(Current))
        .is_some_and(|(A, B)| A > B)
}
pub fn ParseRelease(Bytes: &[u8], Current: &str) -> Result<Option<Release>, String> {
    if Bytes.len() > MAX_METADATA {
        return Err("Release metadata exceeded its budget".into());
    }
    let V: serde_json::Value =
        serde_json::from_slice(Bytes).map_err(|_| "Invalid release metadata")?;
    if V["draft"].as_bool() != Some(false) || V["prerelease"].as_bool() != Some(false) {
        return Ok(None);
    }
    let Tag = V["tag_name"].as_str().ok_or("Release has no version")?;
    if !Newer(Tag, Current) {
        return Ok(None);
    }
    let Assets = V["assets"].as_array().ok_or("Release has no assets")?;
    for A in Assets
        .iter()
        .take(256)
        .filter(|A| A["name"].as_str() == Some("TaskLensMonitor.exe"))
    {
        let Url = A["browser_download_url"]
            .as_str()
            .ok_or("Release has no download URL")?;
        if Url
            != format!(
                "https://github.com/{REPOSITORY}/releases/download/{Tag}/TaskLensMonitor.exe"
            )
        {
            return Err("Release asset is outside the configured repository".into());
        }
        let Size = A["size"]
            .as_u64()
            .filter(|N| *N > 0 && *N <= MAX_IMAGE_BYTES)
            .ok_or("Release executable size is unsupported")?;
        let Hash = A["digest"]
            .as_str()
            .and_then(|D| D.strip_prefix("sha256:"))
            .filter(|D| D.len() == 64 && D.bytes().all(|C| C.is_ascii_hexdigit()))
            .ok_or("Release has no SHA-256 digest; update was not offered")?;
        return Ok(Some(Release {
            Version: Tag.into(),
            Url: Url.into(),
            Digest: Hash.to_ascii_lowercase(),
            Size,
        }));
    }
    Ok(None)
}
pub fn Check(Cancelled: &AtomicBool) -> Result<Option<Release>, String> {
    let Url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let Bytes = GetHttps(&Url, MAX_METADATA, Duration::from_secs(10), Cancelled)?;
    ParseRelease(&Bytes, env!("CARGO_PKG_VERSION"))
}
pub fn Digest(Bytes: &[u8]) -> Result<String, String> {
    unsafe {
        let mut Provider = null_mut();
        if BCryptOpenAlgorithmProvider(&mut Provider, BCRYPT_SHA256_ALGORITHM, null(), 0) < 0 {
            return Err("SHA-256 is unavailable".into());
        }
        let mut Hash = [0u8; 32];
        let Result = BCryptHash(
            Provider,
            null(),
            0,
            Bytes.as_ptr(),
            u32::try_from(Bytes.len()).map_err(|_| "Image is too large")?,
            Hash.as_mut_ptr(),
            32,
        );
        BCryptCloseAlgorithmProvider(Provider, 0);
        if Result < 0 {
            return Err("Image verification failed".into());
        }
        Ok(Hash.iter().map(|B| format!("{B:02x}")).collect())
    }
}
pub fn VerifyImage(Bytes: &[u8], Hash: &str, Size: u64) -> Result<(), String> {
    if Size == 0 || Size > MAX_IMAGE_BYTES || Bytes.len() as u64 != Size || Hash.len() != 64 {
        return Err("Update size or digest is invalid".into());
    }
    if Digest(Bytes)? != Hash {
        return Err("Downloaded image does not match GitHub's SHA-256 digest".into());
    }
    let U16 = |I| {
        Bytes
            .get(I..I + 2)
            .map(|B| u16::from_le_bytes([B[0], B[1]]))
    };
    let Offset = Bytes
        .get(60..64)
        .map(|B| u32::from_le_bytes(B.try_into().unwrap()) as usize)
        .ok_or("Invalid executable header")?;
    if Bytes.get(..2) != Some(b"MZ")
        || Bytes.get(Offset..Offset + 4) != Some(b"PE\0\0")
        || U16(Offset + 4) != Some(0x8664)
        || U16(Offset + 24) != Some(0x20b)
        || U16(Offset + 24 + 68) != Some(2)
        || U16(Offset + 22).is_none_or(|F| F & 0x2000 != 0)
        || !Bytes
            .windows(b"TaskLens.Monitor".len())
            .any(|W| W == b"TaskLens.Monitor")
    {
        return Err("Release asset is not a TaskLens Windows x64 application".into());
    }
    Ok(())
}
struct Http(*mut std::ffi::c_void);
impl Drop for Http {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn SplitHttps(Url: &str) -> Result<(&str, &str), String> {
    if Url.len() > 8192 || Url.contains(['\r', '\n', '\\', '#']) {
        return Err("Invalid update URL".into());
    }
    let Rest = Url
        .strip_prefix("https://")
        .ok_or("Update requires HTTPS")?;
    let (Host, Path) = Rest.split_once('/').ok_or("Invalid HTTPS URL")?;
    if ![
        "api.github.com",
        "github.com",
        "release-assets.githubusercontent.com",
        "objects.githubusercontent.com",
    ]
    .contains(&Host)
    {
        return Err("Update host is not trusted".into());
    }
    Ok((Host, Path))
}
fn GetHttps(
    Initial: &str,
    Limit: usize,
    Budget: Duration,
    Cancelled: &AtomicBool,
) -> Result<Vec<u8>, String> {
    unsafe {
        SplitHttps(Initial)?;
        let Started = Instant::now();
        let mut Url = Initial.to_string();
        let Session = Http(WinHttpOpen(
            Wide(&format!("TaskLensMonitor/{}", env!("CARGO_PKG_VERSION"))).as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        if Session.0.is_null() {
            return Err("Network access unavailable".into());
        }
        if WinHttpSetTimeouts(Session.0, 1500, 2000, 2000, 2000) == 0 {
            return Err("Could not set network timeouts".into());
        }
        for _ in 0..=4 {
            if Cancelled.load(Ordering::Acquire) || Started.elapsed() > Budget {
                return Err("Update request cancelled or timed out".into());
            }
            let (Host, Path) = SplitHttps(&Url)?;
            let Connection = Http(WinHttpConnect(Session.0, Wide(Host).as_ptr(), 443, 0));
            if Connection.0.is_null() {
                return Err("GitHub is unreachable".into());
            }
            let Request = Http(WinHttpOpenRequest(
                Connection.0,
                Wide("GET").as_ptr(),
                Wide(&format!("/{Path}")).as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            ));
            if Request.0.is_null() {
                return Err("Could not create update request".into());
            }
            let Disabled = WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION;
            if WinHttpSetOption(
                Request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                (&Disabled as *const u32).cast(),
                4,
            ) == 0
            {
                return Err("Could not restrict update request".into());
            }
            let Headers =
                Wide("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n");
            if WinHttpSendRequest(
                Request.0,
                Headers.as_ptr(),
                (Headers.len() - 1) as u32,
                null(),
                0,
                0,
                0,
            ) == 0
                || WinHttpReceiveResponse(Request.0, null_mut()) == 0
            {
                return Err("GitHub is unavailable; no retry is scheduled".into());
            }
            let mut Status = 0u32;
            let mut N = 4;
            if WinHttpQueryHeaders(
                Request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut Status as *mut u32).cast(),
                &mut N,
                null_mut(),
            ) == 0
            {
                return Err("Invalid update response".into());
            }
            if [301, 302, 303, 307, 308].contains(&Status) {
                let mut Buffer = vec![0u16; 4096];
                let mut N = (Buffer.len() * 2) as u32;
                if WinHttpQueryHeaders(
                    Request.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    Buffer.as_mut_ptr().cast(),
                    &mut N,
                    null_mut(),
                ) == 0
                {
                    return Err("Invalid update redirect".into());
                }
                let N = Buffer.iter().position(|C| *C == 0).unwrap_or(Buffer.len());
                Url = String::from_utf16_lossy(&Buffer[..N]);
                SplitHttps(&Url)?;
                continue;
            }
            if Status != 200 {
                return Err(format!("GitHub release check returned HTTP {Status}"));
            }
            let mut Output = Vec::new();
            let mut Buffer = [0u8; 64 * 1024];
            loop {
                if Cancelled.load(Ordering::Acquire) || Started.elapsed() > Budget {
                    return Err("Update transfer cancelled or timed out".into());
                }
                let mut Read = 0;
                if WinHttpReadData(
                    Request.0,
                    Buffer.as_mut_ptr().cast(),
                    Buffer.len() as u32,
                    &mut Read,
                ) == 0
                {
                    return Err("Update transfer interrupted".into());
                }
                if Read == 0 {
                    return Ok(Output);
                }
                if Output.len().saturating_add(Read as usize) > Limit {
                    return Err("Update response exceeded its size budget".into());
                }
                Output.extend_from_slice(&Buffer[..Read as usize]);
            }
        }
        Err("Too many update redirects".into())
    }
}

#[cfg(test)]
mod Tests {
    use super::*;
    #[test]
    fn StableVersionComparisonIsNumeric() {
        assert!(Newer("v0.10.0", "0.3.0"));
        for V in ["v0.3.0", "0.2.9", "0.4.0-beta", "v01.4.0", "1.2.3.4", "4.0"] {
            assert!(!Newer(V, "0.3.0"));
        }
    }
    #[test]
    fn ReleaseAssetsAreRepositoryBoundAndRequireDigests() {
        let mut V = serde_json::json!({"tag_name":"v0.4.0","draft":false,"prerelease":false,"assets":[{"name":"TaskLensMonitor.exe","browser_download_url":"https://github.com/gmoddev/taskmonitor/releases/download/v0.4.0/TaskLensMonitor.exe","size":123,"digest":format!("sha256:{}","a".repeat(64))}]});
        assert!(
            ParseRelease(&serde_json::to_vec(&V).unwrap(), "0.3.0")
                .unwrap()
                .is_some()
        );
        V["assets"][0]["browser_download_url"] =
            serde_json::json!("https://evil.example/TaskLensMonitor.exe");
        assert!(ParseRelease(&serde_json::to_vec(&V).unwrap(), "0.3.0").is_err());
        V["prerelease"] = serde_json::json!(true);
        assert!(
            ParseRelease(&serde_json::to_vec(&V).unwrap(), "0.3.0")
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn HashAndImageValidationRejectUntrustedPayloads() {
        assert_eq!(
            Digest(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(VerifyImage(b"abc", &Digest(b"abc").unwrap(), 3).is_err());
        for U in [
            "http://github.com/x",
            "https://github.com.evil.test/x",
            "https://github.com@evil.test/x",
            "https://github.com:443/x",
        ] {
            assert!(SplitHttps(U).is_err());
        }
    }
    #[test]
    fn ImageChecksRequireTheExpectedWindowsTargetAndExactBytes() {
        let mut B = vec![0u8; 512];
        B[..2].copy_from_slice(b"MZ");
        B[60..64].copy_from_slice(&128u32.to_le_bytes());
        B[128..132].copy_from_slice(b"PE\0\0");
        B[132..134].copy_from_slice(&0x8664u16.to_le_bytes());
        B[152..154].copy_from_slice(&0x20bu16.to_le_bytes());
        B[220..222].copy_from_slice(&2u16.to_le_bytes());
        B.extend_from_slice(b"TaskLens.Monitor");
        let Hash = Digest(&B).unwrap();
        VerifyImage(&B, &Hash, B.len() as u64).unwrap();
        B[500] = 1;
        assert!(VerifyImage(&B, &Hash, B.len() as u64).is_err());
        B[132..134].copy_from_slice(&0x14cu16.to_le_bytes());
        assert!(VerifyImage(&B, &Digest(&B).unwrap(), B.len() as u64).is_err());
    }
    #[test]
    #[ignore = "Explicit network probe; ordinary tests and smoke checks stay offline"]
    fn ProbeConfiguredRepository() {
        let Start = Instant::now();
        let Result = Check(&AtomicBool::new(false));
        println!(
            "[TaskLens:UpdateProbe] {Result:?}; elapsed {:?}",
            Start.elapsed()
        );
        assert!(Start.elapsed() < Duration::from_secs(30));
        assert!(
            Result.is_ok()
                || Result
                    .as_ref()
                    .err()
                    .is_some_and(|E| E.starts_with("GitHub release check returned HTTP")),
            "native HTTP probe could not reach a release response: {Result:?}"
        );
    }
}
