# Copy Existing Model Config on Add Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Allow users to copy an existing model configuration (including safely inheriting its API key on the backend) from a dropdown inside the "Add model" form before editing and saving as a new model.

**Architecture:** Extend `model/upsert` in `yi-agent-app-server` with an optional `copy_key_from` field (mutually exclusive with `original_name`, rejecting duplicate target names, and supporting both primary `models.json` and `magpie.models.json` overlay sources). On the desktop frontend, add a copy-source selector to `SettingsModelForm` in add mode, wire `copiedFrom` state and local duplicate-name blocking in `SettingsModelsTab`, and reuse `model/test`'s existing `name`-based key lookup.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-runtime`), TypeScript / React (`desktop/`), Vitest + Testing Library, `cargo nextest`.

## Global Constraints

- Plaintext `api_key` must NEVER be sent to the desktop frontend; `model/list` and `ModelEntryView` continue returning only `has_key` and `api_key_masked`.
- Do NOT add a copy button to `SettingsModelList` rows; the copy entry point lives only at the top of `SettingsModelForm` in add mode.
- Preserve backwards-compatible `model/upsert` behavior when neither `original_name` nor `copy_key_from` is supplied.
- Keep `zh/settings.ts` and `en/settings.ts` i18n keys in sync.
- Run `cargo fmt --all` and `just ci-fast` (in `yi-agent-rs/`) plus `npm test` (in `desktop/`) before final commit; update `docs/project-management/` in the same branch/PR as required by `CLAUDE.md`.

---

### Task 1: Backend `model/upsert` `copy_key_from` support

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs:274-420`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` (module `tests`)

**Interfaces:**
- Consumes: existing `optional_string_field`, `update_catalog_if`, `load_overlay_models_for`, `has_overlay_model`, `RpcError::invalid_model`, `RpcError::model_not_found`.
- Produces: `model/upsert` JSON-RPC accepts optional `"copy_key_from": "<source_name>"`. Rejects combination with `original_name` (`invalid_model`), rejects duplicate target `name` (`invalid_model`), rejects missing source when `api_key` is omitted (`model_not_found`), copies plaintext `api_key` from primary or overlay entry when `api_key` is omitted, and leaves `reasoning_capabilities`/`limits`/`max_tokens` as `None`.

- [ ] **Step 1: Write the failing unit tests in `ops.rs`**

Add the following tests inside `mod tests` at the end of `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`:

