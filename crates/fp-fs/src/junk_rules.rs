//! Junk and app-cache rules as data.
//!
//! The rules live in `rules/junk.<os>.toml`, embedded at build time. This
//! module parses and validates them; nothing here touches the filesystem
//! except [`validate_paths`], which asks the deletion policy whether each
//! root may ever be a cleanup target. A rule that fails validation is a bug
//! in the data, caught by tests, not at runtime on a user's machine.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::policy::{owner_name_ok, Policy};
use crate::tool_runner::KNOWN_TOOL_IDS;

const MACOS: &str = include_str!("../rules/junk.macos.toml");
const WINDOWS: &str = include_str!("../rules/junk.windows.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Rebuildable; preselected in the UI.
    Safe,
    /// User may care; never preselected.
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Rebuildable: moved to quarantine, removed after the undo window.
    Quarantine,
    /// User-visible data: OS Trash.
    Trash,
    /// Cleaned by an allowlisted tool.
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Select {
    /// Each direct child of the root is a candidate.
    #[default]
    Children,
    /// Measured only; a tool does the cleaning.
    None,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub label: String,
    pub root: String,
    #[serde(default)]
    pub select: Select,
    /// Part of the legacy Insights catalogue.
    #[serde(default)]
    pub insight: bool,
    /// App that owns the folder (bundle id on macOS, image name on Windows).
    #[serde(default)]
    pub owner: Option<String>,
    /// Children are named after their owner (e.g. reverse-DNS cache folders).
    #[serde(default)]
    pub owner_from_child: bool,
    /// Child names never to touch.
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub min_age_days: u32,
    pub risk: Risk,
    pub mode: Mode,
    #[serde(default)]
    pub tool: Option<String>,
    pub rebuild_note: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    rule: Vec<Rule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Macos,
    Windows,
}

impl Platform {
    pub fn current() -> Option<Platform> {
        if cfg!(target_os = "macos") {
            Some(Platform::Macos)
        } else if cfg!(target_os = "windows") {
            Some(Platform::Windows)
        } else {
            None
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuleError {
    #[error("rules do not parse: {0}")]
    Parse(String),
    #[error("rule `{0}`: {1}")]
    Invalid(String, String),
}

/// Parse a rules file and validate it structurally for `platform`.
pub fn parse(src: &str, platform: Platform) -> Result<Vec<Rule>, RuleError> {
    let file: File = toml::from_str(src).map_err(|e| RuleError::Parse(e.to_string()))?;
    validate(&file.rule, platform)?;
    Ok(file.rule)
}

/// Rules for `platform`.
pub fn for_platform(platform: Platform) -> Result<Vec<Rule>, RuleError> {
    parse(
        match platform {
            Platform::Macos => MACOS,
            Platform::Windows => WINDOWS,
        },
        platform,
    )
}

/// Rules for the running OS (empty on unsupported systems). Parsed once.
pub fn current() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        Platform::current()
            .and_then(|p| {
                for_platform(p)
                    .map_err(|e| tracing::error!(error = %e, "bad junk rules"))
                    .ok()
            })
            .unwrap_or_default()
    })
}

pub fn find<'a>(rules: &'a [Rule], id: &str) -> Option<&'a Rule> {
    rules.iter().find(|r| r.id == id)
}

fn bad(r: &Rule, why: &str) -> RuleError {
    RuleError::Invalid(r.id.clone(), why.to_string())
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn root_tokens(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Macos => &["~/"],
        Platform::Windows => &["%LOCALAPPDATA%/", "%APPDATA%/", "%USERPROFILE%/", "%TEMP%/"],
    }
}

