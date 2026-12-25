#!/usr/bin/env python3
"""Phase gate + live status page for the junk/app-cache revamp.

Usage (via scripts/phase_status.sh):
  render                      rebuild docs/junk-revamp-status.html from the JSON
  start N                     mark phase N in-progress (refused unless N-1 passed)
  task N IDX [undo]           tick (or untick) implementation task IDX of phase N
  manual N IDX [undo]         tick (or untick) manual exit criterion IDX of phase N
  test N                      run phase N's test commands, record results, set status

Release-ready page (everything left before real users; frontend and backend both add here):
  release add AREA PRIORITY "title" ["detail"] ["source"]   AREA: Backend|Frontend|Release|Legal|Testing  PRIORITY: P0|P1|P2
  release set ID STATUS       STATUS: open|in-progress|coded|tested|blocked|done
                              open = nothing done; in-progress = being worked on; coded = written, still to test;
                              tested = written and test passed; blocked = waiting on a decision/outside step;
                              done = finished, no test needed (decision made, paperwork filed)
  release kind ID KIND        KIND: code|decision|manual|paperwork  (the type badge)
  release note ID "text"      append a note to an item
  release list [AREA]         print the open items
"""
import json, re, subprocess, sys, time, html, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = ROOT / "docs" / "junk-revamp-status.json"
PAGE = ROOT / "docs" / "junk-revamp-status.html"
UI_DATA = ROOT / "docs" / "junk-revamp-ui-status.json"
READY = ROOT / "docs" / "junk-revamp-release-ready.json"
AREAS = ["Backend", "Frontend", "Release", "Legal", "Testing"]
now = lambda: time.strftime("%Y-%m-%d %H:%M:%S %Z")


STATUSES = ("open", "in-progress", "coded", "tested", "blocked", "done")
FINISHED = ("tested", "done")
KINDS = {"code": "Code", "decision": "Decision", "manual": "Manual check", "paperwork": "Process / paperwork"}
MEANING = {
    "open": "Nothing has been done yet.",
    "in-progress": "Being worked on right now.",
    "coded": "Code is written. Still to be tested.",
    "tested": "Code is written and its tests pass.",
    "blocked": "Waiting for your decision or a step outside the code.",
    "done": "Finished and needs no test (a decision made, a document filed).",
}


def load():
    return json.loads(DATA.read_text())


def save(d):
    d["updated"] = now()
    DATA.write_text(json.dumps(d, indent=2) + "\n")
    render(d)


def phase(d, n):
    return next(p for p in d["phases"] if p["id"] == n)


def gate_ok(d, n):
    prev = [p for p in d["phases"] if p["id"] < n and p["status"] != "on-hold"]
    return all(p["status"] == "passed" for p in prev)


def parse_counts(out):
    t = {"passed": 0, "failed": 0, "ignored": 0}
    for m in re.finditer(r"(\d+) passed; (\d+) failed; (\d+) ignored", out):
        t["passed"] += int(m[1]); t["failed"] += int(m[2]); t["ignored"] += int(m[3])
    return t


def run_tests(d, n):
    p = phase(d, n)
    results = []
    for c in p["commands"]:
        t0 = time.time()
        r = subprocess.run(c["cmd"], shell=True, cwd=ROOT, capture_output=True, text=True)
        out = r.stdout + r.stderr
        counts = parse_counts(out)
        results.append({
            "name": c["name"], "cmd": c["cmd"], "ok": r.returncode == 0,
            "secs": round(time.time() - t0, 1), **counts,
            "tail": "\n".join(out.strip().splitlines()[-12:]),
        })
    return results


