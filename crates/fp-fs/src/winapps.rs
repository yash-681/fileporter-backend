//! Installed apps on Windows: desktop programs (the registry's Uninstall
//! keys, what Settings lists) and Store apps.
//!
//! A Windows program is more than its folder: services, file types, menus
//! and registry entries belong to it. Only its own uninstaller knows them all,
//! so removing an app means running that; its leftover files then go to the
//! Recycle Bin like on a Mac. This part decides what is an app, how it is
//! removed and what belongs to it. It works on plain text, so its tests run
//! everywhere; [`sys`] asks Windows itself.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::apps::Related;
use crate::junk_rules::RuleEnv;
use crate::orphans::win_normalize;

/// Where an app is registered; the start of its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    /// Whole computer, 64-bit list.
    Machine,
    /// Whole computer, 32-bit list.
    Machine32,
    /// This user only.
    User,
}

impl Hive {
    pub const ALL: [Hive; 3] = [Hive::Machine, Hive::Machine32, Hive::User];

    fn prefix(self) -> &'static str {
        match self {
            Hive::Machine => "hklm:",
            Hive::Machine32 => "hklm32:",
            Hive::User => "hkcu:",
        }
    }
}

const STORE: &str = "store:";

/// Is `s` an id this module gave out (and not the name of a program file)?
pub fn is_app_id(s: &str) -> bool {
    parse_id(s).is_some() || store_family(s).is_some()
}

/// The registry list and key name in an id.
pub fn parse_id(id: &str) -> Option<(Hive, &str)> {
    Hive::ALL
        .into_iter()
        .find_map(|h| Some((h, id.strip_prefix(h.prefix())?)))
        .filter(|(_, key)| !key.is_empty() && !key.contains('\\'))
}

/// The package family in the id of a Store app.
pub fn store_family(id: &str) -> Option<&str> {
    id.strip_prefix(STORE).filter(|f| !f.is_empty())
}

/// One Uninstall key as it is in the registry.
#[derive(Debug, Clone, Default)]
pub struct Raw {
    pub key: String,
    pub name: Option<String>,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub location: Option<String>,
    pub icon: Option<String>,
    pub uninstall: Option<String>,
    pub quiet_uninstall: Option<String>,
    pub install_date: Option<String>,
    pub release_type: Option<String>,
    /// Part of another entry (an update, a component).
    pub has_parent: bool,
    pub msi: bool,
    pub system_component: bool,
    pub no_remove: bool,
    pub size_kb: Option<u32>,
    pub written: Option<SystemTime>,
}

/// Folders an app can't "be": it is only ever somewhere inside them.
#[derive(Debug, Clone, Default)]
pub struct Folders {
    pub windows: String,
    /// Program Files, AppData, the home folder, ProgramData…
    pub shared: Vec<String>,
}

/// How an app is removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remove {
    Program {
        exe: String,
        args: String,
    },
    /// A Store app, by its full package name.
    Package {
        full_name: String,
    },
    /// The uninstaller it names isn't there.
    Missing,
}

#[derive(Debug, Clone)]
pub struct WinApp {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// Its own folder, when known.
    pub dir: Option<String>,
    /// Its main program, when known.
    pub exe: Option<String>,
    /// Icon file and index (a program or `.ico`), or the picture of a Store app.
    pub icon: Option<(String, i32)>,
    /// What the installer said it takes up.
    pub size: u64,
    pub installed: Option<SystemTime>,
    /// Installed for the whole computer: Windows asks for permission.
    pub admin: bool,
    pub remove: Remove,
}

#[derive(Debug)]
pub enum Verdict {
    App(Box<WinApp>),
    /// Left out on purpose and counted: part of the system, a security tool, FilePorter.
    Hidden,
    /// Not an app of its own; Settings doesn't list it either.
    Nothing,
}

// ---------------- text paths ----------------

fn norm(p: &str) -> String {
    let p = p.trim().trim_matches('"').replace('/', "\\");
    let p = p.strip_prefix(r"\\?\").unwrap_or(&p);
    p.trim_end_matches('\\').to_lowercase()
}

/// Is `p` inside `base` (or the same)? Ignores case, like Windows.
pub fn under(p: &str, base: &str) -> bool {
    let (p, base) = (norm(p), norm(base));
    !base.is_empty() && (p == base || p.starts_with(&format!("{base}\\")))
}

fn leaf(p: &str) -> &str {
    p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p)
}

