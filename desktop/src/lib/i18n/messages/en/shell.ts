import type { zhShell } from "../zh/shell";

export const enShell: Record<keyof typeof zhShell, string> = {
  // —— Sidebar / chat / input (seeded by Task 3) ——
  "sidebar.newThread": "New session",
  "sidebar.search": "Search sessions",
  "chat.send": "Send",
  "chat.stop": "Stop",
  "chat.placeholder": "Type a message, Enter to send",

  // ══════════════════════════════════════════════════════════════════════════
  // app.*
  // ══════════════════════════════════════════════════════════════════════════
  "app.crashed.title": "Something went wrong",
  "app.crashed.body":
    "An interface error stopped the whole page. Your conversations live on the server, so reloading loses nothing.",
  "app.crashed.reload": "Reload",

  "app.loadTimeout": "Loading timed out. Please retry.",
  "app.activationFailed": "Activation failed",
  "app.activationTimeout": "Activation timed out",
  "app.runtimeNotReady":
    "Runtime not ready: {reason}. Reselect this session to retry.",
  "app.threadBusy":
    "This session is open in another channel or window (read-only view). Close it there and reselect this session to continue.",
  "app.connectionRebuiltSync":
    "The connection was rebuilt and content has not finished loading. Retry to resume the session.",
  "app.connectionRebuilt": "The connection was rebuilt",
  "app.connectionRebuiltRetry":
    "The connection was rebuilt. Reselect this session to retry.",

  "app.compactBusy": "/compact must wait for the current task to finish or Stop first",
  "app.compactNotReady": "Runtime not ready; compaction cancelled",
  "app.unknownResult": "Unknown result",
  "app.slashBusy": "/{name} must wait for the current task to finish or Stop first",
  "app.noUsageYet": "This session has no usage recorded yet",
  "app.forkRunning": "This session is running; fork it after it finishes",
  "app.forkFailed": "Fork failed: {error}",
  "app.clearNotReady": "Runtime not ready; clear cancelled",
  "app.cleared": "Conversation cleared",
  "app.clearFailed": "Clear failed: {error}",
  "app.unknownCommand": "Unknown command: /{name}",
  "app.persistentEnabled": "Persistent mode enabled (this session only)",
  "app.persistentDisabled": "Persistent mode disabled",
  "app.persistentFlagOff": "Enable persistent_mode first in Settings → Experiments",
  "app.persistentInvalidArg": "Usage: /persistent [on|off]",
  "app.persistentFailed": "Failed to toggle persistent mode: {error}",
  "app.persistentInSide": "Cannot run /persistent in an aside; return to the main conversation first",
  "app.persistentNotReady": "Runtime not ready; persistent mode toggle cancelled",
  "app.draftSlashNeedsMessage":
    "Send a message to start the session before using /{name}",

  "app.connectingWait": "Connecting, please wait",
  "app.remoteDraftOffline": "Remote server is not connected. Please try again.",
  "app.syncingWait": "Syncing, please wait",
  "app.preparingSend":
    "The runtime is being prepared; it will send when ready. Switching sessions or editing the draft cancels this send.",
  "app.sendCancelledNotReady":
    "The runtime is still not ready and this send was cancelled. Your draft is saved; try again later.",
  "app.contentNotLoaded": "Content has not finished loading; retry first",
  "app.sendBlockedAttachment":
    "A task is running; attachments must wait until it finishes or you stop it",
  "app.clearedElsewhere":
    "The conversation was cleared elsewhere. Reloading it now.",

  "app.kanbanAddFailed": "Failed to add Kanban: {error}",
  "app.kanbanRemoveFailed": "Failed to remove Kanban: {error}",
  "app.installSessionFailed":
    "Could not create the install session. Check the connection and retry.",
  "app.installSendFailed":
    "The install session was created, but sending the install command failed. Try again later.",

  "app.filter.all": "All supported formats",
  "app.filter.documents": "Documents",
  "app.filter.images": "Images",
  "app.attachmentProblem": "{name}: {problem}",
  "app.attachmentReadError": "{name}: {error}",
  "app.attachmentPendingPreview": "Preview available after sending",
  "app.sideImageReadForbidden": "Side questions never read the parent conversation's images",
  "app.attachmentImageReadFailed": "Could not read image: {error}",

  "app.delete.childrenRunning":
    "This session still has {count} subagents running; deleting it will stop them too.",
  "app.delete.worktreeRemove":
    "The card worktree will also be deleted: {path} ({reason})",
  "app.delete.worktreeKeep": "The card worktree will be kept: {reason}",
  "app.delete.irreversible": "Deletion is irreversible.",
  "app.delete.continue": "Continue?",
  "app.delete.worktreeLeft":
    "The card worktree could not be deleted and remains at: {path}\nReason: {reason}",
  "app.avatarFailed": "Failed to change the lead avatar: {error}",
  "app.batchErrors": "{failed}/{total} operations failed: {first}",

  "app.readonlyDevice":
    "Read-only device: you can view side conversations and return with /back, but cannot ask or close",
  "app.status.side.readonly": "read-only",
  "app.status.side.back": "/back to return",
  "app.status.side.parentApproval":
    "The parent session is awaiting approval; return to the main session to handle it",
  "app.side.help":
    "Side conversations use the context from when they were created and are read-only. You can keep asking; /back or /side-close both exit and discard this side conversation (the answer stops), and re-entering starts fresh. Use /usage to see this side conversation's usage.",
  "app.side.helpArgSuffix": "For help on {command}, see the main session.",
  "app.side.config":
    "This side conversation uses the model and configuration from when it was created; return to the main session to change models or permissions, then reopen it.",
  "app.side.usage":
    "Input {input}, output {output}, cache write {cacheCreation}, cache read {cacheRead}, reasoning {reasoning}",
  "app.side.usageComplete": ".",
  "app.side.usageInProgress": " (in progress).",
  "app.side.noneOpen": "No side conversation is open",
  "app.side.alreadyMain": "Already in the main session",
  "app.side.turnFailed": "This side conversation turn failed",

  "app.transcriptUnrenderable": "Part of this session's content could not be rendered",
  "app.loadFailed": "Loading failed",
  "app.aria.threadList": "Session list",
  "app.aria.detailPanel": "Session details",
  "app.aria.detailPanelToggle": "Session details panel",
  "app.aria.sidebarExpand": "Expand sidebar",
  "app.sidebar.expand": "Expand sidebar ({mod}B)",
  "app.aria.sidebarCollapse": "Collapse sidebar",
  "app.sidebar.collapse": "Collapse sidebar ({mod}B)",
  "app.detail.expand": "Expand session details",
  "app.detail.collapse": "Collapse session details",
  "app.detail.resizeAria": "Resize the session details panel",
  "app.detail.close": "Close details",
  "app.detail.tab.subagents": "Subagents",
  "app.detail.tab.processes": "Background processes",
  "app.detail.tab.inference": "Inference speed",
  "app.detail.tab.preview": "Live Stage",
  "app.detail.tab.files": "Files",
  "app.detail.tab.newTab": "New tab",
  "app.detail.tab.sideChat": "Side chat",

  // ══════════════════════════════════════════════════════════════════════════
  // app.workspace.* — browser-style tab strip and New Tab launcher
  // ══════════════════════════════════════════════════════════════════════════
  "app.workspace.newTabTitle": "Workspace",
  "app.workspace.newTabSubtitle": "Choose a view to open in a new tab",
  "app.workspace.card.files.desc": "Browse, preview, and edit project files",
  "app.workspace.card.subagents.desc": "Inspect subagent tasks and traces",
  "app.workspace.card.processes.desc": "Monitor managed background processes",
  "app.workspace.card.inference.desc": "Live token throughput and telemetry",
  "app.workspace.card.preview.desc": "Interactive local dev preview stage",
  "app.workspace.card.sideChat.desc": "Ask follow-up questions alongside the main conversation",
  "app.workspace.tab.add": "Open new tab",
  "app.workspace.tab.close": "Close tab",

  // ══════════════════════════════════════════════════════════════════════════
  // app.files.* — project file explorer, viewers, and lightweight editor
  // ══════════════════════════════════════════════════════════════════════════
  "app.files.filterPlaceholder": "Filter files…",
  "app.files.showHidden": "Show hidden files",
  "app.files.refresh": "Refresh",
  "app.files.emptyDir": "This directory is empty",
  "app.files.noWorkspace": "No project directory associated with this session",
  "app.files.mode.preview": "Preview",
  "app.files.mode.source": "Source",
  "app.files.action.edit": "Edit",
  "app.files.action.save": "Save",
  "app.files.action.saving": "Saving…",
  "app.files.action.revert": "Revert",
  "app.files.action.reload": "Reload",
  "app.files.action.wrap": "Wrap",
  "app.files.action.reveal": "Reveal in file manager",
  "app.files.conflict.banner": "This file was modified externally since you opened it.",
  "app.files.conflict.reload": "Reload latest",
  "app.files.conflict.overwrite": "Overwrite anyway",
  "app.files.unsaved.prompt": "You have unsaved changes in {name}.",
  "app.files.unsaved.save": "Save & close",
  "app.files.unsaved.discard": "Discard",
  "app.files.unsaved.cancel": "Cancel",
  "app.files.fallback.binary": "Binary file cannot be previewed as text.",
  "app.files.fallback.tooLarge": "File exceeds the inline preview size limit ({size}).",
  "app.files.zoom.fit": "Fit",
  "app.files.pdf.pageOf": "{page} / {total}",
  "app.files.overwrite.title": "Replace existing items?",
  "app.files.overwrite.bodySingle": "\"{path}\" already exists at the destination. Replace it?",
  "app.files.overwrite.bodyMultiple": "{count} items already exist at the destination. Replace all?",
  "app.files.overwrite.more": "and {count} more",
  "app.files.overwrite.confirm": "Replace",
  "app.files.overwrite.cancel": "Cancel",
  "app.files.context.delete": "Delete",
  "app.files.delete.title": "Delete Item",
  "app.files.delete.bodyFile": "Permanently delete file \"{path}\"? This cannot be undone.",
  "app.files.delete.bodyDir": "Permanently delete folder \"{path}\" and all its contents? This cannot be undone.",
  "app.files.delete.confirm": "Delete Permanently",
  "app.files.delete.cancel": "Cancel",
  "app.files.dnd.attachHint": "Attach to chat",
  "app.files.dnd.errorDismiss": "Dismiss error",
  "app.files.toggleTree.show": "Show file tree",
  "app.files.toggleTree.hide": "Hide file tree",
  "app.files.resizeTreeAria": "Resize file tree",

  // ══════════════════════════════════════════════════════════════════════════
  // app.preview.* — Live Stage (Settings → Features `live_stage_enabled`, off by default)
  // ══════════════════════════════════════════════════════════════════════════
  "app.preview.status.live": "LIVE",
  "app.preview.status.replay": "Replay",
  "app.preview.status.disconnected": "Disconnected",
  "app.preview.urlPlaceholder": "http://localhost:5173",
  "app.preview.urlAria": "Preview URL",
  "app.preview.urlInvalid": "Only local http addresses (localhost / 127.0.0.1) are allowed",
  "app.preview.detectedFrom": "Detected · from process {name}",
  "app.preview.detectedLabel": "Detected addresses",
  "app.preview.refresh": "Reload preview",
  "app.preview.viewport.auto": "Auto",
  "app.preview.viewport.desktop": "Desktop",
  "app.preview.viewport.tablet": "Tablet",
  "app.preview.viewport.mobile": "Mobile",
  "app.preview.viewportAria": "Viewport width",
  "app.preview.demoWidth": "Demo width",
  "app.preview.autoReload": "Auto reload",
  "app.preview.autoReloadTitle":
    "Automatically reload preview after file changes (turn off for HMR dev servers)",
  "app.preview.openExternal": "Open in external browser",
  "app.preview.play": "Auto replay",
  "app.preview.pause": "Pause replay",
  "app.preview.replayDisabledTurnRunning":
    "Replay is unavailable while a task is running — available once it finishes",
  "app.preview.replayDisabledAllSkipped":
    "All steps are skipped — restore at least one step to replay",
  "app.preview.speedSlow": "Slow 2.5s",
  "app.preview.speedMedium": "Medium 1.5s",
  "app.preview.speedFast": "Fast 0.8s",
  "app.preview.speedAria": "Replay step interval",
  "app.preview.progressAria": "Replay progress",
  "app.preview.backToLive": "Back to LIVE",
  "app.preview.stepCount": "{current} / {total}",
  "app.preview.stepLabel": "Step {step} · {summary}",
  "app.preview.stepFallback": "Step {step}",
  "app.preview.hotReload": "Hot Reload",
  "app.preview.skipStep": "Skip this step",
  "app.preview.unskipStep": "Restore this step",
  "app.preview.noUrl": "No preview address yet",
  "app.preview.waiting": "Waiting for a local dev server…",
  "app.preview.startHint": "Start a local dev server, or type a local address above.",
  "app.preview.runningProcesses": "Running background processes",
  "app.preview.noProcesses": "This session has no background processes yet.",
  "app.preview.frameTitle": "Live Stage frame",
  "app.preview.guide.button": "Guide",
  "app.preview.guide.title": "Quick start: Live Stage",
  "app.preview.guide.close": "Close guide",
  "app.preview.guide.step1Title": "Connect a local page",
  "app.preview.guide.step1Body":
    "Ask AI to start your dev server (auto-detected), or enter http://localhost:... in the address bar above.",
  "app.preview.guide.step2Title": "Live preview as you edit",
  "app.preview.guide.step2Body":
    "The preview reloads after file edits. Switch viewport presets or toggle Demo width for a wider stage.",
  "app.preview.guide.step3Title": "Timeline replay",
  "app.preview.guide.step3Body":
    "Each file change saves a snapshot. Scrub or auto-replay history, or return to LIVE anytime.",
  "app.preview.guide.promptLabel": "Try asking AI",
  "app.preview.guide.promptText":
    "Start this project's local dev server so I can preview it in the Live Stage panel.",
  "app.preview.guide.copy": "Copy",
  "app.preview.guide.copied": "Copied",
  "app.preview.guide.gotIt": "Got it",

  // ══════════════════════════════════════════════════════════════════════════
  // inference.* — inference-speed telemetry panel (experimental, off by default)
  // ══════════════════════════════════════════════════════════════════════════
  "inference.tokPerSec": "tok/s",
  "inference.ttft": "TTFT",
  "inference.outputTokens": "Output tokens",
  "inference.pureInference": "Pure inference",
  "inference.estimated": "~est",
  "inference.estimatedHint": "Token count estimated heuristically",
  "inference.prefill": "Prefill",
  "inference.decode": "Decode",
  "inference.tool": "Tool",
  "inference.waterfall": "Code / token waterfall",
  "inference.live": "Live",
  "inference.measuring": "Pending",
  "inference.emptyHint": "Waiting for inference events…",
  "inference.waveAria": "Throughput waveform",
  "inference.chartAria": "Inference speed telemetry",

  // ══════════════════════════════════════════════════════════════════════════
  // ui.*
  // ══════════════════════════════════════════════════════════════════════════
  "ui.mode.normal": "Normal",
  "ui.mode.yolo": "YOLO",
  "ui.mode.unknown": "Mode",
  "ui.mode.aria": "Permission mode: {mode}",
  "ui.mode.unknownValue": "unknown",
  "ui.mode.confirmTitle": "Enable YOLO mode?",
  "ui.mode.confirmSkip": "Skips tool-approval prompts.",
  "ui.mode.confirmSandbox": "Relaxes the OS sandbox to full access.",
  "ui.mode.confirmBlacklist": "Blacklisted commands are still hard-denied.",
  "ui.mode.cancel": "Cancel",
  "ui.mode.confirm": "Confirm YOLO",

  // ══════════════════════════════════════════════════════════════════════════
  // sidebar.*
  // ══════════════════════════════════════════════════════════════════════════
  "sidebar.searchPlaceholder": "Search sessions…",
  "sidebar.workspaces": "Workspaces",
  "sidebar.toggleSearch": "Toggle search",
  "sidebar.addWorkspace": "Add workspace",
  "sidebar.clearSearch": "Clear search",
  "sidebar.settings": "Settings",
  "sidebar.chooseDirectory": "Choose a directory to begin",
  "sidebar.noMatches": "No matching sessions",
  "sidebar.pullToRefresh": "Pull to refresh",
  "sidebar.releaseToRefresh": "Release to refresh",
  "sidebar.refreshing": "Refreshing…",
  "sidebar.refreshOffline": "Offline",
  "sidebar.refreshFailed": "Refresh failed",
  "sidebar.pinned": "Pinned",
  "sidebar.collapse": "Collapse",
  "sidebar.expand": "Expand",
  "sidebar.collapsePinned": "Collapse pinned",
  "sidebar.expandPinned": "Expand pinned",
  "sidebar.newThreadHere": "New thread here",
  "sidebar.removeFromList": "Remove from list",
  "sidebar.browse": "Browse…",
  "sidebar.openKanban": "Open Kanban",
  "sidebar.addKanban": "Add Kanban",
  "sidebar.removeKanban": "Remove Kanban",
  "sidebar.unlink": "Unlink",
  "sidebar.linkFolder": "Link folder…",
  "sidebar.kanbanRow": "Kanban",
  "sidebar.openKanbanAria": "Open Kanban for {name}",
  "sidebar.group.collapseAria": "Collapse group {name}",
  "sidebar.group.expandAria": "Expand group {name}",
  "sidebar.group.descriptionPlaceholder": "(Click to add a description)",
  "sidebar.group.delete": "Delete group",
  "sidebar.group.namePlaceholder": "Group name",
  "sidebar.group.descriptionFieldPlaceholder": "Description (optional)",
  "sidebar.group.create": "Create",
  "sidebar.group.cancel": "Cancel",
  "sidebar.group.crossWorkspace":
    "The selected sessions are not in the same workspace and cannot be grouped",
  "sidebar.group.newGroupButton": "New group ({count})",
  "sidebar.menu.selectedCount": "{count} sessions selected",
  "sidebar.menu.tagsAria": "Tags",
  "sidebar.menu.noTags": "No tag",
  "sidebar.menu.forkMulti": "Duplicate ({count})",
  "sidebar.menu.fork": "Duplicate",
  "sidebar.menu.rename": "Rename",
  "sidebar.menu.pin": "Pin",
  "sidebar.menu.unpin": "Unpin",
  "sidebar.menu.pinMulti": "Pin ({count})",
  "sidebar.menu.unpinMulti": "Unpin ({count})",
  "sidebar.menu.deleteConfirm": "Delete the {count} selected sessions?",
  "sidebar.menu.deleteMulti": "Delete ({count})",
  "sidebar.menu.delete": "Delete",
  "sidebar.driverThreads": "Kanban sessions",
  "sidebar.driverThreadsLabel": "Kanban sessions ({count})",
  "sidebar.leadAvatar": "Change lead avatar",
  "sidebar.newThreadButton": "+ New Thread",
  "sidebar.missing": "(missing)",
  "sidebar.unreadAria": "Unread",
  "sidebar.unreadTitle": "Unread result",
  "sidebar.pinAria": "Pin thread",
  "sidebar.unpinAria": "Unpin thread",
  "sidebar.pinShort": "Pin",
  "sidebar.unpinShort": "Unpin",
  "sidebar.deleteAria": "Delete thread",
  "sidebar.deleteShort": "Delete",
  "sidebar.resizeAria": "Resize sidebar",
  "sidebar.statusRunning": "Running",
  "sidebar.statusAwaiting": "Awaiting approval",
  "sidebar.statusAria": "Thread status",
  "sidebar.statusStaleTitle": "{label} (possibly stale)",
  "sidebar.thread.interruptedTooltip": "Previous task was interrupted unexpectedly",

  // ══════════════════════════════════════════════════════════════════════════
  // chat.*
  // ══════════════════════════════════════════════════════════════════════════
  "chat.imageLoadFailed": "Failed to load image: {error}",
  "chat.loadOlder": "Loading earlier messages…",
  "chat.loadOlderButton": "Load earlier messages",
  "chat.scrollToBottom": "Scroll to bottom",
  "chat.retry": "Retry",
  "chat.cache.syncing": "Syncing…",
  "chat.cache.failed": "Content failed to load · retry available",
  "chat.cache.none": "Content not cached · disconnected",
  "chat.cache.offline": "Offline content · updated {age}",
  "chat.loadingMessages": "Loading conversation",
  "chat.state.renderFailed": "This content failed to render",
  "chat.state.loadFailed": "Content failed to load",
  "chat.state.retryHint":
    "The sidebar and input still work: switch to another session or reconnect.",
  "chat.delegation.show": "Details",
  "chat.delegation.hide": "Hide",
  "chat.error.copy": "Copy",
  "chat.error.copied": "Copied",
  "chat.error.close": "Close",
  "chat.error.dismissAria": "Dismiss error",
  "chat.interrupted.serverRestarted":
    "This turn was interrupted unexpectedly because the server restarted before completion.",
  "chat.interrupted.sidecarExited":
    "The background service restarted unexpectedly and interrupted the running task.",
  "chat.retryCause.idle_stall": "Provider stalled",
  "chat.retryCause.request_timeout": "Provider request timed out",
  "chat.retryCause.rate_limited": "Provider rate limited (429)",
  "chat.retryCause.server_error": "Provider server error (5xx)",
  "chat.retryCause.network_error": "Provider unreachable",
  "chat.retrying": "{cause} — retrying {attempt}/{max}…",
  "chat.side.back": "Back to main session",
  "chat.side.backTitle": "Exit the side conversation and return to the main session: {title}",
  "chat.side.backTitleNoParent": "Exit the side conversation and return to the main session",

  // —— Text selection quote & quote side chat ——
  "chat.quote.addToChat": "Add to chat",
  "chat.quote.askInSideChat": "Ask in side chat",
  "chat.quote.commentPlaceholder": "Add a comment or instruction for this excerpt (optional)...",
  "chat.quote.delete": "Delete quote",
  "chat.quote.cancel": "Cancel",
  "chat.quote.save": "Save",
  "chat.quote.removeChip": "Remove quote: {preview}",
  "chat.quote.withComment": "With comment",
  "chat.quote.sourceUnavailable": "Original text is not in view; you can still edit or delete this note",
  "chat.quote.sideTitle": "Side chat",
  "chat.quote.sideClose": "Close side chat",
  "chat.quote.sideQuoteLabel": "Quoted excerpt",
  "chat.quote.removeSideQuote": "Remove quote",
  "chat.quote.sideInputPlaceholder": "Ask a follow-up about this excerpt...",
  // —— Incoming session message bubble ——
  "chat.incoming.leadLabel": "Project Lead",
  "chat.incoming.peerAria": "Message from session {target}",
  "chat.incoming.jumpToSessionTitle": "Jump to session: {target}",
  "chat.incoming.jumpToSessionAria": "Jump to sender session {target}",

  // —— Collapsible turn process ——
  "chat.turnProcess.working": "Working · {duration}",
  "chat.turnProcess.workingNoTimer": "Working",
  "chat.turnProcess.completedWithDuration": "Worked for {duration}",
  "chat.turnProcess.completedStepsOnly": "Execution process ({count} steps)",
  "chat.turnProcess.stepsMeta": "{count} tool calls",
  "chat.turnProcess.toggleAria": "Expand or collapse the execution process",
  "chat.turnProcess.collapseBottom": "Collapse process",

  // —— Conversation turn milestone rail ——
  "chat.milestones.navAria": "Conversation turn timeline",
  "chat.milestones.header": "Timeline · {count} turns",
  "chat.milestones.latestBadge": "Latest",
  "chat.milestones.attachmentFallback": "[Attachment]",
  "chat.milestones.olderHint": "Scroll up to load earlier turns",
  "chat.milestones.itemAria": "Jump to turn {ordinal}: {preview}",

  // ══════════════════════════════════════════════════════════════════════════
  // input.*
  // ══════════════════════════════════════════════════════════════════════════
  "input.blocked": "This command is not available in the current session",
  "input.placeholder.sideMobile":
    "Side conversation · ask a question (Enter for newline, tap Send) · /back to return",
  "input.placeholder.sideDesktop":
    "Side conversation · ask a question (Enter to send, Shift+Enter for newline) · /back to return",
  "input.placeholder.mobile": "Type a message… (Enter for newline, tap Send to send)",
  "input.placeholder.desktop": "Type a message… (Enter to send, Shift+Enter for newline)",
  "input.attach": "Attach file",
  "input.runCommand": "Run command",
  "input.send": "Send",
  "input.stop": "Stop",
  "input.stopping": "Stopping…",
  "input.stopUnavailable": "Not connected to server; unable to stop",
  "input.stopTimeout": "Stop request timed out; please retry",
  "input.compacting": "Compacting…",
  "input.removeAttachment": "Remove {name}",
  "input.modelAria": "Model: {label}",
  "input.effortAria": "Reasoning effort: {label}",
  "input.modelNotFound": "Model not found; it may have been deleted",
  "input.link.titleCreate": "Add link",
  "input.link.titleEdit": "Edit link",
  "input.link.placeholder": "Enter a URL (e.g. example.com/doc)",
  "input.link.save": "Save",
  "input.link.cancel": "Cancel",
  "input.link.open": "Open link",
  "input.link.unlink": "Unlink",
  "input.link.invalidUrl": "Enter a valid http(s) URL",

  // ══════════════════════════════════════════════════════════════════════════
  // status.*
  // ══════════════════════════════════════════════════════════════════════════
  "status.repair": "Repair pairing",
  "status.persistent": "∞ Persistent",
  "status.sleeping": "∞ Sleeping",
  "status.sleepingFor": "∞ Sleeping — {seconds}s",
  "status.sleepingWithReason": "∞ Sleeping — {seconds}s ({reason})",
  "status.cwdCopy": "Copy path",
  "status.cwdCopied": "Copied",
  "status.cwdReveal": "Reveal in file manager",
  "status.usageAria": "Token usage details",
  "status.usageIn": "in",
  "status.usageCache": "cache",
  "status.usageOut": "out",
  "status.sr.fallback": "{input} in / {output} out",
  "status.sr.withSubagents":
    "{input} cumulative input / {cacheRead} cumulative cache read / {output} cumulative output, including subagents, {count} subagents",
  "status.sr.plain":
    "{input} cumulative input / {cacheRead} cumulative cache read / {output} cumulative output",

  // ══════════════════════════════════════════════════════════════════════════
  // search.*
  // ══════════════════════════════════════════════════════════════════════════
  "search.aria": "Search in conversation",
  "search.inputAria": "Find text",
  "search.placeholder": "Find in conversation",
  "search.noResults": "No results",
  "search.prev": "Previous",
  "search.next": "Next",
  "search.close": "Close search",

  // ══════════════════════════════════════════════════════════════════════════
  // env.*
  // ══════════════════════════════════════════════════════════════════════════
  "env.switch": "Switch environment",
  "env.local": "Local",
  "env.manage": "Manage servers...",
  "env.dot.connected": "Connected",
  "env.dot.busy": "Connecting",
  "env.dot.offline": "Disconnected",
  "env.dot.error": "Connection failed",
  "env.pendingAria": "{count} awaiting approval",

  // ══════════════════════════════════════════════════════════════════════════
  // home.* — empty-session home view (centered main canvas)
  // ══════════════════════════════════════════════════════════════════════════
  "home.headline": "Build your future.",
  "home.workspace.pick": "Choose workspace…",
  "home.workspace.aria": "Select workspace",
  "home.workspace.browse": "Browse another folder…",
  "home.workspace.remoteBadgeAria": "Remote server {label}",
  "sidebar.addLocalFolder": "Add local folder…",
  "sidebar.browseRemoteServer": "Choose folder on {label}…",
  "sidebar.manageRemoteServers": "Manage remote servers…",
  "sidebar.addRemoteWorkspace": "Add remote workspace…",
  "sidebar.disconnectServer": "Disconnect server",
  "sidebar.remoteConnecting": "Connecting to {label}…",
  "sidebar.remoteOffline": "Not connected to {label}",
  "sidebar.remoteConnect": "Connect",
  "sidebar.remoteInstalling": "Installing remote components ({label})…",
  "sidebar.remoteError": "Connection failed: {error}",
  "sidebar.remoteErrorGeneric": "Connection failed",
  "sidebar.remoteRetry": "Retry",
  "sidebar.remoteTrustHost": "Trust host",
  "sidebar.remoteOpenSettings": "Open remote settings",
  "sidebar.remoteWorkspaceAria": "Remote workspace {name} on {label}",
  "home.draftRemoteImageUnsupported":
    "Image upload from a phone isn't available in a new-thread draft yet. Send a message to create the thread first.",

  // ══════════════════════════════════════════════════════════════════════════
  // updater.* — sidebar bottom-right auto-update button
  // ══════════════════════════════════════════════════════════════════════════
  "updater.available": "Download update",
  "updater.availableAria": "Download update v{version}",
  "updater.availableTitle": "New version v{version} available. Click to download and restart",
  "updater.availableTitleWithNotes": "New version v{version}: {notes}",
  "updater.downloading": "{percent}%",
  "updater.downloadingUnknown": "Downloading",
  "updater.downloadingTitle": "Downloading v{version}...",
  "updater.installing": "Installing…",
  "updater.installingTitle": "Installing v{version} and preparing to restart...",
  "updater.retry": "Retry update",
  "updater.errorTitle": "Update to v{version} failed: {error} (click to retry)",
  "updater.confirmTitle": "Sessions are running",
  "updater.confirmBody":
    "{count} session(s) are currently running. Updating now will interrupt them and restart the app.",
  "updater.confirmCancel": "Cancel",
  "updater.confirmProceed": "Update now",
};