def render_ui():
    """Second page: the UI integration (what is wired, how it was tested, the results). Hand-written data, see UI_DATA."""
    if not UI_DATA.exists():
        return ""
    u = json.loads(UI_DATA.read_text())
    e = html.escape
    wired = "".join(
        f'<tr><td><code>{e(r["command"])}</code></td><td>{e(r["where"])}</td><td><span class="b {r["status"]}">{e(r["status"])}</span></td><td>{e(r.get("note", ""))}</td></tr>'
        for r in u["integration"])
    suites = ""
    for su in u["suites"]:
        ok = sum(1 for t in su["results"] if t["ok"])
        rows = "".join(f'<tr><td>{e(t["id"])}</td><td>{e(t["title"])}</td><td class="{"ok" if t["ok"] else "bad"}">{"PASS" if t["ok"] else "FAIL"}</td><td>{e(t.get("detail", ""))}</td></tr>' for t in su["results"])
        suites += (f'<h3>{e(su["name"])}: {ok}/{len(su["results"])} passed</h3><p class="muted">{e(su["what"])} <code>{e(su["cmd"])}</code></p>'
                   f'<table><tr><th>ID</th><th>Check</th><th>Result</th><th>Detail</th></tr>{rows}</table>')
    real = "".join(f'<li class="ok">&#9745; {e(x)}</li>' for x in u["real_backend"])
    gaps = "".join(f"<li>{e(x)}</li>" for x in u["known_issues"])
    notdone = "".join(f"<li>{e(x)}</li>" for x in u["not_integrated"])
    return f'''<section class="card passed"><h2>UI integration in the Clean tab <span class="b passed">{e(u["status"])}</span></h2>
<p class="muted">{e(u["summary"])}</p>
<p class="muted">Frontend branch <code>{e(u["branch"])}</code> &middot; updated {e(u["updated"])} &middot; no commits, pushes or branches were made.</p></section>
<section class="card"><h2>What is wired</h2><table><tr><th>Backend command</th><th>Where it shows in Clean</th><th>Status</th><th>Notes</th></tr>{wired}</table></section>
<section class="card"><h2>Tests and results</h2>{suites}</section>
<section class="card"><h2>Against the real backend</h2><ul>{real}</ul></section>
<section class="card"><h2>Not integrated (backend not ready, or not a Clean-tab feature)</h2><ul>{notdone}</ul></section>
<section class="card"><h2>Known issues and honest limits</h2><ul>{gaps}</ul></section>'''


def ready_load():
    return json.loads(READY.read_text()) if READY.exists() else {"updated": now(), "items": []}


def ready_save(r):
    r["updated"] = now()
    READY.write_text(json.dumps(r, indent=2, ensure_ascii=False) + "\n")
    render(load())


def ready_counts():
    items = ready_load()["items"]
    opn = [i for i in items if i["status"] not in FINISHED]
    return len(opn), sum(1 for i in opn if i["priority"] == "P0"), len(items)