fn parent(p: &str) -> Option<&str> {
    let p = p.trim_end_matches('\\');
    p.rfind('\\').map(|i| &p[..i])
}

fn is_exe(p: &str) -> bool {
    p.to_ascii_lowercase().ends_with(".exe")
}

/// `C:\…`, with something after the drive.
fn full_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

impl Folders {
    /// Can `dir` be one app's own folder?
    fn is_own_dir(&self, dir: &str) -> bool {
        full_path(dir)
            && !under(dir, &self.windows)
            && !self.shared.iter().any(|s| under(s, dir))
            && ![
                r"\package cache",
                r"\installshield installation information",
            ]
            .iter()
            .any(|shared| norm(dir).contains(shared))
            && !norm(dir).contains(r"\common files")
    }

    /// The app's folder: where the installer said, or around its files.
    fn dir_of(&self, raw: &Raw, files: &[&str]) -> Option<String> {
        let said = raw
            .location
            .as_deref()
            .map(|l| l.trim().trim_matches('"').replace('/', "\\"));
        if let Some(said) = said.filter(|l| self.is_own_dir(l)) {
            return Some(said.trim_end_matches('\\').to_string());
        }
        files.iter().find_map(|f| {
            let mut dir = parent(f)?;
            // `App\bin\app.exe`, `App\uninstall\unins000.exe`, `App\app-1.2.3\app.exe`
            let inner = leaf(dir).to_lowercase();
            if ["bin", "uninstall", "uninst", "_uninst", "installer"].contains(&inner.as_str())
                || inner.starts_with("app-")
            {
                dir = parent(dir).filter(|up| self.is_own_dir(up)).unwrap_or(dir);
            }
            self.is_own_dir(dir).then(|| dir.to_string())
        })
    }
}

// ---------------- commands ----------------

/// Splits an uninstall command into program and arguments. The program is
/// often written without quotes although its path has spaces, so the longest
/// reading that `exists` wins over the first one that looks right.
pub fn split_command(cmd: &str, exists: &dyn Fn(&str) -> bool) -> Option<(String, String)> {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        let (exe, args) = rest.split_once('"')?;
        return (!exe.trim().is_empty()).then(|| (exe.trim().into(), args.trim().into()));
    }
    let ends: Vec<usize> = cmd
        .char_indices()
        .filter(|(_, c)| c.is_whitespace())
        .map(|(i, _)| i)
        .chain([cmd.len()])
        .collect();
    let runs = |p: &str| {
        let low = p.to_ascii_lowercase();
        [".exe", ".cmd", ".bat", ".com"]
            .iter()
            .any(|e| low.ends_with(e))
    };
    let mut fallback = None;
    for end in ends {
        let exe = cmd[..end].trim();
        if !runs(exe) {
            continue;
        }
        let got = (exe.to_string(), cmd[end..].trim().to_string());
        if exists(exe) {
            return Some(got);
        }
        fallback.get_or_insert(got);
    }
    fallback
}

/// `{8 4 4 4 12}`, the way installers name a product.
fn guid_in(s: &str) -> Option<&str> {
    let from = s.find('{')?;
    let g = s.get(from..from + 38)?;
    let ok = g.bytes().enumerate().all(|(i, c)| match i {
        0 => c == b'{',
        37 => c == b'}',
        9 | 14 | 19 | 24 => c == b'-',
        _ => c.is_ascii_hexdigit(),
    });
    ok.then_some(g)
}

fn how_to_remove(raw: &Raw, folders: &Folders, exists: &dyn Fn(&str) -> bool) -> Remove {
    let system = format!(r"{}\System32", folders.windows.trim_end_matches('\\'));
    let plain = raw.uninstall.as_deref().unwrap_or_default();
    let by_installer = raw.msi || plain.to_ascii_lowercase().contains("msiexec");
    if by_installer {
        // Many entries say `/I`, which opens "change or repair" instead.
        if let Some(product) = guid_in(plain).or_else(|| guid_in(&raw.key)) {
            return Remove::Program {
                exe: format!(r"{system}\msiexec.exe"),
                args: format!("/x {product} /passive /norestart"),
            };
        }
    }
    [raw.quiet_uninstall.as_deref(), raw.uninstall.as_deref()]
        .into_iter()
        .flatten()
        .filter(|c| !c.trim().is_empty())
        .find_map(|c| {
            let (mut exe, args) = split_command(c, exists)?;
            if !exe.contains('\\') {
                exe = format!(r"{system}\{exe}"); // rundll32.exe and the like
            }
            exists(&exe).then_some(Remove::Program { exe, args })
        })
        .unwrap_or(Remove::Missing)
}

