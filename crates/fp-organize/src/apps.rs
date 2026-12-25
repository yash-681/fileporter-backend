//! List installed apps and plan their removal. Removal itself is a junk plan
//! (`junk_apply` / `junk_undo`): same policy, same sink, same undo.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use fp_core::dto::{
    AppFile, AppIcon, AppIcons, AppsList, AppsPreviewRequest, InstalledApp, JunkPlan,
};
use fp_core::AppError;
use fp_fs::apps::{self, AppBundle, Related};
use fp_fs::policy::Tri;
use fp_store::junk::AppSizeRow;
use fp_store::Store;

use crate::junk::{preview_apps, AppGroupInput, Ctx};

const MAX_APPS: usize = 50;

fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// Key of a file inside one app: its display path, so it stays the same between calls.
fn key_of(rel: &Related, home: &Path) -> String {
    tilde(&rel.path, home)
}

fn related(ctx: &Ctx, app: &AppBundle) -> Vec<Related> {
    apps::related_macos(&ctx.env.home, app)
}

/// An app is measured again when it changes, and after a week in any case.
const APP_SIZE_MAX_AGE: i64 = 7 * 86_400;
/// Settings and caches change all the time, and nothing cheap says so: their size is only
/// reused for a short while. The preview measures what was chosen again either way.
const FILES_SIZE_MAX_AGE: i64 = 10 * 60;

/// Size of each path, from the last measurement where that still holds.
fn sizes(store: &Store, now: SystemTime, paths: &[PathBuf], cancel: &AtomicBool) -> Vec<u64> {
    let now = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let known = store.app_sizes_all().unwrap_or_default();
    // Taken before measuring: an app updated meanwhile is measured again next time.
    let prints: Vec<Option<String>> = paths
        .iter()
        .map(|p| {
            if fp_fs::finder::is_app(p) {
                apps::bundle_fingerprint(p)
            } else {
                Some(String::new())
            }
        })
        .collect();
    let mut rows: Vec<Option<AppSizeRow>> = paths
        .iter()
        .zip(&prints)
        .map(|(p, print)| {
            let row = known.get(p.to_string_lossy().as_ref())?;
            let age = now.checked_sub(row.measured_at)?;
            let max = if row.fingerprint.is_empty() {
                FILES_SIZE_MAX_AGE
            } else {
                APP_SIZE_MAX_AGE
            };
            let same = print.as_deref() == Some(row.fingerprint.as_str());
            (same && (0..max).contains(&age)).then(|| row.clone())
        })
        .collect();
    let mut out: Vec<u64> = rows
        .iter()
        .map(|r| r.as_ref().map_or(0, |r| r.bytes))
        .collect();
    let todo: Vec<usize> = (0..paths.len()).filter(|&i| rows[i].is_none()).collect();
    if todo.is_empty() {
        return out;
    }
    let wanted: Vec<PathBuf> = todo.iter().map(|&i| paths[i].clone()).collect();
    for (&i, (bytes, whole)) in todo.iter().zip(apps::measure_each(&wanted, cancel)) {
        out[i] = bytes;
        // Half a size is shown this once, never remembered.
        if let (true, Some(print)) = (whole, &prints[i]) {
            rows[i] = Some(AppSizeRow {
                bytes,
                fingerprint: print.clone(),
                measured_at: now,
            });
        }
    }
    let keep: Vec<(String, AppSizeRow)> = paths
        .iter()
        .zip(rows)
        .filter_map(|(p, r)| Some((p.to_string_lossy().into_owned(), r?)))
        .collect();
    if let Err(e) = store.app_sizes_replace(&keep) {
        tracing::warn!(error = %e, "could not remember the app sizes");
    }
    out
}

