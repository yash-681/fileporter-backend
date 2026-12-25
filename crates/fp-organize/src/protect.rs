//! The user's protected paths, as the file-moving plans see them.
//!
//! A person can protect files and folders from every clean-up (Settings, `protected_paths_*`).
//! The junk pipeline reads the list through the deletion policy. Organize, Duplicates and
//! folder clean-up build plans from scans instead, so they use this small matcher:
//!
//! * a **source** is blocked when it is a protected path, inside one, or a folder that
//!   contains one (moving or trashing that folder would move the protected item);
//! * a **destination** is blocked when it is inside a protected path (nothing new is put
//!   into a protected folder).
//!
//! Previews leave blocked items out and count them. `apply::check_ready` checks again, so a
//! path protected after the preview still stops the plan. If the list cannot be read, the
//! plan is refused (fail closed).

use std::path::{Component, Path, PathBuf};

use fp_core::{AppError, ErrorCode};
use fp_store::Store;

#[derive(Debug, Clone, Default)]
pub struct Protected {
    list: Vec<PathBuf>,
}

fn clean(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| matches!(c, Component::ParentDir))
}

/// Drop a Windows verbatim prefix (`\\?\C:\x` -> `C:\x`, `\\?\UNC\s\x` -> `\\s\x`).
fn strip_verbatim(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(r) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{r}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(r) => PathBuf::from(r),
        None => p.to_path_buf(),
    }
}

/// Component name in NFC (macOS may hand out NFD), lowercased when `ci`.
fn norm_name(s: &std::ffi::OsStr, ci: bool) -> String {
    use unicode_normalization::UnicodeNormalization;
    let n: String = s.to_string_lossy().nfc().collect();
    if ci {
        n.to_lowercase().nfc().collect()
    } else {
        n
    }
}

/// `p` starts with `base`: verbatim prefixes dropped, names compared in NFC, and
/// without case on macOS and Windows.
fn under(p: &Path, base: &Path) -> bool {
    let ci = cfg!(any(windows, target_os = "macos"));
    let (p, base) = (strip_verbatim(p), strip_verbatim(base));
    let mut a = p.components();
    base.components().all(|b| {
        a.next()
            .is_some_and(|x| norm_name(x.as_os_str(), ci) == norm_name(b.as_os_str(), ci))
    })
}

impl Protected {
    pub fn from_paths(paths: &[PathBuf]) -> Protected {
        Protected {
            list: paths.iter().filter(|p| clean(p)).cloned().collect(),
        }
    }

    /// Read the list. An error means "do not build or run the plan".
    pub fn load(store: &Store) -> Result<Protected, AppError> {
        let rows = store.protected_paths_list().map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!(
                    "Could not read your protected files and folders, so nothing was changed: {e}"
                ),
            )
        })?;
        Ok(Protected::from_paths(
            &rows
                .into_iter()
                .map(|(p, _)| PathBuf::from(p))
                .collect::<Vec<_>>(),
        ))
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn blocks_src(&self, p: &Path) -> bool {
        self.list.iter().any(|u| under(p, u) || under(u, p))
    }

    pub fn blocks_dst(&self, p: &Path) -> bool {
        self.list.iter().any(|u| under(p, u))
    }

    /// Does any step of a plan item touch a protected path?
    pub fn blocks_item(&self, src: &Path, dst: Option<&Path>) -> bool {
        !self.is_empty() && (self.blocks_src(src) || dst.is_some_and(|d| self.blocks_dst(d)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/h/x` as an absolute path on this system (Windows needs a drive letter).
    fn at(s: &str) -> PathBuf {
        if cfg!(windows) && s.starts_with('/') {
            PathBuf::from(format!("C:{s}"))
        } else {
            PathBuf::from(s)
        }
    }

    fn p(list: &[&str]) -> Protected {
        Protected::from_paths(&list.iter().map(|s| at(s)).collect::<Vec<_>>())
    }

    #[test]
    fn sources_inside_equal_or_above_a_protected_path_are_blocked() {
        let x = p(&["/h/Docs/Taxes", "/h/keep.txt"]);
        assert!(x.blocks_src(&at("/h/Docs/Taxes")));
        assert!(x.blocks_src(&at("/h/Docs/Taxes/2025/a.pdf")));
        assert!(
            x.blocks_src(&at("/h/Docs")),
            "a folder containing a protected item"
        );
        assert!(x.blocks_src(&at("/h/keep.txt")));
        assert!(!x.blocks_src(&at("/h/Docs/Other/a.pdf")));
        assert!(
            !x.blocks_src(&at("/h/Docs/Taxes2/a.pdf")),
            "a sibling with a longer name"
        );
    }

    #[test]
    fn destinations_are_blocked_only_inside_a_protected_path() {
        let x = p(&["/h/Docs/Taxes"]);
        assert!(x.blocks_dst(&at("/h/Docs/Taxes/new.pdf")));
        assert!(!x.blocks_dst(&at("/h/Docs/new.pdf")));
        assert!(x.blocks_item(&at("/h/a.txt"), Some(&at("/h/Docs/Taxes/a.txt"))));
        assert!(!x.blocks_item(&at("/h/a.txt"), Some(&at("/h/Docs/a.txt"))));
    }

    #[test]
    fn relative_and_dotdot_entries_are_ignored_and_an_empty_list_blocks_nothing() {
        let x = p(&["relative", "/h/../etc"]);
        assert!(x.is_empty());
        assert!(!x.blocks_item(&at("/h/a"), Some(&at("/h/b"))));
    }

    #[test]
    fn nfc_nfd_names_and_verbatim_prefix() {
        let x = p(&["/h/Caf\u{e9}"]);
        assert!(x.blocks_src(&at("/h/Cafe\u{301}/a.txt")));
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\a")),
            PathBuf::from(r"C:\a")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\s\x")),
            PathBuf::from(r"\\s\x")
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn matching_ignores_case_where_the_disk_does() {
        let x = p(&["/h/Docs/Taxes"]);
        assert!(x.blocks_src(&at("/h/docs/taxes/a.pdf")));
    }
}
