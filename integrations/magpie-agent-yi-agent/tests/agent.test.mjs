// Behavioral tests for the Magpie agent plugin.
//
// `connect()` runs inside Magpie's moejs runtime (no Node APIs), so the plugin
// itself is a pure mapping. These tests exercise that mapping directly, plus a
// small simulation of Magpie's per-key write protocol (backup -> write ->
// restore) to cover the "connect / switch / disconnect restores the user's
// config" behavior without requiring a running Magpie.
//
// Run with: node --test tests/agent.test.mjs   (from integrations/magpie-agent-yi-agent/)

import { test, after } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync, rmSync, mkdirSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

import { agent, connect, _internal } from "../yi-agent.agent.js";

const TEST_TMP_ROOT = join(dirname(fileURLToPath(import.meta.url)), ".tmp");

after(() => {
  rmSync(TEST_TMP_ROOT, { recursive: true, force: true });
});

// ---- pure mapping ---------------------------------------------------------

const pluginDir = join(dirname(fileURLToPath(import.meta.url)), "..");
const pkg = JSON.parse(readFileSync(join(pluginDir, "package.json"), "utf8"));

test("agent and package.json carry the metadata Magpie renders", () => {
  // Magpie renders the Agents row from `agent.icon` (agentplug Desc.Icon); it
  // does not fall back to package.json's `magpie.icon`, which only feeds the
  // Installed list. Without this field the row shows the generic placeholder,
  // so the two must agree. Field presence and agreement are pinned here; the
  // exact version and the hosted icon URL are release data, not contracts.
  assert.equal(typeof pkg.magpie.name, "string");
  assert.ok(pkg.magpie.name.length > 0);
  assert.equal(typeof pkg.magpie.summary?.en, "string");
  assert.ok(pkg.magpie.summary.en.length > 0);
  assert.equal(typeof pkg.magpie.summary?.zh, "string");
  assert.ok(pkg.magpie.summary.zh.length > 0);

  assert.equal(typeof agent.icon, "string");
  assert.ok(agent.icon.length > 0);
  assert.equal(agent.icon, pkg.magpie.icon);

  // The referenced icon.png in this directory is a real PNG (signature + IHDR).
  const png = readFileSync(join(pluginDir, "icon.png"));
  assert.deepEqual(png.subarray(0, 8), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
  assert.equal(png.subarray(12, 16).toString("latin1"), "IHDR");
});

test("agent declaration separates magpie.models.json config from models.json startup", () => {
  assert.equal(agent.id, "yi-agent");
  assert.equal(agent.name, "Yi Agent");
  assert.equal(agent.bin, "yi-agent");
  assert.equal(agent.dir, "~/.yi-agent");
  assert.equal(agent.website, "https://github.com/YichenGong/yi-agent");
  assert.equal(agent.description, "Connect Yi Agent to Magpie's gateway");
  assert.deepEqual(agent.descriptions, {
    en: "Connect Yi Agent to Magpie's gateway",
    zh: "将 Yi Agent 接入 Magpie 网关",
  });
  assert.equal(agent.config, "~/.yi-agent/magpie.models.json");
  assert.equal(agent.format, "json");
  assert.equal(agent.model, undefined);
  assert.deepEqual(agent.startup, {
    config: "~/.yi-agent/models.json",
    format: "json",
    model: "default_model",
  });
  assert.deepEqual(agent.library, {
    skills: "~/.yi-agent/skills",
  });
  assert.equal(agent.prefix, _internal.PREFIX);
  assert.match(agent.notice, /Desktop/);
  assert.match(agent.notice, /magpie\.models\.json/);
  assert.match(agent.notice, /TUI/);
  assert.match(agent.notice, /\/model default/);
});

test("package.json declares magpie metadata, homepage, and bundled LICENSE", () => {
  const pluginDir = join(dirname(fileURLToPath(import.meta.url)), "..");
  const pkg = JSON.parse(readFileSync(join(pluginDir, "package.json"), "utf8"));
  assert.equal(pkg.version, "0.3.1");
  assert.equal(pkg.homepage, agent.website);
  assert.equal(pkg.license, "SEE LICENSE IN LICENSE");
  assert.ok(pkg.files.includes("LICENSE"));
  const rootLicense = readFileSync(join(pluginDir, "..", "..", "LICENSE"), "utf8");
  const pkgLicense = readFileSync(join(pluginDir, "LICENSE"), "utf8");
  assert.equal(pkgLicense, rootLicense);
  assert.equal(pkg.magpie.name, "Yi Agent");
  assert.equal(pkg.magpie.summary?.en, agent.descriptions.en);
  assert.equal(pkg.magpie.summary?.zh, agent.descriptions.zh);
});

test("toEntry maps a Magpie model to an openai gateway entry", () => {
  const entry = _internal.toEntry(
    { id: "anthropic/claude-sonnet-4-5", context: 200000 },
    { v1: "http://127.0.0.1:3425/v1", key: "yi-agent-key" },
  );
  assert.equal(entry.name, "magpie/anthropic/claude-sonnet-4-5");
  assert.equal(entry.provider, "openai");
  assert.equal(entry.api_url, "http://127.0.0.1:3425/v1");
  assert.equal(entry.api_key, "yi-agent-key");
  assert.equal(entry.model, "anthropic/claude-sonnet-4-5");
  assert.equal(entry.api_style, "chat");
  assert.equal(entry.context_length, 200000);
  assert.equal(entry.reasoning_capabilities, undefined);
});

test("pickApiStyle selects responses only when /v1/responses is native", () => {
  assert.equal(
    _internal.pickApiStyle({ id: "openai/gpt-5", native_endpoints: ["/v1/responses"] }),
    "responses",
  );
  assert.equal(
    _internal.pickApiStyle({
      id: "openai/gpt-5",
      native_endpoints: ["/v1/chat/completions", "/v1/responses"],
    }),
    "responses",
  );

  const chatCases = [
    { id: "openai/gpt-4o", native_endpoints: ["/v1/chat/completions"] },
    { id: "anthropic/claude-sonnet-4-5", native_endpoints: ["/v1/messages"] },
    { id: "group/mixed", native_endpoints: [] },
    { id: "unknown" },
    { id: "bad", native_endpoints: "/v1/responses" },
    null,
  ];
  for (const model of chatCases) {
    assert.equal(
      _internal.pickApiStyle(model),
      "chat",
      `api_style must be "chat" for ${JSON.stringify(model)}`,
    );
  }
});

test("buildReasoningCapabilities normalizes tiers onto the active api_style channel", () => {
  const gateway = { v1: "g/v1", key: "k" };

  const responsesEntry = _internal.toEntry(
    {
      id: "openai/gpt-5",
      native_endpoints: ["/v1/responses"],
      efforts: ["high", "ultra", "low", "low", 42, "minimal", "xhigh"],
    },
    gateway,
  );
  assert.equal(responsesEntry.api_style, "responses");
  assert.deepEqual(responsesEntry.reasoning_capabilities, {
    responses: {
      supported: ["minimal", "low", "high", "xhigh"],
      probed_at: 1,
    },
  });
  assert.equal(responsesEntry.reasoning_capabilities.responses.error, undefined);

  const chatEntry = _internal.toEntry(
    {
      id: "anthropic/claude-sonnet-4-5",
      native_endpoints: ["/v1/messages"],
      efforts: ["max", "medium", "none"],
    },
    gateway,
  );
  assert.equal(chatEntry.api_style, "chat");
  assert.deepEqual(chatEntry.reasoning_capabilities, {
    chat: {
      supported: ["none", "medium", "max"],
      probed_at: 1,
    },
  });
});

test("buildReasoningCapabilities omits the field when efforts are empty or unrecognized", () => {
  const gateway = { v1: "g/v1", key: "k" };
  const cases = [
    { id: "a" },
    { id: "a", efforts: [] },
    { id: "a", efforts: null },
    { id: "a", efforts: "high" },
    { id: "a", efforts: ["ultra", "off", 123, null] },
  ];
  for (const model of cases) {
    const entry = _internal.toEntry(model, gateway);
    assert.equal(
      entry.reasoning_capabilities,
      undefined,
      `reasoning_capabilities must be omitted for ${JSON.stringify(model)}`,
    );
  }
});

test("toEntry omits context_length when absent or unusable", () => {
  const gateway = { v1: "g/v1", key: "k" };
  const cases = [
    { id: "a" }, // absent
    { id: "a", context: undefined },
    { id: "a", context: null },
    { id: "a", context: "200000" }, // string, not number
    { id: "a", context: 0 }, // zero is "undeclared" in Yi Agent
    { id: "a", context: -1 }, // negative
    { id: "a", context: 4294967296 }, // > u32::MAX
    { id: "a", context: 1.5 }, // not an integer
  ];
  for (const model of cases) {
    const entry = _internal.toEntry(model, gateway);
    assert.equal(
      entry.context_length,
      undefined,
      `context_length must be omitted for ${JSON.stringify(model)}`,
    );
  }
});

test("toEntry accepts u32::MAX as a valid context length", () => {
  const entry = _internal.toEntry(
    { id: "a", context: 4294967295 },
    { v1: "g/v1", key: "k" },
  );
  assert.equal(entry.context_length, 4294967295);
});

test("connect maps every model and returns only the overlay models key", () => {
  const input = {
    gateway: { v1: "http://127.0.0.1:3425/v1", key: "yi-agent-key" },
    model: { id: "anthropic/claude-sonnet-4-5", context: 200000 },
    models: [
      {
        id: "anthropic/claude-sonnet-4-5",
        context: 200000,
        native_endpoints: ["/v1/messages"],
        efforts: ["high", "low"],
      },
      {
        id: "openai/gpt-5",
        context: 128000,
        native_endpoints: ["/v1/responses"],
        efforts: ["xhigh", "medium", "unknown"],
      },
      {
        id: "openai/gpt-4o",
        context: 128000,
        native_endpoints: ["/v1/chat/completions"],
        efforts: [],
      },
    ],
  };
  const out = connect(input);
  assert.deepEqual(Object.keys(out), ["models"]);
  assert.equal(out.models.length, 3);
  assert.equal(out.models[0].name, "magpie/anthropic/claude-sonnet-4-5");
  assert.equal(out.models[0].api_style, "chat");
  assert.deepEqual(out.models[0].reasoning_capabilities, {
    chat: { supported: ["low", "high"], probed_at: 1 },
  });
  assert.equal(out.models[1].name, "magpie/openai/gpt-5");
  assert.equal(out.models[1].api_style, "responses");
  assert.deepEqual(out.models[1].reasoning_capabilities, {
    responses: { supported: ["medium", "xhigh"], probed_at: 1 },
  });
  assert.equal(out.models[2].name, "magpie/openai/gpt-4o");
  assert.equal(out.models[2].api_style, "chat");
  assert.equal(out.models[2].reasoning_capabilities, undefined);
});

test("connect works without a selected model (sync while user uses own model)", () => {
  const input = {
    gateway: { v1: "g/v1", key: "k" },
    model: undefined,
    models: [{ id: "a", context: 100 }],
  };
  const out = connect(input);
  assert.deepEqual(Object.keys(out), ["models"]);
  assert.equal(out.models.length, 1);
  assert.equal(out.models[0].name, "magpie/a");
});

test("default_model Magpie writes equals the entry name it emits", () => {
  // Magpie writes default_model = agent.prefix + model.id. The entry's `name`
  // must equal that exact string, or Yi Agent can't resolve it.
  const id = "anthropic/claude-sonnet-4-5";
  const input = {
    gateway: { v1: "g/v1", key: "k" },
    model: { id },
    models: [{ id, context: 100 }],
  };
  const out = connect(input);
  const writtenDefault = agent.prefix + id;
  const names = out.models.map((m) => m.name);
  assert.ok(names.includes(writtenDefault), `no entry named ${writtenDefault}`);
});

test("connect skips models without an id", () => {
  const input = {
    gateway: { v1: "g/v1", key: "k" },
    model: undefined,
    models: [{ context: 100 }, null, undefined, "not-an-object"],
  };
  const out = connect(input);
  assert.equal(out.models.length, 0);
});

test("connect is deterministic across repeated calls with the same directory", () => {
  const input = {
    gateway: { v1: "g/v1", key: "k" },
    model: { id: "a", context: 100 },
    models: [{ id: "a", context: 100 }, { id: "b", context: 200 }],
  };
  assert.deepEqual(connect(input), connect(input));
});

// ---- Magpie two-file write-protocol simulation (config + startup) ----------
//
// Mirrors Magpie's `agent.config` + `agent.startup` behavior (`plugged.go`):
//   - `config` (`magpie.models.json`): stores connect()'s `models` array alone,
//     removing `models` on disconnect.
//   - `startup` (`models.json`): backs up and writes ONLY `default_model`,
//     leaving `models`, `subagent_model`, `subagent_role_models`, and any
//     unrelated keys untouched. If the user later switches `default_model` to
//     their own model inside Yi Agent, catalog sync refreshes only
//     `magpie.models.json` and disconnect leaves the user's `default_model` alone.

function loadJson(path) {
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return {}; // no config file
  }
}