/// Every app the user can remove, with sizes and the files it leaves behind.
pub fn list(store: &Store, ctx: &Ctx, cancel: &AtomicBool) -> AppsList {
    if !cfg!(target_os = "macos") {
        return AppsList {
            supported: false,
            apps: Vec::new(),
            hidden: 0,
        };
    }
    let (bundles, hidden) = apps::discover_macos(&ctx.env.home);
    let rels: Vec<Vec<Related>> = bundles.iter().map(|b| related(ctx, b)).collect();
    let paths: Vec<_> = rels.iter().flatten().map(|r| r.path.clone()).collect();
    let sizes = sizes(store, ctx.now, &paths, cancel);
    // Spotlight knows when an app was opened; where it does not, the newest saved window state or
    // preferences file is a fair stand-in.
    let used: Vec<_> = apps::last_used(&bundles.iter().map(|b| b.path.clone()).collect::<Vec<_>>())
        .into_iter()
        .zip(&bundles)
        .map(|(u, b)| u.or_else(|| apps::last_activity_macos(&ctx.env.home, &b.id)))
        .collect();
    let mut at = 0usize;
    let mut out = Vec::new();
    for ((b, rel), used) in bundles.iter().zip(&rels).zip(used) {
        let files: Vec<AppFile> = rel
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let bytes = sizes[at + i];
                AppFile {
                    key: key_of(r, &ctx.env.home),
                    kind: r.kind.to_string(),
                    path: tilde(&r.path, &ctx.env.home),
                    bytes,
                    ready: r.ready,
                }
            })
            .collect();
        let app_bytes = files.first().map_or(0, |f| f.bytes);
        at += rel.len();
        out.push(InstalledApp {
            id: b.id.clone(),
            name: b.name.clone(),
            version: b.version.clone(),
            bytes: app_bytes,
            used_days_ago: used.map(|t| apps::days_between(t, ctx.now)),
            installed_days_ago: b.installed.map(|t| apps::days_between(t, ctx.now)),
            running: (ctx.owner_probe)(&b.id) == Tri::Yes,
            needs_admin: apps::needs_admin(&b.path),
            files,
        });
    }
    AppsList {
        supported: true,
        apps: out,
        hidden,
    }
}

/// Icons for the named apps (as small PNG data URLs). Unknown ids and apps without an icon are left out.
pub fn icons(ctx: &Ctx, app_ids: &[String]) -> Result<AppIcons, AppError> {
    use base64::Engine;
    if app_ids.is_empty() || app_ids.len() > 100 {
        return Err(AppError::invalid_input("Ask for between 1 and 100 apps."));
    }
    if !cfg!(target_os = "macos") {
        return Ok(AppIcons { icons: Vec::new() });
    }
    let (bundles, _) = apps::discover_macos(&ctx.env.home);
    let want: Vec<&AppBundle> = bundles.iter().filter(|b| app_ids.contains(&b.id)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let found: std::sync::Mutex<Vec<AppIcon>> = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..want.len().clamp(1, 6) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(b) = want.get(i) else { break };
                if let Some(png) = apps::icon_png(&b.path, 64) {
                    let data_url = format!(
                        "data:image/png;base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(png)
                    );
                    if let Ok(mut f) = found.lock() {
                        f.push(AppIcon {
                            app_id: b.id.clone(),
                            data_url,
                        });
                    }
                }
            });
        }
    });
    let mut icons = found.into_inner().unwrap_or_default();
    icons.sort_by(|a, b| a.app_id.cmp(&b.app_id));
    Ok(AppIcons { icons })
}