```rust
    /// `copy_key_from` 复制已有条目的明文 key 创建新条目：源条目不动，新条目能力缓存为空。
    #[test]
    fn upsert_with_copy_key_from_copies_key_and_keeps_source_intact() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        set_capabilities(&path, "A");
        let source_key = load_catalog_from(&path).models[0].api_key.clone();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "A-copy",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m-new",
            }),
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 2);
        let src = catalog.models.iter().find(|m| m.name == "A").unwrap();
        let dup = catalog.models.iter().find(|m| m.name == "A-copy").unwrap();
        assert_eq!(src.api_key, source_key);
        assert!(src.reasoning_capabilities.is_some());
        assert_eq!(dup.api_key, source_key);
        assert_eq!(dup.model, "m-new");
        assert!(
            dup.reasoning_capabilities.is_none(),
            "duplicated entry must not inherit source capabilities"
        );
        assert!(dup.limits.is_none());
    }

    /// `copy_key_from` 指向 `magpie.models.json` 叠加层条目也能拷贝 key。
    #[test]
    fn upsert_with_copy_key_from_copies_key_from_overlay_entry() {
        let (_dir, path) = catalog_path();
        let overlay_path = path.with_file_name("magpie.models.json");
        std::fs::write(
            &overlay_path,
            serde_json::to_string(&json!({
                "models": [{
                    "name": "OverlayModel",
                    "provider": "openai",
                    "api_url": "https://overlay.example/v1",
                    "model": "gpt-overlay",
                    "api_key": "sk-overlay-secret",
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "OverlayModel-copy",
                "copy_key_from": "OverlayModel",
                "provider": "openai",
                "api_url": "https://overlay.example/v1",
                "model": "gpt-overlay-2",
            }),
        )
        .unwrap();

        let primary = try_load_catalog_from(&path).unwrap();
        assert_eq!(primary.models.len(), 1);
        assert_eq!(primary.models[0].name, "OverlayModel-copy");
        assert_eq!(primary.models[0].api_key, "sk-overlay-secret");
    }

    /// 同时提供 `copy_key_from` 与显式 `api_key` 时，显式 `api_key` 优先。
    #[test]
    fn upsert_with_copy_key_from_allows_explicit_api_key_override() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        call(
            &path,
            "model/upsert",
            json!({
                "name": "A-copy",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
                "api_key": "sk-explicit-override",
            }),
        )
        .unwrap();

        let catalog = load_catalog_from(&path);
        let dup = catalog.models.iter().find(|m| m.name == "A-copy").unwrap();
        assert_eq!(dup.api_key, "sk-explicit-override");
    }

    /// `copy_key_from` 源条目不存在时返回 `model_not_found` 且零写盘。
    #[test]
    fn upsert_with_copy_key_from_rejects_missing_source() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "name": "Ghost-copy",
                "copy_key_from": "Ghost",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::model_not_found("Ghost").code);
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "A");
    }

    /// `copy_key_from` 模式下目标名与已有条目撞名：`invalid_model` 且零写盘。
    #[test]
    fn upsert_with_copy_key_from_rejects_duplicate_target_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();
        call(&path, "model/upsert", entry_json("B")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "name": "B",
                "copy_key_from": "A",
                "provider": "anthropic",
                "api_url": "https://other",
                "model": "m-other",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::invalid_model("").code);
        assert!(err.message.contains("already exists"));
        let catalog = load_catalog_from(&path);
        let b = catalog.models.iter().find(|m| m.name == "B").unwrap();
        assert_eq!(b.api_url, "https://b");
    }

    /// `original_name` 与 `copy_key_from` 互斥：同时传入返回 `invalid_model` 且零写盘。
    #[test]
    fn upsert_rejects_copy_key_from_combined_with_original_name() {
        let (_dir, path) = catalog_path();
        call(&path, "model/upsert", entry_json("A")).unwrap();

        let err = call(
            &path,
            "model/upsert",
            json!({
                "original_name": "A",
                "copy_key_from": "A",
                "name": "A-new",
                "provider": "anthropic",
                "api_url": "https://a",
                "model": "m",
            }),
        )
        .unwrap_err();

        assert_eq!(err.code, RpcError::invalid_model("").code);
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].name, "A");
    }
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(copy_key_from)'
```
Expected: FAIL (at least the copy, overlay, missing-source, duplicate-target, and mutual-exclusion assertions fail because `copy_key_from` is not yet handled).

- [ ] **Step 3: Implement `copy_key_from` handling in `ops.rs::upsert`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`, inside `fn upsert(path: &Path, params: &Value)`:

1. Right after `original_name` parsing (around line 280), parse `copy_key_from` and check mutual exclusion:

```rust
    let copy_key_from =
        optional_string_field(params, "copy_key_from").filter(|s| !s.trim().is_empty());
    if original_name.is_some() && copy_key_from.is_some() {
        return Err(RpcError::invalid_model(
            "copy_key_from cannot be combined with original_name",
        ));
    }
