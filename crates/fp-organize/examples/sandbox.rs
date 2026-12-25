//! Sandbox harness runner (development only). See `scripts/sandbox.sh`.
//!
//!   user        run the cleanup pipeline in a throwaway home folder
//!   tools       run every tool rule against stub programs (no real tool runs)
//!   real-npm    run the real `npm cache clean` against a throwaway cache
//!   admin-run   D3: a REAL administrator cleanup of the dedicated sandbox
//!               folder only (shows the password prompt)
//!   admin-status  what the sandbox rule would remove (no rights needed)
//!
//! Needs `--features sandbox`. The app never enables that feature.

use std::process::ExitCode;
use std::time::SystemTime;

use fp_fs::elevate::{self, ElevError};
use fp_fs::policy::Policy;
use fp_fs::privileged::{self, HelperCtx, Os, PurgeEntry, Request, Response, SysEnv, Trust};
use fp_organize::sandbox::{self, Fixture, Report};

const RULE: &str = "sys-sandbox";

fn finish(r: &Report) -> ExitCode {
    r.print();
    if r.ok() {
        println!("\nAll {} checks passed.", r.checks.len());
        ExitCode::SUCCESS
    } else {
        println!("\nSome checks FAILED.");
        ExitCode::FAILURE
    }
}

fn measure() -> Result<Response, String> {
    let os = if cfg!(windows) {
        Os::Windows
    } else {
        Os::Macos
    };
    let rules = privileged::rules_for(os)?;
    let env = SysEnv {
        system_root: std::env::var_os("SystemRoot").map(Into::into),
        program_data: std::env::var_os("ProgramData").map(Into::into),
    };
    let policy = Policy::for_current_user().ok_or("no home folder")?;
    let ctx = HelperCtx {
        rules: &rules,
        env: &env,
        policy: &policy,
        trust: Trust::PRODUCTION,
        now: SystemTime::now(),
    };
    Ok(privileged::handle(
        &ctx,
        &Request::Measure {
            rule_id: RULE.into(),
        },
    ))
}

fn admin_status() -> ExitCode {
    match measure() {
        Ok(Response::Measured {
            total_bytes,
            entries,
        }) => {
            println!("{} eligible entries, {} bytes", entries.len(), total_bytes);
            for e in &entries {
                println!("  {} ({} bytes)", e.name, e.bytes);
            }
            if entries.is_empty() {
                println!("Nothing eligible. Run `scripts/sandbox.sh admin-setup` first.");
            }
            ExitCode::SUCCESS
        }
        Ok(Response::Refused { reason }) => {
            println!("Refused: {reason}");
            println!("(Expected if the folder does not exist yet: run `scripts/sandbox.sh admin-setup`.)");
            ExitCode::FAILURE
        }
        Ok(other) => {
            println!("Unexpected answer: {other:?}");
            ExitCode::FAILURE
        }
        Err(e) => {
            println!("Could not check: {e}");
            ExitCode::FAILURE
        }
    }
}

fn admin_run() -> ExitCode {
    let entries = match measure() {
        Ok(Response::Measured { entries, .. }) if !entries.is_empty() => entries,
        Ok(Response::Measured { .. }) => {
            println!("Nothing eligible in the sandbox folder. Run `scripts/sandbox.sh admin-setup` first.");
            return ExitCode::FAILURE;
        }
        Ok(Response::Refused { reason }) => {
            println!("Refused: {reason}\nRun `scripts/sandbox.sh admin-setup` first.");
            return ExitCode::FAILURE;
        }
        Ok(other) => {
            println!("Unexpected answer: {other:?}");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            println!("Could not check: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "About to remove {} sandbox entries with administrator rights.",
        entries.len()
    );
    let request = Request::Purge {
        rule_id: RULE.into(),
        entries: entries
            .iter()
            .map(|e| PurgeEntry {
                name: e.name.clone(),
                identity: e.identity,
            })
            .collect(),
    };
    match elevate::run_elevated(
        &[request],
        "FilePorter sandbox test: remove the throwaway files in the sandbox folder.",
    ) {
        Ok(responses) => {
            for r in &responses {
                match r {
                    Response::Purged {
                        removed,
                        removed_bytes,
                        skipped,
                    } => {
                        println!("Removed {removed} entries ({removed_bytes} bytes).");
                        for s in skipped {
                            println!("  skipped {}: {}", s.name, s.reason);
                        }
                    }
                    other => println!("Answer: {other:?}"),
                }
            }
            println!("Now run `scripts/sandbox.sh admin-verify`.");
            ExitCode::SUCCESS
        }
        Err(ElevError::Cancelled) => {
            println!("Cancelled at the password prompt. Nothing was removed.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("Failed: {e:?}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    // The administrator run re-launches this program as the helper.
    if let Some(i) = args.iter().position(|a| a == elevate::HELPER_FLAG) {
        std::process::exit(elevate::helper_main(&args[i + 1..]));
    }
    let tmp = std::env::temp_dir().join(format!("fp-sandbox-{}", std::process::id()));
    match args.get(1).map(String::as_str) {
        Some("user") => {
            let _ = std::fs::create_dir_all(&tmp);
            match Fixture::build(&tmp) {
                Ok(fx) => {
                    println!("Throwaway home: {}\n", fx.home.display());
                    let code = finish(&sandbox::user_flow(&fx));
                    let _ = std::fs::remove_dir_all(&tmp); // SAFE: the throwaway folder this run created
                    code
                }
                Err(e) => {
                    println!("Could not build the fixture: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        #[cfg(unix)]
        Some("tools") => {
            let _ = std::fs::create_dir_all(&tmp);
            let code = finish(&sandbox::tools_stub_flow(&tmp));
            let _ = std::fs::remove_dir_all(&tmp); // SAFE: the throwaway folder this run created
            code
        }
        #[cfg(unix)]
        Some("real-npm") => {
            let _ = std::fs::create_dir_all(&tmp);
            let code = finish(&sandbox::real_npm_flow(&tmp));
            let _ = std::fs::remove_dir_all(&tmp); // SAFE: the throwaway folder this run created
            code
        }
        Some("admin-status") => admin_status(),
        Some("admin-run") => admin_run(),
        _ => {
            println!("usage: sandbox <user|tools|real-npm|admin-status|admin-run>");
            ExitCode::FAILURE
        }
    }
}