def render_ready():
    """Third page: everything still needed before real users get the app. Fed by `release add/set/note`."""
    r = ready_load()
    e = html.escape
    items = r["items"]
    opn = [i for i in items if i["status"] not in FINISHED]
    p0 = [i for i in opn if i["priority"] == "P0"]
    pct = int(100 * (len(items) - len(opn)) / len(items)) if items else 0
    order = {"P0": 0, "P1": 1, "P2": 2}
    st_order = {"blocked": 0, "in-progress": 1, "open": 2, "coded": 3, "tested": 4, "done": 5}
    chips = "".join(f'<span class="chip"><b>{sum(1 for i in opn if i["area"] == a)}</b> {a}</span>' for a in AREAS)
    counts = "".join(f'<span class="chip"><span class="b {st}">{st}</span> <b>{sum(1 for i in items if i["status"] == st)}</b></span>' for st in STATUSES)
    legend = "".join(f'<li><span class="b {st}">{st}</span> {e(MEANING[st])}</li>' for st in STATUSES)
    kinds = "".join(f'<li><span class="k {k}">{v}</span> {m}</li>' for (k, v), m in zip(KINDS.items(), ("something to build or fix in the code", "a choice only you can make", "something a person has to run or check by hand", "a legal, release or website task, not code")))
    sections = ""
    for area in AREAS:
        rows_ = sorted((i for i in items if i["area"] == area), key=lambda i: (st_order[i["status"]], order[i["priority"]], i["id"]))
        if not rows_:
            continue
        body = ""
        for i in rows_:
            links = "".join(f' <a class="xl" href="{l["href"]}">{e(l["label"])}</a>' for l in i.get("links", []))
            notes = "".join(f"<li>{e(n)}</li>" for n in i.get("notes", []))
            det = i.get("detail", "")
            lines = ""
            if det:
                import re as _re
                parts = _re.split(r"\s*(Probable solution:|Other options:|Suggested:|Today:)\s*", det)
                if len(parts) > 1:
                    pre = parts[0].replace("Decision needed.", "").strip()
                    lines = (f"<p class=lead>{e(pre)}</p>" if pre else "")
                    for k in range(1, len(parts) - 1, 2):
                        lines += f"<p class=ln><b>{e(parts[k].rstrip(':'))}</b> {e(parts[k + 1])}</p>"
                else:
                    lines = f"<p class=ln>{e(det)}</p>"
            tech = f"<details class=tech><summary>Technical details</summary><p class=muted>{e(i['tech'])}</p></details>" if i.get("tech") else ""
            body += (f'<tr class="{i["status"]}" id="{e(i["id"])}"><td>{e(i["id"])}</td><td><span class="pr {i["priority"]}">{i["priority"]}</span></td>'
                     f'<td><b>{e(i["title"])}</b>{lines}{tech}'
                     f'{"<ul class=notes>"+notes+"</ul>" if notes else ""}'
                     f'<div class="muted small">{e(i.get("source", ""))}{links}</div></td>'
                     f'<td><span class="b {i["status"]}" title="{e(MEANING[i["status"]])}">{i["status"]}</span><br><span class="k {i.get("kind", "code")}">{KINDS[i.get("kind", "code")]}</span></td><td class="muted small">{e(i["updated"][:10])}</td></tr>')
        done = sum(1 for i in rows_ if i["status"] in FINISHED)
        sections += (f'<section class="card"><h2>{area} <span class="muted small">{done}/{len(rows_)} finished</span></h2>'
                     f'<table><tr><th>ID</th><th>Pri</th><th>What</th><th>Status</th><th>Updated</th></tr>{body}</table></section>')
    return f'''<section class="card {"passed" if not opn else "failed" if p0 else "testing"}"><h2>Release ready <span class="b {"passed" if not opn else "failed" if p0 else "testing"}">{"ready" if not opn else f"{len(opn)} to finish"}</span></h2>
<p class="muted">Everything still needed before real users get FilePorter, from the backend, the frontend, the release process and legal. Add items with <code>scripts/phase_status.sh release add</code>; they appear here and in the banners on the other pages.</p>
<div class="bar"><i style="width:{pct}%"></i></div>
<p class="muted">{len(items) - len(opn)}/{len(items)} finished (tested or done) &middot; <b>{len(p0)} P0 blocker{"s" if len(p0) != 1 else ""}</b> not finished &middot; updated {e(r["updated"])}</p>
<div class="chips">{counts}</div>
<div class="chips">{chips}</div>
<details open><summary><b>What the badges mean</b></summary><ul class="legend">{legend}</ul><p class="muted small">Type badge under each status:</p><ul class="legend">{kinds}</ul></details>
<p class="muted small">P0 blocks shipping. P1 should be done before launch. P2 can follow. Testing items are planned for later but listed so they are not forgotten.</p></section>{sections or "<section class=card><p class=muted>Nothing listed yet.</p></section>"}'''


