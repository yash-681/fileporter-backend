//! Running the privileged helper without a paid signing identity.
//!
//! There is no installed daemon. For each system cleanup the app starts a
//! copy of *itself* with [`HELPER_FLAG`] as administrator, hands it a batch of
//! requests, reads the answers and lets it exit. The operating system's own
//! prompt (macOS password dialog, Windows UAC) is the consent step.
//!
//! macOS: `osascript ... with administrator privileges` runs a small script
//! as root. The script copies the app binary into a fresh root-owned folder,
//! checks the copy against the SHA-256 the app computed a moment earlier, and
//! only then runs it, so swapping the app binary after the check cannot run
//! attacker code as root. Requests come in on stdin, answers go out on stdout:
//! no output path an attacker could point somewhere else.
//! Windows: `ShellExecuteEx` with the `runas` verb. Answers are written to a
//! file that must not already exist, in a folder the app just created.
//!
//! Limits, stated plainly: without a signature the prompt names an unknown
//! publisher, and on Windows a per-user install lives in a folder the user
//! can write to, so malware already running as that user could swap the
//! program before the user approves the prompt.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::privileged::{HelperCtx, Os, Request, Response, SysEnv, Trust};

/// Passed to the app binary to run as the helper instead of opening a window.
pub const HELPER_FLAG: &str = "--fp-privileged-helper";

#[derive(Debug, thiserror::Error)]
pub enum ElevError {
    #[error("the administrator prompt was cancelled")]
    Cancelled,
    #[error("administrator access is not available on this computer")]
    Unsupported,
    #[error("the helper failed: {0}")]
    Failed(String),
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Single-quote `s` for `/bin/sh`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Escape `s` for an AppleScript string literal.
pub fn applescript_escape(s: &str) -> String {
    s.replace('\\', r"\\").replace('"', "\\\"")
}

/// The one-line root script (macOS). `exe` is copied, verified, then run.
pub fn mac_script(exe: &Path, sha256: &str, request_file: &Path) -> String {
    let exe = shell_quote(&exe.to_string_lossy());
    let req = shell_quote(&request_file.to_string_lossy());
    let hash = shell_quote(sha256);
    format!(
        "set -e; D=$(/usr/bin/mktemp -d /private/tmp/fp-helper.XXXXXX); \
         trap '/bin/rm -rf \"$D\"' EXIT; \
         /bin/cp -- {exe} \"$D/h\"; /bin/chmod 0500 \"$D/h\"; \
         if [ \"$(/usr/bin/shasum -a 256 \"$D/h\" | /usr/bin/cut -d' ' -f1)\" != {hash} ]; then \
           echo '[{{\"result\":\"refused\",\"reason\":\"the program changed\"}}]'; exit 0; fi; \
         \"$D/h\" {HELPER_FLAG} < {req}"
    )
}

/// Wrap `script` for `osascript -e`.
pub fn applescript(script: &str, prompt: &str) -> String {
    format!(
        "do shell script \"{}\" with administrator privileges with prompt \"{}\"",
        applescript_escape(script),
        applescript_escape(prompt)
    )
}

/// Did `osascript` fail because the person pressed Cancel (error -128)?
pub fn osascript_cancelled(stderr: &str) -> bool {
    stderr.contains("-128") || stderr.to_ascii_lowercase().contains("user canceled")
}

fn private_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(fp_core::ids::new_id("fphelper"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    #[cfg(not(unix))]
    std::fs::DirBuilder::new().create(&dir)?;
    Ok(dir)
}

/// Run `requests` as administrator and return one response per request
/// (or a single `Refused`).
pub fn run_elevated(requests: &[Request], prompt: &str) -> Result<Vec<Response>, ElevError> {
    if !crate::privileged::HELPER_ENABLED {
        return Err(ElevError::Unsupported);
    }
    let body = serde_json::to_string(requests).map_err(|e| ElevError::Failed(e.to_string()))?;
    let dir = private_dir().map_err(|e| ElevError::Failed(e.to_string()))?;
    let result = run_in_dir(&dir, &body, prompt);
    // SAFE: `dir` is the private folder this function just created for its own request files.
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(target_os = "macos")]
fn run_in_dir(dir: &Path, body: &str, prompt: &str) -> Result<Vec<Response>, ElevError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let exe = std::env::current_exe()
        .and_then(|p| crate::paths::canonicalize(&p))
        .map_err(|e| ElevError::Failed(e.to_string()))?;
    let hash = sha256_file(&exe).map_err(|e| ElevError::Failed(e.to_string()))?;
    let req = dir.join("req.json");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&req)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .map_err(|e| ElevError::Failed(e.to_string()))?;
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(applescript(&mac_script(&exe, &hash, &req), prompt))
        .output()
        .map_err(|e| ElevError::Failed(e.to_string()))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if osascript_cancelled(&err) {
            ElevError::Cancelled
        } else {
            ElevError::Failed("the administrator request was not completed".into())
        });
    }
    parse_responses(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(windows)]
