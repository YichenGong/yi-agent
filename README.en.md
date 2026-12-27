# yi-agent

An AI coding agent written in Rust. Drive it from your terminal, native desktop app, or browser in plain language to read code, change code, and run commands — or hand specs and plans to the built-in Project Kanban for background implementation and serialized merges.

- **Unified surfaces** — full-screen TUI, native desktop app (macOS / Windows), and out-of-the-box browser Web UI (`yi-agent web`) sharing the same sessions and configuration
- **Project Kanban** — separates thinking from coding: implement and verify in isolated git worktrees in parallel, then merge to `main` one card at a time through a serialized merge queue
- **Lightweight and controllable** — single native binary with no runtime dependencies; approval prompts for risky actions and three built-in sandbox levels (read-only, workspace-write, full access)

[中文](README.md)

---

## Install

```bash
npm install -g @yi-agent/yi-agent
```

Requires Node.js 14 or newer. The package ships prebuilt binaries for macOS
(Intel / Apple Silicon), Linux (x64), and Windows (x64), so no compilation is
needed. On Apple Silicon macOS and Windows, the desktop app is also installed
via `optionalDependencies` / postinstall (copied to `/Applications` on macOS,
silent NSIS / MSI installer on Windows).

On macOS / Linux you can also use Homebrew:

```bash
brew install YichenGong/yi-agent/yi-agent
```

> Behind a slow or partial npm mirror, pass
> `--registry=https://registry.npmjs.org` explicitly. Mirrors lag behind; a
> missing platform subpackage shows up as `Platform package ... not installed`.

> If `yi-agent` is not found after install: for npm, run
> `export PATH="$(npm prefix -g)/bin:$PATH"` (and add it to `~/.zshrc` / `~/.bashrc`);
> for Homebrew, run `eval "$(brew shellenv)"`, or `brew link --overwrite yi-agent`
> if an existing binary blocks linking.

Offline dmg, building from source, and other installation options are covered in
the user guide ([docs/guide.md](docs/guide.md), Chinese). Building from source
on Windows also needs Visual Studio Build Tools (MSVC C++ toolchain), the
Windows SDK, CMake, and NASM.

## Quick start

```bash
cd /path/to/your/project
yi-agent          # launch the interactive TUI
yi-agent web      # or open the same graphical UI in your browser (embedded assets)
```

The first run walks you through an API key and model identifier, tests the
connection, then writes `~/.yi-agent/models.json`. After that, just say what you
want:

```
> how do I run the tests here? start with the README and CI config
```

It will read files and figure it out on its own, and ask once before running any
command.

## Project Kanban (Superpowers Kanban)

The hardest part of coding with AI is constantly context-switching between aligning on requirements and babysitting implementation. **Project Kanban** splits the two into a pipeline:

- **Foreground alignment (you + AI)**: brainstorm, nail down a design spec and implementation plan, then say "enqueue this" / "add to kanban" and move on to the next task.
- **Background execution (automated)**: each card runs in its own isolated `git worktree` to write code, run tests, and self-verify while `main` stays clean. Multiple cards run in parallel without stepping on each other.
- **Serialized merge queue (safe landing)**: once verified, the card waits in **Needs Action** for your click on **Merge**. Merges run strictly one at a time inside the card's own session; if a conflict cannot be resolved cleanly, it stops and asks you.

### Kanban highlights

- **Project-level & built-in**: enabled by default in yi-agent (no experimental flag). Right-click a project in the desktop app to add a board (removing it preserves all card data). Available across desktop, mobile vertical board, and TUI (`/kanban` and `Ctrl+P` Kanban tab).
- **Four automatic columns**: `Queued` -> `In Progress` -> `Needs Action` -> `Done`. Only `Needs Action` requires your input (decisions or merge confirmation).
- **Pre-queued cards & dependencies**:
  - Record early ideas as **pre-queued** cards without consuming concurrency slots, then promote them to full cards once spec + plan are ready (keeping the same card ID).
  - Declare card **dependencies** (`depends_on`): cards whose prerequisites are not yet `Done` are skipped so ready cards behind them can proceed instead of blocking the queue; dependency chains are visible in both the desktop drawer and TUI.
