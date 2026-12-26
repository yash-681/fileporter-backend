//! Asking Finder to move an app that this user can't move alone.
//!
//! Apps from the App Store or an installer belong to the system, so
//! `NSFileManager` is refused. Finder may move them: it shows macOS's own
//! password window, and FilePorter never sees the password. The app still goes
//! to the Trash, so nothing is deleted here.
//!
//! The paths are handed over as arguments, never written into the script, so a
//! file name can't become part of it.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FinderError {
    #[error("The administrator password wasn’t given")]
    Cancelled,
    #[error("FilePorter isn’t allowed to ask Finder. Turn on Finder for FilePorter in System Settings, Privacy & Security, Automation")]
    NotAllowed,
    #[error("Finder couldn’t move it")]
    Failed,
    // Windows, where an app is removed by its own uninstaller.
    #[error("The permission Windows asked for wasn’t given")]
    NotConfirmed,
    #[error("Its uninstaller was closed before it finished")]
    Unfinished,
    #[error("Its uninstaller stopped with an error")]
    Uninstaller,
    #[error("Its uninstaller is missing. Install the app again, then remove it")]
    NoUninstaller,
    #[error("It was updated or moved after the preview. Refresh the list")]
    Changed,
}

impl FinderError {
    /// The person said no: nothing went wrong.
    pub fn declined(&self) -> bool {
        matches!(
            self,
            Self::Cancelled | Self::NotConfirmed | Self::Unfinished
        )
    }
}

/// How an app that needs an administrator is moved to the Trash and back.
pub trait AppMover {
    /// Returns where it is in the Trash, when known.
    fn trash(&self, app: &Path) -> Result<Option<PathBuf>, FinderError>;
    fn put_back(&self, trashed: &Path, original: &Path) -> Result<(), FinderError>;
    /// Runs the own uninstaller of the app with this id (Windows). `dir` is its
    /// folder as the person saw it. Returns once the app is no longer installed.
    fn uninstall(&self, _id: &str, _dir: &Path) -> Result<(), FinderError> {
        Err(FinderError::NoUninstaller)
    }
}

/// The real Finder.
pub struct Finder;

/// Is this an app bundle (a real folder, never a link)? The name alone doesn't say:
/// an app with the id `com.example.app` has a cache folder called just that.
pub fn is_app(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        && path.join("Contents/Info.plist").is_file()
}

/// What an `osascript` failure means, from the error number it ends with.
pub fn read_error(stderr: &str) -> FinderError {
    if stderr.contains("(-128)") {
        FinderError::Cancelled
    } else if stderr.contains("(-1743)") {
        FinderError::NotAllowed
    } else {
        FinderError::Failed
    }
}

// The person may take a while to find the password: ten minutes instead of AppleScript's two.
#[cfg(target_os = "macos")]
const TRASH: &str = r#"on run argv
    set theApp to (POSIX file (item 1 of argv)) as alias
    with timeout of 600 seconds
        tell application "Finder" to set theResult to delete theApp
    end timeout
    try
        return POSIX path of (theResult as alias)
    on error
        return ""
    end try
end run"#;

#[cfg(target_os = "macos")]
const PUT_BACK: &str = r#"on run argv
    set theApp to (POSIX file (item 1 of argv)) as alias
    set theFolder to (POSIX file (item 2 of argv)) as alias
    with timeout of 600 seconds
        tell application "Finder" to move theApp to theFolder
    end timeout
    return ""
end run"#;

#[cfg(target_os = "macos")]
fn run(script: &str, args: &[&Path]) -> Result<String, FinderError> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .args(args)
        .output()
        .map_err(|_| FinderError::Failed)?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_string());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let why = read_error(&err);
    tracing::warn!(reason = %why, "Finder did not move an app");
    Err(why)
}

#[cfg(target_os = "macos")]
impl AppMover for Finder {
    fn trash(&self, app: &Path) -> Result<Option<PathBuf>, FinderError> {
        let at = run(TRASH, &[app])?;
        // Only what is on disk counts, not what the script answered.
        if std::fs::symlink_metadata(app).is_ok() {
            return Err(FinderError::Failed);
        }
        let at = at.trim_end_matches('/');
        Ok((!at.is_empty())
            .then(|| PathBuf::from(at))
            .filter(|p| std::fs::symlink_metadata(p).is_ok()))
    }

    fn put_back(&self, trashed: &Path, original: &Path) -> Result<(), FinderError> {
        let folder = original.parent().ok_or(FinderError::Failed)?;
        // It was renamed in the Trash because that name was taken: Finder would put it back under the wrong one.
        if trashed.file_name() != original.file_name() {
            return Err(FinderError::Failed);
        }
        run(PUT_BACK, &[trashed, folder])?;
        if std::fs::symlink_metadata(original).is_err() {
            return Err(FinderError::Failed);
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
impl AppMover for Finder {
    fn trash(&self, _app: &Path) -> Result<Option<PathBuf>, FinderError> {
        Err(FinderError::Failed)
    }
    fn put_back(&self, _trashed: &Path, _original: &Path) -> Result<(), FinderError> {
        Err(FinderError::Failed)
    }
    #[cfg(windows)]
    fn uninstall(&self, id: &str, dir: &Path) -> Result<(), FinderError> {
        crate::winapps::sys::uninstall(id, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_why_finder_refused() {
        assert_eq!(
            read_error("execution error: User canceled. (-128)"),
            FinderError::Cancelled
        );
        assert_eq!(
            read_error("Not authorized to send Apple events to Finder. (-1743)"),
            FinderError::NotAllowed
        );
        assert_eq!(
            read_error("Finder got an error: Handler can’t handle objects of this class. (-10010)"),
            FinderError::Failed
        );
    }

    #[test]
    fn only_a_real_app_folder_counts_as_an_app() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("A.app/Contents")).unwrap();
        std::fs::write(d.path().join("A.app/Contents/Info.plist"), b"x").unwrap();
        std::fs::create_dir(d.path().join("com.example.app")).unwrap();
        assert!(
            !is_app(&d.path().join("com.example.app")),
            "a cache folder named after an id"
        );
        std::fs::create_dir(d.path().join("A")).unwrap();
        std::fs::write(d.path().join("B.app"), b"x").unwrap();
        assert!(is_app(&d.path().join("A.app")));
        assert!(
            !is_app(&d.path().join("A"))
                && !is_app(&d.path().join("B.app"))
                && !is_app(&d.path().join("C.app"))
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.path().join("A.app"), d.path().join("L.app")).unwrap();
            assert!(!is_app(&d.path().join("L.app")));
        }
    }

    /// The scripts must at least compile; nothing is run or asked.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_scripts_compile() {
        let d = tempfile::tempdir().unwrap();
        for (i, script) in [TRASH, PUT_BACK].iter().enumerate() {
            let out = std::process::Command::new("/usr/bin/osacompile")
                .arg("-o")
                .arg(d.path().join(format!("{i}.scpt")))
                .args(["-e", script])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
