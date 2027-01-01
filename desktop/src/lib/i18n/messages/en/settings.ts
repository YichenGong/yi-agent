import type { zhSettings } from "../zh/settings";

export const enSettings: Record<keyof typeof zhSettings, string> = {
  "settings.dialog.title": "Settings",
  "settings.dialog.close": "Close settings",
  "settings.dialog.back": "Back to settings categories",

  "settings.tabs.general": "General",
  "settings.tabs.features": "Features",
  "settings.tabs.runtime": "Runtime",
  "settings.tabs.remote": "Remote",
  "settings.tabs.models": "Models",
  "settings.tabs.skills": "Skills",
  "settings.tabs.mcp": "MCP",
  "settings.tabs.webSearch": "Web Search",
  "settings.tabs.tags": "Tags",
  "settings.tabs.flags": "Flags",

  // ─── Features ───────────────────────────────────────────────────────────
  "settings.features.mobileEmpty": "No feature is available on phones yet.",
  "settings.features.dynamicIsland": "Dynamic Island",
  "settings.features.dynamicIslandToggle": "Dynamic Island toggle",
  "settings.features.dynamicIslandHint":
    "Shows a persistent floating window at the top of the screen with in-progress, pending-approval, and completed tasks. Off by default.",
  "settings.features.inferenceTelemetry": "Inference speed telemetry",
  "settings.features.inferenceTelemetryToggle": "Inference speed telemetry toggle",
  "settings.features.inferenceTelemetryHint":
    "Collects real-time TTFT and decode speed, showing a tok/s gauge in the status bar and right detail panel. Off by default.",
  "settings.features.liveStage": "Live Stage",
  "settings.features.liveStageToggle": "Live Stage toggle",
  "settings.features.liveStageHint":
    "Adds a Live Stage tab in the right detail panel with local dev server hot-reload preview, file change step recording, and snapshot time-travel replay. Off by default.",
  "settings.features.cesDemo": "CES Demo Mode",
  "settings.features.cesDemoToggle": "CES Demo Mode toggle",
  "settings.features.cesDemoHint":
    "Applies dedicated constraints for CES live demos: defers first-turn automatic session renaming until after the main reply completes on single-concurrency hardware, and automatically caps history images at 1 (without overwriting runtime settings; restores your previous setting when turned off). Off by default.",

  // ─── Project picker (shared by Skills / MCP) ────────────────────────────
  "settings.projectPicker.label": "Project",

  // ─── Runtime: footer, notices, save receipts ────────────────────────────
  "settings.runtime.loading": "Loading…",
  "settings.runtime.empty": "No runtime settings to configure",
  "settings.runtime.save": "Save",
  "settings.runtime.saving": "Saving…",
  "settings.runtime.undo": "Discard changes",
  "settings.runtime.dirtyCount": "{count} changed",
  "settings.runtime.customizedCount": "{count} customized",
  "settings.runtime.conflicts": "These were changed elsewhere; your draft was kept: {keys}.",
  "settings.runtime.degraded.lastKnownGood":
    "The config could not be read; using the last known good values, so new settings are not guaranteed to apply.",
  "settings.runtime.degraded.startupFallback":
    "The config could not be read; using startup fallback values, so new settings are not guaranteed to apply.",
  "settings.runtime.degraded.code": " Error class: {code}.",
  "settings.runtime.degraded.invalidKeys": " Needs fixing: {keys}.",
  "settings.runtime.savedLive":
    "Saved; sessions on the same instance that support hot reload will pick this up at the next safe execution point, usually without a restart. See each field for exceptions around explicit startup overrides, role safety limits, and the default sandbox.",
  "settings.runtime.savedLegacy": "Saved.",
  "settings.runtime.sandboxException":
    "The default sandbox affects only sessions created after saving; existing sessions use a pinned baseline and fall back to read-only with a warning when an older history has none.",
  "settings.runtime.notApplied": "Not applied: {keys}.",
  "settings.runtime.overriddenEntry": "{key} (shadowed by {source})",
  "settings.runtime.overriddenBy.override": "a startup override",
  "settings.runtime.overriddenBy.environment": "an environment variable",

  // Group headings and one-line hints (backend group keys are fixed)
  "settings.runtime.group.agent": "Agent",
  "settings.runtime.group.compact": "Context compaction",
  "settings.runtime.group.vision": "Vision images",
  "settings.runtime.group.startup": "Startup",
  "settings.runtime.group.tui": "Terminal notifications",
  "settings.runtime.group.power": "Power & sleep",
  "settings.runtime.group.agent.hint": "Execution limits and prompt overrides for a single conversation",
  "settings.runtime.group.compact.hint": "Automatic compaction strategy when context nears its limit",
  "settings.runtime.group.vision.hint":
    "How many history images to keep, and the resolution cap for sent and previewed images",
  "settings.runtime.group.tui.hint": "How the terminal UI notifies you when a turn ends",
  "settings.runtime.group.startup.hint": "Defaults that take effect at startup",
  "settings.runtime.group.power.hint":
    "Prevents idle sleep while online and (on AC power or with work running)",

  // Enum value display (affects display only; the raw value is always submitted)
  "settings.runtime.value.none": "—",
  "settings.runtime.value.on": "On",
  "settings.runtime.value.off": "Off",
  "settings.runtime.value.sandbox.readOnly": "Read-only",
  "settings.runtime.value.sandbox.workspaceWrite": "Workspace write",
  "settings.runtime.value.sandbox.dangerFullAccess": "Full access",
  "settings.runtime.value.notificationMethod.auto": "Auto",
  "settings.runtime.value.notificationMethod.osc9": "OSC 9 (with body)",
  "settings.runtime.value.notificationMethod.bel": "Bell",
  "settings.runtime.value.notificationCondition.unfocused": "Only when unfocused",
  "settings.runtime.value.notificationCondition.always": "Always",

  // Titles and descriptions for known backend fields; unknown keys fall back to the backend text
  "settings.runtime.field.agent.max_turns.label": "Max turns",
  "settings.runtime.field.agent.max_turns.description":
    "Maximum number of turns the agent may take in one conversation",
  "settings.runtime.field.agent.max_direct_children.label": "Max direct child agents",
  "settings.runtime.field.agent.max_direct_children.description":
    "Number of unterminated direct child agents one agent may own at once",
  "settings.runtime.field.agent.max_resident_subagents.label": "Resident subagent capacity",
  "settings.runtime.field.agent.max_resident_subagents.description":
    "Number of subagents this daemon may keep resident; the root agent does not count",
  "settings.runtime.field.agent.system_prompt.label": "System prompt",
  "settings.runtime.field.agent.system_prompt.description":
    "Overrides the default system prompt; leave empty to use the default",
  "settings.runtime.field.agent.skills_catalog_budget.label": "Skills catalog budget (bytes)",
  "settings.runtime.field.agent.skills_catalog_budget.description":
    "Upper bound for the skills catalog injected into the system prompt; truncated or queried per policy when exceeded",
  "settings.runtime.field.power.prevent_idle_sleep.label": "Prevent sleep while working",
  "settings.runtime.field.power.prevent_idle_sleep.description":
    "Prevents idle sleep while online and (on AC power or with work running); keeps waiting for the grace window after the condition clears",
  "settings.runtime.field.power.idle_grace_minutes.label": "Keep-awake grace after condition clears (min)",
  "settings.runtime.field.power.idle_grace_minutes.description":
    "How long to keep blocking sleep after the online and (on AC power or with work running) condition clears; range 1–120",
  "settings.runtime.field.power.remote_touch_minutes.label": "Remote interaction window (min)",
  "settings.runtime.field.power.remote_touch_minutes.description":
    "A remote client such as a phone counts as active if its last request was within this window; must not exceed the keep-awake grace above. Range 1–60",
  "settings.runtime.field.compact.ratio.label": "Compaction trigger ratio (%)",
  "settings.runtime.field.compact.ratio.description":
    "Triggers automatic compaction when context usage reaches this percentage",
  "settings.runtime.field.compact.max_context_length.label": "Max context length (tokens)",
  "settings.runtime.field.compact.max_context_length.description":
    "Global soft cap for the context window (tokens); leave empty to follow the model config (default 200,000). When both the model context length and this cap are set, the smaller value is used",
  "settings.runtime.field.compact.user_budget_tokens.label": "User tokens kept on compaction",
  "settings.runtime.field.compact.user_budget_tokens.description":
    "Number of real user input tokens to keep when compacting",
  "settings.runtime.field.compact.tool_budget_tokens.label": "Tool tokens kept on compaction",
  "settings.runtime.field.compact.tool_budget_tokens.description":
    "Number of complete tool-interaction tokens to keep when compacting",
  "settings.runtime.field.vision.max_history_images.label": "Max history images",
  "settings.runtime.field.vision.max_history_images.description":
    "Maximum number of most recent history images kept in a single request (leave empty to rely only on the model limit; when both apply, the smaller wins)",
  "settings.runtime.field.vision.max_image_dimension.label": "Max image longest edge (px)",
  "settings.runtime.field.vision.max_image_dimension.description":
    "Longest-edge pixel cap for sent images and default high-detail image viewing (256–6000, default 2048)",
  "settings.runtime.field.startup.sandbox.label": "Default sandbox mode",
  "settings.runtime.field.startup.sandbox.description":
    "File-write sandbox at startup; empty means the default mode",
  "settings.runtime.field.tui.notifications.label": "Terminal notifications",
  "settings.runtime.field.tui.notifications.description":
    "Sends a terminal notification when a turn completes or waits for approval; empty means the default (on)",
  "settings.runtime.field.tui.terminal_title.label": "Terminal title",
  "settings.runtime.field.tui.terminal_title.description":
    "Shows the project name and run state in the terminal tab title; empty means the default (on)",
  "settings.runtime.field.tui.notification_method.label": "Notification protocol",
  "settings.runtime.field.tui.notification_method.description":
    "auto picks per terminal; osc9 includes the body, bel just rings",
  "settings.runtime.field.tui.notification_condition.label": "Notification trigger",
  "settings.runtime.field.tui.notification_condition.description":
    "unfocused sends only when the window is unfocused; always sends every time",

  // Row text and controls
  "settings.runtime.field.hostOverride": "Host startup override: {value}",
  "settings.runtime.field.hostEnvironment": "Host environment variable: {value}",
  "settings.runtime.field.defaultValue": "Default {value}",
  "settings.runtime.field.isSet": "Set to {value}",
  "settings.runtime.field.unsaved": "Unsaved",
  "settings.runtime.field.restore": "Restore default",
  "settings.runtime.control.defaultOption": "Default ({value})",
  "settings.runtime.control.unsetOption": "Not set (default {value})",
  "settings.runtime.control.defaultPlaceholder": "Default {value}",
  "settings.runtime.control.systemPromptPlaceholder": "Leave empty to use the default system prompt",
  "settings.runtime.backToGroups": "Runtime",

  // ─── Search ──────────────────────────────────────────────────────────────
  "settings.search.placeholder": "Search settings…",
  "settings.search.ariaLabel": "Search settings",
  "settings.search.clear": "Clear search",
  "settings.search.cancel": "Close search",
  "settings.search.empty": "No matching settings",
  "settings.search.resultsAria": "Settings search results",

  // ─── Remote access (pairing / relay) ────────────────────────────────────
  "settings.remote.title": "Remote Access",
  "settings.remote.qrHintPrefix": "Scan the QR code below to pair your phone via the",
  "settings.remote.phoneEndpoint": "phone-side endpoint",
  "settings.remote.qrHintBody":
    "; you can also enter the pairing code and the phone-side address manually. The field below takes the relay's",
  "settings.remote.desktopEndpoint": "desktop-side endpoint",
  "settings.remote.qrHintSuffix": ", which the local sidecar uses after saving.",
  "settings.remote.mint": "Generate pairing code",
  "settings.remote.minting": "Generating…",
  "settings.remote.remaining": "{seconds}s remaining",
  "settings.remote.pairCodeLabel": "Pairing code",
  "settings.remote.qrLabel": "Pairing QR code",
  "settings.remote.relayLabel": "Relay URL",
  "settings.remote.relayHintPrefix": "Enter the relay's desktop-side endpoint (",
  "settings.remote.relayHintMiddle":
    "); after saving, the local sidecar reconnects with the new address. The phone uses a different address:",
  "settings.remote.save": "Save",
  "settings.remote.savedReconnecting": "Saved, reconnecting",
  "settings.remote.devicesTitle": "Paired devices",
  "settings.remote.noDevices": "No paired devices yet.",
  "settings.remote.disconnected": "Not connected to the desktop service",
  "settings.remote.adminRequired": "Desktop permission required",
  "settings.remote.revoke": "Revoke",
  "settings.remote.revokeDevice": "Revoke {name}",

  // ─── Remote servers (SSH slots) ─────────────────────────────────────────
  "settings.remoteServer.title": "Remote Servers",
  "settings.remoteServer.add": "Add",
  "settings.remoteServer.emptyState":
    "No servers yet. After adding one, a persistent yi-agent runs on that machine over ssh.",
  "settings.remoteServer.status.connected": "Connected",
  "settings.remoteServer.status.connecting": "Connecting",
  "settings.remoteServer.status.installing": "Installing",
  "settings.remoteServer.status.disconnected": "Disconnected",
  "settings.remoteServer.status.error": "Connection failed",
  "settings.remoteServer.stage.probing": "Detecting the remote platform…",
  "settings.remoteServer.stage.downloading": "Downloading remote components…",
  "settings.remoteServer.stage.uploading": "Uploading to the remote host…",
  "settings.remoteServer.stage.unpacking": "Installing on the remote host…",
  "settings.remoteServer.stage.building": "Building local dev binary…",
  "settings.remoteServer.badge.resumed": "Resumed",
  "settings.remoteServer.badge.delta": "Delta",
  "settings.remoteServer.version": " · version {version}",
  "settings.remoteServer.runningVersion": " · running {version}",
  "settings.remoteServer.reinstall": "Reinstall",
  "settings.remoteServer.versionPendingHint":
    "Currently running {running}; reconnect to switch to target version {target}.",
  "settings.remoteServer.reconnectToSwitch": "Reconnect & switch",
  "settings.remoteServer.binaryMissingHint":
    "The remote yi-agent binary is missing and automatic recovery failed. Reinstall to reconnect.",
  "settings.remoteServer.reinstallAndConnect": "Reinstall & connect",
  "settings.remoteServer.devBinaryUnavailableHint":
    "Could not automatically build a matching dev binary for the remote host (see reason above). Commit your changes or install the missing toolchain and retry, or upload a local binary manually.",
  "settings.remoteServer.chooseLocalBinary": "Choose local binary",
  "settings.remoteServer.trustHint":
    "This host's key is not trusted yet. Trusting it writes its fingerprint to known_hosts so later connections no longer ask.",
  "settings.remoteServer.trustAndRetry": "Trust host and retry",
  "settings.remoteServer.versionSkew.message":
    "The remote component ({remote}) is older than the local build ({local}); some newer features may be unavailable.",
  "settings.remoteServer.versionSkew.upgrade": "Upgrade to local version",
  "settings.remoteServer.versionSkew.dismiss": "Later",
  "settings.remoteServer.manualUpload": "Upload binary manually",
  "settings.remoteServer.willUpload": "Will upload {path}",
  "settings.remoteServer.cancel": "Cancel",
  "settings.remoteServer.connect": "Connect",
  "settings.remoteServer.disconnect": "Disconnect",
  // Disconnect only drops the local SSH link (remote tasks keep running); stopping
  // the server kills the persistent remote app-server. Keep the two distinct.
  "settings.remoteServer.disconnectHint": "Disconnects locally; remote tasks keep running",
  "settings.remoteServer.stopServer": "Stop server",
  "settings.remoteServer.stoppingServer": "Stopping...",
  "settings.remoteServer.stopServerConfirmTitle":
    "Stop the persistent remote app-server process",
  "settings.remoteServer.stopServerTooltip":
    "Stop the persistent remote app-server process",
  "settings.remoteServer.addFolder": "Add folder",
  "settings.remoteServer.configureModels": "Configure models",
  "settings.remoteServer.edit": "Edit",
  "settings.remoteServer.remove": "Delete",
  "settings.remoteServer.action.save": "Save",
  "settings.remoteServer.action.remove": "Delete",
  "settings.remoteServer.action.connect": "Connect",
  "settings.remoteServer.action.disconnect": "Disconnect",
  "settings.remoteServer.action.stopServer": "Stop server",
  "settings.remoteServer.action.removeWorkspace": "Remove folder",
  "settings.remoteServer.action.trust": "Trust host",
  "settings.remoteServer.action.reinstall": "Reinstall",
  "settings.remoteServer.actionFailed": "{action} failed: {message}",
  "settings.remoteServer.form.label": "Display name",
  "settings.remoteServer.form.host":
    "ssh target (`user@host`, or an alias from ~/.ssh/config)",
  "settings.remoteServer.form.port": "Port (leave empty to use ssh's default 22)",
  "settings.remoteServer.form.binaryVersion":
    "Remote binary version (leave empty to match this machine)",
  "settings.remoteServer.workspaces": "Saved folders",
  "settings.remoteServer.removeWorkspace": "Remove",
  "settings.remoteServer.removeWorkspaceAria": "Remove workspace {path}",

  // ─── Models ─────────────────────────────────────────────────────────────
  "settings.models.title": "Models",
  "settings.models.subtitle.local": "Manage this machine's global model list and default assignments.",
  "settings.models.subtitle.server": "Manage the model list on server {label} ({host}).",
  "settings.models.addModel": "Add model",
  "settings.models.notConnected": "Not connected to the desktop service",
  "settings.models.loading": "Loading models…",
  "settings.models.loadError": "Unable to read the model list",
  "settings.models.notFoundError": "Model not found; it may have been deleted",
  "settings.models.noDefaultWarning":
    "No default model is set: new conversations will prompt \"no model configured\".",
  "settings.models.setDefaultAction": "Set \"{name}\" as default",
  "settings.models.envInUsePrefix": "Currently in use:",
  "settings.models.envInUseSuffix": "(from .env, not yet in the list)",
  "settings.models.importCurrent": "Import current config",
  "settings.models.keySet": "Key {masked}",
  "settings.models.keyUnset": "No key set",
  "settings.models.section.defaults": "Default assignments",
  "settings.models.defaultModel": "Global default model",
  "settings.models.defaultModelHint": "Used for normal conversations",
  "settings.models.subagentModel": "Subagent model",
  "settings.models.subagentModelHint": "Used for background subtasks; follows global by default",
  "settings.models.followGlobal": "Follow global default",
  "settings.models.followSubagent": "Follow subagent default",
  "settings.models.rolesToggle": "Assign by role (advanced)",
  "settings.models.rolesDefaultAll": "All follow the subagent by default",
  "settings.models.rolesOverridden": "{count} overridden",
  "settings.models.listTitle": "Model list",
  "settings.models.listTitleCount": "Model list ({count})",
  "settings.models.emptyWithEnv": "No entries in the list yet",
  "settings.models.empty": "No models configured yet",
  "settings.models.missingV1Hint":
    "OpenAI-compatible API URLs usually end with /v1; please confirm",
  "settings.models.target.label": "Configuration target",
  "settings.models.target.local": "Local",
  "settings.models.remoteConnectTitle": "Not connected to {label}",
  "settings.models.remoteConnectBody":
    "Connect to read and edit the model configuration on server {label} ({host}).",
  "settings.models.remoteConnectAction": "Connect & load models",
  "settings.models.remoteConnectFailed": "Failed to connect to the server",
  "settings.models.targetBanner.prefix": "Configuring for server {label} ({host})",
  "settings.models.targetBanner.suffix": "— writes to the remote only and does not copy local keys.",
  "settings.models.targetBanner.note":
    "What you see here is the model list on that server; it does not affect this machine's list.",

  // Model list rows
  "settings.models.badge.default": "Default",
  "settings.models.badge.subagent": "Subagent",
  "settings.models.badge.missingV1": "Missing /v1?",
  "settings.models.badge.noKey": "No key",
  "settings.models.roleBoundTitle": "{label} role uses this model: {description}",
  "settings.models.effort.unsupported": "No explicit tiers",
  "settings.models.effort.unknown": "Not probed",
  "settings.models.effort.failed": "Probe failed",
  "settings.models.effort.tooltip": "Supported: {tiers}",
  "settings.models.action.edit": "Edit",
  "settings.models.action.reprobe": "Reprobe",
  "settings.models.action.reprobeShort": "Retest",
  "settings.models.action.reprobeBusy": "Probing…",
  "settings.models.action.reprobeAria": "Reprobe {name}",
  "settings.models.action.delete": "Delete",
  "settings.models.action.deleteAria": "Delete {name}",

  // Model form
  "settings.models.form.back": "← Back",
  "settings.models.form.title.add": "Add model",
  "settings.models.form.title.edit": "Edit {name}",
  "settings.models.form.section.basic": "Basics",
  "settings.models.form.section.connection": "Connection",
  "settings.models.form.section.advanced": "Reasoning & advanced",
  "settings.models.form.name": "Name",
  "settings.models.form.modelId": "Model ID",
  "settings.models.form.apiFormat": "API format",
  "settings.models.form.apiUrl": "API URL",
  "settings.models.form.apiKey": "API key",
  "settings.models.form.keySaved": "Saved {masked}",
  "settings.models.form.keyNotSet": "Not set",
  "settings.models.form.keyPlaceholderAdd": "Enter the API key",
  "settings.models.form.keyPlaceholderEdit": "Leave empty to keep the existing key",
  "settings.models.form.copyFrom": "Copy config from existing model",
  "settings.models.form.copyFromNone": "None (start blank)",
  "settings.models.form.keyCopied": "Will reuse key from {name} ({masked})",
  "settings.models.form.keyCopiedUnset": "{name} has no key set",
  "settings.models.form.keyPlaceholderCopy": "Leave empty to reuse the source key",
  "settings.models.form.nameExists": "Model \"{name}\" already exists; please choose a different name",
  "settings.models.form.reasoningEffort": "Reasoning effort",
  "settings.models.form.contextLength": "Max context length (tokens)",
  "settings.models.form.contextLengthPlaceholder": "Leave empty to use the default (200,000)",
  "settings.models.form.contextLengthInvalid":
    "Max context length must be an integer between 1000 and 10000000",
  "settings.models.form.effortUnset": "Not set",
  "settings.models.form.effortUnsupported": "{tier} (not supported by this model)",
  "settings.models.form.advanced": "Advanced",
  "settings.models.form.apiStyle": "API channel",
  "settings.models.form.apiStyleAuto": "Auto",
  "settings.models.form.test": "Test",
  "settings.models.form.testing": "Testing…",
  "settings.models.form.cancel": "Cancel",
  "settings.models.form.save": "Save",
  "settings.models.form.testOk": "Connection succeeded",
  "settings.models.form.testFail": "Connection failed",

  // ─── Skills ─────────────────────────────────────────────────────────────
  "settings.skills.unavailable": "The current connection cannot read the skill list",
  "settings.skills.listError": "Unable to read the skill list",
  "settings.skills.loading": "Loading skills…",
  "settings.skills.empty": "No skills installed yet",
  "settings.skills.bodyLoading": "Loading…",
  "settings.skills.bodyError": "Unable to read this skill (the file may have been deleted or moved)",
  "settings.skills.pickerAria": "Skills settings project",
  "settings.skills.addTitle": "How to add a Skill",
  "settings.skills.addIntroPrefix": "Put a file named",
  "settings.skills.pathPlaceholder": "skill-name",
  "settings.skills.addIntroSuffix":
    "into a subdirectory of any directory below (the subdirectory name is the skill name). It loads automatically at the start of the next conversation; no restart needed.",
  "settings.skills.dir.project": "Project-level directory",
  "settings.skills.dir.user": "User-level directory",
  "settings.skills.dir.system": "Built-in directory",
  "settings.skills.dir.projectNote": "Applies to this project only",
  "settings.skills.dir.userNote": "Applies to all projects on this machine",
  "settings.skills.dir.systemNote": "Installed with the app; overwritten on upgrade",
  "settings.skills.namingPrefix":
    "A skill name may only contain lowercase letters, digits, and hyphens (e.g.",
  "settings.skills.namingSuffix":
    "), up to 64 characters. The file must start with frontmatter:",
  "settings.skills.example":
    "---\nname: my-skill\ndescription: One sentence about what this skill does and when to use it.\n---\n\nBody: the steps the model follows after loading this skill.",
  "settings.skills.askPrefix": "You can also ask Yi-Agent in chat: use the built-in",
  "settings.skills.askMiddle": "to create a new skill, or the built-in",
  "settings.skills.askSuffix": "to install an existing skill from an external repository.",

  // ─── MCP ────────────────────────────────────────────────────────────────
  "settings.mcp.unavailable": "The current connection cannot read the MCP config",
  "settings.mcp.loadError": "Unable to read the MCP config",
  "settings.mcp.loading": "Loading MCP config…",
  "settings.mcp.empty": "No MCP servers installed",
  "settings.mcp.pickerAria": "MCP settings project",
  "settings.mcp.masterEnabled": "Global MCP enabled",
  "settings.mcp.masterDisabled": "Global MCP disabled",
  "settings.mcp.masterSwitch": "Global MCP switch",
  "settings.mcp.serverSwitch": "{name} switch",
  "settings.mcp.writeFailed": "Save failed; reverted to the previous state",
  "settings.mcp.expandTools": "Expand the tool list for {name}",
  "settings.mcp.toolsUnprobed":
    "Tool list not probed yet (fetched automatically on the server's first call)",
  "settings.mcp.toolsEmpty": "This server provides no tools",
  "settings.mcp.toolCount": "{count} tools ({readOnly} read-only)",
  "settings.mcp.readOnly": "Read-only",
  "settings.mcp.addTitle": "How to add an MCP server",
  "settings.mcp.addIntroPrefix":
    "Tell the assistant \"add an xxx MCP\" (it calls the mcp_reload tool to write the config), or write the server into the file below manually (Claude Desktop-compatible schema).",
  "settings.mcp.addIntroStrong": "Changes take effect next conversation",
  "settings.mcp.addIntroSuffix": "; no restart needed:",
  "settings.mcp.addFootnote":
    "The tool list is probed and cached automatically on the server's first call; the switches above write to disk immediately and make the current conversation reload, but new tools appear only from the next message.",

  // ─── Web search ─────────────────────────────────────────────────────────
  "settings.webSearch.enable": "Enable web search",
  "settings.webSearch.engineTitle": "Search engine",
  "settings.webSearch.currentEngine": "Current engine",
  "settings.webSearch.apiKey": "API Key",
  "settings.webSearch.baseUrl": "Base URL",
  "settings.webSearch.count": "Result count",
  "settings.webSearch.freshness": "Time range",
  "settings.webSearch.freshness.noLimit": "Any time",
  "settings.webSearch.freshness.oneDay": "Past day",
  "settings.webSearch.freshness.oneWeek": "Past week",
  "settings.webSearch.freshness.oneMonth": "Past month",
  "settings.webSearch.freshness.oneYear": "Past year",
  "settings.webSearch.apiKeyPlaceholder": "Enter API Key",
  "settings.webSearch.missingKey": "No API key configured; web search will be unavailable.",
  "settings.webSearch.loading": "Loading…",
  "settings.webSearch.save": "Save",
  "settings.webSearch.saving": "Saving…",
  "settings.webSearch.test": "Test connection",
  "settings.webSearch.testing": "Testing…",
  "settings.webSearch.noChanges": "No changes to save",
  "settings.webSearch.saved": "Saved",
  "settings.webSearch.readFailed": "Failed to read config: {message}",
  "settings.webSearch.saveFailed": "Save failed: {message}",
  "settings.webSearch.testFailed": "Test failed: {message}",
  "settings.webSearch.testDone": "{message} ({ms} ms)",

  // ─── Tags ───────────────────────────────────────────────────────────────
  "settings.tags.title": "Tags",
  "settings.tags.hint":
    "Six fixed colors with names you define; renaming takes effect immediately for all conversations, and existing tag colors do not change.",
  "settings.tags.nameEmpty": "Name cannot be empty",
  "settings.tags.nameTooLong": "Name must be at most {max} characters",
  "settings.tags.inputAria": "{default} tag name",

  // ─── Experimental flags ─────────────────────────────────────────────────
  "settings.flags.readFailed": "Failed to read flags: {message}",
  "settings.flags.loading": "Loading…",
  "settings.flags.empty":
    "No flags registered yet. When a feature lands, register it in the yi-agent-flags registry.",
  "settings.flags.intro":
    "These are experimental features togglable only in this development build; this page does not exist in stable.",
  "settings.flags.sourceExpiry": "Source {source} · expires {expires}",
  "settings.flags.leadHint":
    "Takes effect for new conversations and list refreshes immediately; open conversations refresh their tool set on the next switch.",
  "settings.flags.persistentModeHint": "When enabled, use /persistent in a root conversation to turn on persistent long-running mode for that session only (not inherited across sessions).",
  "settings.flags.leadLimitLabel": "Max bidirectional auto exchanges (times)",
  "settings.flags.leadLimitAria": "Max bidirectional auto exchanges",
  "settings.flags.leadLimitHelp":
    "Prevents runaway back-and-forth between the lead and normal conversations; the counter resets after the user sends a message ({min}–{max}, default {default}).",
  "settings.flags.leadLimitRange": "Enter an integer between {min} and {max}",
  "settings.flags.writeFailedRetry": "Save failed; please retry",
  "settings.flags.switchAria": "{name} switch",

  "settings.tabs.kanban": "Kanban",
  "settings.kanban.loading": "Loading…",
  "settings.kanban.reload": "Reload",
  "settings.kanban.loadFailed": "Failed to load kanban concurrency settings: {message}",
  "settings.kanban.loadFailedFallback":
    "Failed to load kanban concurrency settings; server settings are not loaded.",
  "settings.kanban.refreshFailed": "Failed to refresh load: {message}",
  "settings.kanban.saved": "Saved",
  "settings.kanban.saveFailed": "Save failed: {message}",
  "settings.kanban.target.label": "Kanban settings target",
  "settings.kanban.targetBanner":
    "Managing kanban concurrency and auto-merge settings on {label} ({host}). Time windows follow that server's local time.",
  "settings.kanban.remoteDisconnected":
    "Not connected to {label} ({host}). Connect to view and edit its kanban settings.",
  "settings.kanban.remoteConnectAction": "Connect now",
  "settings.kanban.remoteConnecting": "Connecting…",
  "settings.kanban.remoteConnectFailed":
    "Failed to connect to server. Check remote settings and try again.",
  "settings.kanban.live.title": "Current load",
  "settings.kanban.live.effective": "Effective limit",
  "settings.kanban.live.running": "Active sessions",
  "settings.kanban.live.hint":
    "Includes regular sessions and kanban tasks. The effective limit is derived live from the windows below and the default.",
  "settings.kanban.refresh": "Refresh",
  "settings.kanban.default.title": "Default concurrency",
  "settings.kanban.default.aria": "Default concurrency",
  "settings.kanban.default.hint":
    "Used when no window matches. Setting it to 0 pauses automatic kanban dispatch without affecting sessions you start manually.",
  "settings.kanban.windows.title": "Window concurrency rules",
  "settings.kanban.windows.hint":
    "Evaluated against the service machine's local time; the first matching rule from top to bottom wins.",
  "settings.kanban.window.title": "Window {n}",
  "settings.kanban.window.moveUp": "Move window {n} up",
  "settings.kanban.window.moveDown": "Move window {n} down",
  "settings.kanban.window.remove": "Remove window {n}",
  "settings.kanban.moveUp": "Move up",
  "settings.kanban.moveDown": "Move down",
  "settings.kanban.allDay": "All day",
  "settings.kanban.window.allDayAria": "Window {n} all day",
  "settings.kanban.window.startAria": "Window {n} start time",
  "settings.kanban.window.endAria": "Window {n} end time",
  "settings.kanban.window.maxAria": "Window {n} concurrency limit",
  "settings.kanban.timeRangeSeparator": "to",
  "settings.kanban.maxTasks": "Concurrency limit",
  "settings.kanban.addWindow": "Add window",
  "settings.kanban.saving": "Saving…",
  "settings.kanban.save": "Save",
  "settings.kanban.weekday.Aria": "Window {n} {day}",
  "settings.kanban.weekday.0": "Mon",
  "settings.kanban.weekday.1": "Tue",
  "settings.kanban.weekday.2": "Wed",
  "settings.kanban.weekday.3": "Thu",
  "settings.kanban.weekday.4": "Fri",
  "settings.kanban.weekday.5": "Sat",
  "settings.kanban.weekday.6": "Sun",
  "settings.kanban.autoMerge.title": "AutoMerge",
  "settings.kanban.autoMerge.label": "AutoMerge",
  "settings.kanban.autoMerge.hint":
    "When enabled, cards awaiting merge are automatically added to the merge queue. When disabled, you add them manually.",
  "settings.kanban.invalid.default": "Default concurrency must be an integer between 0 and 65535",
  "settings.kanban.invalid.days": "Window {n} must select at least one day",
  "settings.kanban.invalid.maxTasks":
    "Window {n} concurrency must be an integer between 0 and 65535",
  "settings.kanban.invalid.startFormat": "Window {n} start time is malformed (expected HH:MM)",
  "settings.kanban.invalid.endFormat":
    "Window {n} end time is malformed (expected HH:MM or 24:00)",
  "settings.kanban.invalid.order": "Window {n} start time must be earlier than its end time",
};