- **Concurrency & merge queue controls**: tune concurrency limits and scheduled concurrency windows in Settings -> Kanban; idle sessions automatically release concurrency slots; merge queue displays queue position and supports cancelling before merge starts.
- **Onboarding & one-click Superpowers install**: first-time board open walks through a 3-step guide, checks for [superpowers](https://github.com/obra/superpowers), and offers one-click installation if missing.
- **Unified CLI**: merged into the main binary as `yi-agent kanban <verb>` (`add`, `add-prequeued`, `promote`, `deps`, `merge-request`, `merge-cancel`, `list`, `on`, `off`, and more).

See the full walkthrough in [Project Kanban Guide](docs/kanban-guide.md) (Chinese).

## Core features

### Agent & tools

- **Read/write code & shell execution** — read, write, exact edits, full-repo search, and shell commands; long-running jobs move to managed background processes with live output and termination
- **Document & spreadsheet reading (`read_document`)** — native reading for PDF (page ranges), DOCX (headings and tables), HTML, plain text, and spreadsheets (`.xlsx` / `.xls` / `.xlsm` / `.xlsb` / `.ods`), plus drag-and-drop image and document attachments
- **Role-based subagents** — fan work out in parallel with live traces, with per-role model assignment (`explore` / `plan` / `coding` / `review` / `chore`)
- **Side questions (`/side`)** — ask follow-up questions against a read-only snapshot of the current conversation; discarded on exit without polluting main context
- **Web, MCP & Skills** — built-in WebFetch / WebSearch; add or toggle MCP servers (`stdio` / `http`) in plain language; user-level and project-level Skills
- **Auto-compact & context limits** — automatic conversation compaction with per-model context length and global soft-cap settings

### Desktop app, Web UI & polish

- **Native desktop app (macOS / Windows) & browser Web UI (`yi-agent web`)** — shared interface, frontend assets embedded in the single binary, one-time pairing URL login, and sidebar auto-updater on desktop
- **Optional feature toggles** (in Settings -> Features):
  - **Live Stage**: live preview of running apps and code changes
  - **Inference telemetry**: real-time Prefill / Decode throughput and waterfall visualization
  - **macOS Dynamic Island**: notch-aligned live session status and approval alerts
- **Rich rendering & remote access** — Markdown with LaTeX math rendering, light/dark themes, keyboard shortcuts, and multi-device remote access over WebSocket / self-hosted WSS relay (iOS remote client and QR pairing are currently experimental)

## Use it with superpowers (recommended)

[superpowers](https://github.com/obra/superpowers) is an open-source library that
turns engineering process into skills: brainstorm the requirement, write a spec
and a plan, implement test-first, then review and verify. yi-agent loads it
as-is, and it serves as the upstream workflow for **Project Kanban**.

You can click **Install Superpowers** directly from the Kanban onboarding guide
in the desktop app, or install it manually into your skill root
(`~/.yi-agent/skills/`):

```bash
git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers
mkdir -p ~/.yi-agent/skills
cp -r /tmp/superpowers/skills/* ~/.yi-agent/skills/
```

They appear on your next turn — no restart: `brainstorming`, `writing-plans`,
`executing-plans`, `test-driven-development`, `systematic-debugging`,
`requesting-code-review`, `using-git-worktrees`, `verification-before-completion`,
and seven more (15 in total).

You do not have to remember commands. Describe the task and it will usually start
with brainstorming; you can also name a skill directly:

```
> use brainstorming to pin down what I actually want here
> use systematic-debugging to find out why this test fails
```

To scope skills to one project, put them in `<project>/.yi-agent/skills/`.

## More

The details live in the user guide ([docs/guide.md](docs/guide.md), Chinese):
non-interactive mode, browser Web UI, remote access, configuration and file
locations, hand-written MCP config, and the desktop app. Kanban details are in
[docs/kanban-guide.md](docs/kanban-guide.md), module progress in
[docs/project-management/](docs/project-management/README.md), and development
rules in [CLAUDE.md](CLAUDE.md).

## License

[MIT + NO CLAUDE License (MITNC-1.0)](LICENSE) (`LicenseRef-MITNC-1.0` — source-available license granting MIT-style permissions to everyone except Anthropic and its affiliates; see [LICENSE](LICENSE)).
