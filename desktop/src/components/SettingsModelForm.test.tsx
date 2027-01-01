/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { SettingsModelForm, type ModelDraft } from "./SettingsModelForm";
import type { ModelEntryView } from "../lib/models";

afterEach(cleanup);

function makeDraft(overrides: Partial<ModelDraft> = {}): ModelDraft {
  return {
    original: "Claude",
    copiedFrom: null,
    name: "Claude",
    provider: "anthropic",
    api_url: "https://api.anthropic.com",
    model: "claude-sonnet-4-5",
    api_key: "",
    keyEdited: false,
    api_style: "",
    reasoning_effort: "",
    context_length: "",
    ...overrides,
  };
}

const EXISTING: ModelEntryView = {
  name: "Claude",
  provider: "anthropic",
  api_url: "https://api.anthropic.com",
  model: "claude-sonnet-4-5",
  has_key: true,
  api_key_masked: "••••1234",
};

describe("SettingsModelForm", () => {
  it("shows masked key status in edit mode without pre-filling the password input", () => {
    render(
      <SettingsModelForm
        draft={makeDraft()}
        existingEntry={EXISTING}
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

    expect(screen.getByText("编辑 Claude")).toBeTruthy();
    expect(screen.getByText("已保存 ••••1234")).toBeTruthy();
    const keyInput = screen.getByLabelText("API 密钥") as HTMLInputElement;
    expect(keyInput.value).toBe("");
    expect(keyInput.placeholder).toBe("留空则保留原密钥");
  });

  it("shows a /v1 hint when openai api_url looks like it is missing /v1", () => {
    render(
      <SettingsModelForm
        draft={makeDraft({
          original: null,
          name: "GW",
          provider: "openai",
          api_url: "https://gateway.example",
        })}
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

    expect(screen.getByText("新增模型")).toBeTruthy();
    expect(screen.getByText(/以 \/v1 结尾/)).toBeTruthy();
  });

  it("wires back/cancel, test, save, advanced toggle, and keyEdited patch", () => {
    const onPatch = vi.fn();
    const onToggleAdvanced = vi.fn();
    const onTest = vi.fn();
    const onSave = vi.fn();
    const onCancel = vi.fn();

    render(
      <SettingsModelForm
        draft={makeDraft()}
        existingEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError="保存出错"
        testResult={{ ok: true, reason: null }}
        isMobile={false}
        onPatch={onPatch}
        onToggleAdvanced={onToggleAdvanced}
        onTest={onTest}
        onSave={onSave}
        onCancel={onCancel}
      />,
    );

    expect(screen.getByRole("alert").textContent).toBe("保存出错");
    expect(screen.getByText("连接成功")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-new" } });
    expect(onPatch).toHaveBeenCalledWith({ api_key: "sk-new", keyEdited: true });

    fireEvent.click(screen.getByRole("button", { name: /高级/ }));
    expect(onToggleAdvanced).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "测试" }));
    expect(onTest).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(onSave).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: /返回/ }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("disables all form inputs and selects when disabled is true", () => {
    render(
      <SettingsModelForm
        draft={makeDraft()}
        existingEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen
        busy={false}
        testing={false}
        disabled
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

    expect((screen.getByLabelText("名称") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByLabelText("模型标识") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByLabelText("API 格式") as HTMLSelectElement).disabled).toBe(true);
    expect((screen.getByLabelText("API 地址") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByLabelText("API 密钥") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByLabelText("推理档位") as HTMLSelectElement).disabled).toBe(true);
    expect((screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement).disabled).toBe(true);
    expect((screen.getByLabelText("API 通道") as HTMLSelectElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "测试" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "保存" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("renders the context length input with bounds and patches its value", () => {
    const onPatch = vi.fn();
    render(
      <SettingsModelForm
        draft={makeDraft({ context_length: "128000" })}
        existingEntry={EXISTING}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={onPatch}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    const input = screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement;
    expect(input.type).toBe("number");
    expect(input.value).toBe("128000");
    expect(input.min).toBe("1000");
    expect(input.max).toBe("10000000");
    expect(input.step).toBe("1000");
    expect(input.getAttribute("inputmode")).toBe("numeric");
    expect(input.placeholder).toBe("留空则使用默认（200,000）");

    fireEvent.change(input, { target: { value: "64000" } });
    expect(onPatch).toHaveBeenCalledWith({ context_length: "64000" });
  });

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

  it("hides the copy-from selector when there are no copyable models", () => {
    render(
      <SettingsModelForm
        draft={makeDraft({ original: null, name: "", model: "", api_url: "" })}
        copyableModels={[]}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        onPatch={vi.fn()}
        onCopyFrom={vi.fn()}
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

  it("shows an unset-key hint in copy mode when the source entry has no key", () => {
    render(
      <SettingsModelForm
        draft={makeDraft({ original: null, copiedFrom: "Claude", name: "Claude-copy" })}
        copyableModels={[EXISTING]}
        copySourceEntry={{ ...EXISTING, has_key: false, api_key_masked: "" }}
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

    expect(screen.getByText("Claude 未设置密钥")).toBeTruthy();
    expect(screen.getByLabelText("API 密钥").getAttribute("placeholder")).toBe(
      "留空则沿用原密钥",
    );
  });
});

describe("SettingsModelForm ChatGPT subscription provider", () => {
  const providerOptions = () =>
    Array.from((screen.getByLabelText("API 格式") as HTMLSelectElement).options).map(
      (o) => o.value,
    );

  function renderForm(
    draft: ModelDraft,
    extra: { chatgptOAuthEnabled?: boolean; advancedOpen?: boolean } = {},
  ) {
    return render(
      <SettingsModelForm
        draft={draft}
        effortTiers={["low", "high"]}
        advancedOpen={extra.advancedOpen ?? false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        chatgptOAuthEnabled={extra.chatgptOAuthEnabled}
        onPatch={vi.fn()}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
  }

  it("keeps openai_chatgpt out of the provider select unless the flag is enabled", () => {
    renderForm(makeDraft({ original: null, name: "", provider: "anthropic" }));
    expect(providerOptions()).toEqual(["anthropic", "openai"]);
  });

  it("offers openai_chatgpt when enabled and hides key, url and api channel for it", () => {
    renderForm(makeDraft({ provider: "openai_chatgpt", api_url: "" }), {
      chatgptOAuthEnabled: true,
      advancedOpen: true,
    });

    expect(providerOptions()).toContain("openai_chatgpt");
    expect(screen.queryByLabelText("API 密钥")).toBeNull();
    expect(screen.queryByLabelText("API 地址")).toBeNull();
    // 固定走 Responses：通道下拉连它的折叠开关一起不渲染。
    expect(screen.queryByLabelText("API 通道")).toBeNull();
    expect(screen.queryByRole("button", { name: /高级/ })).toBeNull();
    // 自动鉴权提示顶替了被藏掉的连接控件。
    expect(screen.getByText(/自动鉴权/)).toBeTruthy();
    // 基础信息与推理/上下文配置照旧保留。
    expect(screen.getByLabelText("名称")).toBeTruthy();
    expect(screen.getByLabelText("模型标识")).toBeTruthy();
    expect(screen.getByLabelText("推理档位")).toBeTruthy();
    expect(screen.getByLabelText("最大上下文长度（tokens）")).toBeTruthy();
  });

  it("still shows openai_chatgpt when editing such an entry with the flag off", () => {
    renderForm(
      makeDraft({ provider: "openai_chatgpt", name: "chatgpt/gpt-5", model: "gpt-5" }),
      { chatgptOAuthEnabled: false },
    );

    expect(providerOptions()).toContain("openai_chatgpt");
    expect(screen.queryByLabelText("API 密钥")).toBeNull();
  });

  it("clears the api url, a typed api key and the api channel when switching to openai_chatgpt", () => {
    const onPatch = vi.fn();
    render(
      <SettingsModelForm
        draft={makeDraft({
          original: null,
          provider: "openai",
          api_key: "sk-typed",
          keyEdited: true,
          api_style: "chat",
        })}
        effortTiers={["low", "high"]}
        advancedOpen={false}
        busy={false}
        testing={false}
        disabled={false}
        actionError={null}
        testResult={null}
        isMobile={false}
        chatgptOAuthEnabled
        onPatch={onPatch}
        onToggleAdvanced={vi.fn()}
        onTest={vi.fn()}
        onSave={vi.fn()}
        onCancel={vi.fn()}
      />,
    );

    fireEvent.change(screen.getByLabelText("API 格式"), {
      target: { value: "openai_chatgpt" },
    });
    // 旧 provider 的 base URL 也一并清掉：留着会被原样写盘，订阅条目就指向了别家地址。
    expect(onPatch).toHaveBeenCalledWith({
      provider: "openai_chatgpt",
      api_url: "",
      api_key: "",
      keyEdited: false,
      api_style: "",
      // 复制源只对同 provider 有意义：留着保存时会带上 copy_key_from。
      copiedFrom: null,
    });
  });
});