def render(d):
    def badge(s):
        return f'<span class="b {s}">{s}</span>'
    total_tasks = sum(len(p["tasks"]) for p in d["phases"] if p["status"] != "on-hold")
    done_tasks = sum(sum(t["done"] for t in p["tasks"]) for p in d["phases"] if p["status"] != "on-hold")
    passed = sum(p["status"] == "passed" for p in d["phases"])
    live = sum(p["status"] != "on-hold" for p in d["phases"])
    pct = int(100 * done_tasks / total_tasks) if total_tasks else 0
    hold = " ".join(f'Phase {q["id"]} ({q["title"]}) is on hold.' for q in d["phases"] if q["status"] == "on-hold")
    cards = []
    locked_shown = False
    for p in d["phases"]:
        e = html.escape
        gate = ""
        if p["status"] == "not-started" and not gate_ok(d, p["id"]):
            blk = next((q["id"] for q in d["phases"] if q["id"] < p["id"] and q["status"] not in ("on-hold", "passed")), None)
            gate = f'<p class="gate">Locked until Phase {blk} passes.</p>'
        passed_phase = p["status"] == "passed"
        def tb(flag, manual=False):
            if manual:
                st = "tested" if flag else "open"
            else:
                st = ("tested" if passed_phase else "coded") if flag else "open"
            return f'<span class="b {st}" title="{e(MEANING[st])}">{st}</span>'
        tasks = "".join(f'<li class="{"ok" if t["done"] else ""}">{"&#9745;" if t["done"] else "&#9744;"} {tb(t["done"])} {e(t["text"])}</li>' for t in p["tasks"])
        manual = "".join(f'<li class="{"ok" if m["done"] else ""}">{"&#9745;" if m["done"] else "&#9744;"} {tb(m["done"], True)} <span class="k manual">Manual check</span> {e(m["text"])}</li>' for m in p["manual"])
        rows = ""
        for r in p.get("latest", []):
            rows += (f'<tr><td>{e(r["name"])}</td><td class="{"ok" if r["ok"] else "bad"}">{"PASS" if r["ok"] else "FAIL"}</td>'
                     f'<td>{r["passed"]}</td><td>{r["failed"]}</td><td>{r["ignored"]}</td><td>{r["secs"]}s</td></tr>')
        tests = (f'<table><tr><th>Check</th><th>Result</th><th>Pass</th><th>Fail</th><th>Ign</th><th>Time</th></tr>{rows}</table>'
                 f'<p class="muted">Last run {e(p.get("last_run", "-"))}</p>') if rows else '<p class="muted">No test run yet.</p>'
        hist = "".join(f'<li>{e(h["at"])}: {"PASS" if h["ok"] else "FAIL"} ({h["passed"]} tests passed, {h["failed"]} failed)</li>' for h in reversed(p["runs"][-8:]))
        notes = "".join(f"<li>{e(x)}</li>" for x in p.get("issues", []))
        cards.append(f'''<section class="card {p["status"]}" id="phase-{p["id"]}"><h2>Phase {p["id"]}: {e(p["title"])} {badge(p["status"])}</h2>{gate}
<p class="muted">{e(p["goal"])}</p>
<h3>Implementation ({sum(t["done"] for t in p["tasks"])}/{len(p["tasks"])})</h3><ul>{tasks or "<li class='muted'>none</li>"}</ul>
<h3>Tests</h3>{tests}
<h3>Exit criteria (manual)</h3><ul>{manual or "<li class='muted'>none</li>"}</ul>
{"<h3>Known issues</h3><ul>"+notes+"</ul>" if notes else ""}
{"<details><summary>Run history</summary><ul>"+hist+"</ul></details>" if hist else ""}</section>''')
    PAGE.write_text(f'''<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><title>Junk revamp: phase status</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
body{{font:15px/1.5 system-ui,sans-serif;margin:0;background:#f6f7f9;color:#1c2330}}
main{{max-width:980px;margin:0 auto;padding:24px}}
h1{{margin:0 0 4px}} h2{{font-size:18px;margin:0 0 4px}} h3{{font-size:13px;text-transform:none;margin:14px 0 4px;color:#46506a}}
.muted{{color:#6b7488;margin:2px 0}} .bar{{height:10px;background:#dde1ea;border-radius:6px;overflow:hidden;margin:10px 0}}
.bar i{{display:block;height:100%;background:#2f7d4f;width:{pct}%}}
.card{{background:#fff;border:1px solid #dde1ea;border-left:5px solid #b9c0cf;border-radius:8px;padding:14px 18px;margin:14px 0}}
.card.passed{{border-left-color:#2f7d4f}} .card.failed{{border-left-color:#b3261e}} .card.in-progress,.card.testing{{border-left-color:#c98a00}} .card.on-hold{{opacity:.6}}
.b{{font-size:12px;padding:2px 8px;border-radius:10px;background:#e8ebf2;margin-left:8px;font-weight:500}}
.b.passed{{background:#d9f0e1;color:#1d5c37}} .b.failed{{background:#fadad7;color:#8a1b14}} .b.in-progress,.b.testing{{background:#fff0c9;color:#7a5600}} .b.on-hold{{background:#e8ebf2}}
ul{{margin:0;padding-left:0;list-style:none}} li.ok{{color:#1d5c37}}
table{{border-collapse:collapse;width:100%;font-size:13px}} td,th{{border-bottom:1px solid #eceff4;padding:4px 8px;text-align:left}}
.tabs{{display:flex;gap:6px;margin:0 0 14px}} .tabs a{{padding:6px 14px;border-radius:8px;background:#e8ebf2;color:#1c2330;text-decoration:none;font-size:14px}} .tabs a.on{{background:#1c2330;color:#fff}}
p.ln{{margin:4px 0;color:#2b3447}} p.lead{{margin:4px 0;color:#46506a}} details.tech{{margin-top:4px;font-size:12px}} details.tech summary{{cursor:pointer;color:#6b7488}}
code{{font-size:12px;background:#eef0f5;padding:1px 4px;border-radius:4px}} [hidden]{{display:none}}
.cnt{{background:#b3261e;color:#fff;border-radius:9px;padding:0 6px;font-size:11px;margin-left:4px}} .banner{{margin:0 0 10px;font-size:13px}} .banner a{{color:#8a1b14}}
.chips{{display:flex;gap:8px;flex-wrap:wrap;margin:8px 0}} .chip{{background:#eef0f5;border-radius:12px;padding:2px 10px;font-size:13px}}
.pr{{font-size:11px;font-weight:600;padding:1px 6px;border-radius:6px;background:#e8ebf2}} .pr.P0{{background:#fadad7;color:#8a1b14}} .pr.P1{{background:#fff0c9;color:#7a5600}}
.b.open{{background:#e8ebf2}} .b.coded{{background:#dfe9ff;color:#1c3f8f}} .b.tested{{background:#d9f0e1;color:#1d5c37}} .b.done{{background:#eef0f4;color:#46506a}} .k{{display:inline-block;margin-top:3px;padding:1px 7px;border-radius:9px;font-size:11px;border:1px solid #cfd5e3;color:#46506a;background:#fff}} .k.decision{{border-color:#e0b34a;color:#7a5600}} .k.manual{{border-color:#9db4ee;color:#1c3f8f}} .k.paperwork{{border-color:#c9a7e6;color:#5a2a82}} ul.legend{{list-style:none;margin:6px 0;padding:0;font-size:13px}} ul.legend li{{margin:3px 0}} .b.blocked{{background:#fadad7;color:#8a1b14}} tr.done td,tr.tested td{{opacity:.6}} .small{{font-size:12px}} .xl{{margin-left:8px}} ul.notes{{margin:4px 0 0 14px;list-style:disc;font-size:12px;color:#46506a}}
td.ok{{color:#1d5c37;font-weight:600}} td.bad{{color:#b3261e;font-weight:600}} .gate{{color:#8a1b14;margin:2px 0}}
</style></head><body><main>
<nav class="tabs"><a href="#backend" id="t-backend">Backend phases</a><a href="#ui" id="t-ui">UI implementation</a><a href="#ready" id="t-ready">Release ready <span class="cnt">{ready_counts()[0]}</span></a></nav>
<p class="banner"><a href="#ready">Release ready: {ready_counts()[0]} to finish, {ready_counts()[1]} P0 blocker(s) &rarr;</a></p>
<div id="page-backend" class="page">
<h1>Junk &amp; app-cache revamp: phase status</h1>
<p class="muted">Updated {html.escape(d["updated"])} &middot; {passed}/{live} phases passed &middot; {done_tasks}/{total_tasks} tasks done &middot; a phase starts only after the previous one is PASSED. {hold}</p>
<p><a href="junk-revamp-decisions.html"><b>Decisions and reviews needed &rarr;</b></a> <span class="muted">all 17 decided; plain-words issues, options and what was chosen.</span></p>
<p><a href="ui-changes-to-review.html"><b>UI changes to review (plain words) &rarr;</b></a> <span class="muted">16 suggested screen changes; approve, change or skip each.</span></p>
<p><a href="ui-recommendation-protected-paths.html"><b>UI recommendation: protected files and folders &rarr;</b></a> <span class="muted">what the Settings screen should offer; backend done.</span></p>
<div class="bar"><i></i></div>
{"".join(cards)}
</div>
<div id="page-ui" class="page">
<h1>Junk &amp; app-cache revamp: UI implementation</h1>
{render_ui()}
</div>
<div id="page-ready" class="page">
<h1>Junk &amp; app-cache revamp: release ready</h1>
{render_ready()}
</div>
<script>
const show=()=>{{const h=location.hash;const page=h==="#ui"?"ui":(h==="#ready"||/^#R-/.test(h))?"ready":"backend";
for(const k of ["backend","ui","ready"]){{document.getElementById("page-"+k).hidden=k!==page;document.getElementById("t-"+k).className=k===page?"on":"";}}
if(/^#(R-|phase-)/.test(h)){{const el=document.getElementById(h.slice(1));if(el)el.scrollIntoView();}}}};
addEventListener("hashchange",show);show();
</script>
</main></body></html>''')


