//! The part of [`super`] that asks Windows: the registry, the Store's package
//! list, running programs, icons, and running an uninstaller.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

use super::{
    is_app_id, is_guarded_app, is_system_package, judge, last_run, note_is_about, parse_id, rot13,
    store_family, store_id, tidy, under, Folders, Hive, Raw, Remove, Verdict, WinApp,
};
use crate::finder::FinderError;
use crate::policy::Tri;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const USER_ASSIST: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\UserAssist";

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

// ---------------- registry ----------------

/// An open registry key, closed when dropped.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open` and closed only here.
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    fn open(root: HKEY, path: &str, view: u32) -> Option<Key> {
        let path = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: `path` is NUL-terminated and `key` receives the handle.
        let status = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ | view, &mut key) };
        (status == 0).then_some(Key(key))
    }

    fn names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: `name` is writable for `len`; the parts not wanted are null.
            let status = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        out
    }

    /// A text value, with `%Folder%` parts filled in.
    fn text(&self, name: &str) -> Option<String> {
        let name = wide(name);
        let mut size = 0u32;
        // SAFETY: NUL-terminated name; without a buffer only the size is asked.
        let status = unsafe {
            RegGetValueW(
                self.0,
                std::ptr::null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != 0 || !(2..=1 << 16).contains(&size) {
            return None;
        }
        // Filling in folder names can make it longer than first said.
        let mut buf = vec![0u16; size as usize + 512];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: `buf` is writable for `size` bytes.
        let status = unsafe {
            RegGetValueW(
                self.0,
                std::ptr::null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let end = buf.iter().position(|c| *c == 0)?;
        (status == 0).then(|| String::from_utf16_lossy(&buf[..end]))
    }

    fn number(&self, name: &str) -> Option<u32> {
        let name = wide(name);
        let (mut data, mut size) = (0u32, 4u32);
        // SAFETY: NUL-terminated name; `data` takes the 4 bytes `size` says.
        let status = unsafe {
            RegGetValueW(
                self.0,
                std::ptr::null(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut data).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(data)
    }

    fn written(&self) -> Option<SystemTime> {
        let mut at = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: only the time is asked for; the other outputs are null.
        let status = unsafe {
            RegQueryInfoKeyW(
                self.0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut at,
            )
        };
        let ft = (u64::from(at.dwHighDateTime) << 32) | u64::from(at.dwLowDateTime);
        (status == 0 && ft != 0)
            .then(|| crate::recycle::from_filetime(ft))
            .flatten()
    }

    /// Every value's name and raw data.
    fn values(&self) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = vec![0u16; 16_384];
            let mut len = name.len() as u32;
            let mut data = vec![0u8; 4096];
            let mut size = data.len() as u32;
            // SAFETY: both buffers are writable for the lengths given.
            let status = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    data.as_mut_ptr(),
                    &mut size,
                )
            };
            const MORE_DATA: u32 = 234;
            match status {
                0 => {
                    data.truncate(size as usize);
                    out.push((String::from_utf16_lossy(&name[..len as usize]), data));
                }
                MORE_DATA => {}
                _ => break,
            }
        }
        out
    }
}

fn open_list(hive: Hive, key: &str) -> Option<Key> {
    let path = if key.is_empty() {
        UNINSTALL.to_string()
    } else {
        format!(r"{UNINSTALL}\{key}")
    };
    match hive {
        Hive::Machine => Key::open(HKEY_LOCAL_MACHINE, &path, KEY_WOW64_64KEY),
        Hive::Machine32 => Key::open(HKEY_LOCAL_MACHINE, &path, KEY_WOW64_32KEY),
        Hive::User => Key::open(HKEY_CURRENT_USER, &path, 0),
    }
}

fn read(hive: Hive, key: &str) -> Option<Raw> {
    let k = open_list(hive, key)?;
    let yes = |name| k.number(name) == Some(1);
    Some(Raw {
        key: key.to_string(),
        name: k.text("DisplayName"),
        publisher: k.text("Publisher"),
        version: k.text("DisplayVersion"),
        location: k.text("InstallLocation"),
        icon: k.text("DisplayIcon"),
        uninstall: k.text("UninstallString"),
        quiet_uninstall: k.text("QuietUninstallString"),
        install_date: k.text("InstallDate"),
        release_type: k.text("ReleaseType"),
        has_parent: k.text("ParentKeyName").is_some_and(|p| !p.is_empty()),
        msi: yes("WindowsInstaller"),
        system_component: yes("SystemComponent"),
        no_remove: yes("NoRemove"),
        size_kb: k.number("EstimatedSize"),
        written: k.written(),
    })
}

fn folders() -> Folders {
    let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let local = var("LOCALAPPDATA");
    Folders {
        windows: var("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()),
        shared: [
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
            "USERPROFILE",
            "PUBLIC",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
        ]
        .into_iter()
        .filter_map(var)
        .chain(local.map(|l| format!(r"{l}\Programs")))
        .collect(),
    }
}

fn there(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

// ---------------- the list ----------------

/// Every app the user can remove, and how many were left out on purpose.
pub fn list() -> (Vec<WinApp>, u32) {
    let folders = folders();
    let mut hidden = 0u32;
    let mut apps = Vec::new();
    for hive in Hive::ALL {
        let keys = open_list(hive, "").map(|k| k.names()).unwrap_or_default();
        for raw in keys.iter().filter_map(|k| read(hive, k)) {
            match judge(hive, &raw, &folders, &there) {
                Verdict::App(a) => apps.push(*a),
                Verdict::Hidden => hidden += 1,
                Verdict::Nothing => {}
            }
        }
    }
    let (store, more) = store_apps(None);
    apps.extend(store);
    (tidy(apps), hidden + more)
}

/// Looks one app up again.
pub fn by_id(id: &str) -> Option<WinApp> {
    if let Some(family) = store_family(id) {
        return store_apps(Some(family)).0.into_iter().next();
    }
    let (hive, key) = parse_id(id)?;
    match judge(hive, &read(hive, key)?, &folders(), &there) {
        Verdict::App(a) => Some(*a),
        _ => None,
    }
}

/// Runs `f` on a thread of its own that may use Windows' component calls.
fn with_com<T: Send>(apartment: bool, f: impl FnOnce() -> T + Send) -> Option<T> {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
    };
    std::thread::scope(|s| {
        s.spawn(|| {
            let kind = if apartment {
                COINIT_APARTMENTTHREADED
            } else {
                COINIT_MULTITHREADED
            };
            // SAFETY: a fresh thread; undone below on the same thread.
            let ready = unsafe { CoInitializeEx(None, kind) }.is_ok();
            let out = f();
            if ready {
                // SAFETY: pairs with the successful call above.
                unsafe { CoUninitialize() };
            }
            out
        })
        .join()
        .ok()
    })
}

/// Store apps of this user (or the one of `family`) and how many were left out.
fn store_apps(family: Option<&str>) -> (Vec<WinApp>, u32) {
    let family = family.map(str::to_string);
    match with_com(false, move || read_store(family.as_deref())) {
        Some(Ok(found)) => found,
        Some(Err(e)) => {
            tracing::warn!(error = %e, "could not list the Store apps");
            (Vec::new(), 0)
        }
        None => (Vec::new(), 0),
    }
}

fn read_store(family: Option<&str>) -> windows::core::Result<(Vec<WinApp>, u32)> {
    use windows::core::HSTRING;
    use windows::ApplicationModel::PackageSignatureKind;
    use windows::Management::Deployment::PackageManager;

    let mut out = Vec::new();
    let mut hidden = 0u32;
    // An empty user means the current one, which needs no administrator.
    for p in PackageManager::new()?.FindPackagesByUserSecurityId(&HSTRING::new())? {
        let Ok(id) = p.Id() else { continue };
        let Ok(fam) = id.FamilyName().map(|f| f.to_string()) else {
            continue;
        };
        if family.is_some_and(|f| !f.eq_ignore_ascii_case(&fam)) {
            continue;
        }
        let part = p.IsFramework().unwrap_or(true) || p.IsResourcePackage().unwrap_or(true);
        let from_windows = p
            .SignatureKind()
            .map_or(true, |k| k == PackageSignatureKind::System);
        // Codecs, fonts and the like have nothing to open.
        let opens = p
            .GetAppListEntries()
            .and_then(|e| e.Size())
            .is_ok_and(|n| n > 0);
        if part || !opens {
            continue;
        }
        let name = p.DisplayName().map(|n| n.to_string()).unwrap_or_default();
        let publisher = p
            .PublisherDisplayName()
            .map(|n| n.to_string())
            .unwrap_or_default();
        let pkg = id.Name().map(|n| n.to_string()).unwrap_or_default();
        if from_windows
            || name.trim().is_empty()
            || is_system_package(&pkg)
            || is_guarded_app(&name, &publisher)
        {
            hidden += 1;
            continue;
        }
        let version = id
            .Version()
            .map(|v| format!("{}.{}.{}", v.Major, v.Minor, v.Build))
            .unwrap_or_default();
        let logo = p
            .Logo()
            .and_then(|u| u.Path())
            .ok()
            .map(|u| file_of(&u.to_string()));
        out.push(WinApp {
            id: store_id(&fam),
            name,
            publisher,
            version,
            dir: p
                .InstalledPath()
                .ok()
                .map(|d| d.to_string())
                .filter(|d| !d.is_empty()),
            exe: None,
            icon: logo.map(|l| (l, 0)),
            size: 0,
            installed: p
                .InstalledDate()
                .ok()
                .and_then(|d| u64::try_from(d.UniversalTime).ok())
                .and_then(crate::recycle::from_filetime),
            admin: false,
            remove: Remove::Package {
                full_name: id.FullName()?.to_string(),
            },
        });
    }
    Ok((out, hidden))
}

/// `/C:/Program%20Files/x.png` -> `C:\Program Files\x.png`
fn file_of(uri_path: &str) -> String {
    let b = uri_path.trim_start_matches('/').as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%')
            .then(|| b.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(c) => {
                out.push(c);
                i += 3;
            }
            None => {
                out.push(if b[i] == b'/' { b'\\' } else { b[i] });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Bytes a Store app keeps for the user. Windows removes them with the app.
pub fn store_data_dir(id: &str) -> Option<PathBuf> {
    let family = store_family(id)?;
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    Some(local.join("Packages").join(family)).filter(|p| p.is_dir())
}

// ---------------- last used ----------------

/// When each app was last opened, from Explorer's own notes.
pub fn last_used(apps: &[&WinApp]) -> Vec<Option<SystemTime>> {
    let mut notes: Vec<(String, SystemTime)> = Vec::new();
    if let Some(all) = Key::open(HKEY_CURRENT_USER, USER_ASSIST, 0) {
        for list in all.names() {
            let path = format!(r"{USER_ASSIST}\{list}\Count");
            let Some(k) = Key::open(HKEY_CURRENT_USER, &path, 0) else {
                continue;
            };
            notes.extend(
                k.values()
                    .into_iter()
                    .filter_map(|(name, data)| Some((rot13(&name), last_run(&data)?))),
            );
        }
    }
    apps.iter()
        .map(|app| {
            notes
                .iter()
                .filter(|(note, _)| note_is_about(note, app))
                .map(|(_, at)| *at)
                .max()
        })
        .collect()
}

// ---------------- running ----------------

struct Process {
    pid: u32,
    parent: u32,
}

fn processes() -> Option<Vec<Process>> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    // SAFETY: `entry` is a plain struct with its size set, and the snapshot
    // handle is closed before returning.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            out.push(Process {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
            });
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    (!out.is_empty()).then_some(out)
}

/// The program file of a running process, when it may be asked.
fn program_of(pid: u32) -> Option<String> {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is closed below and `buf` is writable for `len`.
    let ok = unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        ok
    };
    (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// Processes with a window on screen.
fn with_windows() -> HashSet<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn each(
        window: windows_sys::Win32::Foundation::HWND,
        found: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::core::BOOL {
        let mut pid = 0u32;
        // SAFETY: `found` is the set below, alive for the whole enumeration.
        unsafe {
            if IsWindowVisible(window) != 0 {
                GetWindowThreadProcessId(window, &mut pid);
                (*(found as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut found: HashSet<u32> = HashSet::new();
    // SAFETY: `each` only uses the pointer during this call.
    unsafe { EnumWindows(Some(each), (&raw mut found) as isize) };
    found
}

/// Programs that are open: the file of every process, and whether it shows a window.
pub struct Running(Option<Vec<(String, bool)>>);

pub fn running() -> Running {
    let windows = with_windows();
    Running(processes().map(|all| {
        all.iter()
            .filter_map(|p| Some((program_of(p.pid)?, windows.contains(&p.pid))))
            .collect()
    }))
}

impl Running {
    /// Is `app` open? A helper without a window that lives in its folder does
    /// not count: nobody could quit it, and the uninstaller stops it.
    pub fn has(&self, app: &WinApp) -> Tri {
        let Some(all) = &self.0 else {
            return Tri::Unknown;
        };
        let open = all.iter().any(|(file, window)| {
            app.exe.as_deref().is_some_and(|e| under(file, e))
                || (*window && app.dir.as_deref().is_some_and(|d| under(file, d)))
        });
        if open {
            Tri::Yes
        } else {
            Tri::No
        }
    }
}

/// Is the app with this id open? Gone counts as not open.
pub fn is_running(id: &str) -> Tri {
    debug_assert!(is_app_id(id));
    by_id(id).map_or(Tri::No, |app| running().has(&app))
}

// ---------------- icons ----------------

/// The app's icon as a PNG of at most `px` pixels.
pub fn icon_png(app: &WinApp, px: u32) -> Option<Vec<u8>> {
    let from_exe = || app.exe.clone().map(|e| (e, 0));
    let (file, index) = app.icon.clone().or_else(from_exe)?;
    let picture = if store_family(&app.id).is_some() {
        let file = sharpest(&file, px)?;
        image::ImageReader::open(file)
            .ok()?
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?
    } else {
        crate::shell_image::icon(&file, index, px)?
    };
    crate::shell_image::png(&picture, px).filter(|p| p.len() < 200_000)
}

/// A Store app names `logo.png`, but keeps `logo.scale-200.png` and others.
fn sharpest(logo: &str, px: u32) -> Option<PathBuf> {
    let logo = PathBuf::from(logo);
    let stem = logo.file_stem()?.to_string_lossy().to_lowercase();
    let mut all: Vec<(u32, PathBuf)> = std::fs::read_dir(logo.parent()?)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            name.ends_with(".png")
                && !name.contains("contrast-")
                && name
                    .strip_prefix(&stem)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .filter_map(|p| Some((image::image_dimensions(&p).ok()?.0, p)))
        .collect();
    all.sort();
    // The smallest one that is big enough, else the biggest.
    let at = all
        .iter()
        .position(|(w, _)| *w >= px)
        .unwrap_or(all.len().saturating_sub(1));
    (at < all.len()).then(|| all.swap_remove(at).1)
}

// ---------------- removing ----------------

fn still_installed(id: &str) -> bool {
    if store_family(id).is_some() {
        return by_id(id).is_some();
    }
    parse_id(id)
        .and_then(|(hive, key)| read(hive, key))
        .is_some_and(|r| r.name.is_some())
}

/// Runs the app's own uninstaller and waits until the app is gone. `dir` is
/// where it was when the user agreed; another place means another app.
pub fn uninstall(id: &str, dir: &std::path::Path) -> Result<(), FinderError> {
    let app = by_id(id).ok_or(FinderError::Failed)?;
    if app.dir.as_deref().map(PathBuf::from).unwrap_or_default() != dir {
        return Err(FinderError::Changed);
    }
    match &app.remove {
        Remove::Missing => Err(FinderError::NoUninstaller),
        Remove::Package { full_name } => {
            let name = full_name.clone();
            let said = with_com(false, move || remove_package(&name));
            if let Some(Err(e)) = &said {
                tracing::warn!(error = %e, "a Store app was not removed");
            }
            if still_installed(id) {
                return Err(FinderError::Uninstaller);
            }
            Ok(())
        }
        Remove::Program { exe, args } => {
            let (exe, args) = (exe.clone(), args.clone());
            let id = id.to_string();
            with_com(true, move || run_uninstaller(&id, &exe, &args))
                .unwrap_or(Err(FinderError::Uninstaller))
        }
    }
}

fn remove_package(full_name: &str) -> windows::core::Result<()> {
    use windows::core::HSTRING;
    use windows::Management::Deployment::PackageManager;
    let done = PackageManager::new()?
        .RemovePackageAsync(&HSTRING::from(full_name))?
        .join()?;
    let code = done.ExtendedErrorCode()?;
    code.ok()
}

/// How long an uninstaller may take, with its questions.
const LONGEST: Duration = Duration::from_secs(45 * 60);
/// How long the app may stay in the list after its uninstaller has ended:
/// some hand over to another program that finishes the work.
const SETTLE: Duration = Duration::from_secs(15);

struct Started {
    handle: HANDLE,
    pid: u32,
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: the handle came from ShellExecuteExW and is closed only here.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Starts a program the way Explorer does, so Windows asks for permission
/// when it needs any. `None` when it was handed to a program already open.
fn start(exe: &str, args: &str) -> Result<Option<Started>, FinderError> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
    use windows_sys::Win32::System::Threading::GetProcessId;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let (file, params) = (wide(exe), wide(args));
    let dir = wide(exe.rfind('\\').map_or("", |i| &exe[..i]));
    // SAFETY: the struct is zeroed, its size is set and every text it points
    // to is NUL-terminated and outlives the call.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.lpDirectory = dir.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) == 0 {
            let code = GetLastError();
            tracing::warn!(code, "an uninstaller did not start");
            return Err(if code == ERROR_CANCELLED {
                FinderError::NotConfirmed
            } else {
                FinderError::Uninstaller
            });
        }
        Ok((!info.hProcess.is_null()).then(|| Started {
            handle: info.hProcess,
            pid: GetProcessId(info.hProcess),
        }))
    }
}

fn run_uninstaller(id: &str, exe: &str, args: &str) -> Result<(), FinderError> {
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    // Windows Installer: done after a restart. The app is gone all the same.
    const DONE: [u32; 4] = [0, 3010, 1641, 1605];
    const USER_STOPPED: [u32; 2] = [1602, 1223];

    let before: HashSet<u32> = processes()
        .unwrap_or_default()
        .iter()
        .map(|p| p.pid)
        .collect();
    let started = start(exe, args)?;
    // Many uninstallers copy themselves elsewhere and go on from there, so
    // everything they start belongs to them too.
    let mut family: HashSet<u32> = started.iter().map(|s| s.pid).collect();
    let begun = Instant::now();
    let mut idle: Option<Instant> = None;
    let mut gone: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = processes().unwrap_or_default();
        loop {
            let more: Vec<u32> = now
                .iter()
                .filter(|p| family.contains(&p.parent) && !before.contains(&p.pid))
                .map(|p| p.pid)
                .filter(|p| !family.contains(p))
                .collect();
            if more.is_empty() {
                break;
            }
            family.extend(more);
        }
        let ended = started.as_ref().is_none_or(|s| {
            // SAFETY: a valid process handle, only looked at.
            unsafe { WaitForSingleObject(s.handle, 0) == WAIT_OBJECT_0 }
        });
        let main = started.as_ref().map(|s| s.pid);
        let busy = !ended
            || now
                .iter()
                .any(|p| family.contains(&p.pid) && Some(p.pid) != main);
        if !still_installed(id) {
            // Off the list; give it a moment to finish with its files. It may
            // also have opened a web page that stays open.
            let since = *gone.get_or_insert_with(Instant::now);
            if !busy || since.elapsed() > SETTLE {
                return Ok(());
            }
            continue;
        }
        gone = None;
        if busy {
            idle = None;
            if begun.elapsed() > LONGEST {
                return Err(FinderError::Unfinished);
            }
            continue;
        }
        let mut code = 0u32;
        if let Some(s) = &started {
            // SAFETY: a valid handle of a process that has ended.
            unsafe { GetExitCodeProcess(s.handle, &mut code) };
        }
        if USER_STOPPED.contains(&code) {
            return Err(FinderError::Unfinished);
        }
        if !DONE.contains(&code) {
            tracing::warn!(code, "an uninstaller ended with an error");
            return Err(FinderError::Uninstaller);
        }
        if idle.get_or_insert_with(Instant::now).elapsed() > SETTLE {
            return Err(FinderError::Unfinished);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW};

    /// A made-up app of this user: a folder, a registry entry and an
    /// "uninstaller" (cmd) that removes that entry.
    struct Fake {
        key: String,
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn new(name: &str, uninstall: &str) -> Fake {
            let key = format!("FilePorterTest{name}{}", std::process::id());
            let base = std::env::var("LOCALAPPDATA").unwrap();
            let dir = tempfile::Builder::new()
                .prefix("fp-app")
                .tempdir_in(base)
                .unwrap();
            std::fs::write(dir.path().join("app.exe"), [0u8; 5000]).unwrap();
            let path = wide(&format!(r"{UNINSTALL}\{key}"));
            let mut k: HKEY = std::ptr::null_mut();
            let values = [
                ("DisplayName", format!("Selftest {name}")),
                ("DisplayVersion", "1.2".to_string()),
                ("InstallLocation", dir.path().to_string_lossy().into_owned()),
                ("UninstallString", uninstall.replace("{key}", &key)),
            ];
            // SAFETY: every text is NUL-terminated and lives through its call.
            unsafe {
                assert_eq!(
                    RegCreateKeyExW(
                        HKEY_CURRENT_USER,
                        path.as_ptr(),
                        0,
                        std::ptr::null(),
                        0,
                        windows_sys::Win32::System::Registry::KEY_ALL_ACCESS,
                        std::ptr::null(),
                        &mut k,
                        std::ptr::null_mut(),
                    ),
                    0
                );
                for (n, v) in values {
                    let (n, v) = (wide(n), wide(&v));
                    let bytes = (v.len() * 2) as u32;
                    RegSetValueExW(k, n.as_ptr(), 0, 1, v.as_ptr().cast(), bytes);
                }
                RegCloseKey(k);
            }
            Fake { key, dir }
        }

        fn id(&self) -> String {
            format!("hkcu:{}", self.key)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let path = wide(&format!(r"{UNINSTALL}\{}", self.key));
            // SAFETY: removes only the entry this test made.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, path.as_ptr()) };
        }
    }

    const REMOVES_ITSELF: &str = r#""C:\Windows\System32\reg.exe" delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{key}" /f"#;

    #[test]
    fn an_app_is_listed_and_its_own_uninstaller_removes_it() {
        let fake = Fake::new("Removes", REMOVES_ITSELF);
        let (apps, _) = list();
        let app = apps.iter().find(|a| a.id == fake.id()).expect("listed");
        assert_eq!(
            (app.name.as_str(), app.version.as_str()),
            ("Selftest Removes", "1.2")
        );
        let dir = PathBuf::from(app.dir.as_deref().unwrap());
        assert_eq!(dir, fake.dir.path());
        assert!(!app.admin && app.installed.is_some());
        assert_eq!(is_running(&fake.id()), Tri::No);
        // Moved since the user agreed: not touched.
        assert_eq!(
            uninstall(&fake.id(), std::path::Path::new(r"C:\Elsewhere")),
            Err(FinderError::Changed)
        );
        uninstall(&fake.id(), &dir).unwrap();
        assert!(by_id(&fake.id()).is_none());
    }

    #[test]
    fn an_uninstaller_that_leaves_the_app_is_not_a_removal() {
        let fake = Fake::new("Stays", r#""C:\Windows\System32\cmd.exe" /c exit 1602"#);
        let dir = fake.dir.path().to_path_buf();
        assert_eq!(uninstall(&fake.id(), &dir), Err(FinderError::Unfinished));
        let gone = Fake::new("NoFile", r#""C:\nowhere\unins.exe" /S"#);
        let dir = gone.dir.path().to_path_buf();
        assert_eq!(uninstall(&gone.id(), &dir), Err(FinderError::NoUninstaller));
    }

    #[test]
    fn this_test_is_a_running_program_and_windows_has_icons() {
        let me = std::env::current_exe().unwrap();
        let mut app = WinApp {
            id: "hkcu:me".into(),
            name: "Me".into(),
            publisher: String::new(),
            version: String::new(),
            dir: None,
            exe: Some(me.to_string_lossy().into_owned()),
            icon: None,
            size: 0,
            installed: None,
            admin: false,
            remove: Remove::Missing,
        };
        assert_eq!(running().has(&app), Tri::Yes);
        app.exe = Some(r"C:\nowhere\x.exe".into());
        assert_eq!(running().has(&app), Tri::No);
        app.icon = Some((r"C:\Windows\explorer.exe".into(), 0));
        let png = icon_png(&app, 64).expect("an icon");
        let picture = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(picture.width(), 64);
        assert!(picture.pixels().any(|p| p.0[3] > 200), "not empty");
    }

    #[test]
    fn the_store_list_can_be_read() {
        // What is installed differs per PC; reading it must work on all.
        assert!(with_com(false, || read_store(None)).unwrap().is_ok());
    }
}
