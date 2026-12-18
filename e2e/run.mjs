#!/usr/bin/env node
// FilePorter end-to-end click-through runner.
//
//   node e2e/run.mjs --app <path to the e2e build> --out <folder> [--label macOS] [--no-peer] [--no-shots] [--demo]
//   --demo uses realistic file and device names and larger files, for product screenshots.
//
// The app must be built with `--features e2e` (see docs/production.md). The
// runner makes a throwaway test folder, starts a second instance as the
// "other computer" for sharing, starts the main instance with the
// click-through script, and writes <out>/result.json, <out>/shots/*.jpg and
// <out>/report.html. Nothing outside <out> is touched: each instance has its
// own data folder, "Trash" folder and Downloads folder.
import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";
import { writeReport } from "./report.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const opt = (name, def) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : def;
};
const flag = (name) => args.includes(`--${name}`);
const app = path.resolve(opt("app", ""));
const out = path.resolve(opt("out", path.join(os.tmpdir(), `fileporter-e2e-${Date.now()}`)));
const labelName = opt("label", { darwin: "macOS", win32: "Windows", linux: "Linux" }[process.platform] || process.platform);
const withPeer = !flag("no-peer");
const demo = flag("demo");
const NAMES = demo ? { main: "MacBook Air", peer: "Office Laptop" } : { main: "E2E Main", peer: "E2E Peer" };
const withShots = !flag("no-shots") && (process.platform === "darwin" || process.platform === "win32");
const timeoutMs = Number(opt("timeout", "900")) * 1000;
if (!fs.existsSync(app)) {
  console.error(`App not found: ${app}`);
  process.exit(2);
}

fs.rmSync(out, { recursive: true, force: true });
const dirs = {
  files: path.join(out, "work", demo ? "Downloads" : "FP-E2E"),
  main: path.join(out, "work", "main-data"),
  mainTrash: path.join(out, "work", "main-trash"),
  peer: path.join(out, "work", "peer-data"),
  peerTrash: path.join(out, "work", "peer-trash"),
  peerDownloads: path.join(out, "work", "peer-received"),
  mainDownloads: path.join(out, "work", "main-received"),
  shots: path.join(out, "shots"),
};
for (const d of Object.values(dirs)) fs.mkdirSync(d, { recursive: true });

// ------------------------------------------------------------ test files
function png(w, h, rgb) {
  const crc = (buf) => {
    let c = ~0;
    for (const b of buf) { c ^= b; for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1; }
    return ~c >>> 0;
  };
  const chunk = (type, data) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
    const td = Buffer.concat([Buffer.from(type), data]);
    const c = Buffer.alloc(4); c.writeUInt32BE(crc(td));
    return Buffer.concat([len, td, c]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0); ihdr.writeUInt32BE(h, 4); ihdr[8] = 8; ihdr[9] = 2;
  const raw = Buffer.alloc((w * 3 + 1) * h);
  for (let y = 0; y < h; y++) for (let x = 0; x < w; x++) {
    const o = y * (w * 3 + 1) + 1 + x * 3;
    raw[o] = (rgb[0] + x) & 255; raw[o + 1] = (rgb[1] + y) & 255; raw[o + 2] = rgb[2];
  }
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr), chunk("IDAT", zlib.deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
}
const pdf = (title) => Buffer.from(`%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[]/Count 0>>endobj\n% ${title}\ntrailer<</Root 1 0 R>>\n%%EOF\n`);
const DEMO_NAMES = {
  "report-2026.pdf": "Quarterly Report Q4.pdf",
  "receipt-coffee.pdf": "Receipt - Blue Tokai Coffee.pdf",
  "receipt-taxi.pdf": "Receipt - Airport Taxi.pdf",
  "notes.txt": "Meeting notes.txt",
  "holiday.png": "Goa beach.png",
  "holiday copy.png": "Goa beach copy.png",
  "sunset.png": "Sunset at Marine Drive.png",
  "song.mp3": "Podcast episode 12.mp3",
  "clip.mp4": "Product walkthrough.mp4",
  "backup.zip": "Website backup.zip",
  "script.py": "resize_photos.py",
  "installer.bin": "Brand Guidelines 2026.pdf",
  "Backup/installer.bin": "Backup/Brand Guidelines 2026.pdf",
  "Old/installer (1).bin": "Old/Brand Guidelines 2026 (1).pdf",
  "Old/old-letter.docx": "Old/Offer letter.docx",
};
const put = (rel, data, ageDays = 0) => {
  if (demo) {
    rel = DEMO_NAMES[rel] || rel;
    if (Buffer.isBuffer(data) && data.length >= 2048 && !rel.endsWith(".png")) data = Buffer.concat([data, Buffer.alloc(data.length * 40)]);
  }
  const p = path.join(dirs.files, rel);
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, data);
  if (ageDays) { const t = new Date(Date.now() - ageDays * 864e5); fs.utimesSync(p, t, t); }
};
const big = randomBytes(150 * 1024); // a 150 KB file saved three times
const photo = png(320, 200, [40, 90, 160]);
put("report-2026.pdf", pdf("Report"));
put("receipt-coffee.pdf", pdf("Receipt"));
put("receipt-taxi.pdf", pdf("Receipt 2"));
put("notes.txt", "Meeting notes\n");
put("holiday.png", photo);
put("holiday copy.png", photo);
put("sunset.png", png(256, 160, [200, 80, 30]));
put("song.mp3", randomBytes(4096));
put("clip.mp4", randomBytes(8192));
put("backup.zip", randomBytes(2048));
put("script.py", "print('hello')\n");
put("installer.bin", big);
put("Backup/installer.bin", big);
put("Old/installer (1).bin", big, 400);
put("Old/old-letter.docx", randomBytes(3000), 800);
put("Projects/web/package.json", '{"name":"web","version":"1.0.0"}\n');
put("Projects/web/src/index.js", "console.log('web')\n");
put("Projects/web/node_modules/left-pad/LICENSE", "MIT License\n".repeat(20));
put("Projects/web/node_modules/right-pad/LICENSE", "MIT License\n".repeat(20));
const fileCount = (d) => fs.readdirSync(d, { withFileTypes: true }).reduce((n, e) => n + (e.isDirectory() ? fileCount(path.join(d, e.name)) : 1), 0);
const fixtureFiles = fileCount(dirs.files);
// Best-effort: a hash mismatch (or the folder vanishing, e.g. a concurrent run sharing
// the same --out path) should show up in the report, never crash the run after a
// successful click-through just because this integrity check couldn't finish.
const fixtureHash = () => {
  if (!fs.existsSync(dirs.files)) return null;
  const h = createHash("sha256");
  const walk = (d) => {
    let entries;
    try { entries = fs.readdirSync(d, { withFileTypes: true }); } catch { return; }
    for (const e of entries.sort((a, b) => a.name.localeCompare(b.name))) {
      const p = path.join(d, e.name);
      if (e.isDirectory()) walk(p);
      else { try { h.update(path.relative(dirs.files, p) + ":" + fs.statSync(p).size + "\n"); } catch {} }
    }
  };
  walk(dirs.files);
  return h.digest("hex").slice(0, 16);
};