```

2. Inside `update_catalog_if(path, |catalog| { ... })`, update the `existing` and `api_key` resolution branches:

```rust
        let existing = if let Some(orig) = &original_name {
            let Some(orig_idx) = catalog.models.iter().position(|m| &m.name == orig) else {
                reject = Some(if has_overlay_model(path, orig) {
                    UpsertReject::ManagedExternally(orig.clone())
                } else {
                    UpsertReject::NotFound(orig.clone())
                });
                return None;
            };
            if catalog.models.iter().any(|m| m.name == name) {
                reject = Some(UpsertReject::AlreadyExists(name.clone()));
                return None;
            }
            if has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            Some(orig_idx)
        } else if copy_key_from.is_some() {
            if catalog.models.iter().any(|m| m.name == name) {
                reject = Some(UpsertReject::AlreadyExists(name.clone()));
                return None;
            }
            if has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            None
        } else {
            let existing = catalog.models.iter().position(|m| m.name == name);
            if existing.is_none() && has_overlay_model(path, &name) {
                reject = Some(UpsertReject::ManagedExternally(name.clone()));
                return None;
            }
            existing
        };
        let api_key = match key_input {
            KeyInput::Keep => {
                if let Some(source) = &copy_key_from {
                    let copied = catalog
                        .models
                        .iter()
                        .find(|m| &m.name == source)
                        .map(|m| m.api_key.clone())
                        .or_else(|| {
                            load_overlay_models_for(path)
                                .into_iter()
                                .find(|m| &m.name == source)
                                .map(|m| m.api_key)
                        });
                    match copied {
                        Some(key) => key,
                        None => {
                            reject = Some(UpsertReject::NotFound(source.clone()));
                            return None;
                        }
                    }
                } else {
                    existing
                        .map(|i| catalog.models[i].api_key.clone())
                        .unwrap_or_default()
                }
            }
            KeyInput::Clear => String::new(),
            KeyInput::Set(key) => key,
        };
```

- [ ] **Step 4: Run tests to verify all pass**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::model::ops)'
```
Expected: PASS (all existing `ops` tests and all 6 new `copy_key_from` tests pass).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs
git commit -m "feat(app-server): support copy_key_from in model/upsert"
```

---

### Task 2: Frontend `models.ts` helper, RPC param forwarding, and i18n messages

**Files:**
- Modify: `desktop/src/lib/models.ts:108-155,280-296`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts:283-315`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts:287-320`
- Test: `desktop/src/lib/models.test.ts`

**Interfaces:**
- Consumes: Task 1's `model/upsert` `copy_key_from` JSON-RPC parameter.
- Produces:
  - `ModelUpsertInput.copy_key_from?: string`
  - `suggestCopyName(sourceName: string, existingNames: ReadonlySet<string> | readonly string[]): string`
  - i18n keys:
    - `settings.models.form.copyFrom`
    - `settings.models.form.copyFromNone`
    - `settings.models.form.keyCopied` (`{ name, masked }`)
    - `settings.models.form.keyCopiedUnset` (`{ name }`)
    - `settings.models.form.keyPlaceholderCopy`
    - `settings.models.form.nameExists` (`{ name }`)

- [ ] **Step 1: Write failing tests in `desktop/src/lib/models.test.ts`**

Import `suggestCopyName` from `./models` and add tests:

```ts
describe("upsertModel.copy_key_from", () => {
  it("passes copy_key_from when supplied and omits it when undefined", async () => {
    const rpc = vi.fn().mockResolvedValue({ ok: true });
    await upsertModel(rpc, {
      name: "A-copy",
      copy_key_from: "A",
      provider: "anthropic",
      api_url: "u",
      model: "m",
    });
    expect(rpc).toHaveBeenCalledWith("model/upsert", {
      name: "A-copy",
      copy_key_from: "A",
      provider: "anthropic",
      api_url: "u",
      model: "m",
    });
    expect(rpc.mock.calls[0][1]).not.toHaveProperty("api_key");
  });
});

describe("suggestCopyName", () => {
  it("appends -copy when unused", () => {
    expect(suggestCopyName("Claude", ["Claude", "GPT"])).toBe("Claude-copy");
  });

  it("increments numeric suffix when -copy already exists", () => {
    expect(suggestCopyName("Claude", ["Claude", "Claude-copy"])).toBe("Claude-copy-2");
    expect(
      suggestCopyName("Claude", new Set(["Claude", "Claude-copy", "Claude-copy-2"])),
    ).toBe("Claude-copy-3");
  });
});
```

- [ ] **Step 2: Run Vitest to verify tests fail**

Run from `desktop/`:
```bash
npx vitest run src/lib/models.test.ts
```
Expected: FAIL (`suggestCopyName` is not exported and `copy_key_from` is not forwarded).

- [ ] **Step 3: Implement `models.ts` changes and add i18n keys**

In `desktop/src/lib/models.ts`:
1. Add `copy_key_from?: string;` to `ModelUpsertInput` right after `original_name?: string;`:
```ts
  /** 新增条目时从已有条目继承明文 key（与 `original_name` 互斥）。 */
  copy_key_from?: string;
