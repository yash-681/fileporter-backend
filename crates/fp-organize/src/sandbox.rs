//! Sandbox harness (development only; compiled with the `sandbox` feature,
//! which the app never enables).
//!
//! It runs the junk pipeline against a throwaway home folder full of fake
//! caches, logs, leftovers and "precious" files, with stub tools that only
//! record how they were called, so cleanup logic can be exercised without
//! touching a real file. Each flow returns a [`Report`] of plain checks.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use fp_core::dto::JunkPreviewRequest;
use fp_fs::junk_rules::{self, Platform, RuleEnv};
use fp_fs::policy::{Policy, Tri};
use fp_fs::sink::Sink;
#[cfg(unix)]
use fp_fs::tool_runner::{self, ToolSpec};
use fp_store::Store;

use crate::junk::{self, Ctx};

#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn push(&mut self, name: &str, ok: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name: name.into(),
            ok,
            detail: detail.into(),
        });
    }

    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.ok)
    }

    pub fn print(&self) {
        for c in &self.checks {
            println!(
                "{} {}{}",
                if c.ok { "PASS" } else { "FAIL" },
                c.name,
                if c.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", c.detail)
                }
            );
        }
    }
}

/// A throwaway home folder.
pub struct Fixture {
    pub base: PathBuf,
    pub home: PathBuf,
}

fn write(path: &Path, bytes: usize) -> io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(path, vec![7u8; bytes])
}

/// Make `path` and everything under it look `days` old.
fn age(path: &Path, days: u64) -> io::Result<()> {
    let t = SystemTime::now() - Duration::from_secs(days * 86_400);
    let md = fs::symlink_metadata(path)?;
    if md.is_dir() {
        for e in fs::read_dir(path)? {
            age(&e?.path(), days)?;
        }
    }
    fs::File::open(path)?.set_modified(t)
}

impl Fixture {
    /// Build the fake home under `base` (macOS layout).
    pub fn build(base: &Path) -> io::Result<Fixture> {
        let base = fp_fs::paths::canonicalize(base)?;
        let home = base.join("home");
        let lib = home.join("Library");
        write(&lib.join("Caches/com.fake.alpha/data.bin"), 20_000)?;
        write(&lib.join("Caches/com.fake.beta/data.bin"), 12_000)?;
        write(&lib.join("Caches/plainfolder/x.bin"), 4_000)?;
        write(&lib.join("Caches/com.gone.app/c.bin"), 9_000)?;
        write(&lib.join("Logs/com.gone.app/l.log"), 3_000)?;
        write(&lib.join("Logs/fake-app/fake.log"), 8_000)?;
        write(&home.join("Documents/keep.txt"), 100)?;
        write(&home.join("Projects/thesis/important.txt"), 100)?;
        write(&lib.join("Messages/Attachments/aa/bb/photo.jpg"), 5_000)?;
        write(&lib.join("Mail/V10/msg.emlx"), 5_000)?;
        write(
            &lib.join("Containers/com.apple.mail/Data/Library/Mail Downloads/doc.pdf"),
            5_000,
        )?;
        write(
            &home.join(".npm/_cacache/content-v2/sha512/ab/cd/blob"),
            6_000,
        )?;
        fs::create_dir_all(home.join("Applications"))?;
        fs::create_dir_all(base.join("trash"))?;
        // Old enough for every rule and for leftover detection.
        for d in [lib.join("Caches"), lib.join("Logs"), home.join(".npm")] {
            age(&d, 60)?;
        }
        Ok(Fixture { base, home })
    }

    pub fn env(&self) -> RuleEnv {
        RuleEnv {
            home: self.home.clone(),
            local_appdata: None,
            appdata: None,
            temp: None,
        }
    }

    pub fn quarantine(&self) -> PathBuf {
        self.base.join("quarantine")
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.home.join(rel).exists()
    }
}

fn trash_into(dir: PathBuf) -> impl Fn(&Path) -> Result<Option<PathBuf>, String> {
    let n = std::sync::atomic::AtomicU32::new(0);
    move |p: &Path| {
        let i = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dest = dir.join(format!("{i}-{}", p.file_name().unwrap().to_string_lossy()));
        // SAFE: dev-only harness (feature 'sandbox') working inside a throwaway folder
        fs::rename(p, &dest).map_err(|e| e.to_string())?;
        Ok(Some(dest))
    }
}