// ---------------- names ----------------

/// "Notepad++ (64-bit x64)" -> "Notepad++", "7-Zip 23.01" -> "7-Zip".
fn plain_name(name: &str, version: &str) -> String {
    let mut n = name.trim();
    loop {
        let before = n;
        if let Some(open) = n.strip_suffix(')').and_then(|_| n.rfind('(')) {
            let inside = n[open + 1..n.len() - 1].to_lowercase();
            if inside == "user"
                || [
                    "x64", "x86", "64-bit", "32-bit", "64 bit", "32 bit", "arm64",
                ]
                .iter()
                .any(|w| inside.contains(w))
            {
                n = n[..open].trim_end();
            }
        }
        if let Some((head, last)) = n.rsplit_once(' ') {
            let number = last.trim_start_matches(['v', 'V']);
            let is_version =
                number.contains('.') && number.chars().all(|c| c.is_ascii_digit() || c == '.');
            if is_version || (!version.is_empty() && last == version) {
                n = head
                    .trim_end()
                    .trim_end_matches(" version")
                    .trim_end_matches(['-', ' ']);
            }
        }
        if n == before || n.is_empty() {
            break;
        }
    }
    if n.is_empty() { name.trim() } else { n }.to_string()
}

/// Lower-case words of a name.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Security tools, password managers, VPNs and cloud drives stay out of the
/// list, as on a Mac. The names of the leftover rules that only make sense
/// for folders ("temp", "microsoft") are not used here.
fn is_guarded(name: &str) -> bool {
    const FOLDERS_ONLY: [&str; 9] = [
        "microsoft",
        "packages",
        "temp",
        "nvidia",
        "amd",
        "intel",
        "ssh",
        "defender",
        "gnupg",
    ];
    let words = words(name);
    // At a word's start only: "eset" is not in "Reset".
    (0..words.len()).any(|i| {
        let rest = words[i..].concat();
        crate::orphans::protected_fragments()
            .iter()
            .filter(|f| !FOLDERS_ONLY.contains(&f.as_str()))
            .any(|f| rest.starts_with(f.as_str()))
    })
}

/// Parts other programs and Windows need, and hardware drivers.
fn is_system_part(name: &str) -> bool {
    let low = name.to_lowercase();
    let has = |all: &[&str]| all.iter().all(|w| low.contains(w));
    has(&["visual c++", "redistributable"])
        || has(&["visual c++", "runtime"])
        || low.starts_with("microsoft edge")
        || low.contains("webview2")
        || low.starts_with("microsoft .net")
        || low.starts_with("microsoft asp.net core")
        || low.starts_with("microsoft windows desktop runtime")
        || low.starts_with("microsoft update health")
        || low.starts_with("windows pc health")
        || words(name).iter().any(|w| w == "driver" || w == "drivers")
}

const OWN_NAME: &str = "fileporter";

// ---------------- entries ----------------

/// What a registry entry is.
pub fn judge(hive: Hive, raw: &Raw, folders: &Folders, exists: &dyn Fn(&str) -> bool) -> Verdict {
    let Some(full) = raw.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
        return Verdict::Nothing;
    };
    let update = raw.release_type.as_deref().is_some_and(|t| {
        ["update", "hotfix", "service pack"]
            .iter()
            .any(|w| t.to_lowercase().contains(w))
    });
    let no_command = !raw.msi
        && [&raw.uninstall, &raw.quiet_uninstall]
            .iter()
            .all(|c| c.as_deref().is_none_or(|c| c.trim().is_empty()));
    if raw.system_component || raw.has_parent || update || no_command {
        return Verdict::Nothing;
    }
    let publisher = raw.publisher.clone().unwrap_or_default();
    if raw.no_remove
        || win_normalize(full).starts_with(OWN_NAME)
        || is_system_part(full)
        || is_guarded(full)
        || is_guarded(&publisher)
    {
        return Verdict::Hidden;
    }
    let version = raw.version.clone().unwrap_or_default().trim().to_string();
    let remove = how_to_remove(raw, folders, exists);
    // `C:\App\app.exe,0`
    let icon = raw.icon.as_deref().map(|i| {
        let i = i.trim().trim_matches('"');
        match i.rsplit_once(',') {
            Some((p, n)) if n.trim().parse::<i32>().is_ok() => (
                p.trim().trim_matches('"').to_string(),
                n.trim().parse().unwrap_or(0),
            ),
            _ => (i.to_string(), 0),
        }
    });
    let icon = icon.filter(|(p, _)| full_path(p));
    let uninstaller = match &remove {
        Remove::Program { exe, .. } if !under(exe, &folders.windows) => Some(exe.as_str()),
        _ => None,
    };
    let files: Vec<&str> = icon
        .iter()
        .map(|(p, _)| p.as_str())
        .chain(uninstaller)
        .collect();
    let dir = folders.dir_of(raw, &files);
    let exe = icon.as_ref().map(|(p, _)| p.clone()).filter(|p| {
        let stem = leaf(p).to_lowercase();
        is_exe(p)
            && uninstaller.is_none_or(|u| norm(u) != norm(p))
            && !stem.starts_with("unins")
            && dir.as_deref().is_some_and(|d| under(p, d))
    });
    Verdict::App(Box::new(WinApp {
        id: format!("{}{}", hive.prefix(), raw.key),
        name: plain_name(full, &version),
        publisher,
        version,
        dir,
        exe,
        icon,
        size: u64::from(raw.size_kb.unwrap_or(0)) * 1024,
        installed: raw
            .install_date
            .as_deref()
            .and_then(parse_date)
            .or(raw.written),
        admin: hive != Hive::User,
        remove,
    }))
}