```
2. In `upsertModel`, forward `copy_key_from` right after `original_name`:
```ts
  if (input.copy_key_from !== undefined) params.copy_key_from = input.copy_key_from;
```
3. Add `suggestCopyName` at the end of `desktop/src/lib/models.ts`:
```ts
/**
 * 为复制已有模型生成不冲突的默认名称：优先 `<source>-copy`，冲突则依次尝试
 * `<source>-copy-2`、`<source>-copy-3`…
 */
export function suggestCopyName(
  sourceName: string,
  existingNames: ReadonlySet<string> | readonly string[],
): string {
  const taken = existingNames instanceof Set ? existingNames : new Set(existingNames);
  const base = `${sourceName}-copy`;
  if (!taken.has(base)) return base;
  let index = 2;
  while (taken.has(`${base}-${index}`)) {
    index += 1;
  }
  return `${base}-${index}`;
}
```

In `desktop/src/lib/i18n/messages/zh/settings.ts` (under `// 模型表单`):
```ts
  "settings.models.form.copyFrom": "从已有模型复制配置",
  "settings.models.form.copyFromNone": "不复制（从空白开始）",
  "settings.models.form.keyCopied": "将沿用 {name} 的密钥（{masked}）",
  "settings.models.form.keyCopiedUnset": "{name} 未设置密钥",
  "settings.models.form.keyPlaceholderCopy": "留空则沿用原密钥",
  "settings.models.form.nameExists": "模型「{name}」已存在，请换一个名称",
```

In `desktop/src/lib/i18n/messages/en/settings.ts` (under `// Model form`):
```ts
  "settings.models.form.copyFrom": "Copy config from existing model",
  "settings.models.form.copyFromNone": "None (start blank)",
  "settings.models.form.keyCopied": "Will reuse key from {name} ({masked})",
  "settings.models.form.keyCopiedUnset": "{name} has no key set",
  "settings.models.form.keyPlaceholderCopy": "Leave empty to reuse the source key",
  "settings.models.form.nameExists": "Model \"{name}\" already exists; please choose a different name",
```

- [ ] **Step 4: Run Vitest to verify tests pass**

Run from `desktop/`:
```bash
npx vitest run src/lib/models.test.ts src/lib/i18n
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/models.ts desktop/src/lib/models.test.ts desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "feat(desktop): add copy_key_from RPC param, suggestCopyName, and i18n keys"
```

---

### Task 3: `SettingsModelForm` & `SettingsModelsTab` copy selector, key inheritance UI, and duplicate guard

**Files:**
- Modify: `desktop/src/components/SettingsModelForm.tsx:12-195`
- Modify: `desktop/src/components/SettingsModelsTab.tsx:210-325,415-450`
- Test: `desktop/src/components/SettingsModelForm.test.tsx`
- Test: `desktop/src/components/SettingsModelsTab.test.tsx`

**Interfaces:**
- Consumes: Task 2's `ModelUpsertInput.copy_key_from`, `suggestCopyName`, and the 6 i18n keys.
- Produces:
  - `ModelDraft.copiedFrom: string | null`
  - `SettingsModelFormProps`: optional `copyableModels?: readonly ModelEntryView[]`, `copySourceEntry?: ModelEntryView`, `onCopyFrom?: (sourceName: string | null) => void`
  - Complete add-mode copy workflow in `SettingsModelsTab` (prefill, reset, key inheritance status, `model/test` with `name: copiedFrom`, local duplicate-name block, `model/upsert` with `copy_key_from`).

