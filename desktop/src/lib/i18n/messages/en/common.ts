/**
 * English copy for the `common` module: cross-domain action/state words
 * (`common.ok`, ...) plus the user-visible text that lives in the pure `lib/`
 * helpers (`common.<domain>.*`).
 *
 * Mirrors `zh/common.ts` key-for-key; the `Record<keyof typeof zhCommon, string>`
 * annotation makes a missing or misspelled key a compile error.
 *
 * Anything that is protocol or data — slash command names, model ids, tool names,
 * raw backend errors, paths — stays untranslated in both files.
 */

import type { zhCommon } from "../zh/common";

export const enCommon: Record<keyof typeof zhCommon, string> = {
  // —— Cross-domain actions and states ——
  "common.ok": "OK",
  "common.cancel": "Cancel",
  "common.save": "Save",
  "common.delete": "Delete",
  "common.close": "Close",
  "common.retry": "Retry",
  "common.copy": "Copy",
  "common.copied": "Copied",
  "common.loading": "Loading…",
  "common.search": "Search",
  "common.refresh": "Refresh",
  "common.none": "None",
  "common.unknown": "Unknown",
  "common.enabled": "On",
  "common.disabled": "Off",
  "common.itemCount": "{count} items",

  // —— Time ——
  "common.time.unknown": "Unknown",
  "common.time.justNow": "Just now",
  "common.time.minutesAgo": "{count} min ago",
  "common.time.hoursAgo": "{count} hr ago",
  "common.time.daysAgo": "{count} d ago",

  // —— Colour tags ——
  "common.color.red": "Red",
  "common.color.orange": "Orange",
  "common.color.yellow": "Yellow",
  "common.color.green": "Green",
  "common.color.blue": "Blue",
  "common.color.purple": "Purple",

  // —— Errors / pre-flight ——
  "common.error.imageReadFailed": "Could not read file: {name}",
  "common.error.heicTranscode":
    "Could not convert HEIC image \u201c{name}\u201d: this device cannot decode HEIC in the browser. Export it as JPEG from Photos and try again.",
  "common.error.transcodedTooLarge":
    "Converted image \u201c{name}\u201d exceeds the {limit} MB limit (about {size} MB); crop or downscale it and try again.",
  "common.error.webSearchTestFailed": "Test failed: the response could not be parsed",

  // —— Connection ——
  "common.conn.disconnected":
    "The connection to your computer was lost. Reconnecting automatically — no action needed.",
  "common.conn.noComputer":
    "Desktop app not connected. Make sure the desktop app is running; the connection resumes automatically once it is.",
  "common.conn.connected": "Connected",
  "common.conn.connecting": "Connecting…",
  "common.conn.exited": "Disconnected, reconnecting…",
  "common.conn.failed": "Connection failed, retrying…",

  // —— Slash commands ——
  "common.slash.clear": "Clear the conversation context",
  "common.slash.compact": "Compact the conversation history",
  "common.slash.fork": "Fork a new copy of this conversation (requires an idle session)",
  "common.slash.config": "Show the current configuration",
  "common.slash.usage": "View token usage and context occupancy",
  "common.slash.context": "View current context occupancy and composition",
  "common.slash.help": "Show help",
  "common.slash.side":
    "Open a temporary aside (read-only, based on the context when it was created)",
  "common.slash.back": "Return from the aside to the main conversation",
  "common.slash.sideClose": "Close the current aside",
  "common.slash.persistent": "Toggle persistent long-running mode for this session",
  "common.slash.group.session": "Session",
  "common.slash.group.side": "Aside",
  "common.slash.group.status": "Status",
  "common.slash.group.help": "Help",
  "common.slash.noArgs": "{command} takes no arguments",

  // —— Tool summaries ——
  "common.tool.askLead": "Message the lead: {message}",
  "common.tool.leadCreateThread": "Create session",
  "common.tool.leadCreateThreadWithTitle": "Create session: {title}",
  "common.tool.leadSendMessage": "Message session",
  "common.tool.leadSendMessageWithBody": "Message session: {message}",
  "common.tool.leadCloseThread": "Close session",
  "common.tool.leadCloseThreadWithId": "Close session: {id}",
  "common.tool.leadDeleteThread": "Delete session",
  "common.tool.leadDeleteThreadWithId": "Delete session: {id}",
  "common.tool.listSessions": "List sessions",
  "common.tool.listSessionsInProject": "List sessions ({project})",
  "common.tool.sendToSession": "Message session",
  "common.tool.sendToSessionWithBody": "Message session: {message}",

  // —— Pairing repair ——
  "common.repair.deviceRemoved": "This device was removed from the desktop. Pair it again.",

  // —— Onboarding ——
  "common.onboarding.missingProvider": "No API format selected",
  "common.onboarding.missingModel": "No model identifier set",
  "common.onboarding.invalidApiUrl": "API URL format is invalid",
  "common.onboarding.missingApiKey": "No API key set",

  // —— Usage card ——
  "common.usage.titleTotals": "Token usage",
  "common.usage.titleSnapshot": "This turn's usage",

  // —— Skills ——
  "common.skills.scope.project": "Project",
  "common.skills.scope.user": "User",
  "common.skills.scope.system": "Built-in",

  // —— Model picker ——
  "common.models.followDefault": "Follow global default",
  "common.models.followDefaultWith": "Follow global default · {model}",
  "common.models.effortAuto": "Auto",
  "common.models.effortAutoWith": "Auto ({effort})",
  "common.models.effortUnsupported": "{effort} (not supported by this model)",
  "common.models.role.explore": "Code search, research, and information gathering",
  "common.models.role.plan": "Design, breakdown, and architecture trade-offs",
  "common.models.role.coding": "Writing, editing, and debugging code",
  "common.models.role.review": "Code review, risk checks, and sign-off",
  "common.models.role.chore": "Routine upkeep, cleanup, and mechanical tidying",

  // —— Attachments ——
  "common.attach.unsupportedType": "Unsupported file type: {ext}",
  "common.attach.unsupportedTypeNoExt": "Unsupported file type: (no extension)",
  "common.attach.unsupportedImageType": "Unsupported image type: {ext}",
  "common.attach.unsupportedImageTypeNoExt": "Unsupported image type: (no extension)",
  "common.attach.tooLargeFile": "File exceeds the 50 MB limit",
  "common.attach.tooLargeImage": "Image exceeds the 20 MB limit",

  // —— Kanban ——
  "common.kanban.column.queued": "Queued",
  "common.kanban.column.doing": "In progress",
  "common.kanban.column.needDecision": "Needs attention",
  "common.kanban.column.done": "Done",
  "common.kanban.status.merging": "Merging",
  "common.kanban.status.mergeQueuedPosition": "Merge queue #{position}",
  "common.kanban.status.mergeQueued": "In merge queue",
  "common.kanban.status.preQueued": "Pending enqueue",
  "common.kanban.status.queued": "Queued",
  "common.kanban.status.waitingDeps": "Waiting on dependencies",
  "common.kanban.status.depFailed": "Dependency failed",
  "common.kanban.status.depCancelled": "Dependency cancelled",
  "common.kanban.status.depMissing": "Dependency deleted",
  "common.kanban.status.depAbnormal": "Dependency problem",
  "common.kanban.status.runningStale": "Running · lost contact",
  "common.kanban.status.running": "Running",
  "common.kanban.status.needsYou": "Needs attention",
  "common.kanban.status.awaitingMerge": "Awaiting merge",
  "common.kanban.status.done": "Done",
  "common.kanban.status.failed": "Failed",
  "common.kanban.status.cancelled": "Cancelled",
  "common.kanban.status.doingStale": "In progress · lost contact",
  "common.kanban.status.doing": "In progress",

  // —— Subagent states ——
  "common.subagent.state.queued": "Queued",
  "common.subagent.state.running": "Running",
  "common.subagent.state.waitingForResource": "Waiting for resources",
  "common.subagent.state.waitingForPermission": "Waiting for approval",
  "common.subagent.state.waitingForChildren": "Waiting for subtasks",
  "common.subagent.state.paused": "Paused",
  "common.subagent.state.completed": "Completed",
  "common.subagent.state.completedNoChanges": "Completed, no changes",
  "common.subagent.state.blocked": "Blocked",
  "common.subagent.state.stalled": "Stalled",
  "common.subagent.state.timedOut": "Timed out",
  "common.subagent.state.budgetExhausted": "Budget exhausted",
  "common.subagent.state.failed": "Failed",
  "common.subagent.state.cancelled": "Cancelled",
  "common.subagent.state.recoveryRequired": "Recovery required",
  "common.subagent.state.unknown": "Unknown state",

  // —— Background processes ——
  "common.process.starting": "Starting",
  "common.process.running": "Running",
  "common.process.ready": "Ready",
  "common.process.exited": "Exited",
  "common.process.killed": "Terminated",
  "common.process.failedToStart": "Failed to start",
  "common.process.abnormalExit": "Abnormal exit",

  // —— Dynamic Island ——
  "common.island.wing.runningCount": "{count} running",
  "common.island.wing.awaitingCount": "{count} pending",
  "common.island.wing.finishedCount": "{count} done",
  "common.island.aria.runningAwaiting": "{running} running, {awaiting} awaiting approval",
  "common.island.aria.runningFinishedFailed":
    "{running} running, {finished} finished (incl. failures)",
  "common.island.aria.runningFinished": "{running} running, {finished} finished",
  "common.island.aria.running": "{running} running",
  "common.island.aria.awaiting": "{awaiting} awaiting approval",
  "common.island.aria.finishedFailed": "{finished} finished (incl. failures)",
  "common.island.aria.finished": "{finished} finished",

  // —— Aside ——
  "common.side.blocked.attachments": "Handle the pending attachments first",
  "common.side.blocked.commandInSide": "Cannot run /{command} in an aside; return to the main conversation first",
  "common.side.blocked.readonlyClose": "Read-only devices cannot close an aside",
  "common.side.blocked.unsupported": "The current host does not support asides",
  "common.side.blocked.nested": "Cannot start an aside from within an aside",
  "common.side.blocked.readonlyOpen": "Read-only devices cannot start an aside",
  "common.side.blocked.notConnected": "Not connected yet; cannot start an aside",
  "common.side.blocked.noParent": "Open a conversation first, then start an aside",
  "common.side.closed.userClosed": "This aside was closed",
  "common.side.closed.expired": "This aside was closed after a long idle period",
  "common.side.closed.parentCleared": "The parent conversation was cleared; this aside was closed",
  "common.side.closed.parentDeleted": "The parent conversation was deleted; this aside was closed",
  "common.side.closed.hostShutdown": "The host exited; this aside was closed",
  "common.side.closed.clientDisconnected": "The connection dropped; this aside was closed",
  "common.side.closed.featureDisabled": "Asides were turned off; this aside was closed",
  "common.side.closed.resourceLost": "A resource the aside depended on was lost; this aside was closed",
  "common.side.closed.unknown": "This aside was closed ({reason})",
  "common.side.closeUnconfirmed": "The aside close was not confirmed; try again shortly",
  "common.side.busy": "The aside is still answering; wait for this turn to end or press Esc to stop",
  "common.side.disconnectedCannotAsk": "The connection dropped; cannot ask",

  // —— Image placeholders ——
  "common.image.placeholder": "Image",
  "common.image.strippedNote": "[{label} not included in the snapshot]",

  // —— Misc ——
  "common.misc.runningSessions": "{count} sessions running",
  "common.misc.runningAgents": "{count} agents running",
  "common.misc.runningSessionsAndAgents": "{sessions}, {agents} total",
  "common.misc.remoteCannotSetSidecar":
    "A remote client cannot configure the local sidecar",
  "common.misc.transcriptStalled":
    "The reading position could not be located; click to relocate",
  "common.misc.fontScale.small": "Small",
  "common.misc.fontScale.standard": "Standard",
  "common.misc.fontScale.large": "Large",
  "common.misc.delegation.unavailable": "This conversation cannot delegate to a subagent right now",
  "common.misc.delegation.authorityDenied":
    "The runtime rejected this conversation's delegation permission",
  "common.misc.delegation.sessionClosed":
    "This conversation is closed and cannot delegate to a subagent",
  "common.misc.delegation.stale":
    "This conversation's delegation connection expired; it will retry next turn",
  "common.misc.delegation.unknown": "Subagent delegation is in an unexpected state",
  "common.misc.superpowersInstallPrompt":
    "Please install the Superpowers skill set into `~/.yi-agent/skills/` for me. Steps:\n1. Clone the repo with `git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers-install` (clean up the temp dir first if it already exists);\n2. Make sure `~/.yi-agent/skills` exists, then copy every subdirectory under `/tmp/superpowers-install/skills/` into `~/.yi-agent/skills/`;\n3. Clean up the `/tmp/superpowers-install` temp dir;\n4. Verify `~/.yi-agent/skills/` now contains `brainstorming` and `writing-plans`, briefly report the installed skill list, and remind me that it takes effect in the next turn.",
  "common.misc.trace.blankText": "Message cannot be empty",
  "common.misc.trace.queued": "Message queued",
  "common.misc.trace.cancelSubmitted": "Cancel request submitted",
  "common.misc.trace.nothingToCancel": "This task has no cancellable subtasks right now.",
  "common.misc.trace.confirmationExpired":
    "The cancel confirmation expired. Preview again, then confirm.",
  "common.misc.trace.cancelFailed": "Cancel failed. Preview again, then retry.",
  "common.misc.trace.cancelFailedDetail": "{base} ({detail})",
  "common.misc.trace.waitingMessage": "Still waiting for the server to confirm; no result yet.",
  "common.misc.trace.waitingPreview": "The preview has not returned yet; the result is undetermined.",
  "common.misc.trace.waitingConfirm": "The cancel request has not returned yet; the result is undetermined.",
  "common.slash.sideUsage": "[question]",
  "common.slash.persistentUsage": "[on|off]",
  "common.image.missingUploadId": "The image/upload/begin response is missing uploadId",
  "common.image.missingCommittedPath": "The image/upload/commit response is missing path",
};
