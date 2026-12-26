//! Small Windows facts and helpers. Asks the system itself instead of
//! running console programs: their text is translated on a non-English
//! Windows, and each run flashes a console window over the app.

use std::process::Command;

/// Start `cmd` without a console window on Windows (no change elsewhere).
pub fn no_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Image names (`slack.exe`, lower case) of every running program. `None`
/// when the system gives no list: callers must treat that as unknown.
#[cfg(windows)]
pub fn running_images() -> Option<std::collections::HashSet<String>> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut names = std::collections::HashSet::new();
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
            let len = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            names.insert(String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase());
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    // At least this program is running, so an empty list is a failed one.
    (!names.is_empty()).then_some(names)
}

/// Does any program have a file under `dir` open, or can that not be told?
/// Windows has no `lsof`; instead every file is opened for a moment asking to
/// be its only user, which the system refuses while anyone else has it open.
/// Nothing is read or changed.
#[cfg(windows)]
pub fn tree_in_use_or_unknown(dir: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const FILE_WRITE_DATA: u32 = 0x0002;
    walkdir::WalkDir::new(dir).into_iter().any(|entry| {
        let Ok(entry) = entry else { return true };
        if !entry.file_type().is_file() {
            return false;
        }
        // A loaded program or library keeps no open handle, but the system
        // refuses to let anyone write to it.
        let loaded = entry.path().extension().is_some_and(|e| {
            ["exe", "dll", "node", "pyd"]
                .iter()
                .any(|known| e.eq_ignore_ascii_case(known))
        });
        let busy = || {
            std::fs::OpenOptions::new()
                .access_mode(if loaded {
                    DELETE | FILE_WRITE_DATA
                } else {
                    DELETE
                })
                .share_mode(0)
                .open(entry.path())
                .is_err()
        };
        // The virus scanner and the search index look into new files for a
        // moment: only a file that stays open is in use.
        busy() && {
            std::thread::sleep(std::time::Duration::from_millis(250));
            busy()
        }
    })
}

/// The Recycle Bin folder that takes `path`, or the top of its drive when no
/// bin would: network drives and USB sticks have none, a drive can be set to
/// "remove files immediately", and an item can be bigger than the bin. There,
/// a delete would be for good. Unknown counts as no bin.
#[cfg(windows)]
pub fn bin_for(path: &std::path::Path) -> Result<std::path::PathBuf, std::path::PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
    let path = crate::paths::simplified(path);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut root = vec![0u16; wide.len().max(260) + 1];
    // SAFETY: the input is NUL-terminated and the buffer is writable for the
    // length given.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        let top = path.ancestors().last().unwrap_or(&path);
        return Err(top.to_path_buf());
    }
    let end = root.iter().position(|c| *c == 0).unwrap_or(0);
    let drive = std::path::PathBuf::from(std::ffi::OsString::from_wide(&root[..end]));
    let bin = drive.join(crate::recycle::BIN_DIR);
    let mut volume = [0u16; 64];
    // SAFETY: `root` is NUL-terminated and `volume` is writable for its length.
    unsafe {
        if GetDriveTypeW(root.as_ptr()) != DRIVE_FIXED {
            return Err(drive);
        }
        // No volume name (a virtual drive): there is no setting to look up.
        if GetVolumeNameForVolumeMountPointW(
            root.as_ptr(),
            volume.as_mut_ptr(),
            volume.len() as u32,
        ) == 0
        {
            return Ok(bin);
        }
    }
    // \\?\Volume{guid}\ -> {guid}
    let len = volume.iter().position(|c| *c == 0).unwrap_or(0);
    let name = String::from_utf16_lossy(&volume[..len]);
    let Some(guid) = name
        .find('{')
        .and_then(|a| Some(&name[a..=name.find('}')?]))
    else {
        return Ok(bin);
    };
    let settings =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    let off = user_dword(&settings, "NukeOnDelete") == Some(1)
        || user_dword(
            r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer",
            "NoRecycleFiles",
        ) == Some(1);
    let too_big = user_dword(&settings, "MaxCapacity")
        .is_some_and(|mb| bigger_than(&path, u64::from(mb) * 1024 * 1024));
    if off || too_big {
        Err(drive)
    } else {
        Ok(bin)
    }
}

/// Is a file, or everything in a folder together, bigger than `max`? Stops
/// counting as soon as it is.
pub fn bigger_than(path: &std::path::Path, max: u64) -> bool {
    let mut total = 0u64;
    walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .any(|e| {
            total = total.saturating_add(e.metadata().map_or(0, |m| m.len()));
            total > max
        })
}

/// A number from the user's part of the registry.
#[cfg(windows)]
pub(crate) fn user_dword(key: &str, value: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let (mut data, mut size) = (0u32, 4u32);
    // SAFETY: both names are NUL-terminated; `data` takes the 4 bytes `size` says.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_drives_with_a_recycle_bin_take_deletes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(bin_for(dir.path()).is_ok(), "the drive Windows is on");
        let long = std::fs::canonicalize(dir.path()).unwrap(); // \\?\C:\…
        assert!(bin_for(&long).is_ok(), "{long:?}");
        assert!(bin_for(std::path::Path::new(r"\\127.0.0.1\none$\a.txt")).is_err());
        assert!(bin_for(std::path::Path::new(r"Q:\nothing\a.txt")).is_err());
        assert_eq!(user_dword(r"Software\FilePorter\None", "x"), None);
    }

    #[test]
    fn this_program_is_in_the_running_list() {
        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(running_images().unwrap().contains(&me), "{me}");
    }

    #[test]
    fn an_open_file_makes_its_folder_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("pkg");
        std::fs::create_dir(&sub).unwrap();
        for name in ["a.js", "b.dll"] {
            std::fs::write(sub.join(name), b"x").unwrap();
        }
        assert!(!tree_in_use_or_unknown(dir.path()));
        let open = std::fs::File::open(sub.join("a.js")).unwrap();
        assert!(tree_in_use_or_unknown(dir.path()));
        drop(open);
        assert!(!tree_in_use_or_unknown(dir.path()));
        assert!(tree_in_use_or_unknown(&dir.path().join("gone")));
        assert_eq!(std::fs::read(sub.join("b.dll")).unwrap(), b"x");
    }
}

#[cfg(test)]
mod size_tests {
    #[test]
    fn counts_a_whole_folder_and_stops_at_the_limit() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("in")).unwrap();
        std::fs::write(t.path().join("a"), [0u8; 600]).unwrap();
        std::fs::write(t.path().join("in/b"), [0u8; 600]).unwrap();
        assert!(super::bigger_than(t.path(), 1000));
        assert!(!super::bigger_than(t.path(), 1200));
        assert!(!super::bigger_than(&t.path().join("a"), 600));
    }
}