def release_cli(a):
    r = ready_load()
    if not a or a[0] == "list":
        area = a[1] if len(a) > 1 else None
        for i in r["items"]:
            if i["status"] not in FINISHED and (not area or i["area"].lower() == area.lower()):
                print(f'{i["id"]} {i["priority"]} {i["status"]:<11} {i["area"]:<9} {i["title"]}')
        return
    if a[0] == "add":
        if len(a) < 4 or a[1] not in AREAS or a[2] not in ("P0", "P1", "P2"):
            sys.exit('usage: release add AREA(' + "|".join(AREAS) + ') PRIORITY(P0|P1|P2) "title" ["detail"] ["source"]')
        n = 1 + max([int(i["id"].split("-")[1]) for i in r["items"]] or [0])
        r["items"].append({"id": f"R-{n:03d}", "area": a[1], "priority": a[2], "title": a[3], "detail": a[4] if len(a) > 4 else "",
                           "source": a[5] if len(a) > 5 else "", "status": "open", "added": now(), "updated": now(), "notes": [], "links": []})
        ready_save(r)
        return print(f"Added R-{n:03d}")
    item = next((i for i in r["items"] if i["id"] == (a[1] if len(a) > 1 else "")), None)
    if a[0] not in ("set", "note", "kind") or not item or len(a) < 3:
        sys.exit('usage: release set ID ' + "|".join(STATUSES) + '  |  release kind ID ' + "|".join(KINDS) + '  |  release note ID "text"')
    if a[0] == "set":
        if a[2] not in STATUSES:
            sys.exit("status must be one of: " + ", ".join(STATUSES))
        item["status"] = a[2]
    elif a[0] == "kind":
        if a[2] not in KINDS:
            sys.exit("kind must be one of: " + ", ".join(KINDS))
        item["kind"] = a[2]
    else:
        item.setdefault("notes", []).append(f'{now()[:10]}: {a[2]}')
    item["updated"] = now()
    ready_save(r)
    print(f'{item["id"]}: {item["status"]}')


