//! Runs the few external cleanup tools (`brew cleanup`, `npm cache clean`,
//! ...) that know best how to prune their own caches.
//!
//! Safety: tools are looked up by id in a fixed table, resolved only to
//! absolute paths from a fixed list (never `PATH`), run with a minimal
//! environment and a timeout, and every run returns a record the caller
//! journals. Rules never carry a command line.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub id: &'static str,
    /// First existing absolute path wins.
    pub candidates: &'static [&'static str],
    pub args: &'static [&'static str],
}

#[cfg(target_os = "windows")]
pub const TOOLS: &[ToolSpec] = &[ToolSpec {
    id: "docker-builder-prune",
    candidates: &[r"C:\Program Files\Docker\Docker\resources\bin\docker.exe"],
    args: &["builder", "prune", "-f"],
}];

#[cfg(not(target_os = "windows"))]
pub const TOOLS: &[ToolSpec] = &[
    ToolSpec {
        id: "brew-cleanup",
        candidates: &["/opt/homebrew/bin/brew", "/usr/local/bin/brew"],
        args: &["cleanup", "--prune=all"],
    },
    ToolSpec {
        id: "npm-cache-clean",
        candidates: &["/opt/homebrew/bin/npm", "/usr/local/bin/npm"],
        args: &["cache", "clean", "--force"],
    },
    ToolSpec {
        id: "simctl-delete-unavailable",
        candidates: &["/usr/bin/xcrun"],
        args: &["simctl", "delete", "unavailable"],
    },
    ToolSpec {
        id: "docker-builder-prune",
        candidates: &[
            "/usr/local/bin/docker",
            "/opt/homebrew/bin/docker",
            "/Applications/Docker.app/Contents/Resources/bin/docker",
        ],
        args: &["builder", "prune", "-f"],
    },
];

/// Every tool id any platform's rules may use (validated at load time).
pub const KNOWN_TOOL_IDS: &[&str] = &[
    "brew-cleanup",
    "npm-cache-clean",
    "simctl-delete-unavailable",
    "docker-builder-prune",
];

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("unknown tool: {0}")]
    Unknown(String),
    #[error("tool is not installed")]
    NotInstalled,
    #[error("could not start the tool: {0}")]
    Spawn(String),
}

/// What happened. Journal this.
#[derive(Debug, Clone)]
pub struct ToolRun {
    pub tool: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub secs: f32,
    pub output_tail: String,
}

impl ToolRun {
    pub fn ok(&self) -> bool {
        self.exit_code == Some(0) && !self.timed_out
    }
}

/// Resolve a tool id to its absolute program path, if installed.
pub fn resolve(
    table: &[ToolSpec],
    id: &str,
) -> Result<(PathBuf, &'static [&'static str]), ToolError> {
    let spec = table
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| ToolError::Unknown(id.into()))?;
    spec.candidates
        .iter()
        .map(Path::new)
        .find(|p| p.is_absolute() && p.is_file())
        .map(|p| (p.to_path_buf(), spec.args))
        .ok_or(ToolError::NotInstalled)
}

pub fn run(id: &str, timeout: Duration) -> Result<ToolRun, ToolError> {
    run_in(TOOLS, id, timeout)
}

pub fn run_in(table: &[ToolSpec], id: &str, timeout: Duration) -> Result<ToolRun, ToolError> {
    run_in_env(table, id, timeout, &[])
}

/// [`run_in`] with extra environment variables. The app never passes any;
/// the sandbox harness uses this to point a tool at throwaway folders.
pub fn run_in_env(
    table: &[ToolSpec],
    id: &str,
    timeout: Duration,
    extra_env: &[(&str, &str)],
) -> Result<ToolRun, ToolError> {
    let (program, args) = resolve(table, id)?;
    let start = Instant::now();
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .env_clear()
        .env("PATH", minimal_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        cmd.env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, home);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // Its own process group, so a timeout can stop the tool and everything it
    // started (a shell script's children would otherwise keep running).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = crate::win::no_console(&mut cmd)
        .spawn()
        .map_err(|e| ToolError::Spawn(e.to_string()))?;
    // Read both pipes while waiting: a tool that prints a lot would otherwise
    // block on a full pipe and be mistaken for a hung one.
    let out_rx = child.stdout.take().map(read_tail_in_thread);
    let err_rx = child.stderr.take().map(read_tail_in_thread);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() >= timeout => {
                timed_out = true;
                kill_group(&mut child);
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break None,
        }
    };
    // After a timeout the pipes should close at once; never wait long for them.
    let grace = if timed_out {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(10)
    };
    let mut text = String::new();
    for rx in [out_rx, err_rx].into_iter().flatten() {
        if let Ok(bytes) = rx.recv_timeout(grace) {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    let tail: Vec<&str> = text.lines().rev().take(10).collect();
    Ok(ToolRun {
        tool: id.to_string(),
        program,
        args: args.iter().map(|a| a.to_string()).collect(),
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        secs: start.elapsed().as_secs_f32(),
        output_tail: tail.into_iter().rev().collect::<Vec<_>>().join("\n"),
    })
}

/// Keep the last 64 KiB of a pipe, reading until it closes.
fn read_tail_in_thread<R: std::io::Read + Send + 'static>(
    mut pipe: R,
) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        const KEEP: usize = 64 * 1024;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.len() > 2 * KEEP {
                buf.drain(..buf.len() - KEEP);
            }
        }
        let _ = tx.send(buf);
    });
    rx
}