// ---------------------------------------------------------------- run
const script = path.join(here, "clickthrough.js");
const peerPort = 47901, mainPort = 47902;
const logLines = [];
function start(role, extra) {
  const env = {
    ...process.env,
    FILEPORTER_E2E_SCRIPT: script,
    FILEPORTER_LOG: "info",
    ...extra,
  };
  const child = spawn(app, [], { env, stdio: ["ignore", "pipe", "pipe"] });
  const onData = (buf) => {
    for (const line of buf.toString().split(/\r?\n/)) {
      if (!line.trim()) continue;
      const clean = line.replace(/\x1b\[[0-9;]*m/g, "");
      if (clean.includes("[e2e]") || /\b(ERROR|WARN)\b/.test(clean)) {
        logLines.push(`${role}: ${clean}`);
        console.log(`${role}: ${clean}`);
      }
    }
  };
  child.stdout.on("data", onData);
  child.stderr.on("data", onData);
  return child;
}

const reportFile = path.join(out, "main-report.json");
let peer = null;
if (withPeer) {
  peer = start("peer", {
    FILEPORTER_DATA_DIR: dirs.peer,
    FILEPORTER_TRASH_DIR: dirs.peerTrash,
    FILEPORTER_E2E_DOWNLOADS: dirs.peerDownloads,
    FILEPORTER_PORT: String(peerPort),
    FILEPORTER_E2E_CONFIG: JSON.stringify({ role: "peer", deviceName: NAMES.peer }),
  });
  await new Promise((r) => setTimeout(r, 6000));
}
const t0 = Date.now();
const before = fixtureHash();
const main = start("main", {
  FILEPORTER_DATA_DIR: dirs.main,
  FILEPORTER_TRASH_DIR: dirs.mainTrash,
  FILEPORTER_E2E_DOWNLOADS: dirs.mainDownloads,
  FILEPORTER_PORT: String(mainPort),
  FILEPORTER_E2E_PICK: dirs.files,
  FILEPORTER_E2E_REPORT: reportFile,
  ...(withShots ? { FILEPORTER_E2E_SHOTS: dirs.shots } : {}),
  FILEPORTER_E2E_CONFIG: JSON.stringify({
    role: "main", demo, deviceName: NAMES.main, folderName: path.basename(dirs.files), shots: withShots,
    peer: withPeer ? { name: NAMES.peer, port: peerPort } : null,
  }),
});
const exited = new Promise((r) => main.on("exit", (code) => r(code)));
const timedOut = new Promise((r) => setTimeout(() => r("timeout"), timeoutMs));
const outcome = await Promise.race([exited, timedOut]);
if (outcome === "timeout") main.kill();
if (peer) peer.kill();
await new Promise((r) => setTimeout(r, 1500));

let report;
try {
  report = JSON.parse(fs.readFileSync(reportFile, "utf8"));
} catch {
  report = { crashed: outcome === "timeout" ? `No report after ${timeoutMs / 1000} s.` : `The app exited (${outcome}) without a report.`, results: [] };
}
const received = fs.existsSync(dirs.peerDownloads) ? fileCount(dirs.peerDownloads) : 0;
const result = {
  label: labelName,
  os: `${os.type()} ${os.release()} (${os.arch()})`,
  host: process.platform,
  app: path.basename(app),
  durationS: Math.round((Date.now() - t0) / 1000),
  fixture: { files: fixtureFiles, before, after: fixtureHash() },
  peer: withPeer ? { receivedFiles: received } : null,
  log: logLines,
  ...report,
};
fs.writeFileSync(path.join(out, "result.json"), JSON.stringify(result, null, 2));
fs.rmSync(path.join(out, "work"), { recursive: true, force: true });
const html = writeReport([{ dir: out, result }], path.join(out, "report.html"));
const fails = (result.results || []).filter((r) => r.status === "fail").length + (result.crashed ? 1 : 0);
console.log(`\n${labelName}: ${(result.results || []).length} steps, ${fails} failed. Report: ${html}`);
process.exit(fails ? 1 : 0);
