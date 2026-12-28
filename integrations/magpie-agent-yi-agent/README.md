# @yi-agent/magpie-agent-yi-agent

A [Magpie](https://usemagpie.ai) agent plugin that connects
[Yi Agent](https://github.com/YichenGong/yi-agent) to Magpie's gateway.

Install it with:

```bash
magpie plugin add @yi-agent/magpie-agent-yi-agent
```

Then find **Yi Agent** on Magpie's Agents page, pick one of Magpie's models in
its row, and the plugin writes that model into Yi Agent's config. Switch it off
and everything goes back to how you had it.

## What it does

Yi Agent keeps its user-managed model catalog and active pointers in
`~/.yi-agent/models.json` and merges read-only entries from a sibling
`~/.yi-agent/magpie.models.json` overlay. While the agent is connected, Magpie
keeps the two files strictly separated:

| File & field | Value written while connected |
| --- | --- |
| `magpie.models.json` → `models[].name` | `magpie/` + the Magpie model id (e.g. `magpie/anthropic/claude-sonnet-4-5`) |
| `magpie.models.json` → `models[].provider` | `openai` |
| `magpie.models.json` → `models[].api_url` | `gateway.v1` (the gateway's OpenAI-compatible `/v1` root) |
| `magpie.models.json` → `models[].api_key` | the key Magpie assigned to Yi Agent |
| `magpie.models.json` → `models[].model` | the Magpie model id, passed through unchanged |
| `magpie.models.json` → `models[].api_style` | `"responses"` when Magpie reports `/v1/responses` in `native_endpoints`, otherwise `"chat"` |
| `magpie.models.json` → `models[].context_length` | filled in when Magpie reports a valid positive context length |
| `magpie.models.json` → `models[].reasoning_capabilities` | filled for the entry's active channel (`responses` or `chat`) when Magpie reports non-empty supported `efforts` |
| `models.json` → `default_model` | written by Magpie's `startup` config as `magpie/` + the selected model id (backed up and restored on disconnect unless you switch to your own model inside Yi Agent) |
| `~/.yi-agent/skills` | declared via `agent.library.skills`, so Magpie's Library can sync user-level skills directly to Yi Agent |

The gateway translates requests to whatever API each model speaks, so Yi Agent
talks to every Magpie model through its OpenAI-compatible `/v1` gateway, using
`/v1/responses` only for models that speak Responses natively and `/v1/chat/completions`
otherwise to avoid unnecessary protocol translation.

## Things to know

- **Two icons, two sources.** Magpie's *Installed* list draws a plugin's logo
  from `package.json`'s `magpie.icon`; the *Agents* page draws each agent's row
  icon from the agent module's own exported `icon` field and does not fall back
  to `magpie.icon`. Both point at the same PNG here, so the two rows match — keep
  them in sync if you ever change the artwork (the tests compare them).

- **Your own models in `models.json` stay untouched.** Magpie writes its
  directory into the dedicated `~/.yi-agent/magpie.models.json` overlay and
  never overwrites `models` in `~/.yi-agent/models.json`. Models you already
  had — or add in Yi Agent Settings while connected — remain visible beside
  Magpie's `magpie/...` entries and survive every model switch, catalog sync,
  and disconnect. If a user entry and a Magpie entry share the exact same
  `name`, the user entry in `models.json` takes precedence.
- **Library skills sync (`~/.yi-agent/skills`).** The plugin declares
  `library.skills: "~/.yi-agent/skills"`, which is Yi Agent's user-level skills
  root. Skills enabled for Yi Agent in Magpie's Library land there and are
  discovered automatically. `library.instructions` and `library.mcp` are
  intentionally not declared because Yi Agent only reads project-level
  `<workdir>/AGENTS.md` and `<workdir>/.yi-agent/mcp.json`.
- **`subagent_model` and `subagent_role_models` remain user-owned.** Because
  your own entries stay in `models.json` while connected, existing
  `subagent_model` and per-role `subagent_role_models` (`explore`, `plan`,
  `coding`, `review`, `chore`) never become dangling references and are not
  overwritten by this plugin. You can also point `subagent_model` or any role
  override at a `magpie/...` entry inside Yi Agent Settings or TUI.
  Note: Magpie's agent-plugin schema (`agentplug.Desc`) exposes a single
  primary model picker per plugin (its `settings` fields only support plain
  text/toggle/choice inputs, not model pickers), so per-role subagent model
  selection stays in Yi Agent Settings / TUI.
- **Switching models inside Yi Agent.** Because this plugin uses Magpie's
  `startup` field on `~/.yi-agent/models.json`, if you switch `default_model`
  to one of your own models inside Yi Agent while connected, Magpie keeps
  `magpie.models.json` synced without overwriting your `default_model` (and
  leaves your `default_model` alone on disconnect). If you switch to another
  `magpie/...` model inside Yi Agent, Magpie still treats the file as
  Magpie-wired and restores your original `default_model` on disconnect.
- **Reasoning effort capabilities are only written when known.** When Magpie
  reports a non-empty `efforts` list for a model, the plugin seeds
  `reasoning_capabilities.<channel>.supported` so Yi Agent's picker shows the
  right tiers immediately without probing. When Magpie reports `efforts: []`,
  the field is omitted (leaving capability unknown) so Yi Agent does not treat
  an uncatalogued model as supporting zero tiers.
- **Path: a custom `YI_AGENT_HOME` / `YI_AGENT_SKILLS_DIR` is not supported.**
  The declared paths are fixed at `~/.yi-agent/magpie.models.json`,
  `~/.yi-agent/models.json`, and `~/.yi-agent/skills`. Yi Agent also reads
  `YI_AGENT_HOME` (and `YI_AGENT_SKILLS_DIR` for user skills), but this plugin
  does not: it declares the literal `~/.yi-agent/...` paths, so setting
  `YI_AGENT_HOME` or `YI_AGENT_SKILLS_DIR` for both programs does not help — a
  Yi Agent started with them reads the overridden locations and never sees what
  Magpie writes. Declaring `$YI_AGENT_HOME/...` instead is not an option either:
  Magpie expands a `$VAR` in a declared path, and an unset variable expands to
  an empty string, which would leave Magpie writing `/magpie.models.json`. Use
  the default location, or leave this plugin off.
- **Desktop reloads `magpie.models.json` and `models.json` lazily; a running TUI
  does not.** Yi Agent Desktop watches both files and re-reads them
  automatically for new or resumed threads, subagent spawns, and when you open
  the model picker; already-open Desktop threads keep their active model until
  you switch models in the picker or start a new thread. Yi Agent's TUI reads
  the catalog at startup and re-reads it only when you switch the model with
  `/model`. After connecting, switching models, or disconnecting in Magpie, a
  TUI that was already running keeps using the old model — restart it, or run
  `/model default` to pick up the change.
- **Known limitation (technical debt): Magpie's "Provider in model names" setting has no effect yet.**
  Magpie passes each model's formatted display name in `model.name`, but Yi Agent's
  `ModelEntry` currently has no separate `display_name` field — `models[].name` is
  both the lookup key (referenced by `default_model` as `magpie/<id>`) and the UI
  label, so the plugin cannot substitute `model.name` into `models[].name`. In
  addition, Magpie's agent-plugin schema (`agentplug.Desc`) does not yet expose a
  `noNames` flag for plugins to annotate Magpie's model-name controls in
  Settings, Routing, and provider settings with a notice that the setting does
  not affect Yi Agent.
  Once Yi Agent adds a `display_name` field on `ModelEntry` (and renders it in
  Desktop/TUI pickers), wire `display_name: model.name` in `toEntry()` to enable
  this setting end-to-end.

## Development

```bash
cd integrations/magpie-agent-yi-agent
npm test            # node --test tests/agent.test.mjs
```

The plugin entry (`yi-agent.agent.js`) runs in Magpie's restricted agent
runtime (not Node.js and not Bun): it has no dependencies, no Node APIs, and no
I/O. The tests exercise the pure mapping directly, plus a simulation of
Magpie's two-file `config` + `startup` write protocol (backup → write → sync →
restore) covering: no existing config, preserving user entries/edits made while
connected, preserving `subagent_model` and `subagent_role_models`, switching
back to a user model inside Yi Agent (`Beside` semantics), model add/remove,
repeated `connect()`, disconnect restoration, and unusable model metadata.

## Publishing

This package is versioned independently of Yi Agent. To publish a new version:

```bash
cd integrations/magpie-agent-yi-agent
npm version patch   # or minor / major
git push            # CI publishes the new version when it lands on main
```

CI (`.github/workflows/magpie-agent-yi-agent.yml`) publishes only when the version
actually changed — an already-published version is skipped, so re-merging
without bumping doesn't republish. You can also publish by hand:

```bash
cd integrations/magpie-agent-yi-agent
npm publish --access public
```

Community-market listing is separate from npm publication and is not
automatic; see
[magpie-community/plugins](https://github.com/magpie-community/plugins) for how
to request listing if you want it.
