#!/usr/bin/env python3
"""Repo-wide delete audit (D17).

Fails when production Rust code calls a raw delete or rename (remove_file,
remove_dir, remove_dir_all, fs::rename, .rename()) outside crates/fp-fs/src/sink.rs
unless the same or the previous line carries `// SAFE: <reason>`.
Test code (everything after #[cfg(test)], tests/ folders, *_tests.rs, examples/) is exempt.
Junk-cleanup modules must additionally never use a SAFE note for a delete of user
data: they may only annotate renames/removals of FilePorter's own files.

  sink_audit.py            audit the repo
  sink_audit.py --self-test  plant a raw delete in a scratch copy and prove the audit fails on it
"""
import re, sys, glob, pathlib, tempfile, shutil

ROOT = pathlib.Path(__file__).resolve().parent.parent
PAT = re.compile(
    r"\b(remove_dir_all|remove_file|remove_dir|rename|unlink|unlinkat|rmdir|DeleteFileW|RemoveDirectoryW|MoveFileExW|SHFileOperationW)\b\s*(\(|::<|\)|,)"
    r"|\bfs::(remove_dir_all|remove_file|remove_dir|rename)\b"
    r"|trash::delete|Command::new\(\s*\"(rm|/bin/rm|del)\""
)
STR = re.compile(r'"(?:\\.|[^"\\])*"')
SINK = "crates/fp-fs/src/sink.rs"
JUNK = re.compile(r"(policy|junk_.*|orphans|privileged|tool_runner)\.rs$|fp-organize/src/junk\.rs$|commands/junk\.rs$")


def files(root):
    out = glob.glob(str(root / "crates/**/*.rs"), recursive=True) + glob.glob(str(root / "src-tauri/src/**/*.rs"), recursive=True)
    for f in sorted(out):
        rel = pathlib.Path(f).relative_to(root).as_posix()
        if rel == SINK or "/tests/" in rel or rel.endswith("_tests.rs") or "/examples/" in rel or "/target/" in rel:
            continue
        yield f, rel


SAFE_RE = re.compile(r"//\s*SAFE:\s*\S")


def audit(root):
    bad = []
    for f, rel in files(root):
        lines = open(f, encoding="utf-8").read().split("\n")
        in_block = False
        for n, line in enumerate(lines, 1):
            s = line.strip()
            # A test MODULE ends the audit of the file; #[cfg(test)] on a single item does not.
            if re.match(r"#\[cfg\(test\)\]", s):
                nxt = next((x.strip() for x in lines[n:] if x.strip() and not x.strip().startswith("#[")), "")
                if re.match(r"(pub(\([a-z]+\))?\s+)?mod\s+\w+", nxt):
                    break
                continue
            if in_block:
                in_block = "*/" not in s
                continue
            if s.startswith("/*"):
                in_block = "*/" not in s
                continue
            code = line if "Command::new" in line else STR.sub('""', line)
            if s.startswith("//") or not PAT.search(code):
                continue
            prev = lines[n - 2].strip() if n >= 2 else ""
            safe = bool(SAFE_RE.search(line)) or (prev.startswith("//") and bool(SAFE_RE.search(prev)))
            if not safe:
                bad.append(f"{rel}:{n}: raw delete/rename without a SAFE reason: {s[:90]}")
            elif JUNK.search(rel):
                bad.append(f"{rel}:{n}: junk module must use sink.rs, not an annotated raw delete: {s[:90]}")
    return bad


def main():
    if "--self-test" in sys.argv:
        tmp = pathlib.Path(tempfile.mkdtemp())
        try:
            for sub in ("crates", "src-tauri"):
                shutil.copytree(ROOT / sub, tmp / sub, ignore=shutil.ignore_patterns("target", "node_modules", "gen"))
            if audit(tmp):
                print("self-test: the real tree is not clean, fix that first"); return 1
            planted = tmp / "crates/fp-organize/src/planted.rs"
            planted.write_text("pub fn evil(p: &std::path::Path) { let _ = std::fs::remove_dir_all(p); }\n")
            if not any("planted.rs" in b for b in audit(tmp)):
                print("self-test FAILED: a planted raw delete was not caught"); return 1
            planted.write_text("// SAFE: test\npub fn ok(p: &std::path::Path) { let _ = std::fs::remove_file(p); }\n")
            if audit(tmp):
                print("self-test FAILED: an annotated delete was rejected"); return 1
            junk = tmp / "crates/fp-fs/src/junk_planted.rs"
            junk.write_text("// SAFE: nope\npub fn j(p: &std::path::Path) { let _ = std::fs::remove_file(p); }\n")
            if not any("junk_planted.rs" in b for b in audit(tmp)):
                print("self-test FAILED: an annotated delete in a junk module was accepted"); return 1
            junk.unlink()
            sneaky = {
                "bare_import": "use std::fs::rename;\npub fn f(a: &std::path::Path, b: &std::path::Path) { let _ = rename(a, b); }\n",
                "trash_delete": "pub fn f(p: &std::path::Path) { let _ = trash::delete(p); }\n",
                "value_fn": "pub fn f(v: Vec<std::path::PathBuf>) { v.iter().for_each(|p| { let _ = std::fs::remove_dir(p); }); let g = std::fs::remove_file; let _ = g; }\n",
                "libc": "pub fn f() { unsafe { libc::unlink(std::ptr::null()); } }\n",
                "empty_reason": "// SAFE:\npub fn f(p: &std::path::Path) { let _ = std::fs::remove_file(p); }\n",
                "prev_line_code": "pub fn f(a: &std::path::Path, b: &std::path::Path) {\n    let _ = std::fs::remove_file(a); // SAFE: ours\n    let _ = std::fs::remove_file(b);\n}\n",
                "after_single_cfg_test": "#[cfg(test)]\nfn only_in_tests() {}\npub fn f(p: &std::path::Path) { let _ = std::fs::remove_dir_all(p); }\n",
            }
            for name, body in sneaky.items():
                planted.write_text(body)
                if not any("planted.rs" in b for b in audit(tmp)):
                    print(f"self-test FAILED: sneaky form not caught: {name}"); return 1
            planted.write_text("pub fn f() { let x = \"remove_file(a)\"; let _ = x; }\n#[serde(rename = \"a\")]\nstruct S;\n")
            if any("planted.rs" in b for b in audit(tmp)):
                print("self-test FAILED: words in strings or serde attributes were flagged"); return 1
            planted.unlink()
            print("self-test: planted raw delete caught, annotated one accepted, junk module strict")
            return 0
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
    bad = audit(ROOT)
    for b in bad:
        print(b)
    print("sink audit: clean" if not bad else f"sink audit: {len(bad)} problem(s)")
    return 1 if bad else 0


sys.exit(main())