fn run_in_dir(dir: &Path, body: &str, _prompt: &str) -> Result<Vec<Response>, ElevError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    const ERROR_CANCELLED: u32 = 1223;
    const SW_HIDE: i32 = 0;
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain(Some(0)).collect() };

    let exe = std::env::current_exe().map_err(|e| ElevError::Failed(e.to_string()))?;
    let req = dir.join("req.json");
    let resp = dir.join("resp.json");
    std::fs::write(&req, body).map_err(|e| ElevError::Failed(e.to_string()))?;
    let params = format!("{HELPER_FLAG} \"{}\" \"{}\"", req.display(), resp.display());
    let verb = wide(std::ffi::OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let params_w = wide(std::ffi::OsStr::new(&params));
    // SAFETY: all pointers are NUL-terminated buffers that outlive the call;
    // the process handle is closed below.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params_w.as_ptr();
        info.nShow = SW_HIDE;
        if ShellExecuteExW(&mut info) == 0 {
            return Err(if GetLastError() == ERROR_CANCELLED {
                ElevError::Cancelled
            } else {
                ElevError::Failed("the administrator request could not start".into())
            });
        }
        let waited = WaitForSingleObject(info.hProcess, 10 * 60 * 1000);
        CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 {
            return Err(ElevError::Failed(
                "the helper did not finish in time".into(),
            ));
        }
    }
    let text = std::fs::read_to_string(&resp)
        .map_err(|_| ElevError::Failed("the helper gave no answer".into()))?;
    parse_responses(&text)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn run_in_dir(_: &Path, _: &str, _: &str) -> Result<Vec<Response>, ElevError> {
    Err(ElevError::Unsupported)
}

pub fn parse_responses(text: &str) -> Result<Vec<Response>, ElevError> {
    serde_json::from_str::<Vec<Response>>(text.trim())
        .map_err(|_| ElevError::Failed("the helper's answer could not be read".into()))
}

// ---------------- the helper side ----------------

#[cfg(unix)]
fn is_elevated() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn is_elevated() -> bool {
    true // Windows: the runas prompt elevated us; the helper checks reparse points, not owners.
}

fn refused_json(why: &str) -> String {
    serde_json::to_string(&vec![Response::Refused {
        reason: why.to_string(),
    }])
    .unwrap_or_default()
}