- [ ] **Step 1: Write failing component tests**

In `desktop/src/components/SettingsModelForm.test.tsx`:
Update `makeDraft` to include `copiedFrom: null`, and add tests:

```tsx
  it("renders the copy-from selector only in add mode when existing models are provided", () => {
    const onCopyFrom = vi.fn();
    const { rerender } = render(
      <SettingsModelForm
        draft={makeDraft({ original: null, name: "", model: "", api_url: "" })}
        copyableModels={[EXISTING]}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onCopyFrom={onCopyFrom}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    const select = screen.getByLabelText("从已有模型复制配置") as HTMLSelectElement;
    expect(select.value).toBe("");
    fireEvent.change(select, { target: { value: "Claude" } });
    expect(onCopyFrom).toHaveBeenCalledWith("Claude");

    // Edit mode hides the selector
    rerender(
      <SettingsModelForm
        draft={makeDraft({ original: "Claude" })}
        existingEntry={EXISTING}
        copyableModels={[EXISTING]}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onCopyFrom={onCopyFrom}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    expect(screen.queryByLabelText("从已有模型复制配置")).toBeNull();
  });

  it("shows inherited key hint in copy mode until the user edits the key field", () => {
    const { rerender } = render(
      <SettingsModelForm
        draft={makeDraft({ original: null, copiedFrom: "Claude", name: "Claude-copy" })}
        copyableModels={[EXISTING]}
        copySourceEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    expect(screen.getByText("将沿用 Claude 的密钥（••••1234）")).toBeTruthy();
    const keyInput = screen.getByLabelText("API 密钥") as HTMLInputElement;
    expect(keyInput.placeholder).toBe("留空则沿用原密钥");

    rerender(
      <SettingsModelForm
        draft={makeDraft({
          original: null,
          copiedFrom: "Claude",
          name: "Claude-copy",
          api_key: "sk-new",
          keyEdited: true,
        })}
        copyableModels={[EXISTING]}
        copySourceEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    expect(screen.queryByText("将沿用 Claude 的密钥（••••1234）")).toBeNull();
  });
```

In `desktop/src/components/SettingsModelsTab.test.tsx`, add integration tests covering the full copy workflow:

```tsx
  it("copies an existing model config in add mode, reuses key on test/save, and resets when cleared", async () => {
    const richEntry: ModelEntryView = {
      name: "Primary",
      provider: "openai",
      api_url: "https://gw.example/v1",
      model: "gpt-5",
      reasoning_effort: "high",
      context_length: 128000,
      api_style: "responses",
      has_key: true,
      api_key_masked: "••••9999",
    };
    const call = vi.fn(async (method: string, _params: unknown) => {
      if (method === "model/list") return payload({ models: [richEntry], default_model: "Primary" });
      if (method === "model/test") return { ok: true, reason: null };
      return { ok: true };
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("gpt-5");

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    const copySelect = screen.getByLabelText("从已有模型复制配置") as HTMLSelectElement;
    fireEvent.change(copySelect, { target: { value: "Primary" } });

    expect((screen.getByLabelText("名称") as HTMLInputElement).value).toBe("Primary-copy");
    expect((screen.getByLabelText("模型标识") as HTMLInputElement).value).toBe("gpt-5");
    expect((screen.getByLabelText("API 地址") as HTMLInputElement).value).toBe("https://gw.example/v1");
    expect((screen.getByLabelText("推理档位") as HTMLSelectElement).value).toBe("high");
    expect((screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement).value).toBe("128000");
    expect(screen.getByText("将沿用 Primary 的密钥（••••9999）")).toBeTruthy();

    // Test connection without editing key sends source entry name
    fireEvent.change(screen.getByLabelText("模型标识"), { target: { value: "gpt-5-mini" } });
    fireEvent.click(screen.getByRole("button", { name: "测试" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith("model/test", {
        provider: "openai",
        model: "gpt-5-mini",
        api_url: "https://gw.example/v1",
        name: "Primary",
      }),
    );

    // Save without editing key sends copy_key_from and omits api_key
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          name: "Primary-copy",
          copy_key_from: "Primary",
          model: "gpt-5-mini",
          provider: "openai",
          api_url: "https://gw.example/v1",
          api_style: "responses",
          reasoning_effort: "high",
          context_length: 128000,
        }),
      ),
    );
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("api_key");
  });

  it("omits copy_key_from when the user enters a new api_key after copying", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("从已有模型复制配置"), { target: { value: "A" } });
    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-brand-new" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ name: "A-copy", api_key: "sk-brand-new" }),
      ),
    );
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("copy_key_from");
  });

  it("blocks saving a duplicate name in add mode before calling model/upsert", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("从已有模型复制配置"), { target: { value: "A" } });
    fireEvent.change(screen.getByLabelText("名称"), { target: { value: "A" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("模型「A」已存在");
    expect(callsTo(call, "model/upsert")).toHaveLength(0);
  });
```

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run from `desktop/`:
```bash
npx vitest run src/components/SettingsModelForm.test.tsx src/components/SettingsModelsTab.test.tsx
```
Expected: FAIL.