/// `YYYYMMDD`
fn parse_date(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    crate::apps::civil(
        s[..4].parse().ok()?,
        s[4..6].parse().ok().filter(|m| (1..=12).contains(m))?,
        s[6..].parse().ok().filter(|d| (1..=31).contains(d))?,
    )
}

/// Drops entries that describe the same app twice, and sorts by name.
pub fn tidy(mut apps: Vec<WinApp>) -> Vec<WinApp> {
    let mut seen: Vec<(String, String, Remove)> = Vec::new();
    apps.retain(|a| {
        let me = (a.name.to_lowercase(), a.version.clone(), a.remove.clone());
        let new = a.remove == Remove::Missing || !seen.contains(&me);
        if new {
            seen.push(me);
        }
        new
    });
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// Store packages that belong to Windows although the Store signed them.
pub fn is_system_package(name: &str) -> bool {
    let low = name.to_lowercase();
    [
        "microsoft.windowsstore",
        "microsoft.storepurchaseapp",
        "microsoft.desktopappinstaller",
        "microsoft.sechealthui",
        "microsoft.winget",
        "microsoft.windows.",
        "microsoftwindows.",
        "windows.",
        "microsoft.ui.",
        "microsoft.net.",
        "microsoft.vclibs",
        "microsoft.services.",
        "microsoft.microsoftedge",
        "microsoft.xboxidentityprovider",
        "microsoft.languageexperiencepack",
    ]
    .iter()
    .any(|p| low.starts_with(p))
        || low.contains(OWN_NAME)
}

pub fn store_id(family: &str) -> String {
    format!("{STORE}{family}")
}

/// A guarded Store app (a password manager, a VPN).
pub fn is_guarded_app(name: &str, publisher: &str) -> bool {
    is_guarded(name) || is_guarded(publisher)
}

// ---------------- what belongs to an app ----------------

/// File names too common to say whose folder it is.
const COMMON: [&str; 12] = [
    "launcher",
    "update",
    "updater",
    "setup",
    "main",
    "client",
    "start",
    "uninstall",
    "installer",
    "desktop",
    "application",
    "electron",
];

/// Names its data folders may have, below AppData.
fn data_names(app: &WinApp) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let ok = |n: &str| {
        n.chars().count() >= 3
            && !COMMON.contains(&n.to_lowercase().as_str())
            && !n.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            && !n.starts_with('.')
    };
    let mut add = |parts: Vec<&str>| {
        if parts.iter().all(|p| ok(p)) && !crate::orphans::is_protected_name(parts[parts.len() - 1])
        {
            let parts: Vec<String> = parts.into_iter().map(str::to_string).collect();
            if !out.contains(&parts) {
                out.push(parts);
            }
        }
    };
    add(vec![&app.name]);
    let stem = app.exe.as_deref().map(|e| {
        let l = leaf(e);
        l.get(..l.len().saturating_sub(4)).unwrap_or(l)
    });
    if let Some(stem) = stem {
        add(vec![stem]);
    }
    if let Some(dir) = app.dir.as_deref() {
        add(vec![leaf(dir)]);
    }
    // "Mozilla Firefox" by "Mozilla" keeps its data in `Mozilla\Firefox`.
    let maker = app
        .publisher
        .split([',', '.'])
        .next()
        .unwrap_or_default()
        .trim();
    let first = maker.split(' ').next().unwrap_or_default();
    for by in [maker, first] {
        add(vec![by, &app.name]);
        if let Some(rest) = app.name.strip_prefix(by).map(str::trim) {
            add(vec![by, rest]);
        }
    }
    out
}

