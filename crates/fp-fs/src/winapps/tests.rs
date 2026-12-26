use super::*;
use std::collections::HashSet;
use std::time::Duration;

fn folders() -> Folders {
    Folders {
        windows: r"C:\Windows".into(),
        shared: [
            r"C:\Program Files",
            r"C:\Program Files (x86)",
            r"C:\ProgramData",
            r"C:\Users\Ann\AppData\Local\Programs",
            r"C:\Users\Ann\AppData\Roaming",
        ]
        .map(String::from)
        .to_vec(),
    }
}

fn raw(key: &str, name: &str, uninstall: &str) -> Raw {
    Raw {
        key: key.into(),
        name: Some(name.into()),
        uninstall: Some(uninstall.into()),
        ..Raw::default()
    }
}

fn app(hive: Hive, r: &Raw) -> WinApp {
    match judge(hive, r, &folders(), &|_| true) {
        Verdict::App(a) => *a,
        other => panic!("{:?} is not an app: {other:?}", r.name),
    }
}

#[test]
fn ids_say_where_an_app_is_registered() {
    assert_eq!(
        parse_id("hklm32:Foo Bar_is1"),
        Some((Hive::Machine32, "Foo Bar_is1"))
    );
    assert_eq!(parse_id("hkcu:{A}"), Some((Hive::User, "{A}")));
    assert_eq!(
        store_family("store:Spotify.Music_zpd"),
        Some("Spotify.Music_zpd")
    );
    for no in [
        "slack.exe",
        "hklm:",
        "store:",
        r"hkcu:..\..\Run",
        "com.a.b",
        "",
    ] {
        assert!(!is_app_id(no), "{no}");
    }
}

#[test]
fn uninstall_commands_are_split_into_program_and_arguments() {
    let there = |p: &str| p == r"C:\Program Files\My App\unins000.exe";
    let split = |c: &str| split_command(c, &there);
    let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
    let exe = r"C:\Program Files\My App\unins000.exe";
    assert_eq!(split(&format!("\"{exe}\" /SILENT")), pair(exe, "/SILENT"));
    assert_eq!(
        split(&format!("{exe} /SILENT /X=a b")),
        pair(exe, "/SILENT /X=a b")
    );
    assert_eq!(split(exe), pair(exe, ""));
    assert_eq!(split("MsiExec.exe /X{A}"), pair("MsiExec.exe", "/X{A}"));
    // Nothing there: the first part that looks like a program.
    assert_eq!(
        split(r"D:\x\a.exe --remove b.exe"),
        pair(r"D:\x\a.exe", "--remove b.exe")
    );
    for bad in ["", "   ", "\"", "\"\" /S", "steam://uninstall/1"] {
        assert_eq!(split(bad), None, "{bad}");
    }
}

#[test]
fn each_kind_of_installer_is_removed_its_own_way() {
    let guid = "{23170F69-40C1-2702-2301-000001000000}";
    let msi = Raw {
        msi: true,
        ..raw(
            guid,
            "7-Zip 23.01 (x64 edition)",
            &format!("MsiExec.exe /I{guid}"),
        )
    };
    let a = app(Hive::Machine, &msi);
    assert_eq!(a.name, "7-Zip");
    assert!(a.admin && a.dir.is_none());
    assert_eq!(
        a.remove,
        Remove::Program {
            exe: r"C:\Windows\System32\msiexec.exe".into(),
            args: format!("/x {guid} /passive /norestart"),
        },
        "/I would open the repair window"
    );
    // The quiet command wins; it asks nothing, like on a Mac.
    let quiet = Raw {
        quiet_uninstall: Some(
            r#""C:\Users\Ann\AppData\Local\Programs\Slack\Uninstall Slack.exe" /currentuser /S"#
                .into(),
        ),
        icon: Some(r"C:\Users\Ann\AppData\Local\Programs\Slack\Slack.exe,0".into()),
        ..raw(
            "slack",
            "Slack 4.39.95",
            r#""C:\Users\Ann\AppData\Local\Programs\Slack\Uninstall Slack.exe" /currentuser"#,
        )
    };
    let a = app(Hive::User, &quiet);
    assert!(!a.admin);
    assert_eq!(
        a.dir.as_deref(),
        Some(r"C:\Users\Ann\AppData\Local\Programs\Slack")
    );
    assert_eq!(
        a.exe.as_deref(),
        Some(r"C:\Users\Ann\AppData\Local\Programs\Slack\Slack.exe")
    );
    assert!(matches!(&a.remove, Remove::Program { args, .. } if args == "/currentuser /S"));
    // An uninstaller that is gone is said to be missing, never guessed.
    let Verdict::App(a) = judge(Hive::User, &quiet, &folders(), &|_| false) else {
        panic!()
    };
    assert_eq!(a.remove, Remove::Missing);
}