/// Run the helper: read requests, answer, and return the process exit code.
/// `args` are the arguments after [`HELPER_FLAG`]. Call before any window or
/// database is created.
pub fn helper_main(args: &[String]) -> i32 {
    use std::io::{Read, Write};
    let (input, out_path): (String, Option<PathBuf>) = if cfg!(windows) {
        let (Some(req), Some(resp)) = (args.first(), args.get(1)) else {
            return 2;
        };
        (
            std::fs::read_to_string(req).unwrap_or_default(),
            Some(PathBuf::from(resp)),
        )
    } else {
        let mut s = String::new();
        let _ = std::io::stdin().take(4 << 20).read_to_string(&mut s);
        (s, None)
    };
    let output = if !is_elevated() {
        refused_json("not running with administrator rights")
    } else {
        let os = if cfg!(windows) {
            Os::Windows
        } else {
            Os::Macos
        };
        match crate::privileged::rules_for(os) {
            Ok(rules) => {
                let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        PathBuf::from(if cfg!(windows) {
                            r"C:\Windows\System32\config\systemprofile"
                        } else {
                            "/var/root"
                        })
                    });
                let policy = crate::policy::Policy::with_home(&home);
                let env = SysEnv {
                    system_root: std::env::var_os("SystemRoot").map(PathBuf::from),
                    program_data: std::env::var_os("ProgramData").map(PathBuf::from),
                };
                let ctx = HelperCtx {
                    rules: &rules,
                    env: &env,
                    policy: &policy,
                    trust: Trust::PRODUCTION,
                    now: std::time::SystemTime::now(),
                };
                crate::privileged::run_batch(&input, &ctx)
            }
            Err(_) => refused_json("the helper's rules are unreadable"),
        }
    };
    match out_path {
        // The answer file must not exist yet: never overwrite anything.
        Some(p) => {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
            {
                Ok(mut f) => i32::from(f.write_all(output.as_bytes()).is_err()) * 3,
                Err(_) => 3,
            }
        }
        None => {
            let _ = std::io::stdout().write_all(output.as_bytes());
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting_survives_hostile_paths() {
        assert_eq!(
            shell_quote("/Applications/File Porter.app/x"),
            "'/Applications/File Porter.app/x'"
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote("$(id); `x` \"y\""), "'$(id); `x` \"y\"'");
    }

    #[test]
    fn applescript_escaping_and_wrapping() {
        assert_eq!(applescript_escape(r#"a"b\c"#), r#"a\"b\\c"#);
        let w = applescript("echo \"hi\"", "Clean \"junk\"");
        assert!(w.starts_with("do shell script \"echo \\\"hi\\\"\" with administrator privileges with prompt \"Clean \\\"junk\\\"\""));
    }

    #[test]
    fn mac_script_verifies_the_copy_before_running_it() {
        let s = mac_script(
            Path::new("/Applications/Weird 'App'.app/Contents/MacOS/x"),
            "abc123",
            Path::new("/tmp/req 1.json"),
        );
        let copy = s.find("/bin/cp").unwrap();
        let verify = s.find("shasum").unwrap();
        let run = s.find(HELPER_FLAG).unwrap();
        assert!(copy < verify && verify < run, "copy, then verify, then run");
        assert!(s.contains("'abc123'"));
        assert!(s.contains(r"'/Applications/Weird '\''App'\''.app/Contents/MacOS/x'"));
        assert!(s.contains("< '/tmp/req 1.json'"));
        assert!(s.starts_with("set -e;"));
        assert!(!s.contains('\n'), "must be one line");
        assert!(
            s.contains("/bin/rm -rf"),
            "the root copy is always cleaned up"
        );
    }

    #[test]
    fn cancel_detection() {
        assert!(osascript_cancelled(
            "execution error: User canceled. (-128)"
        ));
        assert!(!osascript_cancelled("execution error: nope (1)"));
    }

    #[test]
    fn sha256_matches_the_known_value() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn responses_parse_and_garbage_fails() {
        let ok = parse_responses(r#"[{"result":"refused","reason":"x"}]"#).unwrap();
        assert!(matches!(ok.as_slice(), [Response::Refused { .. }]));
        assert!(parse_responses("<html>").is_err());
        assert!(parse_responses("").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn without_administrator_rights_the_helper_refuses() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert!(!is_elevated());
        assert!(refused_json("x").contains("refused"));
    }

    #[test]
    fn elevation_request_is_a_batch_of_known_operations_only() {
        let body = serde_json::to_string(&[Request::Measure {
            rule_id: "sys-library-caches".into(),
        }])
        .unwrap();
        assert!(body.contains("\"op\":\"measure\""));
        assert!(body.contains("sys-library-caches"));
        assert!(!body.contains("path"));
    }

    /// Runs the real root script as the current user (no prompt): a fake
    /// "app" must be copied, hash-checked and run; a changed binary must not.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_script_runs_a_verified_copy_and_refuses_a_changed_one() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let exe = t.path().join("App With Space");
        std::fs::write(&exe, "#!/bin/sh\ncat >/dev/null\necho '[{\"result\":\"refused\",\"reason\":\"fake ran\"}]'\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let req = t.path().join("req.json");
        std::fs::write(&req, "[]").unwrap();
        let hash = sha256_file(&exe).unwrap();
        let run = |h: &str| {
            let o = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(mac_script(&exe, h, &req))
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).into_owned()
        };
        let before: Vec<_> = std::fs::read_dir("/private/tmp")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("fp-helper."))
            .collect();
        let ok = parse_responses(&run(&hash)).unwrap();
        assert!(matches!(&ok[..], [Response::Refused { reason }] if reason == "fake ran"));
        let bad = parse_responses(&run("0000")).unwrap();
        assert!(
            matches!(&bad[..], [Response::Refused { reason }] if reason == "the program changed")
        );
        let after: Vec<_> = std::fs::read_dir("/private/tmp")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("fp-helper."))
            .collect();
        assert_eq!(
            before.len(),
            after.len(),
            "the temporary copy is always removed"
        );
    }
}