/// Folders inside a data folder that are only caches and logs.
const ONLY_CACHE: [&str; 11] = [
    "cache",
    "caches",
    "cacheddata",
    "code cache",
    "gpucache",
    "dawncache",
    "shadercache",
    "crashpad",
    "logs",
    "log",
    "temp",
];

fn holds_only_cache(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut any = false;
    for e in rd {
        let Ok(e) = e else { return false };
        any = true;
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !ONLY_CACHE.contains(&name.as_str()) || !e.file_type().is_ok_and(|t| t.is_dir()) {
            return false;
        }
    }
    any
}

/// The app itself first, then the folders it keeps in the user's AppData.
/// Like on a Mac, settings are listed but left for the user to choose.
pub fn related(env: &RuleEnv, app: &WinApp) -> Vec<Related> {
    let dir = app.dir.clone().map(PathBuf::from).unwrap_or_default();
    let mut out = vec![Related {
        kind: "Application",
        root: dir.parent().map(Path::to_path_buf).unwrap_or_default(),
        path: dir,
        ready: true,
    }];
    // Windows removes the data of a Store app together with the app.
    if store_family(&app.id).is_some() {
        return out;
    }
    let low = env
        .local_appdata
        .as_ref()
        .and_then(|l| Some(l.parent()?.join("LocalLow")));
    let names = data_names(app);
    for base in [env.local_appdata.clone(), env.appdata.clone(), low]
        .into_iter()
        .flatten()
    {
        let mut add = |path: PathBuf, kind: &'static str, ready: bool| {
            let text = path.to_string_lossy();
            // Per-user programs live in AppData themselves: that part is the app.
            let is_app = app
                .dir
                .as_deref()
                .is_some_and(|d| under(&text, d) || under(d, &text));
            let real = std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
            let known = out.iter().any(|r| {
                under(&r.path.to_string_lossy(), &text) || under(&text, &r.path.to_string_lossy())
            });
            if real && !is_app && !known {
                out.push(Related {
                    kind,
                    root: path.parent().map(Path::to_path_buf).unwrap_or_default(),
                    path,
                    ready,
                });
            }
        };
        for parts in &names {
            let path = parts.iter().fold(base.clone(), |p, n| p.join(n));
            if holds_only_cache(&path) {
                add(path, "Temporary cache", true);
            } else {
                add(path, "Settings and local data", false);
            }
            if let [one] = parts.as_slice() {
                add(base.join(format!("{one}-updater")), "Temporary cache", true);
            }
        }
    }
    out
}

// ---------------- last used ----------------

/// Explorer notes which programs were started, with their names in ROT13.
pub fn rot13(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' => char::from((c as u8 - b'a' + 13) % 26 + b'a'),
            'A'..='Z' => char::from((c as u8 - b'A' + 13) % 26 + b'A'),
            _ => c,
        })
        .collect()
}

/// When a noted program last ran.
pub fn last_run(data: &[u8]) -> Option<SystemTime> {
    let ft = u64::from_le_bytes(data.get(60..68)?.try_into().ok()?);
    (ft != 0)
        .then(|| crate::recycle::from_filetime(ft))
        .flatten()
}

/// Does a note (a path, a shortcut, or the name of a Store app) mean `app`?
pub fn note_is_about(note: &str, app: &WinApp) -> bool {
    if let Some(family) = store_family(&app.id) {
        return note
            .split_once('!')
            .is_some_and(|(f, _)| f.eq_ignore_ascii_case(family));
    }
    if let Some(shortcut) = note.to_lowercase().strip_suffix(".lnk") {
        return win_normalize(leaf(shortcut)) == win_normalize(&app.name);
    }
    if note.contains('\\') {
        return app.dir.as_deref().is_some_and(|d| {
            // The start of the path may be a code for a folder like Program Files.
            under(note, d)
                || (note.starts_with('{')
                    && note
                        .split_once('\\')
                        .is_some_and(|(_, rest)| under(rest, leaf(d))))
        });
    }
    win_normalize(note) == win_normalize(&app.name)
}

#[cfg(windows)]
pub mod sys;

#[cfg(test)]
mod tests;