function tempAgentDir() {
  // macOS TMPDIR (/var/folders/...) can be sandboxed with EPERM for the test
  // runner, so isolate under this plugin's own directory instead.
  mkdirSync(TEST_TMP_ROOT, { recursive: true });
  const dir = mkdtempSync(join(TEST_TMP_ROOT, "yi-agent-"));
  return {
    dir,
    overlayPath: join(dir, "magpie.models.json"),
    startupPath: join(dir, "models.json"),
  };
}

function createHarness() {
  const { overlayPath, startupPath } = tempAgentDir();
  let startupStash = null; // { had: boolean, prev: unknown, wiredValue: string }

  function wire(input, selectedId) {
    const overlay = loadJson(overlayPath);
    const out = connect({
      ...input,
      model: selectedId ? { id: selectedId } : undefined,
    });
    overlay.models = out.models;
    writeFileSync(overlayPath, JSON.stringify(overlay, null, 2));

    if (selectedId) {
      const startup = loadJson(startupPath);
      const nextValue = agent.prefix + selectedId;
      if (!startupStash || startup[agent.startup.model] !== startupStash.wiredValue) {
        startupStash = {
          had: Object.prototype.hasOwnProperty.call(startup, agent.startup.model),
          prev: startup[agent.startup.model],
          wiredValue: nextValue,
        };
      } else {
        startupStash.wiredValue = nextValue;
      }
      startup[agent.startup.model] = nextValue;
      writeFileSync(startupPath, JSON.stringify(startup, null, 2));
    }
  }

  function sync(input) {
    const startup = loadJson(startupPath);
    const current = startup[agent.startup.model];
    if (startupStash && current === startupStash.wiredValue) {
      const ref = current.slice(agent.prefix.length);
      wire(input, ref);
    } else {
      // Beside mode: user switched default_model inside Yi Agent.
      wire(input, "");
    }
  }

  function disconnect() {
    if (startupStash) {
      const startup = loadJson(startupPath);
      if (startup[agent.startup.model] === startupStash.wiredValue) {
        if (startupStash.had) {
          startup[agent.startup.model] = startupStash.prev;
        } else {
          delete startup[agent.startup.model];
        }
        writeFileSync(startupPath, JSON.stringify(startup, null, 2));
      }
      startupStash = null;
    }
    const overlay = loadJson(overlayPath);
    delete overlay.models;
    writeFileSync(overlayPath, JSON.stringify(overlay, null, 2));
  }

  return { overlayPath, startupPath, wire, sync, disconnect };
}