- [ ] **Step 3: Implement `SettingsModelForm.tsx` and `SettingsModelsTab.tsx`**

In `desktop/src/components/SettingsModelForm.tsx`:
1. Add `copiedFrom: string | null;` to `ModelDraft`.
2. Add optional props to `SettingsModelFormProps`:
```ts
  copyableModels?: readonly ModelEntryView[];
  copySourceEntry?: ModelEntryView;
  onCopyFrom?: (sourceName: string | null) => void;
```
3. In the form body, right below the `actionError` block and above `{/* 分组 1：基础信息 */}`, render the copy selector when `draft.original === null && copyableModels && copyableModels.length > 0 && onCopyFrom`:
```tsx
      {draft.original === null && copyableModels && copyableModels.length > 0 && onCopyFrom && (
        <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
          {t("settings.models.form.copyFrom")}
          <select
            value={draft.copiedFrom ?? ""}
            onChange={(e) => onCopyFrom(e.target.value === "" ? null : e.target.value)}
            disabled={disabled}
            className={CONTROL_CLASS}
          >
            <option value="">{t("settings.models.form.copyFromNone")}</option>
            {copyableModels.map((entry) => (
              <option key={entry.name} value={entry.name}>
                {entry.name === entry.model ? entry.name : `${entry.name} (${entry.model})`}
              </option>
            ))}
          </select>
        </label>
      )}
```
4. Update the API Key header status & placeholder to also handle copy mode (`draft.original === null && draft.copiedFrom !== null && !draft.keyEdited && copySourceEntry`):
```tsx
              {draft.original !== null && existingEntry ? (
                <span className="font-mono text-fg-subtle">
                  {existingEntry.has_key
                    ? t("settings.models.form.keySaved", { masked: existingEntry.api_key_masked })
                    : t("settings.models.form.keyNotSet")}
                </span>
              ) : draft.original === null &&
                draft.copiedFrom !== null &&
                !draft.keyEdited &&
                copySourceEntry ? (
                <span className="font-mono text-fg-subtle">
                  {copySourceEntry.has_key
                    ? t("settings.models.form.keyCopied", {
                        name: copySourceEntry.name,
                        masked: copySourceEntry.api_key_masked,
                      })
                    : t("settings.models.form.keyCopiedUnset", { name: copySourceEntry.name })}
                </span>
              ) : null}
```
And for the `<input id="model-form-api-key">` placeholder:
```tsx
              placeholder={
                draft.original !== null
                  ? t("settings.models.form.keyPlaceholderEdit")
                  : draft.copiedFrom !== null
                    ? t("settings.models.form.keyPlaceholderCopy")
                    : t("settings.models.form.keyPlaceholderAdd")
              }
```