/// Stop the tool and, on Unix, every process it started.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain kill(2) on the process group this run created
            // with `process_group(0)`; a negative pid addresses that group.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

fn minimal_path() -> &'static str {
    if cfg!(windows) {
        r"C:\Windows\System32;C:\Windows"
    } else {
        "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_stops_the_tool_and_what_it_started_without_waiting_for_them() {
        const SLOW: &[ToolSpec] = &[ToolSpec {
            id: "slow-child",
            candidates: &["/bin/sh"],
            args: &["-c", "sleep 5; echo done"],
        }];
        let t = Instant::now();
        let run = run_in(SLOW, "slow-child", Duration::from_millis(300)).unwrap();
        assert!(run.timed_out && !run.ok());
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    }

    #[test]
    fn a_tool_with_a_lot_of_output_is_not_mistaken_for_a_hung_one() {
        const LOUD: &[ToolSpec] = &[ToolSpec {
            id: "loud",
            candidates: &["/bin/sh"],
            args: &["-c", "yes line | head -c 600000; echo last-line"],
        }];
        let run = run_in(LOUD, "loud", Duration::from_secs(20)).unwrap();
        assert!(run.ok() && !run.timed_out);
        assert!(run.output_tail.contains("last-line"));
    }

    const T: &[ToolSpec] = &[
        ToolSpec {
            id: "echo",
            candidates: &["relative/echo", "/bin/echo"],
            args: &["hello"],
        },
        ToolSpec {
            id: "sleep",
            candidates: &["/bin/sleep"],
            args: &["5"],
        },
        ToolSpec {
            id: "missing",
            candidates: &["/nonexistent/tool"],
            args: &[],
        },
        ToolSpec {
            id: "fail",
            candidates: &["/usr/bin/false"],
            args: &[],
        },
    ];

    #[test]
    fn runs_allowlisted_tool_and_records_output() {
        let r = run_in(T, "echo", Duration::from_secs(5)).unwrap();
        assert!(r.ok());
        assert_eq!(r.output_tail.trim(), "hello");
        assert_eq!(r.program, Path::new("/bin/echo"));
    }

    #[test]
    fn relative_candidates_are_never_used_and_unknown_ids_fail() {
        assert!(matches!(
            run_in(T, "nope", Duration::from_secs(1)),
            Err(ToolError::Unknown(_))
        ));
        assert!(matches!(
            run_in(T, "missing", Duration::from_secs(1)),
            Err(ToolError::NotInstalled)
        ));
        let (p, _) = resolve(T, "echo").unwrap();
        assert!(p.is_absolute());
    }

    #[test]
    fn timeout_kills_the_tool() {
        let r = run_in(T, "sleep", Duration::from_millis(200)).unwrap();
        assert!(r.timed_out);
        assert!(!r.ok());
        assert!(r.secs < 3.0);
    }

    #[test]
    fn nonzero_exit_is_reported_not_ok() {
        let r = run_in(T, "fail", Duration::from_secs(5)).unwrap();
        assert!(!r.ok());
        assert_eq!(r.exit_code, Some(1));
    }

    #[test]
    fn every_shipped_tool_has_absolute_candidates() {
        for t in TOOLS {
            assert!(
                t.candidates.iter().all(|c| Path::new(c).is_absolute()),
                "{}",
                t.id
            );
            assert!(KNOWN_TOOL_IDS.contains(&t.id));
        }
    }
}
