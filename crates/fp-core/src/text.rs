//! Text helpers shared by search and sorting.

/// What this system calls its bin, for every message a person reads.
pub const BIN: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

use unicode_normalization::UnicodeNormalization;

use crate::AppError;

/// Key used for case-insensitive search and sorting of file names: Unicode
/// NFC (so macOS's decomposed "é" matches a typed "é") then lowercase.
pub fn name_key(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

/// Validate and normalize a `pathPrefix` scope (a `/`-separated subfolder
/// path, relative to the scanned folder): splits on `/` and `\`, drops
/// empty segments and `.`, and rejects `..` or a segment containing `:`
/// (drive letters). `Ok(None)` if nothing is left (empty, root, or
/// separators/`.` only) — no scoping.
pub fn clean_path_prefix(raw: &str) -> Result<Option<String>, AppError> {
    let parts: Vec<&str> = raw
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.iter().any(|s| *s == ".." || s.contains(':')) {
        return Err(AppError::invalid_input(
            "Scope to a folder inside the scanned folder, like Work/Clients.",
        )
        .with_details(serde_json::json!({ "field": "pathPrefix" })));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfd_and_nfc_give_the_same_key() {
        let nfd = "Re\u{301}sume\u{301}.PDF";
        let nfc = "Résumé.pdf";
        assert_eq!(name_key(nfd), name_key(nfc));
    }

    #[test]
    fn path_prefix_joins_clean_segments() {
        assert_eq!(
            clean_path_prefix("/Work//Clients/").unwrap(),
            Some("Work/Clients".to_string())
        );
        assert_eq!(
            clean_path_prefix("Work\\Clients").unwrap(),
            Some("Work/Clients".to_string())
        );
    }

    #[test]
    fn empty_or_root_only_is_no_scope() {
        assert_eq!(clean_path_prefix("").unwrap(), None);
        assert_eq!(clean_path_prefix("/").unwrap(), None);
        assert_eq!(clean_path_prefix("./").unwrap(), None);
    }

    #[test]
    fn traversal_and_drive_letters_are_rejected() {
        assert!(clean_path_prefix("Work/../etc").is_err());
        assert!(clean_path_prefix("C:/Users").is_err());
    }
}