/// Structural checks that don't need the filesystem.
pub fn validate(rules: &[Rule], platform: Platform) -> Result<(), RuleError> {
    let mut seen = HashSet::new();
    for r in rules {
        if !valid_id(&r.id) {
            return Err(bad(r, "id must be lowercase kebab-case"));
        }
        if !seen.insert(r.id.as_str()) {
            return Err(bad(r, "duplicate id"));
        }
        if r.label.trim().is_empty() || r.rebuild_note.trim().is_empty() {
            return Err(bad(r, "label and rebuild_note are required"));
        }
        let Some(rest) = root_tokens(platform)
            .iter()
            .find_map(|t| r.root.strip_prefix(t))
        else {
            return Err(bad(
                r,
                "root must start with a known token for this platform",
            ));
        };
        if rest.is_empty()
            || r.root.contains('\\')
            || rest
                .split('/')
                .any(|c| c.is_empty() || c == "." || c == "..")
        {
            return Err(bad(r, "root has an empty, `.`/`..` or backslash segment"));
        }
        if let Some(o) = &r.owner {
            if !owner_name_ok(o) {
                return Err(bad(r, "owner has characters that are not allowed"));
            }
        }
        if r.owner.is_some() && r.owner_from_child {
            return Err(bad(r, "owner and owner_from_child are exclusive"));
        }
        match (r.mode, r.select, &r.tool) {
            (Mode::Tool, Select::None, Some(t)) if KNOWN_TOOL_IDS.contains(&t.as_str()) => {}
            (Mode::Tool, _, _) => {
                return Err(bad(r, "tool mode needs select = none and a known tool id"))
            }
            (_, Select::None, _) => return Err(bad(r, "select = none is only for tool rules")),
            (_, _, Some(_)) => return Err(bad(r, "tool set on a non-tool rule")),
            _ => {}
        }
        // Rebuildable data goes through quarantine; only review-risk data
        // goes to the Trash; a review item is never silently quarantined
        // away, and a safe item never needs the Trash.
        match (r.risk, r.mode) {
            (Risk::Safe, Mode::Trash) => {
                return Err(bad(r, "safe rules use quarantine or a tool, not the Trash"))
            }
            (Risk::Review, Mode::Quarantine) => {
                return Err(bad(r, "review rules go to the Trash, not quarantine"))
            }
            _ => {}
        }
        if r.exclude
            .iter()
            .any(|e| e.is_empty() || e.contains('/') || e.contains('\\') || e == "..")
        {
            return Err(bad(r, "exclude entries must be plain names"));
        }
    }
    Ok(())
}

/// Folders a root can be expanded against.
#[derive(Debug, Clone)]
pub struct RuleEnv {
    pub home: PathBuf,
    pub local_appdata: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub temp: Option<PathBuf>,
}