test("no existing config files: connect writes overlay and startup, disconnect cleans both", () => {
  const { overlayPath, startupPath, wire, disconnect } = createHarness();
  assert.deepEqual(loadJson(overlayPath), {});
  assert.deepEqual(loadJson(startupPath), {});

  wire(
    {
      gateway: { v1: "g/v1", key: "k" },
      models: [
        {
          id: "a",
          context: 100,
          native_endpoints: ["/v1/responses"],
          efforts: ["high", "none"],
        },
      ],
    },
    "a",
  );

  const overlay = loadJson(overlayPath);
  assert.equal(overlay.models.length, 1);
  assert.equal(overlay.models[0].api_style, "responses");
  assert.deepEqual(overlay.models[0].reasoning_capabilities, {
    responses: { supported: ["none", "high"], probed_at: 1 },
  });
  assert.deepEqual(loadJson(startupPath), { default_model: "magpie/a" });

  disconnect();
  assert.deepEqual(loadJson(overlayPath), {});
  assert.deepEqual(loadJson(startupPath), {});
});

test("existing user models, edits while connected, and subagent overrides survive connect/sync/disconnect", () => {
  const { overlayPath, startupPath, wire, sync, disconnect } = createHarness();
  writeFileSync(
    startupPath,
    JSON.stringify({
      models: [{ name: "mine", provider: "openai", api_url: "u", model: "m", api_key: "k" }],
      default_model: "mine",
      subagent_model: "mine",
      subagent_role_models: { explore: "mine", chore: "fast" },
      future_key: 42,
    }),
  );

  wire(
    {
      gateway: { v1: "g/v1", key: "k" },
      models: [{ id: "a", context: 100 }],
    },
    "a",
  );

  // User's own models, subagent_model, and subagent_role_models remain untouched in models.json.
  const connectedStartup = loadJson(startupPath);
  assert.equal(connectedStartup.default_model, "magpie/a");
  assert.equal(connectedStartup.models.length, 1);
  assert.equal(connectedStartup.models[0].name, "mine");
  assert.equal(connectedStartup.subagent_model, "mine");
  assert.deepEqual(connectedStartup.subagent_role_models, { explore: "mine", chore: "fast" });
  assert.equal(connectedStartup.future_key, 42);
  assert.deepEqual(
    loadJson(overlayPath).models.map((m) => m.name),
    ["magpie/a"],
  );

  // User adds a new model in Yi Agent Settings while connected.
  connectedStartup.models.push({
    name: "added-while-connected",
    provider: "anthropic",
    api_url: "https://api.anthropic.com",
    model: "claude-sonnet-4-5",
    api_key: "sk-user",
  });
  writeFileSync(startupPath, JSON.stringify(connectedStartup, null, 2));

  // Magpie catalog sync & model switch must NOT wipe the model added in Yi Agent.
  sync({
    gateway: { v1: "g/v1", key: "k" },
    models: [{ id: "a", context: 100 }, { id: "b", context: 200 }],
  });
  wire(
    {
      gateway: { v1: "g/v1", key: "k" },
      models: [{ id: "a", context: 100 }, { id: "b", context: 200 }],
    },
    "b",
  );

  const afterSwitch = loadJson(startupPath);
  assert.equal(afterSwitch.default_model, "magpie/b");
  assert.deepEqual(
    afterSwitch.models.map((m) => m.name),
    ["mine", "added-while-connected"],
  );

  // Disconnect restores default_model to "mine", keeps user models (including newly added), and clears overlay.
  disconnect();
  const restored = loadJson(startupPath);
  assert.equal(restored.default_model, "mine");
  assert.deepEqual(
    restored.models.map((m) => m.name),
    ["mine", "added-while-connected"],
  );
  assert.equal(restored.subagent_model, "mine");
  assert.deepEqual(restored.subagent_role_models, { explore: "mine", chore: "fast" });
  assert.equal(restored.future_key, 42);
  assert.deepEqual(loadJson(overlayPath), {});
});