def main():
    a = sys.argv[1:]
    d = load()
    if not a or a[0] == "render":
        return save(d)
    if a[0] == "release":
        return release_cli(a[1:])
    cmd, n = a[0], int(a[1])
    p = phase(d, n)
    if cmd == "start":
        if p["status"] == "on-hold":
            sys.exit(f"Phase {n} is on hold.")
        if not gate_ok(d, n):
            sys.exit(f"Refused: an earlier phase is not passed.")
        p["status"] = "in-progress"
    elif cmd in ("task", "manual"):
        if not gate_ok(d, n):
            sys.exit("Refused: an earlier phase is not passed.")
        lst = p["tasks"] if cmd == "task" else p["manual"]
        lst[int(a[2])]["done"] = not (len(a) > 3 and a[3] == "undo")
    elif cmd == "test":
        if not gate_ok(d, n):
            sys.exit("Refused: an earlier phase is not passed.")
        p["status"] = "testing"; save(d)
        res = run_tests(d, n)
        p["latest"] = res; p["last_run"] = now()
        ok = all(r["ok"] for r in res)
        p["runs"].append({"at": now(), "ok": ok, "passed": sum(r["passed"] for r in res), "failed": sum(r["failed"] for r in res)})
        complete = all(t["done"] for t in p["tasks"]) and all(m["done"] for m in p["manual"])
        p["status"] = "passed" if ok and complete else ("failed" if not ok else "in-progress")
        for r in res:
            print(("PASS " if r["ok"] else "FAIL ") + r["name"], f'{r["passed"]}p/{r["failed"]}f/{r["ignored"]}i', f'{r["secs"]}s')
            if not r["ok"]:
                print(r["tail"])
        if ok and not complete:
            print("Tests pass, but tasks/manual criteria are unchecked: phase not marked passed.")
    save(d)
    print(f"Phase {n}: {p['status']}")


main()