#[test]
fn an_apps_folder_is_never_a_shared_one() {
    let f = folders();
    let dir = |location: &str, icon: &str| {
        let r = Raw {
            location: Some(location.into()),
            ..Raw::default()
        };
        f.dir_of(&r, &[icon])
    };
    assert_eq!(
        dir(r"C:\Program Files\VLC\", "").as_deref(),
        Some(r"C:\Program Files\VLC")
    );
    assert_eq!(dir("\"D:\\Games\\X\"", "").as_deref(), Some(r"D:\Games\X"));
    // The installer names a folder many apps share: look at its files instead.
    for shared in [
        r"C:\Program Files",
        r"C:\",
        r"C:\Users\Ann",
        r"C:\Windows\System32",
        "",
        "VLC",
    ] {
        assert_eq!(
            dir(shared, r"C:\Program Files\Y\bin\y.exe").as_deref(),
            Some(r"C:\Program Files\Y"),
            "{shared}"
        );
    }
    for nowhere in [
        r"C:\Windows\Installer\{A}\icon.ico",
        r"C:\ProgramData\Package Cache\{A}\setup.exe",
        r"C:\Program Files (x86)\InstallShield Installation Information\{A}\setup.exe",
        r"C:\Program Files\Common Files\X\x.exe",
        r"C:\Program Files\x.exe",
    ] {
        assert_eq!(dir("", nowhere), None, "{nowhere}");
    }
}

#[test]
fn system_parts_guards_and_fileporter_are_left_out() {
    let verdict = |r: &Raw| judge(Hive::Machine, r, &folders(), &|_| true);
    for name in [
        "Microsoft Visual C++ 2015-2022 Redistributable (x64) - 14.38.33130",
        "Microsoft Edge",
        "Microsoft Edge WebView2 Runtime",
        "Microsoft Windows Desktop Runtime - 8.0.1 (x64)",
        "NVIDIA Graphics Driver 551.23",
        "FilePorter",
        "Bitwarden",
        "ESET Security",
        "Malwarebytes version 4.6",
        "1Password",
        "Google Drive",
    ] {
        assert!(
            matches!(verdict(&raw("k", name, "a.exe")), Verdict::Hidden),
            "{name}"
        );
    }
    // Names that only look like a guarded one.
    for name in [
        "IntelliJ IDEA 2024.1",
        "Factory Reset Tool",
        "Template Studio",
        "Microsoft Office LTSC",
        "Microsoft Visual Studio Code",
        "Mozilla Firefox (x64 en-US)",
    ] {
        assert!(
            matches!(verdict(&raw("k", name, "a.exe")), Verdict::App(_)),
            "{name}"
        );
    }
    let base = raw("k", "Thing", "a.exe");
    for part in [
        Raw {
            system_component: true,
            ..base.clone()
        },
        Raw {
            has_parent: true,
            ..base.clone()
        },
        Raw {
            release_type: Some("Security Update".into()),
            ..base.clone()
        },
        Raw {
            uninstall: None,
            ..base.clone()
        },
        Raw {
            name: Some("  ".into()),
            ..base.clone()
        },
    ] {
        assert!(matches!(verdict(&part), Verdict::Nothing), "{part:?}");
    }
    assert!(matches!(
        verdict(&Raw {
            no_remove: true,
            ..base
        }),
        Verdict::Hidden
    ));
    for (name, system) in [
        ("Microsoft.WindowsStore", true),
        ("Microsoft.Windows.Photos", true),
        ("SpotifyAB.SpotifyMusic", false),
        ("Microsoft.Todos", false),
        ("5319275A.WhatsAppDesktop", false),
    ] {
        assert_eq!(is_system_package(name), system, "{name}");
    }
}

#[test]
fn names_lose_their_version_and_bitness_only() {
    for (from, version, to) in [
        ("7-Zip 23.01 (x64)", "23.01", "7-Zip"),
        ("Notepad++ (64-bit x64)", "8.6", "Notepad++"),
        ("Git version 2.43.0", "2.43.0", "Git"),
        (
            "Microsoft Visual Studio Code (User)",
            "1.86",
            "Microsoft Visual Studio Code",
        ),
        ("Mozilla Firefox (x64 en-US)", "122.0", "Mozilla Firefox"),
        ("Office 2021", "16.0", "Office 2021"),
        ("Tool (beta)", "1", "Tool (beta)"),
        ("3.5", "3.5", "3.5"),
    ] {
        assert_eq!(plain_name(from, version), to);
    }
}

#[test]
fn the_same_app_is_listed_once() {
    let a = app(Hive::Machine, &raw("a", "Zoo", "z.exe /u"));
    let b = app(Hive::Machine32, &raw("b", "Zoo", "z.exe /u"));
    let c = app(Hive::User, &raw("c", "Ant", "a.exe"));
    let names: Vec<String> = tidy(vec![a, b, c]).into_iter().map(|a| a.id).collect();
    assert_eq!(names, ["hkcu:c", "hklm:a"]);
}

#[test]
fn install_dates() {
    let r = Raw {
        install_date: Some("20240131".into()),
        written: Some(SystemTime::UNIX_EPOCH),
        ..raw("k", "Thing", "a.exe")
    };
    let day = SystemTime::UNIX_EPOCH + Duration::from_secs(19_753 * 86_400);
    assert_eq!(app(Hive::User, &r).installed, Some(day));
    // Not a date: when the entry was written.
    let r = Raw {
        install_date: Some("31/01/24".into()),
        ..r
    };
    assert_eq!(app(Hive::User, &r).installed, Some(SystemTime::UNIX_EPOCH));
}

#[test]
fn data_folders_are_found_and_the_app_itself_is_not_one_of_them() {
    let t = tempfile::tempdir().unwrap();
    let local = t.path().join("AppData/Local");
    let roaming = t.path().join("AppData/Roaming");
    for d in [
        "Local/Slack/Cache", // only caches in there
        "Local/slack-updater",
        "Roaming/Slack/storage",
        "Roaming/Other",
        "Local/Mozilla/Firefox/Profiles",
        "Local/Mozilla/Other",
        "LocalLow/Mozilla/Firefox/x",
        "Local/Temp",
    ] {
        std::fs::create_dir_all(t.path().join("AppData").join(d)).unwrap();
    }
    let env = RuleEnv {
        home: t.path().into(),
        local_appdata: Some(local.clone()),
        appdata: Some(roaming.clone()),
        temp: None,
    };
    let found = |a: &WinApp| -> Vec<(String, &'static str, bool)> {
        related(&env, a)
            .into_iter()
            .skip(1)
            .map(|r| {
                assert_eq!(r.path.parent(), Some(r.root.as_path()));
                let rel = r.path.strip_prefix(t.path().join("AppData")).unwrap();
                (rel.to_string_lossy().replace('\\', "/"), r.kind, r.ready)
            })
            .collect()
    };
    let slack = app(Hive::Machine, &raw("s", "Slack", "s.exe"));
    let got: HashSet<_> = found(&slack)
        .into_iter()
        .map(|(p, _, r)| (p.to_lowercase(), r))
        .collect();
    let want = [
        ("local/slack", true),
        ("local/slack-updater", true),
        ("roaming/slack", false),
    ];
    // A case-sensitive disk (Linux) has no `Slack-updater`.
    assert!(
        got.len() >= 2 && got.iter().all(|(p, r)| want.contains(&(p.as_str(), *r))),
        "{got:?}"
    );
    let firefox = Raw {
        publisher: Some("Mozilla".into()),
        ..raw("f", "Mozilla Firefox (x64 en-US)", "f.exe")
    };
    let got: Vec<_> = found(&app(Hive::Machine, &firefox))
        .into_iter()
        .map(|(p, ..)| p)
        .collect();
    assert_eq!(got, ["Local/Mozilla/Firefox", "LocalLow/Mozilla/Firefox"]);
    // "Temp" by "Microsoft" must never claim the system's folders.
    let temp = app(Hive::User, &raw("t", "Temp", "t.exe"));
    assert!(found(&temp).is_empty());
    // A Store app: Windows removes its data itself.
    let store = WinApp {
        id: store_id("Slack_1"),
        ..slack
    };
    assert!(found(&store).is_empty());
}

#[test]
fn a_per_user_app_in_appdata_is_not_its_own_leftover() {
    let mut a = app(Hive::User, &raw("d", "Discord", "d.exe"));
    let t = tempfile::tempdir().unwrap();
    let local = t.path().join("Local");
    std::fs::create_dir_all(local.join("Discord/app-1.0")).unwrap();
    // `under` reads Windows paths, so spell the temp folder that way.
    a.dir = Some(local.join("Discord").to_string_lossy().replace('/', "\\"));
    let env = RuleEnv {
        home: t.path().into(),
        local_appdata: Some(local),
        appdata: None,
        temp: None,
    };
    assert_eq!(related(&env, &a).len(), 1);
}

#[test]
fn explorers_notes_say_when_an_app_was_last_opened() {
    assert_eq!(
        rot13(r"P:\Cebtenz Svyrf\Fynpx.rkr"),
        r"C:\Program Files\Slack.exe"
    );
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut data = vec![0u8; 72];
    assert_eq!(last_run(&data), None);
    data[60..68]
        .copy_from_slice(&(116_444_736_000_000_000u64 + 17_000_000_000_000_000).to_le_bytes());
    assert_eq!(last_run(&data), Some(when));
    assert_eq!(last_run(&data[..64]), None);

    let vlc = WinApp {
        dir: Some(r"C:\Program Files\VideoLAN\VLC".into()),
        ..app(Hive::Machine, &raw("v", "VLC media player", "v.exe"))
    };
    for (note, about) in [
        (r"C:\Program Files\VideoLAN\VLC\vlc.exe", true),
        (
            r"{A77F5D77-2E2B-44C3-A6A2-ABA601054A51}\VideoLAN\VLC media player.lnk",
            true,
        ),
        (r"C:\Program Files\VideoLAN\VLC2\vlc.exe", false),
        (r"C:\Windows\explorer.exe", false),
        ("Microsoft.Todos_8wekyb!App", false),
    ] {
        assert_eq!(note_is_about(note, &vlc), about, "{note}");
    }
    let seven = WinApp {
        dir: Some(r"C:\Program Files\7-Zip".into()),
        ..app(Hive::Machine, &raw("7", "7-Zip", "7.exe"))
    };
    assert!(note_is_about(
        r"{6D809377-6AF0-444B-8957-A3773F02200E}\7-Zip\7zFM.exe",
        &seven
    ));
    let todo = WinApp {
        id: store_id("Microsoft.Todos_8wekyb"),
        ..seven
    };
    assert!(note_is_about("Microsoft.Todos_8wekyb!App", &todo));
}