test("switching to a user model inside Yi Agent keeps overlay synced without overwriting default_model", () => {
  const { overlayPath, startupPath, wire, sync, disconnect } = createHarness();
  writeFileSync(
    startupPath,
    JSON.stringify({
      models: [
        { name: "mine", provider: "openai", api_url: "u", model: "m", api_key: "k" },
        { name: "other", provider: "openai", api_url: "u2", model: "m2", api_key: "k2" },
      ],
      default_model: "mine",
    }),
  );

  wire(
    {
      gateway: { v1: "g/v1", key: "k" },
      models: [{ id: "a", context: 100 }],
    },
    "a",
  );
  assert.equal(loadJson(startupPath).default_model, "magpie/a");

  // User switches default_model inside Yi Agent to one of their own models.
  const edited = loadJson(startupPath);
  edited.default_model = "other";
  writeFileSync(startupPath, JSON.stringify(edited, null, 2));

  // Sync refreshes magpie.models.json but leaves default_model on "other".
  sync({
    gateway: { v1: "g/v1", key: "k" },
    models: [{ id: "b", context: 200 }],
  });
  assert.deepEqual(
    loadJson(overlayPath).models.map((m) => m.name),
    ["magpie/b"],
  );
  assert.equal(loadJson(startupPath).default_model, "other");

  // Disconnect clears magpie.models.json and leaves user's newly picked default_model alone.
  disconnect();
  assert.deepEqual(loadJson(overlayPath), {});
  assert.equal(loadJson(startupPath).default_model, "other");
});

test("repeated connect reflects model add/remove and selection change", () => {
  const { overlayPath, startupPath, wire } = createHarness();
  const gateway = { v1: "g/v1", key: "k" };

  wire(
    {
      gateway,
      models: [{ id: "a", context: 100 }, { id: "b", context: 200 }],
    },
    "a",
  );
  assert.deepEqual(
    loadJson(overlayPath).models.map((m) => m.name),
    ["magpie/a", "magpie/b"],
  );
  assert.equal(loadJson(startupPath).default_model, "magpie/a");

  wire(
    {
      gateway,
      models: [{ id: "b", context: 200 }],
    },
    "b",
  );
  assert.deepEqual(
    loadJson(overlayPath).models.map((m) => m.name),
    ["magpie/b"],
  );
  assert.equal(loadJson(startupPath).default_model, "magpie/b");
});