In `desktop/src/components/SettingsModelsTab.tsx`:
1. Import `suggestCopyName` from `../lib/models`.
2. Add a helper `emptyAddDraft(): ModelDraft` (with `original: null, copiedFrom: null, ...`) and use it in `startAdd`. In `startEdit`, set `copiedFrom: null`.
3. Add `applyCopyFrom(sourceName: string | null)`:
```ts
  const applyCopyFrom = (sourceName: string | null) => {
    setActionError(null);
    setTestResult(null);
    if (sourceName === null) {
      setDraft(emptyAddDraft());
      setAdvancedOpen(false);
      return;
    }
    const source = catalog.models.find((m) => m.name === sourceName);
    if (!source) return;
    setDraft({
      original: null,
      copiedFrom: source.name,
      name: suggestCopyName(
        source.name,
        catalog.models.map((m) => m.name),
      ),
      provider: source.provider,
      api_url: source.api_url,
      model: source.model,
      api_key: "",
      keyEdited: false,
      api_style: source.api_style ?? UNSET,
      reasoning_effort: source.reasoning_effort ?? UNSET,
      context_length: source.context_length != null ? String(source.context_length) : "",
    });
    setAdvancedOpen(false);
  };
```
4. In `saveDraft`:
   - Before setting `busy`, check duplicate name in add mode:
   ```ts
    if (draft.original === null) {
      const trimmedName = draft.name.trim();
      if (trimmedName !== "" && catalog.models.some((m) => m.name === trimmedName)) {
        setActionError(t("settings.models.form.nameExists", { name: trimmedName }));
        return;
      }
    }
   ```
   - When building `input`:
   ```ts
      if (draft.keyEdited) {
        input.api_key = draft.api_key;
      } else if (draft.original === null && draft.copiedFrom !== null) {
        input.copy_key_from = draft.copiedFrom;
      }
   ```
5. In `runTest`:
   ```ts
      const result = await testModel(rpc, {
        provider: draft.provider,
        model: draft.model,
        api_url: draft.api_url,
        ...(draft.keyEdited
          ? { api_key: draft.api_key }
          : draft.original !== null
            ? { name: draft.original }
            : draft.copiedFrom !== null
              ? { name: draft.copiedFrom }
              : { api_key: draft.api_key }),
      });
   ```
6. Compute `copySourceEntry`:
   ```ts
  const copySourceEntry =
    draft && draft.original === null && draft.copiedFrom !== null
      ? catalog.models.find((m) => m.name === draft.copiedFrom)
      : undefined;
   ```
   Pass `copyableModels={catalog.models}`, `copySourceEntry={copySourceEntry}`, and `onCopyFrom={applyCopyFrom}` to `<SettingsModelForm />`.

- [ ] **Step 4: Run Vitest to verify all desktop model tests pass**

Run from `desktop/`:
```bash
npx vitest run src/lib/models.test.ts src/components/SettingsModelForm.test.tsx src/components/SettingsModelsTab.test.tsx
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsModelForm.tsx desktop/src/components/SettingsModelForm.test.tsx desktop/src/components/SettingsModelsTab.tsx desktop/src/components/SettingsModelsTab.test.tsx
git commit -m "feat(desktop): support copying existing model config in add form"
```

---

### Task 4: Project management docs update & full CI verification

**Files:**
- Modify: `docs/project-management/` (update corresponding desktop/settings module entry and `docs/project-management/README.md` counts if applicable)

- [ ] **Step 1: Update `docs/project-management/`**

Record the completed "Add model copy-from-existing-config" capability with verifiable criteria (`cargo nextest run --all-features -p yi-agent-app-server -E 'test(copy_key_from)'` and `cd desktop && npx vitest run src/components/SettingsModelsTab.test.tsx`) in the relevant module file and sync `docs/project-management/README.md` counts.

- [ ] **Step 2: Run full verification**

1. Rust formatting and fast CI in `yi-agent-rs/`:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast
```
2. Desktop full test suite & typecheck in `desktop/`:
```bash
cd desktop && npm test && npm run build
```
Expected: All checks green.

- [ ] **Step 3: Commit docs update**

```bash
git add docs/project-management/
git commit -m "docs: record copy-existing-model-config feature in project management"
```