impl RuleEnv {
    pub fn current() -> Option<RuleEnv> {
        let abs = |n: &str| {
            std::env::var_os(n)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let home = abs(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
        Some(RuleEnv {
            home,
            local_appdata: abs("LOCALAPPDATA"),
            appdata: abs("APPDATA"),
            temp: abs("TEMP"),
        })
    }
}

/// Expand a rule's root. `None` if a needed folder is unknown.
pub fn expand_root(rule: &Rule, env: &RuleEnv) -> Option<PathBuf> {
    let (base, rest) = if let Some(r) = rule.root.strip_prefix("~/") {
        (&env.home, r)
    } else if let Some(r) = rule.root.strip_prefix("%USERPROFILE%/") {
        (&env.home, r)
    } else if let Some(r) = rule.root.strip_prefix("%LOCALAPPDATA%/") {
        (env.local_appdata.as_ref()?, r)
    } else if let Some(r) = rule.root.strip_prefix("%APPDATA%/") {
        (env.appdata.as_ref()?, r)
    } else {
        (env.temp.as_ref()?, rule.root.strip_prefix("%TEMP%/")?)
    };
    let mut p = base.clone();
    for seg in rest.split('/') {
        p.push(seg);
    }
    Some(p)
}

/// Text shown to the user for a rule's root (`%LOCALAPPDATA%\Temp`).
pub fn display_root(rule: &Rule, platform: Platform) -> String {
    match platform {
        Platform::Windows => rule.root.replace('/', "\\"),
        Platform::Macos => rule.root.clone(),
    }
}

/// Every rule root must be somewhere the deletion policy would let us act:
/// not protected itself. Returns the first offender.
pub fn validate_paths(rules: &[Rule], env: &RuleEnv, policy: &Policy) -> Result<(), RuleError> {
    for r in rules {
        let Some(root) = expand_root(r, env) else {
            continue;
        };
        if policy.is_protected(&root) {
            return Err(bad(r, "root is a protected location"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(extra: &str) -> String {
        format!(
            "[[rule]]\nid=\"x\"\nlabel=\"X\"\nroot=\"~/Library/Caches/x\"\nrisk=\"safe\"\nmode=\"quarantine\"\nrebuild_note=\"n\"\n{extra}"
        )
    }

    #[test]
    fn both_shipped_rule_files_validate() {
        for p in [Platform::Macos, Platform::Windows] {
            let rules = for_platform(p).unwrap_or_else(|e| panic!("{p:?}: {e}"));
            assert!(rules.len() >= 10, "{p:?} has {} rules", rules.len());
        }
    }

    #[test]
    fn legacy_insight_ids_are_kept() {
        let mac: Vec<_> = for_platform(Platform::Macos)
            .unwrap()
            .into_iter()
            .filter(|r| r.insight)
            .map(|r| r.id)
            .collect();
        for id in [
            "user-caches",
            "xcode-derived-data",
            "xcode-archives",
            "xcode-device-support",
            "xcode-documentation-cache",
            "simulator-devices",
            "simulator-caches",
            "crash-reports",
            "ios-backups",
        ] {
            assert!(mac.iter().any(|m| m == id), "missing {id}");
        }
        let win: Vec<_> = for_platform(Platform::Windows)
            .unwrap()
            .into_iter()
            .filter(|r| r.insight)
            .map(|r| r.id)
            .collect();
        assert_eq!(
            win,
            [
                "user-temp",
                "crash-dumps",
                "directx-shader-cache",
                "windows-error-reports"
            ]
        );
    }

    #[test]
    fn shipped_rules_pass_the_deletion_policy_on_this_os() {
        let Some(p) = Platform::current() else { return };
        let home = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(home.path()).unwrap();
        let env = RuleEnv {
            home: home.clone(),
            local_appdata: Some(home.join("AppData/Local")),
            appdata: Some(home.join("AppData/Roaming")),
            temp: Some(home.join("AppData/Local/Temp")),
        };
        let policy = Policy::with_home(&home);
        validate_paths(&for_platform(p).unwrap(), &env, &policy).unwrap();
    }

    #[test]
    fn expansion_and_display() {
        let env = RuleEnv {
            home: PathBuf::from("/h"),
            local_appdata: None,
            appdata: None,
            temp: None,
        };
        let rule = &parse(&r(""), Platform::Macos).unwrap()[0];
        assert_eq!(
            expand_root(rule, &env),
            Some(PathBuf::from("/h/Library/Caches/x"))
        );
        assert_eq!(display_root(rule, Platform::Macos), "~/Library/Caches/x");
        let w = &for_platform(Platform::Windows).unwrap()[0];
        assert_eq!(display_root(w, Platform::Windows), "%LOCALAPPDATA%\\Temp");
        assert_eq!(expand_root(w, &env), None);
    }

    #[test]
    fn rejects_bad_data() {
        let cases = [
            (r("").replace("~/Library/Caches/x", "/etc"), "known token"),
            (r("").replace("~/Library/Caches/x", "~/../x"), "segment"),
            (r("").replace("~/Library/Caches/x", "~/"), "segment"),
            (r("owner=\"a b\""), "owner"),
            (r("owner=\"a.b\"\nowner_from_child=true"), "exclusive"),
            (r("tool=\"brew-cleanup\""), "tool"),
            (r("").replace("quarantine", "tool"), "tool mode"),
            (r("select=\"none\""), "only for tool"),
            (r("").replace("safe", "review"), "review rules"),
            (r("").replace("quarantine", "trash"), "safe rules"),
            (r("exclude=[\"a/b\"]"), "plain names"),
            (r("").replace("id=\"x\"", "id=\"Bad_Id\""), "kebab"),
            (r("bogus=1"), "unknown field"),
        ];
        for (src, why) in cases {
            assert!(
                parse(&src, Platform::Macos).is_err(),
                "should reject: {why}"
            );
        }
        let dup = format!("{}{}", r(""), r(""));
        assert!(
            matches!(parse(&dup, Platform::Macos), Err(RuleError::Invalid(_, m)) if m == "duplicate id")
        );
    }

    #[test]
    fn windows_rules_reject_mac_roots_and_vice_versa() {
        assert!(parse(&r(""), Platform::Windows).is_err());
        let w = "[[rule]]\nid=\"w\"\nlabel=\"W\"\nroot=\"%TEMP%/x\"\nrisk=\"safe\"\nmode=\"quarantine\"\nrebuild_note=\"n\"\n";
        assert!(parse(w, Platform::Windows).is_ok());
        assert!(parse(w, Platform::Macos).is_err());
    }

    #[test]
    fn protected_root_is_caught() {
        let home = tempfile::tempdir().unwrap();
        let home = crate::paths::canonicalize(home.path()).unwrap();
        let env = RuleEnv {
            home: home.clone(),
            local_appdata: None,
            appdata: None,
            temp: None,
        };
        let rules = parse(
            &r("").replace("Library/Caches/x", "Documents"),
            Platform::Macos,
        )
        .unwrap();
        assert!(validate_paths(&rules, &env, &Policy::with_home(&home)).is_err());
    }

    #[test]
    fn tool_rules_use_known_tools_and_current_loads() {
        for p in [Platform::Macos, Platform::Windows] {
            for rule in for_platform(p)
                .unwrap()
                .iter()
                .filter(|r| r.mode == Mode::Tool)
            {
                assert!(KNOWN_TOOL_IDS.contains(&rule.tool.as_deref().unwrap()));
            }
        }
        if Platform::current().is_some() {
            assert!(!current().is_empty());
        }
    }
}