/// D1/D7: the real cleanup pipeline, with the shipped macOS rules, user
/// protection, leftovers and undo, in a throwaway home.
pub fn user_flow(fx: &Fixture) -> Report {
    let mut r = Report::default();
    let rules = match junk_rules::for_platform(Platform::Macos) {
        Ok(v) => v,
        Err(e) => {
            r.push("load the shipped rules", false, e.to_string());
            return r;
        }
    };
    let env = fx.env();
    let store = Store::open_in_memory().expect("in-memory store");
    let cancel = AtomicBool::new(false);
    let now = SystemTime::now();
    let probe = |_: &str| Tri::No;

    // D7: no rule can reach the Messages or Mail stores, and leftover
    // detection never offers them.
    let lib = fx.home.join("Library");
    let guarded = [lib.join("Messages"), lib.join("Mail")];
    let mut reach = Vec::new();
    for rule in &rules {
        if let Some(root) = junk_rules::expand_root(rule, &env) {
            for g in &guarded {
                if root.starts_with(g) || g.starts_with(&root) {
                    reach.push(rule.id.clone());
                }
            }
        }
    }
    r.push(
        "D7 no shipped rule reaches Messages or Mail stores",
        reach.is_empty(),
        reach.join(", "),
    );

    // Measure.
    let sums = crate::junk_index::summaries(&store, &rules, &env, now, true, &cancel);
    let caches = sums
        .as_ref()
        .ok()
        .and_then(|s| s.iter().find(|x| x.rule_id == "user-caches"));
    r.push(
        "measure the fake caches",
        caches.is_some_and(|c| c.total_bytes > 0),
        caches
            .map(|c| format!("{} bytes", c.total_bytes))
            .unwrap_or_default(),
    );

    // D1: protect a project folder and one cache folder.
    let protect = [
        fx.home.join("Projects/thesis"),
        fx.home.join("Library/Caches/com.fake.beta"),
    ];
    let policy = Policy::with_home(&fx.home).with_user_protected(&protect);
    let ctx = Ctx {
        rules: &rules,
        env: &env,
        policy: &policy,
        platform: Platform::Macos,
        now,
        owner_probe: &probe,
    };
    let q = fx.quarantine();
    let trash = trash_into(fx.base.join("trash"));
    let sink = match Sink::new(&policy, &q, "sbx1", &trash) {
        Ok(s) => s,
        Err(e) => {
            r.push("open the sink", false, e.to_string());
            return r;
        }
    };

    let req = JunkPreviewRequest {
        handling: None,
        ids: vec!["user-caches".into()],
        orphan_apps: None,
    };
    match junk::preview(&store, &ctx, &req) {
        Ok(plan) => {
            r.push(
                "preview leaves the protected cache out",
                plan.item_count == 3 && plan.groups[0].skipped_count >= 1,
                format!(
                    "{} items, {} skipped",
                    plan.item_count, plan.groups[0].skipped_count
                ),
            );
            match junk::apply(&store, &sink, &q, &ctx, &plan.plan_id, "sbx1", &cancel) {
                Ok(done) => {
                    r.push(
                        "apply moves the unprotected caches",
                        done.moved == 3 && done.failed == 0,
                        format!("moved {}", done.moved),
                    );
                }
                Err(e) => r.push("apply", false, e.message),
            }
        }
        Err(e) => r.push("preview", false, e.message),
    }
    r.push(
        "protected cache and project folder are untouched",
        fx.exists("Library/Caches/com.fake.beta/data.bin")
            && fx.exists("Projects/thesis/important.txt"),
        "",
    );
    r.push(
        "documents, Messages and Mail are untouched",
        fx.exists("Documents/keep.txt")
            && fx.exists("Library/Messages/Attachments/aa/bb/photo.jpg")
            && fx.exists("Library/Mail/V10/msg.emlx"),
        "",
    );
    r.push(
        "the other caches are gone from their place",
        !fx.exists("Library/Caches/com.fake.alpha") && !fx.exists("Library/Caches/plainfolder"),
        "",
    );
    match junk::undo(&store, &sink, "sbx1") {
        Ok(u) => r.push(
            "undo puts them back",
            u.restored == 3 && u.failed == 0 && fx.exists("Library/Caches/com.fake.alpha/data.bin"),
            format!("restored {}", u.restored),
        ),
        Err(e) => r.push("undo", false, e.message),
    }

    // Leftovers of an app that is not installed.
    match junk::detect_orphans(&env, now, &cancel) {
        Ok((apps, _)) => {
            let gone = apps.iter().find(|a| a.id == "com.gone.app");
            r.push(
                "leftover detection finds the removed app",
                gone.is_some(),
                format!("{} leftovers", apps.len()),
            );
            let touches_guarded = apps.iter().any(|a| {
                a.locations
                    .iter()
                    .any(|l| guarded.iter().any(|g| l.path.starts_with(g)))
            });
            r.push(
                "leftover detection never offers Messages or Mail",
                !touches_guarded,
                "",
            );
            if gone.is_some() {
                match junk::preview_orphans(&store, &ctx, &apps, &["com.gone.app".into()]) {
                    Ok(plan) => {
                        let sink2 = Sink::new(&policy, &q, "sbx2", &trash).expect("sink");
                        match junk::apply(&store, &sink2, &q, &ctx, &plan.plan_id, "sbx2", &cancel)
                        {
                            Ok(done) => r.push(
                                "leftovers go to the (fake) Trash",
                                done.moved >= 1 && !fx.exists("Library/Caches/com.gone.app"),
                                format!("moved {}", done.moved),
                            ),
                            Err(e) => r.push("apply leftovers", false, e.message),
                        }
                    }
                    Err(e) => r.push("preview leftovers", false, e.message),
                }
            }
        }
        Err(e) => r.push("detect leftovers", false, e.message),
    }
    r.push(
        "documents still untouched at the end",
        fx.exists("Documents/keep.txt"),
        "",
    );
    r
}

