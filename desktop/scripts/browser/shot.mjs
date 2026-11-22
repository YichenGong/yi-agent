// Screenshot CLI for the desktop UI. No system capture, no Tauri: it drives a
// headless Chrome over CDP, the same way the *-check.mjs regressions do.
//
// Run: cd desktop && npm run shot -- --page session-view --out /path/x.png
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const repoRoot = resolve(root, "..");

// Each fixture exposes its own state hook under a different global name; that
// asymmetry is upstream and not ours to unify. `--probe` text is passed through
// verbatim, so the caller writes `probe.select('B')` / `displayProbe.focus(3)`.
const PAGES = {
  "session-view": "/scripts/browser/session-view.html",
  "transcript-window": "/scripts/browser/transcript-window.html",
  "stream-live": "/scripts/browser/stream-live.html",
  "subagent-trace": "/scripts/browser/subagent-trace.html",
  "session-completeness": "/scripts/browser/session-completeness.html",
};

const USAGE = `Usage: npm run shot -- (--page <name> | --url <url>) [options]

  --page <name>        One of: ${Object.keys(PAGES).join(", ")}
  --url <url>          Screenshot any reachable URL instead
  --probe <js>         Expression to run before capture; repeatable
  --selector <css>     Capture only this element
  --viewport <WxH>     Default 1280x800; comma-separated for several
  --full-page          Capture the whole scrollable content
  --wait-for <css>     Also require this selector before capturing
  --settle <ms>        Extra wait after ready (default 250)
  --out <path>         Override output path (single pass only)
  --allow-blank        Accept an image that is a single flat colour
  --help               Show this text`;

export function parseArgs(argv) {
  const opts = {
    target: null,
    probes: [],
    selector: null,
    viewports: [{ w: 1280, h: 800 }],
    fullPage: false,
    waitFor: null,
    settleMs: 250,
    out: null,
    allowBlank: false,
    help: false,
  };
  const viewports = [];
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const need = () => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${arg} requires a value`);
      return value;
    };
    switch (arg) {
      case "--page": {
        const name = need();
        // `Object.hasOwn`, not `name in PAGES`: `in` walks the prototype chain, so
        // `--page constructor` / `__proto__` / `toString` would pass validation and
        // later resolve to a function instead of a fixture path.
        if (!Object.hasOwn(PAGES, name)) {
          throw new Error(`unknown --page "${name}". Valid: ${Object.keys(PAGES).join(", ")}`);
        }
        opts.target = { kind: "page", name };
        break;
      }
      case "--url":
        opts.target = { kind: "url", url: need() };
        break;
      case "--probe":
        opts.probes.push(need());
        break;
      case "--selector":
        opts.selector = need();
        break;
      case "--viewport": {
        for (const part of need().split(",")) {
          const match = /^(\d+)x(\d+)$/.exec(part.trim());
          if (!match) throw new Error(`bad --viewport "${part}", want WxH`);
          viewports.push({ w: Number(match[1]), h: Number(match[2]) });
        }
        break;
      }
      case "--full-page":
        opts.fullPage = true;
        break;
      case "--wait-for":
        opts.waitFor = need();
        break;
      case "--settle":
        opts.settleMs = Number(need());
        if (!Number.isFinite(opts.settleMs) || opts.settleMs < 0) {
          throw new Error("--settle must be a non-negative number");
        }
        break;
      case "--out":
        opts.out = need();
        break;
      case "--allow-blank":
        opts.allowBlank = true;
        break;
      case "--help":
      case "-h":
        opts.help = true;
        break;
      default:
        throw new Error(`unknown argument "${arg}"`);
    }
  }
  if (viewports.length > 0) opts.viewports = viewports;
  if (!opts.help) {
    if (!opts.target) throw new Error("one of --page or --url is required");
    if (opts.out && opts.viewports.length > 1) {
      throw new Error("--out cannot be combined with several --viewport values");
    }
  }
  return opts;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(USAGE);
    process.exit(0);
  }
  console.log(JSON.stringify(opts));
}