/// Plan the removal of the chosen apps and files. Everything is looked up again on disk:
/// the request only names an app id and file keys, never a path.
pub fn preview(store: &Store, ctx: &Ctx, req: &AppsPreviewRequest) -> Result<JunkPlan, AppError> {
    if !cfg!(target_os = "macos") {
        return Err(AppError::invalid_input(
            "Removing apps is not available on this computer yet.",
        ));
    }
    if req.selections.is_empty() || req.selections.len() > MAX_APPS {
        return Err(AppError::invalid_input(format!(
            "Choose between 1 and {MAX_APPS} apps."
        )));
    }
    let mut seen = HashSet::new();
    if req
        .selections
        .iter()
        .any(|s| !seen.insert(s.app_id.as_str()))
    {
        return Err(AppError::invalid_input("Each app can be chosen once."));
    }
    let (bundles, _) = apps::discover_macos(&ctx.env.home);
    let cancel = AtomicBool::new(false);
    let mut groups = Vec::new();
    for sel in &req.selections {
        let Some(b) = bundles.iter().find(|b| b.id == sel.app_id) else {
            return Err(AppError::invalid_input(
                "That app is no longer installed or can't be removed. Refresh the list.",
            ));
        };
        if sel.keys.is_empty() {
            return Err(AppError::invalid_input(
                "Choose at least one item for each app.",
            ));
        }
        let rel = related(ctx, b);
        let wanted: HashSet<&str> = sel.keys.iter().map(String::as_str).collect();
        let mut chosen: Vec<&Related> = Vec::new();
        for r in &rel {
            if wanted.contains(key_of(r, &ctx.env.home).as_str()) {
                chosen.push(r);
            }
        }
        if chosen.len() != wanted.len() {
            return Err(AppError::invalid_input(
                "Some of those files changed since the list was made. Refresh the list.",
            ));
        }
        let paths: Vec<_> = chosen.iter().map(|r| r.path.clone()).collect();
        let sizes = apps::measure_all(&paths, &cancel);
        groups.push(AppGroupInput {
            app_id: b.id.clone(),
            label: b.name.clone(),
            owner: b.id.clone(),
            items: chosen
                .iter()
                .zip(sizes)
                .map(|(r, bytes)| (r.root.clone(), r.path.clone(), bytes))
                .collect(),
        });
    }
    preview_apps(store, ctx, &groups, req.handling)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use fp_core::dto::AppSelection;
    use fp_fs::junk_rules::{self, Platform, RuleEnv};
    use fp_fs::policy::{owner_running, Policy};

    /// Reads the real /Applications and plans (never applies) the removal of one app.
    /// Run by hand: `cargo test -p fp-organize real_machine -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the real Applications folder"]
    fn real_machine_list_and_preview() {
        let env = RuleEnv::current().unwrap();
        let policy = Policy::for_current_user().unwrap();
        let ctx = Ctx {
            rules: junk_rules::current(),
            env: &env,
            policy: &policy,
            platform: Platform::Macos,
            now: SystemTime::now(),
            owner_probe: &owner_running,
        };
        let t = std::time::Instant::now();
        let list = list(
            &Store::open_in_memory().unwrap(),
            &ctx,
            &AtomicBool::new(false),
        );
        println!(
            "{} apps, {} hidden, in {:?}",
            list.apps.len(),
            list.hidden,
            t.elapsed()
        );
        for a in list.apps.iter().take(40) {
            println!(
                "{:<28} {:>12} used {:?}d running {} files {}",
                a.name,
                a.bytes,
                a.used_days_ago,
                a.running,
                a.files.len()
            );
        }
        let app = list
            .apps
            .iter()
            .find(|a| !a.running && a.files.len() > 1)
            .expect("an app");
        let store = Store::open_in_memory().unwrap();
        let keys: Vec<String> = app.files.iter().map(|f| f.key.clone()).collect();
        let plan = preview(
            &store,
            &ctx,
            &AppsPreviewRequest {
                selections: vec![AppSelection {
                    app_id: app.id.clone(),
                    keys,
                }],
                handling: None,
            },
        )
        .unwrap();
        println!(
            "preview {}: {} items, {} bytes, skipped {}",
            app.name, plan.item_count, plan.total_bytes, plan.groups[0].skipped_count
        );
        assert!(plan.item_count >= 1);
    }

    /// Real Trash, real `~/Applications`: makes its own throwaway app and cache, removes them
    /// through list → preview → apply, checks they are in the Trash, then undoes it.
    /// Run by hand: `cargo test -p fp-organize real_trash_round_trip -- --ignored --nocapture`.
    #[test]
    #[ignore = "uses the real Trash"]
    fn real_trash_round_trip() {
        use crate::junk::{apply, undo};
        use fp_fs::sink::Sink;
        let env = RuleEnv::current().unwrap();
        let policy = Policy::for_current_user().unwrap();
        let id = format!("com.fileporter.selftest{}", std::process::id());
        let apps_dir = env.home.join("Applications");
        let made_dir = !apps_dir.exists();
        let app = apps_dir.join(format!("FP Selftest {}.app", std::process::id()));
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleName</key><string>FP Selftest</string></dict></plist>"),
        ).unwrap();
        std::fs::write(app.join("Contents/blob"), vec![7u8; 50_000]).unwrap();
        let cache = env.home.join("Library/Caches").join(&id);
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("c"), vec![1u8; 20_000]).unwrap();

        let ctx = Ctx {
            rules: junk_rules::current(),
            env: &env,
            policy: &policy,
            platform: Platform::Macos,
            now: SystemTime::now(),
            owner_probe: &owner_running,
        };
        let cancel = AtomicBool::new(false);
        let store = Store::open_in_memory().unwrap();
        let l = list(&store, &ctx, &cancel);
        let me = l
            .apps
            .iter()
            .find(|a| a.id == id)
            .expect("test app is listed");
        println!("listed {:?}: {} files", me.name, me.files.len());
        let keys = me.files.iter().map(|f| f.key.clone()).collect();
        let plan = preview(
            &store,
            &ctx,
            &AppsPreviewRequest {
                selections: vec![AppSelection {
                    app_id: id.clone(),
                    keys,
                }],
                handling: None,
            },
        )
        .unwrap();
        let q = tempfile::tempdir().unwrap();
        let trash = |p: &Path| fp_fs::trash::move_to_trash(p);
        let sink = Sink::new(&policy, q.path(), "selftest", &trash).unwrap();
        let r = apply(
            &store,
            &sink,
            q.path(),
            &ctx,
            &plan.plan_id,
            "selftest",
            &cancel,
        )
        .unwrap();
        println!(
            "applied: moved {} trashed {} bytes failed {}",
            r.moved, r.trashed_bytes, r.failed
        );
        assert_eq!((r.moved, r.failed, r.skipped), (2, 0, 0));
        assert!(!app.exists() && !cache.exists(), "gone from their places");
        let u = undo(&store, &sink, "selftest").unwrap();
        println!("undo: restored {}", u.restored);
        assert_eq!(u.restored, 2);
        assert!(
            app.join("Contents/blob").exists() && cache.join("c").exists(),
            "back where they were"
        );
        // Clean up what this test made.
        // SAFE: test removes the throwaway app it created itself
        std::fs::remove_dir_all(&app).unwrap();
        // SAFE: test removes the throwaway cache it created itself
        std::fs::remove_dir_all(&cache).unwrap();
        if made_dir {
            // SAFE: removes ~/Applications only if this test created it (and only when empty)
            let _ = std::fs::remove_dir(&apps_dir);
        }
    }

    #[test]
    fn sizes_are_remembered_until_the_app_changes_or_they_are_old() {
        use std::time::Duration;
        let t = tempfile::tempdir().unwrap();
        let app = t.path().join("A.app");
        std::fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), b"one").unwrap();
        std::fs::write(app.join("Contents/Resources/big"), vec![1u8; 40_000]).unwrap();
        let cache = t.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("c"), vec![1u8; 20_000]).unwrap();
        let paths = [app.clone(), cache.clone()];
        let store = Store::open_in_memory().unwrap();
        let go = AtomicBool::new(false);
        let now = SystemTime::now();
        let first = sizes(&store, now, &paths, &go);
        assert!(first[0] >= 40_000 && first[1] >= 20_000, "{first:?}");

        // Deep inside, where nothing cheap can tell: the remembered sizes are used.
        std::fs::write(app.join("Contents/Resources/big"), vec![1u8; 80_000]).unwrap();
        std::fs::write(cache.join("c"), vec![1u8; 60_000]).unwrap();
        assert_eq!(
            sizes(&store, now + Duration::from_secs(60), &paths, &go),
            first
        );
        // Its files are measured again after a few minutes, the app is not.
        let later = sizes(&store, now + Duration::from_secs(11 * 60), &paths, &go);
        assert!(later[0] == first[0] && later[1] >= 60_000, "{later:?}");
        // An update writes a new Info.plist.
        std::fs::write(app.join("Contents/Info.plist"), b"two, longer").unwrap();
        let updated = sizes(&store, now + Duration::from_secs(12 * 60), &paths, &go);
        assert!(updated[0] >= 80_000, "{updated:?}");
        // A clock that went back never makes an old size look fresh for years.
        std::fs::write(cache.join("c"), vec![1u8; 100_000]).unwrap();
        assert!(sizes(&store, now - Duration::from_secs(86_400), &paths, &go)[1] >= 100_000);
        // What is gone is forgotten.
        sizes(&store, now + Duration::from_secs(40 * 60), &[cache], &go);
        assert_eq!(store.app_sizes_all().unwrap().len(), 1);
    }

    #[test]
    fn a_stopped_measurement_is_not_remembered() {
        let t = tempfile::tempdir().unwrap();
        let app = t.path().join("A.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/x"), vec![1u8; 9000]).unwrap();
        let store = Store::open_in_memory().unwrap();
        sizes(
            &store,
            SystemTime::now(),
            std::slice::from_ref(&app),
            &AtomicBool::new(true),
        );
        assert!(store.app_sizes_all().unwrap().is_empty());
    }

    #[test]
    fn unknown_app_and_empty_selection_are_refused() {
        let env = RuleEnv::current().unwrap();
        let policy = Policy::for_current_user().unwrap();
        let ctx = Ctx {
            rules: junk_rules::current(),
            env: &env,
            policy: &policy,
            platform: Platform::Macos,
            now: SystemTime::now(),
            owner_probe: &owner_running,
        };
        let store = Store::open_in_memory().unwrap();
        let req = |sel: Vec<AppSelection>| AppsPreviewRequest {
            selections: sel,
            handling: None,
        };
        assert!(preview(&store, &ctx, &req(vec![])).is_err());
        let ghost = AppSelection {
            app_id: "com.no.such.app".into(),
            keys: vec!["/etc".into()],
        };
        assert!(preview(&store, &ctx, &req(vec![ghost.clone()])).is_err());
        assert!(preview(&store, &ctx, &req(vec![ghost.clone(), ghost])).is_err());
    }
}