#[cfg(unix)]
fn stub(path: &Path, body: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

/// D10: every tool rule against stub programs that only record their call:
/// fixed arguments, a cleared environment, a timeout, and not-installed.
#[cfg(unix)]
pub fn tools_stub_flow(base: &Path) -> Report {
    let mut r = Report::default();
    let bin = base.join("bin");
    let log = base.join("tool.log");
    if let Err(e) = fs::create_dir_all(&bin) {
        r.push("make the stub folder", false, e.to_string());
        return r;
    }
    let record = r#"{ echo "ARGS: $*"; echo "PATH: $PATH"; env | sed 's/=.*//' | sed 's/^/ENV: /'; } >> "$FP_STUB_LOG""#;
    let mut table: Vec<ToolSpec> = Vec::new();
    for spec in tool_runner::TOOLS {
        let path = bin.join(spec.id);
        if let Err(e) = stub(&path, record) {
            r.push("write a stub", false, e.to_string());
            return r;
        }
        let leaked: &'static str = Box::leak(path.to_string_lossy().into_owned().into_boxed_str());
        table.push(ToolSpec {
            id: spec.id,
            candidates: Box::leak(vec![leaked].into_boxed_slice()),
            args: spec.args,
        });
    }
    let slow = bin.join("slow");
    let _ = stub(&slow, "sleep 5");
    let slow_path: &'static str = Box::leak(slow.to_string_lossy().into_owned().into_boxed_str());
    table.push(ToolSpec {
        id: "slow",
        candidates: Box::leak(vec![slow_path].into_boxed_slice()),
        args: &[],
    });
    table.push(ToolSpec {
        id: "absent",
        candidates: &["/nonexistent/tool"],
        args: &[],
    });

    let log_s = log.to_string_lossy().into_owned();
    let env = [("FP_STUB_LOG", log_s.as_str())];
    for spec in tool_runner::TOOLS {
        // SAFE: dev-only harness (feature 'sandbox') working inside a throwaway folder
        let _ = fs::remove_file(&log);
        match tool_runner::run_in_env(&table, spec.id, Duration::from_secs(10), &env) {
            Ok(run) => {
                let text = fs::read_to_string(&log).unwrap_or_default();
                let want = format!("ARGS: {}", spec.args.join(" "));
                r.push(
                    &format!("{} runs with exactly its fixed arguments", spec.id),
                    run.ok() && text.contains(&want),
                    want,
                );
                let leaked_vars: Vec<&str> = [
                    "USER",
                    "SHELL",
                    "TERM",
                    "SSH_AUTH_SOCK",
                    "TMPDIR",
                    "LOGNAME",
                ]
                .into_iter()
                .filter(|k| std::env::var_os(k).is_some() && text.contains(&format!("ENV: {k}")))
                .collect();
                r.push(
                    &format!("{} sees a cleared environment", spec.id),
                    leaked_vars.is_empty() && text.contains("PATH: /usr/bin:/bin"),
                    leaked_vars.join(", "),
                );
            }
            Err(e) => r.push(spec.id, false, e.to_string()),
        }
    }
    match tool_runner::run_in_env(&table, "slow", Duration::from_millis(300), &env) {
        Ok(run) => r.push(
            "a tool that hangs is stopped",
            run.timed_out && !run.ok(),
            format!("{:.1}s", run.secs),
        ),
        Err(e) => r.push("timeout", false, e.to_string()),
    }
    r.push(
        "a tool that is not installed is reported, not run",
        matches!(
            tool_runner::run_in_env(&table, "absent", Duration::from_secs(1), &env),
            Err(tool_runner::ToolError::NotInstalled)
        ),
        "",
    );
    r.push(
        "an unknown tool id is refused",
        matches!(
            tool_runner::run_in_env(&table, "rm-rf", Duration::from_secs(1), &env),
            Err(tool_runner::ToolError::Unknown(_))
        ),
        "",
    );
    r
}

/// D10: the real `npm cache clean --force`, pointed at a throwaway cache
/// folder. brew, simctl and docker cannot be isolated this way (they act on
/// the real Cellar, simulators and daemon), so they are not run here.
#[cfg(unix)]
pub fn real_npm_flow(base: &Path) -> Report {
    let mut r = Report::default();
    let Ok((program, _)) = tool_runner::resolve(tool_runner::TOOLS, "npm-cache-clean") else {
        r.push(
            "real npm in the sandbox",
            true,
            "npm is not installed here; skipped",
        );
        return r;
    };
    let cache = base.join("npm-cache");
    let blob = cache.join("_cacache/content-v2/sha512/ab/cd/blob");
    if write(&blob, 5_000).is_err() {
        r.push("seed the throwaway npm cache", false, "");
        return r;
    }
    let real = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".npm/_cacache"))
        .filter(|p| p.exists());
    let before = real
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    let cache_s = cache.to_string_lossy().into_owned();
    let out = tool_runner::run_in_env(
        tool_runner::TOOLS,
        "npm-cache-clean",
        Duration::from_secs(60),
        &[("npm_config_cache", cache_s.as_str())],
    );
    match out {
        Ok(run) => {
            r.push(
                "real npm cleaned only the throwaway cache",
                run.ok() && !blob.exists(),
                format!(
                    "{} exit {:?}: {}",
                    program.display(),
                    run.exit_code,
                    run.output_tail.lines().last().unwrap_or("")
                ),
            );
        }
        Err(e) => r.push("real npm", false, e.to_string()),
    }
    let after = real
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .and_then(|m| m.modified().ok());
    r.push("the real ~/.npm cache was not touched", before == after, "");
    r
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_user_flow_holds_in_a_throwaway_home() {
        let t = tempfile::tempdir().unwrap();
        let fx = Fixture::build(t.path()).unwrap();
        let report = user_flow(&fx);
        report.print();
        assert!(
            report.ok(),
            "{:#?}",
            report.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>()
        );
        assert!(report.checks.len() >= 12);
    }

    #[test]
    fn tools_only_ever_run_with_their_fixed_arguments_and_a_clean_environment() {
        let t = tempfile::tempdir().unwrap();
        let report = tools_stub_flow(t.path());
        report.print();
        assert!(
            report.ok(),
            "{:#?}",
            report.checks.iter().filter(|c| !c.ok).collect::<Vec<_>>()
        );
        assert!(report.checks.len() >= 10);
    }

    /// Runs the real npm against a throwaway cache. Not part of the normal run.
    #[test]
    #[ignore]
    fn real_npm_cleans_only_the_sandbox_cache() {
        let t = tempfile::tempdir().unwrap();
        let report = real_npm_flow(t.path());
        report.print();
        assert!(report.ok());
    }
}
