/*
 * FilePorter end-to-end click-through.
 *
 * Injected into the real app by the e2e build (src-tauri/src/e2e.rs) and run
 * by e2e/run.mjs. It clicks through the interface the way a person would:
 * real buttons, real backend, real files in a test folder. Native pickers
 * return the test folder; "Trash" is a test folder; nothing outside the test
 * folders is touched.
 *
 * Roles (window.__FP_E2E__.role):
 * - "main": every screen and button; reports with the `e2e://report` event.
 * - "peer": a second computer for sharing: approves pairing and accepts the
 *   first incoming transfer, declines the second.
 */
(() => {
  if (window.__FP_E2E_STARTED__) return;
  window.__FP_E2E_STARTED__ = true;

  const CFG = window.__FP_E2E__ || {};
  // Animations are paused while a window is hidden behind others, which
  // would leave screens half faded in: turn them off for the test.
  const still = document.createElement("style");
  still.textContent = "*,*::before,*::after{animation-duration:0s!important;animation-delay:0s!important;transition-duration:0s!important;transition-delay:0s!important}";
  document.documentElement.appendChild(still);
  const T = window.__TAURI_INTERNALS__;
  const realInvoke = (cmd, args) => T.invoke(cmd, args);
  const emit = (event, payload) => realInvoke("plugin:event|emit", { event, payload });
  const log = (msg) => emit("e2e://log", `[${CFG.role}] ${msg}`).catch(() => {});

  // ------------------------------------------------------------ recording
  const errors = [];
  const origError = console.error.bind(console);
  console.error = (...a) => {
    errors.push(a.map((x) => (x instanceof Error ? x.message : typeof x === "object" ? safeJson(x) : String(x))).join(" "));
    origError(...a);
  };
  window.addEventListener("error", (e) => errors.push(`Uncaught: ${e.message}`));
  window.addEventListener("unhandledrejection", (e) => errors.push(`Unhandled rejection: ${e.reason && (e.reason.message || safeJson(e.reason))}`));
  function safeJson(x) { try { return JSON.stringify(x); } catch { return String(x); } }

  // Backend commands are counted by the app itself (e2e feature) and added to the report.


  // ---------------------------------------------------------------- DOM
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const norm = (s) => (s || "").replace(/\s+/g, " ").trim();
  const vis = (el) => !!el && el.isConnected && el.getClientRects().length > 0 && !el.closest("[hidden],[inert]");
  const all = (sel, root = document) => [...root.querySelectorAll(sel)].filter(vis);
  const one = (sel, root = document) => all(sel, root)[0] || null;
  const label = (b) => norm(b.getAttribute("aria-label") || b.textContent || b.title || "");
  /** Labels with counts and names folded, so "Review 3 for Trash…" is one button. */
  const FILE = /\.(pdf|docx?|txt|png|jpe?g|zip|mp[34]|bin|py|js|json|csv)/i;
  const keyOf = (l) => {
    l = l.replace(/Selected$/, "");
    if (/^💻/.test(l)) return "‹device card›";
    if (/^(Documents|Images|Videos|Audio|Archives|Code|Other)\d/.test(l)) return "‹category card›";
    let k = l.replace(/^(Review|Details for|More actions for) (.+)$/i, (m, a, f) => (FILE.test(f) || !f.includes(" ") || /^(this device|[A-Za-z0-9 .'-]+)$/.test(f) ? `${a} ‹item›` : m));
    if (k === l && FILE.test(l) && !/^Review \d|^Show in /.test(l)) k = "‹file card›";
    return k.replace(/\d[\d,.]*\s*(KB|MB|GB|B|bytes)?/g, "#").replace(/E2E Peer|E2E Main|MacBook Air|Office Laptop/g, "‹device›").slice(0, 80);
  };
  /** The sidebar's own active-item label: the one indicator that works on every screen, including
   * Overview (whose own heading is a dynamic greeting, not a fixed ".phead h1"). Falls back to the
   * generic page heading for anything not reflected in the sidebar (e.g. a dialog-driven sub-view). */
  const page = () => norm(document.querySelector("nav.side button.nav.on .lbl")?.textContent)
    || norm(document.querySelector(".phead h1")?.textContent) || "?";
  /** Where a button is: the suggestions pop-up and file-view toolbar count as their own screens. */
  const screenOf = (b) =>
    b.closest(".file-view-toolbar") ? "File lists (every screen)" : b.closest("dialog.suggestions-popup") ? "Suggestions pop-up" : page();
  /** The open dialog, if any (popups, confirmations, pairing). */
  const dialog = () => [...document.querySelectorAll("dialog[open], .scrim.on .modal, [role=dialog]")].filter(vis).pop() || null;

  function findButton(match, root = document) {
    const ok = typeof match === "string" ? (l) => l === match || l.startsWith(match) : (l) => match.test(l);
    return all("button", root).find((b) => ok(label(b))) || null;
  }

  async function until(fn, what, ms = 20000) {
    const end = Date.now() + ms;
    let err;
    while (Date.now() < end) {
      try { const v = await fn(); if (v) return v; } catch (e) { err = e; }
      await sleep(120);
    }
    throw new Error(`Timed out waiting for ${what}${err ? ` (${err.message})` : ""}`);
  }

  // What was seen and what was clicked, per screen.
  const seen = new Map();
  const clicked = new Map();
  const take = (m, k, l) => { if (!m.has(k)) m.set(k, l); };
  const enabledSeen = new Set();
  const skipped = new Set();
  document.addEventListener("click", (e) => {
    const b = e.target instanceof Element && e.target.closest("button");
    if (b) take(clicked, `${screenOf(b)} › ${keyOf(label(b)) || "(icon)"}`, label(b));
  }, true);
  function inventory() {
    for (const b of all("button")) {
      if (b.closest("nav.side, .sidefoot")) continue;
      const k = `${screenOf(b)} › ${keyOf(label(b)) || "(icon)"}`;
      take(seen, k, label(b));
      if (!b.disabled) enabledSeen.add(k);
    }
  }
  setInterval(inventory, 400);

  async function click(match, { root, timeout = 20000 } = {}) {
    const b = await until(() => {
      const r = typeof root === "function" ? root() : root;
      if (root && !r) return null; // wait for the dialog to open
      const x = findButton(match, r || document);
      return x && !x.disabled ? x : null;
    }, `the “${match}” button`, timeout);
    b.scrollIntoView({ block: "center" });
    b.click();
    await sleep(250);
    return b;
  }

  function setValue(el, v) {
    const proto = el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value").set.call(el, v);
    el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? "change" : "input", { bubbles: true }));
  }
  async function fill(sel, v) {
    const el = await until(() => one(sel), sel);
    setValue(el, v);
    await sleep(150);
    return el;
  }
  async function choose(sel, optionText) {
    const el = await until(() => one(sel), sel);
    const opt = await until(() => [...el.options].find((o) => (typeof optionText === "string" ? norm(o.textContent) === optionText || o.value === optionText : optionText.test(o.textContent))), `option “${optionText}” in ${sel}`);
    setValue(el, opt.value);
    await sleep(200);
    return el;
  }

  async function go(name) {
    if (page() === name) return;
    const b = await until(() => findButton(name, document.querySelector("nav.side")), `sidebar item ${name}`);
    b.click();
    await sleep(300);
    const unsaved = one("dialog.unsaved-dialog[open]");
    if (unsaved) { findButton("Discard Changes", unsaved)?.click(); await sleep(300); }
    await until(() => page() === name, `the ${name} screen`, 8000);
    await sleep(400);
  }

  function key(k, mods = {}) {
    const mac = navigator.platform.toLowerCase().includes("mac");
    const init = { key: k, bubbles: true, cancelable: true, metaKey: mac && mods.cmd, ctrlKey: !mac && mods.cmd };
    (document.activeElement || document.body).dispatchEvent(new KeyboardEvent("keydown", init));
  }

  const text = () => norm(document.querySelector("main")?.innerText);
  const errBanners = () => all(".banner.err, .op-banner.err, .scn-note.err, .nd-form-error").map((b) => norm(b.textContent)).filter(Boolean);

  // --------------------------------------------------------------- steps
  const results = [];
  let shotN = 0;
  async function shot(name) {
    if (!CFG.shots) return null;
    const id = `${String(++shotN).padStart(3, "0")}-${name}`.toLowerCase().replace(/[^a-z0-9-]+/g, "-").slice(0, 70);
    await sleep(250);
    await emit("e2e://shot", id);
    await sleep(900);
    return `${id}.jpg`;
  }

  async function step(area, name, fn, { expectError = false } = {}) {
    const e0 = errors.length, t0 = performance.now();
    let status = "pass", detail = "";
    try {
      const note = await fn();
      if (typeof note === "string") detail = note;
    } catch (e) {
      status = "fail";
      detail = String((e && e.message) || e);
    }
    await sleep(250);
    const banners = errBanners();
    if (status === "pass" && banners.length && !expectError) { status = "fail"; detail = `Error shown: ${banners.join(" | ")}`; }
    const newErrors = errors.slice(e0);
    if (status === "pass" && newErrors.length && !expectError) { status = "warn"; detail = `Console error: ${newErrors.join(" | ")}`.slice(0, 500); }
    const image = await shot(`${area}-${name}`);
    results.push({ area, name, status, detail, ms: Math.round(performance.now() - t0), shot: image, page: page() });
    log(`${status.toUpperCase().padEnd(4)} ${area} › ${name}${detail ? ` — ${detail}` : ""}`);
    if (status === "fail") await recover();
    return status !== "fail";
  }

  /** After a failure: close dialogs so the next step starts clean. */
  async function recover() {
    for (let i = 0; i < 3; i++) {
      const d = dialog();
      if (!d) break;
      const b = findButton(/^(Cancel|Close|Close suggestions|Back|Decline)$/, d);
      if (b && !b.disabled) b.click(); else document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
      await sleep(400);
    }
  }

  /**
   * Click every remaining enabled button on the screen that the flows above
   * didn't, except the ones listed in `skip` (destructive ones that are tested
   * on purpose elsewhere). Each click is checked for errors, then dialogs are
   * closed and the screen reopened.
   */
  async function sweep(screen, skip = []) {
    await go(screen);
    const done = new Set();
    for (let round = 0; round < 40; round++) {
      inventory();
      const next = all("button", document.querySelector("main"))
        .concat(dialog() ? all("button", dialog()) : [])
        .find((b) => {
          const k = `${screenOf(b)} › ${keyOf(label(b)) || "(icon)"}`;
          if (b.disabled || clicked.has(k) || done.has(k)) return false;
          if (skip.some((s) => (typeof s === "string" ? label(b).startsWith(s) : s.test(label(b))))) { skipped.add(k); return false; }
          return true;
        });
      if (!next) break;
      const l = label(next);
      done.add(`${screenOf(next)} › ${keyOf(l) || "(icon)"}`);
      await step(screen, `Sweep: “${l.slice(0, 60) || "(icon button)"}”`, async () => {
        next.scrollIntoView({ block: "center" });
        next.click();
        await sleep(700);
        const where = page();
        await recover();
        const discard = screen === "Settings" && findButton(/^(Discard|Discard Changes)$/);
        if (discard && !discard.disabled) { discard.click(); await sleep(300); }
        if (page() !== screen) { const w = page(); await go(screen); return `opened ${w}`; }
        return where === screen ? "" : `opened ${where}`;
      });
    }
  }

  // ------------------------------------------------------------ the peer
  async function runPeer() {
    await until(() => document.querySelector(".brand-version"), "the app to start", 60000);
    await go("Settings");
    await click(/^General/, { root: () => one(".settings-nav") });
    await fill("#device-name", CFG.deviceName || "E2E Peer");
    await click(/^(Save changes|Save Changes)$/);
    await sleep(800);
    await go("Transfers");
    await click("Incoming", { root: () => one(".xfer-tabs") }).catch(() => {});
    log("ready");
    let incoming = 0;
    for (;;) {
      const codes = findButton("Codes match");
      if (codes && !codes.disabled) { codes.click(); log("approved pairing"); await sleep(800); }
      const cont = findButton("Continue", dialog() || document);
      if (cont && dialog()) { cont.click(); log("resolved a conflict"); }
      if (page() !== "Transfers" && !dialog()) await go("Transfers").catch(() => {});
      if (page() === "Transfers") await click("Incoming", { root: () => one(".xfer-tabs") }).catch(() => {});
      const accept = findButton("Accept");
      if (accept && !accept.disabled) {
        incoming++;
        if (incoming % 2 === 1) { accept.click(); log(`accepted transfer ${incoming}`); }
        else { const d = findButton("Decline"); if (d) { d.click(); log(`declined transfer ${incoming}`); } }
        await sleep(1500);
      }
      await sleep(300);
    }
  }

  // ------------------------------------------------------------ the main run
  async function runMain() {
    const started = new Date().toISOString();
    const FOLDER = CFG.folderName;
    const RULE = CFG.demo ? "Receipts to Finance" : "E2E receipts";

    await step("Start", "App opens on Overview", async () => {
      await until(() => document.querySelector(".brand-version"), "the app to connect to its backend", 60000);
      await until(() => page() === "Overview", "the Overview screen");
      if (document.querySelector(".topbar")) throw new Error("The developer top bar is still shown.");
      if (/Development|Screen notes|prototype|mock data/i.test(document.body.innerText)) throw new Error("Developer text is visible.");
      if (/Storage Analytics|AI Suggestions|Document Search|QR Pairing/.test(document.querySelector("nav.side").innerText)) throw new Error("Unfinished Insights screens are in the sidebar.");
      return `version ${norm(document.querySelector(".brand-version").textContent)}`;
    });

    await step("Start", "Sidebar collapses and expands", async () => {
      await click("Collapse sidebar", { root: document.querySelector(".sidefoot") });
      await until(() => document.querySelector(".sidewrap.collapsed"), "a collapsed sidebar");
      await click("Expand sidebar", { root: document.querySelector(".sidefoot") });
      await until(() => !document.querySelector(".sidewrap.collapsed"), "an expanded sidebar");
    });

    for (const name of ["Clean up", "Folder Rules", "History & Undo", "Nearby Devices", "Transfers", "Settings", "Overview"]) {
      await step("Start", `Sidebar opens ${name}`, async () => { await go(name); });
    }

    await step("Overview", "Nothing scanned yet: Choose what to scan", async () => {
      await go("Overview");
      await click("Choose what to scan");
      await until(() => page() === "Clean up", "the Clean up screen");
    });

    // ---- Settings: folder access, preferences, theme, unsaved changes
    await step("Settings", "Folder access: Add a folder adds the test folder", async () => {
      await go("Settings");
      await click(/^Folder access/, { root: () => one(".settings-nav") });
      await click("＋ Add a folder…");
      await until(() => text().includes(FOLDER), `${FOLDER} in the folder list`);
    });
    await step("Settings", "General: change name, then Save changes", async () => {
      await click(/^General/, { root: () => one(".settings-nav") });
      await fill("#device-name", CFG.deviceName || "E2E Main");
      await click(/^(Save changes|Save Changes)$/);
      await until(() => findButton(/^(Save changes|Save Changes)$/)?.disabled ?? true, "the save to finish");
    });
    await step("Settings", "Appearance: path display mode, then Discard", async () => {
      await click(/^Appearance/, { root: () => one(".settings-nav") });
      await choose("#path-mode", CFG.demo ? "friendly" : "full");
      await until(() => findButton("Discard"), "the savebar");
      await click("Discard");
      await until(() => !findButton("Discard"), "the change to be discarded");
    });
    await step("Settings", "Leaving with unsaved changes asks first (Cancel)", async () => {
      await click(/^Duplicates/, { root: () => one(".settings-nav") });
      const sel = one("#duplicate-action");
      setValue(sel, [...sel.options].find((o) => o.value !== sel.value).value);
      await sleep(200);
      findButton("Overview", document.querySelector("nav.side")).click();
      await click("Cancel", { root: () => one("dialog.unsaved-dialog[open]") });
      await sleep(300);
      if (page() !== "Settings") throw new Error("Cancel left Settings.");
      if (one("dialog.unsaved-dialog[open]")) throw new Error("The dialog stayed open.");
    });
    await step("Settings", "Leaving with unsaved changes (Discard Changes)", async () => {
      findButton("Overview", document.querySelector("nav.side")).click();
      await click("Discard Changes", { root: () => one("dialog.unsaved-dialog[open]") });
      await until(() => page() === "Overview", "Overview");
    });
    await step("Settings", "Leaving with unsaved changes (Save Changes)", async () => {
      await go("Settings");
      await click(/^Duplicates/, { root: () => one(".settings-nav") });
      const sel = one("#duplicate-action");
      setValue(sel, [...sel.options].find((o) => o.value !== sel.value).value);
      await sleep(200);
      findButton("Overview", document.querySelector("nav.side")).click();
      await click("Save Changes", { root: () => one("dialog.unsaved-dialog[open]") });
      await until(() => page() === "Overview", "Overview");
    });
    await step("Settings", "Pick a theme and save it", async () => {
      await go("Settings");
      await click(/^Appearance/, { root: () => one(".settings-nav") });
      const before = document.documentElement.dataset.theme || "";
      const radio = await until(() => all('[role=radio]').find((r) => r.getAttribute("aria-checked") === "false"), "another theme");
      radio.click();
      await click(/^(Save changes|Save Changes)$/);
      await until(() => (document.documentElement.dataset.theme || "") !== before, "the theme to change");
      return `theme ${document.documentElement.dataset.theme}`;
    });
    await step("Settings", "Theme back to the default", async () => {
      const def = all('[role=radio]').find((r) => /Default/.test(r.textContent));
      if (def && def.getAttribute("aria-checked") !== "true") { def.click(); await click(/^(Save changes|Save Changes)$/); }
    });

    // ---- Clean up: choosing a scope, indexing, browsing, searching, sorting
    await step("Scan", "Choose a folder to clean up", async () => {
      await go("Clean up");
      const chooser = one(".scope-choose");
      if (chooser) { await click("A folder"); }
      await until(() => one('input[type=search][aria-label="Search files"]') || findButton(/^Index /), "the scope to resolve", 60000);
      const index = findButton(/^Index /);
      if (index) { index.click(); }
      await until(() => one('input[type=search][aria-label="Search files"]'), "scan results", 60000);
      await until(() => all('input[aria-label^="Select "]').length > 0, "files listed");
      return `${all('input[aria-label^="Select "]').length} files shown`;
    });
    await step("Scan", "Search by name", async () => {
      await fill('input[aria-label="Search files"]', "receipt");
      await until(() => /receipt/i.test(text()), "matching files");
      await fill('input[aria-label="Search files"]', "");
    });
    await step("Scan", "Filter by type and sort", async () => {
      await choose("#scn-type", "image");
      await sleep(500);
      await choose("#scn-type", "");
      const sort = one("#scn-sort");
      for (const o of [...sort.options]) { setValue(sort, o.value); await sleep(300); }
      const dir = one(".scn-dir");
      dir.click(); await sleep(250);
      dir.click(); await sleep(250);
    });
    await step("Scan", "Info shows file details", async () => {
      await click(/^Details for /);
      await click("More info");
      await until(() => one(".file-detail-info"), "the details panel");
      const name = norm(one(".file-detail-info h3")?.textContent);
      await click("Close", { root: () => one(".file-detail-info") });
      return name;
    });
    await step("Scan", "Large view shows files as cards", async () => {
      await click("Large", { root: () => one(".file-view-toolbar") });
      await sleep(300);
      await click("Medium", { root: () => one(".file-view-toolbar") });
    });
    await step("Scan", "Show in file manager", async () => {
      // Switching view size above remounted the file list, which collapsed this row's
      // details panel (the only place the "Show in ..." button lives) back closed.
      await click(/^Details for /);
      await click(/^Show in /);
      await click(/^Details for /);
    });
    await step("Scan", "Rescan", async () => {
      await click("Rescan");
      await until(() => !findButton("Cancel scan"), "the scan to finish", 60000);
    });
    await step("Scan", "Ctrl/⌘+F focuses search", async () => {
      document.activeElement?.blur();
      key("f", { cmd: true });
      await until(() => document.activeElement?.matches('input[type="search"]'), "the search box to be focused", 5000);
    });

    // ---- Files to organise (the old Categories page, now a filter on Clean up)
    await step("Organise", "To organise shows what would move, then Apply changes", async () => {
      await go("Clean up");
      await click(/^To organise/, { root: () => one(".scn-chips") });
      await until(() => !/Updating…/.test(text()), "the organise preview to load", 30000);
      const count = findButton(/^Apply changes$/);
      if (!count) return "nothing to organise";
      await click(/^Apply changes$/);
      await click(/^Move /);
      await until(() => /completed|partial/i.test(text()), "the organise operation to finish", 60000);
      return norm(one(".op-banner.ok, .op-banner.warn")?.textContent).slice(0, 140);
    });
    await step("Organise", "Undo… opens History with the undo ready", async () => {
      const undo = findButton(/^Undo…$/);
      if (!undo) return "nothing to undo";
      undo.click();
      await until(() => page() === "History & Undo", "History");
      await click("Confirm undo");
      await until(() => /undone/i.test(text()), "the operation to show as undone", 60000);
    });

    // ---- Duplicates (now a filter on Clean up, with a generic cleanup action)
    await step("Duplicates", "Overview: Duplicate files opens the check", async () => {
      await go("Overview");
      await click(/^Duplicate files:/);
      await until(() => page() === "Clean up", "the Clean up screen");
    });
    await step("Duplicates", "Check for duplicates", async () => {
      await until(() => findButton(/^Check for duplicates$|^Check again$/) || one(".org-groups") || /No duplicate/i.test(text()), "the duplicate check", 60000);
      const again = findButton(/^Check for duplicates$|^Check again$/);
      if (again && !again.disabled) again.click();
      await until(() => one(".org-groups") || /No duplicate/i.test(text()), "duplicate results", 60000);
      return norm(one("main .scn-context, main .ov-banner")?.textContent).slice(0, 160);
    });
    await step("Duplicates", "Select the extra copies (not the kept one) and preview a move to a review folder, then Cancel", async () => {
      const rows = all(".scn-tr, [role=listitem].dupi").filter((r) => /Duplicate/.test(r.textContent) && !/Keep/.test(r.textContent));
      if (!rows.length) return "no duplicates to select";
      for (const r of rows.slice(0, 5)) one('input[type=checkbox]', r)?.click();
      await until(() => one("#scn-action"), "the action bar");
      await choose("#scn-action", "moveToFolder");
      await click(/^Preview…$/);
      await until(() => findButton(/^Confirm:|^Move /), "the move preview");
      await click("Cancel");
    });
    await step("Duplicates", "Preview a Trash removal, then confirm", async () => {
      await choose("#scn-action", "trash");
      await click(/^Preview…$/);
      await click(/^Confirm: /);
      await until(() => /completed|moved/i.test(text()), "the duplicates to be removed", 60000);
    });
    await step("Duplicates", "Undo… the removal", async () => {
      const undo = findButton(/^Undo…$/);
      if (!undo) return "nothing to undo";
      undo.click();
      await until(() => page() === "History & Undo", "History");
      await click("Confirm undo");
      await until(() => (text().match(/undone/gi) || []).length >= 1, "the removal to be undone", 60000);
    });
    await step("Duplicates", "Clear the filter", async () => {
      await go("Clean up");
      const clear = findButton(/^Clear filter$/);
      if (clear) clear.click();
    });

    // ---- Folder rules
    await step("Rules", "Create your first rule", async () => {
      await go("Folder Rules");
      await click(/^Create your first rule$|^＋ New rule$/);
      await fill("#rule-name", RULE);
      await choose("#rule-cond", /name contains/i);
      await fill('input[aria-label="Condition value"]', "receipt");
      await choose("#rule-act", "move");
      await fill('input[aria-label="Folder to move files into"]', "Finance / Receipts");
      await click("Save rule");
      await until(() => text().includes(RULE), "the new rule");
    });
    await step("Rules", "Turn the rule off and on", async () => {
      await click(new RegExp(`^(Enable|Disable) ${RULE}$`));
      await sleep(500);
      await click(new RegExp(`^(Enable|Disable) ${RULE}$`));
    });
    await step("Rules", "＋ New rule → Cancel", async () => {
      await click("＋ New rule");
      await until(() => one("#rule-name"), "the editor");
      await click("Cancel");
    });
    await step("Rules", "Edit → Cancel", async () => {
      // Edit/Delete… live in the row's "More actions" menu, not as standalone buttons.
      await click(`More actions for ${RULE}`);
      await click("Edit");
      await until(() => one("#rule-name"), "the editor");
      await click("Cancel");
    });
    await step("Rules", "Run previews and applies matching files", async () => {
      // There's no combined "Preview & apply" button: Run scans every granted folder and
      // previews automatically, then the plan card's own button applies it.
      await click("Run");
      await click(/^(Confirm: )?Move \d+ files?$/);
      await until(() => /completed/i.test(text()), "the rule to finish", 60000);
      const undo = findButton(/^Undo…$/);
      if (undo) { undo.click(); await until(() => page() === "History & Undo", "History"); await recover(); await go("Folder Rules"); }
    });
    await step("Rules", "Delete → Cancel, then Delete rule", async () => {
      await click(`More actions for ${RULE}`);
      await click("Delete…");
      await click("Cancel");
      await click(`More actions for ${RULE}`);
      await click("Delete…");
      await click("Delete rule");
      await until(() => !text().includes(RULE), "the rule to be gone");
    });

    // ---- Sharing with the second instance
    let paired = false;
    if (CFG.peer) {
      await step("Devices", "Adding a bad address shows an error", async () => {
        await go("Nearby Devices");
        await fill('.nd-field-host input', "127.0.0.1");
        await fill('.nd-field-port input', "99999");
        await click("Add device");
        await until(() => errBanners().length, "an error message");
        return errBanners()[0];
      }, { expectError: true });
      await step("Devices", "Search again", async () => { await click("Search again"); await sleep(1500); });
      await step("Devices", "Find the other computer (nearby or by address)", async () => {
        const row = () => all("li.nd-card").find((li) => new RegExp(CFG.peer.name).test(li.textContent));
        const found = await until(row, "the other computer nearby", 12000).catch(() => null);
        if (found) return "found automatically";
        await fill('.nd-field-host input', "127.0.0.1");
        await fill('.nd-field-port input', String(CFG.peer.port));
        await click("Add device");
        await until(row, "the other computer added by address");
        return "added by address";
      });
      paired = await step("Devices", "Pair → Codes match on both", async () => {
        const row = () => all("li.nd-card").find((li) => new RegExp(CFG.peer.name).test(li.textContent));
        await click("Pair", { root: row });
        await click("Codes match", { timeout: 20000 });
        await until(() => all("li.nd-card, .nd-grid li").some((li) => new RegExp(CFG.peer.name).test(li.textContent) && /Send files/.test(li.textContent)), "the device to be trusted", 30000);
      });
      if (paired) {
        await step("Send", "Send files → Choose files", async () => {
          const row = () => all("li.nd-card, .nd-grid li").find((li) => new RegExp(CFG.peer.name).test(li.textContent));
          await click("Send files", { root: row });
          await until(() => page() === "Transfers", "Transfers");
          const pick = findButton(/^Choose files/);
          pick.click();
          await until(() => /selected|item/i.test(text()), "a selection");
        });
        await step("Send", "Choose a folder → Next → device → Send (accepted)", async () => {
          await click(/^Choose (a )?folder/);
          await until(() => /selected|item/i.test(text()), "a selection");
          await click(/^Next: choose a computer/);
          await click("← Back");
          await click(/^Next: choose a computer/);
          await click(new RegExp(CFG.peer.name));
          await click(new RegExp(`^Send to ${CFG.peer.name}`));
          await until(() => /Sent to /i.test(text()), "the transfer to complete", 120000);
        });
        await step("Send", "View transfers lists it", async () => {
          await click("View transfers");
          await until(() => page() === "Transfers", "Transfers");
          await click("History", { root: () => one(".xfer-tabs") });
          await until(() => /completed/i.test(text()), "a completed transfer");
        });
        await step("Send", "Second transfer is declined → Send again", async () => {
          await click("Send", { root: () => one(".xfer-tabs") });
          const again = findButton("New transfer");
          if (again) again.click();
          await click(/^Choose files/);
          await click(/^Next: choose a computer/);
          await click(new RegExp(CFG.peer.name));
          await click(new RegExp(`^Send to ${CFG.peer.name}`));
          await until(() => /declined/i.test(text()), "the transfer to be declined", 60000);
          await click(/^Send again$/);
          await sleep(500);
          return "declined by the other computer as planned";
        });
      }
    }

    // ---- Every other button, screen by screen
    await sweep("Overview");
    await sweep("Clean up", ["Cancel scan", "Remove folder access"]);
    await step("Suggestions", "Open the assistant from the lightbulb", async () => {
      const opener = findButton(/^Open FilePorter Suggestions/);
      if (!opener) return "nothing to suggest yet";
      opener.click();
      await until(() => one("dialog.suggestions-popup[open]"), "the suggestions pop-up");
    });
    for (let round = 0; round < 40; round++) {
      const pop = one("dialog.suggestions-popup[open]");
      if (!pop) {
        const opener = findButton(/^Open FilePorter Suggestions/);
        if (!opener) break;
        opener.click();
        await sleep(500);
        continue;
      }
      const next = all("button", pop).find((b) => !b.disabled && !clicked.has(`${screenOf(b)} › ${keyOf(label(b)) || "(icon)"}`) &&
        !/^(Close suggestions|Apply \d+|Confirm and Apply|Cancel operation)/.test(label(b)));
      if (!next) break;
      const l = label(next);
      await step("Suggestions", `Click “${l.slice(0, 60)}”`, async () => { next.scrollIntoView({ block: "center" }); next.click(); await sleep(500); });
    }
    await step("Suggestions", "Close suggestions", async () => {
      const pop = one("dialog.suggestions-popup[open]");
      if (pop) { await click("Close suggestions", { root: pop }); }
      await until(() => !one("dialog.suggestions-popup[open]"), "the pop-up to close", 5000);
    });
    await sweep("Folder Rules", ["Delete"]);
    await sweep("History & Undo", ["Undo"]);
    await sweep("Transfers", ["Cancel", "Send request", "Cancel transfer"]);
    await sweep("Nearby Devices", ["Forget", "Pair", "Add device"]);
    await sweep("Settings", ["Remove", "＋ Add a folder…"]);

    if (paired) {
      await step("Devices", "Forget → Cancel, then Forget device", async () => {
        await go("Nearby Devices");
        const row = () => all("li.nd-card, .nd-grid li").find((li) => new RegExp(CFG.peer.name).test(li.textContent));
        await click("Forget", { root: row });
        await click("Cancel");
        await click("Forget", { root: row });
        await click("Forget device");
        await sleep(800);
      });
    }

    await step("Settings", "Remove folder access", async () => {
      await go("Settings");
      await click(/^Folder access/, { root: () => one(".settings-nav") });
      await click("Remove");
      await until(() => !all(".set-list-row").some((r) => r.textContent.includes(FOLDER) && findButton("Remove", r)), "the folder to be removed");
    });
    await step("Overview", "Overview after everything", async () => { await go("Overview"); });

    inventory();
    const seenList = [...seen.keys()].sort();
    const report = {
      role: "main", started, finished: new Date().toISOString(),
      platform: navigator.platform, userAgent: navigator.userAgent,
      app: norm(document.querySelector(".brand-version")?.textContent),
      results,
      buttons: seenList.map((k) => ({
        key: k, label: seen.get(k), clicked: clicked.has(k),
        status: clicked.has(k) ? "clicked" : !enabledSeen.has(k) ? "disabled" : skipped.has(k) ? "skipped" : "not clicked",
      })),
      clickedNotListed: [...clicked.keys()].filter((k) => !seen.has(k)),
      consoleErrors: errors,
    };
    await emit("e2e://report", report);
  }


  const run = CFG.role === "peer" ? runPeer : runMain;
  run().catch(async (e) => {
    log(`crashed: ${e && e.stack}`);
    if (CFG.role !== "peer") await emit("e2e://report", { role: "main", crashed: String(e && e.stack), results, consoleErrors: errors });
  });
})();
