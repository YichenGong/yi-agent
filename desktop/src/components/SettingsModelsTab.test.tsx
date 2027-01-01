/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { SettingsModelsTab } from "./SettingsModelsTab";
import type { ModelEntryView, ModelList } from "../lib/models";
import type { RpcClient } from "../lib/rpc";
import { I18nProvider, setActiveLocale } from "../lib/i18n";

afterEach(() => {
  cleanup();
  // 上一个用例若用 `<I18nProvider language="en">` 渲染，会把模块级 locale 留在 en；
  // 不带 Provider 的后续用例默认应回到 zh-CN。
  setActiveLocale("zh-CN");
});

const ENTRY: ModelEntryView = {
  name: "A",
  provider: "anthropic",
  api_url: "u",
  model: "m",
  has_key: true,
  api_key_masked: "••••1234",
};

function payload(overrides: Partial<ModelList> = {}): ModelList {
  return {
    models: [ENTRY],
    default_model: "A",
    subagent_model: null,
    effective: {
      source: "catalog",
      model_ref: "A",
      provider: "anthropic",
      api_url: "u",
      model: "m",
      has_key: true,
      api_key_masked: "••••1234",
    },
    ...overrides,
  };
}

/** 计数某方法被调用了几次（不关心参数）。 */
function callsTo(call: { mock: { calls: unknown[][] } }, method: string): unknown[][] {
  return call.mock.calls.filter(([m]) => m === method);
}

describe("SettingsModelsTab", () => {
  it("lists entries with a masked key and never echoes the raw key", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);

    // 精简列表里等的是模型标识；掩码只出现在编辑子视图。
    expect(await screen.findByText("m")).toBeTruthy();
    expect(call).toHaveBeenCalledWith("model/list", {});
    // 列表不铺密钥：掩码与原文都不该出现在清单里。
    expect(screen.queryByText("••••1234")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    // 进编辑子视图后才以「已保存 + 掩码」告知已有密钥；原文从不经过桌面端。
    expect(await screen.findByText("已保存 ••••1234")).toBeTruthy();
    // 密钥框始终为空：不回填掩码、更不回填原文，留空即「不改」。
    expect((screen.getByLabelText("API 密钥") as HTMLInputElement).value).toBe("");
  });

  it("does not send api_key when the user leaves it untouched", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    // 密钥框不回填掩码、更不回填原文：留空即「不改」。
    expect((screen.getByLabelText("API 密钥") as HTMLInputElement).value).toBe("");
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://b" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ name: "A", api_url: "https://b" }),
      ),
    );
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("api_key");
  });

  it("sends original_name when renaming an existing model entry", async () => {
    const oldEntry: ModelEntryView = { ...ENTRY, name: "OldName" };
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({
            models: [oldEntry],
            default_model: "OldName",
            effective: { ...payload().effective!, model_ref: "OldName" },
          })
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("名称"), { target: { value: "NewName" } });
    fireEvent.change(screen.getByLabelText("API 地址"), {
      target: { value: "https://new.example/v1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          original_name: "OldName",
          name: "NewName",
          api_url: "https://new.example/v1",
        }),
      ),
    );
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("api_key");
  });

  it("does not send original_name when the name is unchanged", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://b" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => expect(callsTo(call, "model/upsert")).toHaveLength(1));
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("original_name");
  });

  it("sends the key only after the user actually edits it", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-new" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ name: "A", api_key: "sk-new" }),
      ),
    );
  });

  it("refreshes from the catalog after a successful write (no optimistic UI)", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://b" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    // 写成功后必须重读，而不是把本地草稿当成新事实。
    await waitFor(() => expect(callsTo(call, "model/list").length).toBe(2));
  });

  it("shows an inline error and keeps the input on failure", async () => {
    const call = vi.fn(async (method: string, _params: unknown) => {
      if (method === "model/list") return payload();
      throw new Error("boom");
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-typed" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(await screen.findByRole("alert")).toBeTruthy();
    // 失败不乐观更新：用户改的值必须还在，且显示的就是他的输入。
    expect((screen.getByLabelText("API 密钥") as HTMLInputElement).value).toBe("sk-typed");
    // 失败也不重读：草稿留在原地等用户改。
    expect(callsTo(call, "model/list").length).toBe(1);
  });

  it("adds a new model and refreshes", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? { models: [], default_model: null, subagent_model: null } : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("名称"), { target: { value: "New" } });
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://x" } });
    fireEvent.change(screen.getByLabelText("模型标识"), { target: { value: "gpt" } });
    fireEvent.change(screen.getByLabelText("API 密钥"), { target: { value: "sk-1" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ name: "New", api_url: "https://x", model: "gpt", api_key: "sk-1" }),
      ),
    );
    await waitFor(() => expect(callsTo(call, "model/list").length).toBe(2));
  });

  it("deletes a model and refreshes", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "删除 A" }));
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/delete", { name: "A" }));
    await waitFor(() => expect(callsTo(call, "model/list").length).toBe(2));
  });

  it("warns when entries exist but no default is set, and can set one", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ default_model: null }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    // 有条目却没有默认 -> 新建会话会直接被门禁拦下，必须在这里给出出路。
    expect(await screen.findByText(/还没有设置默认模型/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /设为默认/ }));
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/setDefault", { name: "A" }));
  });

  it("sets and clears the global default", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ default_model: null }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    const select = await screen.findByLabelText("全局默认模型");

    fireEvent.change(select, { target: { value: "A" } });
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/setDefault", { name: "A" }));

    // 「跟随全局默认」= 清除引用（null）。
    fireEvent.change(screen.getByLabelText("全局默认模型"), { target: { value: "" } });
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/setDefault", { name: null }));
  });

  it("sets the subagent model and clears it", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ subagent_model: "A" }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    const select = await screen.findByLabelText("子 agent 模型");
    expect((select as HTMLSelectElement).value).toBe("A");

    fireEvent.change(select, { target: { value: "" } });
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/setSubagent", { name: null }));
  });

  it("disables default-assignment selects while a write is in flight", async () => {
    let resolveSetDefault!: () => void;
    const call = vi.fn(async (method: string, _params: unknown) => {
      if (method === "model/list") return payload();
      if (method === "model/setDefault") {
        await new Promise<void>((resolve) => {
          resolveSetDefault = resolve;
        });
        return { ok: true };
      }
      return { ok: true };
    });
    render(<SettingsModelsTab call={call} />);
    const defaultSelect = (await screen.findByLabelText("全局默认模型")) as HTMLSelectElement;
    const subagentSelect = screen.getByLabelText("子 agent 模型") as HTMLSelectElement;

    fireEvent.change(defaultSelect, { target: { value: "" } });
    await waitFor(() => {
      expect(defaultSelect.disabled).toBe(true);
      expect(subagentSelect.disabled).toBe(true);
    });

    resolveSetDefault();
    await waitFor(() => {
      expect(defaultSelect.disabled).toBe(false);
      expect(subagentSelect.disabled).toBe(false);
    });
  });

  it("says so and offers an import when the model comes from .env", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({
            models: [],
            default_model: null,
            effective: {
              source: "env",
              model_ref: null,
              provider: "openai",
              api_url: "https://env",
              model: "env-model",
              has_key: true,
              api_key_masked: "••••9999",
            },
          })
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);

    // 如实告知「在用 .env 的那个模型」，而不是干说「还没有配置任何模型」。
    expect(await screen.findByText(/来自 \.env/)).toBeTruthy();
    expect(screen.getByText(/env-model/)).toBeTruthy();
    // 空清单 + env 兜底时那句「还没有配置任何模型」是假话，绝不能与生效行并存。
    expect(screen.queryByText("还没有配置任何模型")).toBeNull();
    expect(screen.getByRole("button", { name: "导入当前配置" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "导入当前配置" }));
    await waitFor(() => expect(call).toHaveBeenCalledWith("model/importEnv", {}));
    // 写后重读：model/list 至少被调两次（首载 + 导入后）。
    await waitFor(() => expect(callsTo(call, "model/list").length).toBeGreaterThanOrEqual(2));
  });

  it("keeps the empty-state wording when nothing is in effect either", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? { models: [], default_model: null, subagent_model: null, effective: null }
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);

    // 真·空清单（连兜底都没有）：这句才是对的，且没有可导入的生效行。
    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "导入当前配置" })).toBeNull();
  });

  it("keeps the empty-state wording when the catalog is empty without an env fallback", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({
            models: [],
            default_model: null,
            effective: {
              source: "catalog",
              model_ref: "A",
              provider: "anthropic",
              api_url: "u",
              model: "m",
              has_key: true,
              api_key_masked: "••••1234",
            },
          })
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);

    expect(await screen.findByText("还没有配置任何模型")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "导入当前配置" })).toBeNull();
  });

  it("surfaces the host error and keeps the button when the import is rejected", async () => {
    const call = vi.fn(async (method: string, _params: unknown) => {
      if (method === "model/list")
        return payload({
          models: [],
          default_model: null,
          effective: {
            source: "env",
            model_ref: null,
            provider: "openai",
            api_url: "https://env",
            model: "env-model",
            has_key: true,
            api_key_masked: "••••9999",
          },
        });
      throw {
        code: -32602,
        message: "api_url must not be empty",
        data: { code: "invalid_model" },
      };
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByText(/来自 \.env/);

    fireEvent.click(screen.getByRole("button", { name: "导入当前配置" }));

    // 导入失败不能是静默的：宿主的话必须原样露出来。
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("api_url must not be empty");
    // 失败后按钮仍在：用户能修好 .env 再点一次。
    expect(screen.getByRole("button", { name: "导入当前配置" })).toBeTruthy();
    // 失败不重读：没成功过的写不该伪造一次读取。
    expect(callsTo(call, "model/list").length).toBe(1);
  });

  it("does not offer an import when the model resolves from the catalog", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");
    expect(screen.queryByRole("button", { name: "导入当前配置" })).toBeNull();
  });

  it("tests with name (not api_key) when editing without changing the key", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true, reason: null },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.click(screen.getByRole("button", { name: "测试" }));

    await waitFor(() => expect(callsTo(call, "model/test")).toHaveLength(1));
    const params = callsTo(call, "model/test")[0][1] as Record<string, unknown>;
    expect(params.name).toBe("A");
    expect("api_key" in params).toBe(false);
    expect(await screen.findByText("连接成功")).toBeTruthy();
  });

  it("shows the server reason when the test fails", async () => {
    const call = vi.fn(async (method: string, _params: unknown) => {
      if (method === "model/list") return { models: [], default_model: null, subagent_model: null, effective: null };
      if (method === "model/test") return { ok: false, reason: "API 密钥无效或无权限" };
      return {};
    });
    render(<SettingsModelsTab call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://x/v1" } });
    fireEvent.click(screen.getByRole("button", { name: "测试" }));

    expect(await screen.findByText("API 密钥无效或无权限")).toBeTruthy();
  });
});

describe("SettingsModelsTab channel fields", () => {
  it("keeps the advanced section collapsed by default", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    // 「推理档位」是正常字段，直接可见。
    expect(screen.getByLabelText("推理档位")).toBeTruthy();
    // 「高级」默认收起：api_style 选择器不可见。
    expect(screen.queryByLabelText("API 通道")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /高级/ }));
    expect(screen.getByLabelText("API 通道")).toBeTruthy();
  });

  it("sends reasoning_effort and api_style when the user picks them", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("推理档位"), { target: { value: "high" } });
    fireEvent.click(screen.getByRole("button", { name: /高级/ }));
    fireEvent.change(screen.getByLabelText("API 通道"), { target: { value: "responses" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ reasoning_effort: "high", api_style: "responses" }),
      ),
    );
  });

  it("does not send unset fields, so editing without touching them writes nothing extra", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 地址"), { target: { value: "https://b" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => expect(callsTo(call, "model/upsert").length).toBe(1));
    const params = callsTo(call, "model/upsert")[0][1] as Record<string, unknown>;
    expect(params).not.toHaveProperty("api_style");
    expect(params).not.toHaveProperty("reasoning_effort");
  });

  it("hints when an openai url does not end with /v1", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? {
            models: [
              { name: "suspect", provider: "openai", api_url: "https://llmapi.horizon.auto", model: "m", has_key: true, api_key_masked: "••••1" },
              { name: "ok", provider: "openai", api_url: "https://llmapi.horizon.auto/v1", model: "m", has_key: true, api_key_masked: "••••2" },
              { name: "anth", provider: "anthropic", api_url: "https://llmapi.horizon.auto", model: "m", has_key: true, api_key_masked: "••••3" },
            ],
            default_model: null,
            subagent_model: null,
            effective: null,
          }
        : {},
    );
    const { container } = render(<SettingsModelsTab call={call} />);
    // 模型名还会渲染成默认/子代理两个下拉的 <option>，按文本等会命中多个；
    // 等精简列表的行出现即可（行内没有重复文本的问题）。
    await waitFor(() =>
      expect(container.querySelectorAll("[data-model-row]")).toHaveLength(3),
    );

    // 只有 suspect 该被标出；ok（含 /v1）与 anth（anthropic）不提示。
    const badges = await screen.findAllByText("缺 /v1?");
    expect(badges).toHaveLength(1);
    // 角标只是个短提示，完整句子放在 title 里。
    expect(badges[0].getAttribute("title")).toContain("以 /v1 结尾");
  });
});

describe("SettingsModelsTab phone layout", () => {
  it("renders cards instead of a table on the phone", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const { container } = render(<SettingsModelsTab call={call} isMobile />);
    await screen.findByText("m");

    // 手机端用纵向卡片（`data-model-card`）而不是表格。
    expect(container.querySelector("table")).toBeNull();
    expect(container.querySelector("[data-model-card]")).toBeTruthy();
  });

  it("keeps the desktop list compact — badges on one scanline, credentials hidden", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({
            models: [
              {
                ...ENTRY,
                api_url: "https://hidden.example/v1",
              },
            ],
            subagent_model: "A",
          })
        : { ok: true },
    );
    const { container } = render(<SettingsModelsTab call={call} />);
    await waitFor(() => expect(container.querySelector("[data-model-row]")).toBeTruthy());

    const row = container.querySelector("[data-model-row]") as HTMLElement;
    // 桌面是紧凑列表，不再有 4 列表格，也没有卡片标记。
    expect(container.querySelector("table")).toBeNull();
    expect(container.querySelector("[data-model-card]")).toBeNull();

    // 默认 / 子代理 两个归属角标必须有。
    expect(within(row).getByText("默认")).toBeTruthy();
    expect(within(row).getByText("子代理")).toBeTruthy();

    // 第二行展示 provider 值本身，但没有字段标签（列表不留标签栏）。
    expect(within(row).getByText("anthropic")).toBeTruthy();
    expect(within(row).queryByText("提供方")).toBeNull();
    expect(within(row).queryByText("API 格式")).toBeNull();

    // 完整 URL 与密钥掩码收进编辑子视图，列表里一个字都不露。
    expect(row.textContent).not.toContain("https://hidden.example/v1");
    expect(row.textContent).not.toContain("••••1234");

    // 名称与模型标识沿用旧的截断防护：省略号收口，全文留在 title 里。
    const nameSpan = row.querySelector('[title="A"]') as HTMLElement;
    expect(nameSpan.className).toContain("truncate");
    expect(nameSpan.textContent).toBe("A");
    const modelSpan = row.querySelector('[title="m"]') as HTMLElement;
    expect(modelSpan.className).toContain("truncate");

    // 三颗操作按钮并排一行：`whitespace-nowrap` 阻止竖排。
    const edit = within(row).getByRole("button", { name: "编辑" });
    const reprobe = within(row).getByRole("button", { name: "重新探测 A" });
    const remove = within(row).getByRole("button", { name: "删除 A" });
    const actionBar = edit.parentElement as HTMLElement;
    expect(actionBar.className).toContain("whitespace-nowrap");
    expect(reprobe.parentElement).toBe(actionBar);
    expect(remove.parentElement).toBe(actionBar);
  });

  it("switches to the form subview on edit and back to the list on return", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const { container } = render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));

    // 子视图与列表互斥：表单出现，清单与「添加模型」入口都消失。
    expect(screen.getByRole("button", { name: "← 返回" })).toBeTruthy();
    expect(screen.getByLabelText("API 格式")).toBeTruthy();
    expect(container.querySelector("[data-model-row]")).toBeNull();
    expect(screen.queryByRole("button", { name: "添加模型" })).toBeNull();

    // 返回后回到列表视图。
    fireEvent.click(screen.getByRole("button", { name: "← 返回" }));
    expect(await screen.findByRole("button", { name: "添加模型" })).toBeTruthy();
    expect(container.querySelector("[data-model-row]")).toBeTruthy();
  });

  it("drops the old 当前生效 footer but keeps the .env import card", async () => {
    const catalogCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const first = render(<SettingsModelsTab call={catalogCall} />);
    await screen.findByText("m");
    // 派生信息（默认/子代理角标 + 两个下拉）已经把「生效」说清了，不再有冗余页脚。
    expect(screen.queryByText(/当前生效/)).toBeNull();
    first.unmount();

    const envCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({
            models: [],
            default_model: null,
            effective: {
              source: "env",
              model_ref: null,
              provider: "openai",
              api_url: "https://env",
              model: "env-model",
              has_key: true,
              api_key_masked: "••••9999",
            },
          })
        : { ok: true },
    );
    render(<SettingsModelsTab call={envCall} />);
    // .env 兜底仍需要那张「说明 + 导入」卡片。
    expect(await screen.findByText(/来自 \.env/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "导入当前配置" })).toBeTruthy();
  });

  it("keeps the card actionable — same labels, same callback names", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const { container } = render(<SettingsModelsTab call={call} isMobile />);
    await screen.findByText("m");

    const card = container.querySelector("[data-model-card]") as HTMLElement;
    expect(card).toBeTruthy();
    expect(card.textContent).toContain("m");
    expect(card.textContent).toContain("anthropic");
    // 操作按钮语义不变（可点、有可访问名）；44px 触控目标由 `py-2` 实现。
    // 「删除 A」是 aria-label，不是可见文本——必须按角色在卡片内查。
    expect(within(card).getByRole("button", { name: "编辑" })).toBeTruthy();
    expect(within(card).getByRole("button", { name: "重新探测 A" })).toBeTruthy();
    expect(within(card).getByRole("button", { name: "删除 A" })).toBeTruthy();
  });

  it("still shows the /v1 hint on a phone card", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? {
            models: [
              { name: "suspect", provider: "openai", api_url: "https://llmapi.horizon.auto", model: "m", has_key: true, api_key_masked: "••••1" },
            ],
            default_model: null,
            subagent_model: null,
            effective: null,
          }
        : {},
    );
    const { container } = render(<SettingsModelsTab call={call} isMobile />);
    // 等卡片出现再断言。不用 `findByText("suspect")`——模型名还会渲染成下方两个
    // 下拉的 <option>，按文本找会命中多个。
    await waitFor(() => expect(container.querySelector("[data-model-card]")).toBeTruthy());
    const badges = screen.getAllByText("缺 /v1?");
    expect(badges).toHaveLength(1);
    expect(badges[0].getAttribute("title")).toContain("以 /v1 结尾");
  });

  it("shows a target-server banner and never claims to be the local catalog", async () => {
    const call = vi.fn(async (method: string) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(
      <SettingsModelsTab
        call={call}
        targetServer={{ label: "dev-box", host: "10.0.0.5" }}
      />,
    );
    expect(await screen.findByText(/不会复制本机密钥/)).toBeTruthy();
    expect(screen.getByText(/管理服务器 dev-box \(10\.0\.0\.5\) 上的模型清单/)).toBeTruthy();
    // 本机口径的副标题不该同时出现：那等于自相矛盾。
    expect(screen.queryByText("管理本机全局模型清单及默认分配。")).toBeNull();
  });

  it("keeps the local copy when targetServer is null", async () => {
    const call = vi.fn(async (method: string) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    expect(await screen.findByText("管理本机全局模型清单及默认分配。")).toBeTruthy();
    expect(screen.queryByText(/不会复制本机密钥/)).toBeNull();
  });
});

describe("SettingsModelsTab per-role subagent models", () => {
  /** 两个条目：A（默认）与 fast（可被角色引用），避免重复文本让查询有歧义。 */
  function rolePayload(overrides: Partial<ModelList> = {}): ModelList {
    return payload({
      models: [ENTRY, { ...ENTRY, name: "fast", model: "m2" }],
      ...overrides,
    });
  }

  it("keeps the per-role section collapsed and says everything follows the subagent", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? rolePayload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    const toggle = screen.getByRole("button", { name: /按角色分配（高级）/ });
    // 默认折叠：aria-expanded 为 false，各角色下拉都不渲染。
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    for (const label of ["Explore", "Plan", "Coding", "Review", "Chore"]) {
      expect(screen.queryByLabelText(label)).toBeNull();
    }
    // 无覆写时右侧副文案说明继承关系。
    expect(screen.getByText("默认全部跟随子 agent")).toBeTruthy();
  });

  it("shows how many roles are overridden while collapsed", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? rolePayload({ subagent_role_models: { explore: "fast", review: "A" } })
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    expect(screen.getByText("已覆写 2 项")).toBeTruthy();
    expect(screen.queryByText("默认全部跟随子 agent")).toBeNull();
    // 仍然折叠着，不该因为已有覆写就自动展开。
    expect(screen.queryByLabelText("Explore")).toBeNull();
  });

  it("expands into all role selects showing the current bindings", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? rolePayload({ subagent_role_models: { explore: "fast", review: "A" } })
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: /按角色分配（高级）/ }));

    const toggle = screen.getByRole("button", { name: /按角色分配（高级）/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");

    const explore = screen.getByLabelText("Explore") as HTMLSelectElement;
    const plan = screen.getByLabelText("Plan") as HTMLSelectElement;
    const coding = screen.getByLabelText("Coding") as HTMLSelectElement;
    const review = screen.getByLabelText("Review") as HTMLSelectElement;

    // 未覆写的角色停在「跟随子 agent 默认」（空串），已覆写的显示绑定条目。
    expect(explore.value).toBe("fast");
    expect(plan.value).toBe("");
    expect(coding.value).toBe("");
    expect(review.value).toBe("A");

    // 首项固定是跟随子 agent 默认；id 与 spec 一致。
    expect(explore.options[0].textContent).toBe("跟随子 agent 默认");
    expect(explore.id).toBe("models-role-explore-select");
    expect(plan.id).toBe("models-role-plan-select");
    expect(coding.id).toBe("models-role-coding-select");
    expect(review.id).toBe("models-role-review-select");

    const chore = screen.getByLabelText("Chore") as HTMLSelectElement;
    expect(chore.value).toBe("");
    expect(chore.id).toBe("models-role-chore-select");
    expect(screen.getByText("日常运维、清理与机械性整理")).toBeTruthy();
  });

  it("writes and clears explore/chore role overrides and reloads the catalog", async () => {
    const roles: Array<{ role: "explore" | "chore"; label: string }> = [
      { role: "explore", label: "Explore" },
      { role: "chore", label: "Chore" },
    ];

    for (const { role, label } of roles) {
      cleanup();
      const writeCall = vi.fn(async (method: string, _params: unknown) =>
        method === "model/list" ? rolePayload() : { ok: true },
      );
      render(<SettingsModelsTab call={writeCall} />);
      await screen.findByText("m");

      fireEvent.click(screen.getByRole("button", { name: /按角色分配（高级）/ }));
      fireEvent.change(screen.getByLabelText(label), { target: { value: "fast" } });

      await waitFor(() =>
        expect(writeCall).toHaveBeenCalledWith("model/setSubagentRole", {
          role,
          name: "fast",
        }),
      );
      // 写后重读，与页面其它写入保持同一条规则。
      await waitFor(() => expect(callsTo(writeCall, "model/list").length).toBe(2));

      cleanup();
      const clearCall = vi.fn(async (method: string, _params: unknown) =>
        method === "model/list"
          ? rolePayload({ subagent_role_models: { [role]: "fast" } })
          : { ok: true },
      );
      render(<SettingsModelsTab call={clearCall} />);
      await screen.findByText("m");

      fireEvent.click(screen.getByRole("button", { name: /按角色分配（高级）/ }));
      const select = screen.getByLabelText(label) as HTMLSelectElement;
      expect(select.value).toBe("fast");

      // 「跟随子 agent 默认」= 清除覆写（null）。
      fireEvent.change(select, { target: { value: "" } });
      await waitFor(() =>
        expect(clearCall).toHaveBeenCalledWith("model/setSubagentRole", {
          role,
          name: null,
        }),
      );
    }
  });

  it("falls back to no overrides when an old backend omits subagent_role_models", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? { models: [ENTRY], default_model: "A", subagent_model: null, effective: null }
        : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    expect(screen.getByText("默认全部跟随子 agent")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /按角色分配（高级）/ }));
    expect((screen.getByLabelText("Explore") as HTMLSelectElement).value).toBe("");
  });
});

describe("SettingsModelsTab context length", () => {
  it("pre-fills the edit form from the entry's context_length", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ models: [{ ...ENTRY, context_length: 128000 }] }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    const input = screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement;
    expect(input.value).toBe("128000");
  });

  it("leaves the input empty when the entry declares no context_length", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ models: [{ ...ENTRY, context_length: null }] }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    expect((screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement).value).toBe("");
  });

  it("saves a valid context length as a number", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("最大上下文长度（tokens）"), {
      target: { value: "200000" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({ name: "A", context_length: 200000 }),
      ),
    );
  });

  it("sends an explicit null when the input is emptied, so the clear is not lost", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload({ models: [{ ...ENTRY, context_length: 128000 }] }) : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("最大上下文长度（tokens）"), {
      target: { value: "" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => expect(callsTo(call, "model/upsert").length).toBe(1));
    const params = callsTo(call, "model/upsert")[0][1] as Record<string, unknown>;
    // 必须「有」该键且为 null：省略会被宿主当成「保留原值」，清空就无声失败了。
    expect("context_length" in params).toBe(true);
    expect(params.context_length).toBeNull();
  });

  it("rejects out-of-range and non-integer values client-side without calling RPC", async () => {
    for (const bad of ["999", "10000001", "12.5"]) {
      const call = vi.fn(async (method: string, _params: unknown) =>
        method === "model/list" ? payload() : { ok: true },
      );
      render(<SettingsModelsTab call={call} />);
      await screen.findByText("m");

      fireEvent.click(screen.getByRole("button", { name: "编辑" }));
      fireEvent.change(screen.getByLabelText("最大上下文长度（tokens）"), {
        target: { value: bad },
      });
      fireEvent.click(screen.getByRole("button", { name: "保存" }));

      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toContain("1000 到 10000000");
      // 拦截在本地：一次注定被拒的写入不该发出去，草稿也留着让用户改。
      expect(callsTo(call, "model/upsert")).toHaveLength(0);
      expect((screen.getByLabelText("最大上下文长度（tokens）") as HTMLInputElement).value).toBe(bad);
      cleanup();
    }
  });
});

describe("SettingsModelsTab copy from existing", () => {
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

  it("resets the add form to blank when the copy selection is cleared", async () => {
    const call = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("从已有模型复制配置"), { target: { value: "A" } });
    expect((screen.getByLabelText("名称") as HTMLInputElement).value).toBe("A-copy");
    expect((screen.getByLabelText("模型标识") as HTMLInputElement).value).toBe("m");
    expect(screen.getByText("将沿用 A 的密钥（••••1234）")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("从已有模型复制配置"), { target: { value: "" } });

    expect((screen.getByLabelText("名称") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("模型标识") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText("API 地址") as HTMLInputElement).value).toBe("");
    expect(screen.queryByText("将沿用 A 的密钥（••••1234）")).toBeNull();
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

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("模型「A」已存在");
    expect(callsTo(call, "model/upsert")).toHaveLength(0);
  });
});

describe("SettingsModelsTab remote target selector", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const EDGE = { id: "edge-1", label: "边缘机", host: "dev@edge" };

  function fakeClient(call: (...args: [string, unknown]) => Promise<unknown>): RpcClient {
    return { request: call } as unknown as RpcClient;
  }

  it("renders Local + each server and routes model/list to the connected remote client", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({ models: [{ ...ENTRY, name: "RemoteA", model: "remote-m" }], default_model: "RemoteA" })
        : { ok: true },
    );
    const clients: Record<string, RpcClient> = { "gpu-1": fakeClient(remoteCall) };
    render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU, EDGE]}
        getClientForSlot={(slot) => clients[slot] ?? null}
        onConnectServer={vi.fn(async () => null)}
      />,
    );
    await screen.findByText("m");

    // 「本机」+ 每台服务器都在。
    expect(screen.getByRole("button", { name: "本机" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "构建机" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "边缘机" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "构建机" }));
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));
    // 本机清单不再被重读；远端横幅说明读写的是哪台服务器。
    expect(callsTo(localCall, "model/list")).toHaveLength(1);
    expect(await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/)).toBeTruthy();
    expect(await screen.findByText("remote-m")).toBeTruthy();

    // 切回本机：又走 localCall。
    fireEvent.click(screen.getByRole("button", { name: "本机" }));
    await waitFor(() => expect(callsTo(localCall, "model/list")).toHaveLength(2));
    expect(screen.queryByText(/正在为服务器 构建机/)).toBeNull();
  });

  it("shows the connect prompt for a disconnected server and loads models after connecting", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({ models: [{ ...ENTRY, name: "RemoteA", model: "remote-m" }], default_model: "RemoteA" })
        : { ok: true },
    );
    const onConnectServer = vi.fn(async (slot: string) =>
      slot === "gpu-1" ? fakeClient(remoteCall) : null,
    );
    render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        getClientForSlot={() => null}
        onConnectServer={onConnectServer}
      />,
    );
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "构建机" }));
    expect(await screen.findByText(/尚未连接/)).toBeTruthy();
    // 没连上之前不发 model/list，也不谎报远端清单。
    expect(remoteCall).not.toHaveBeenCalled();
    expect(screen.queryByText(/正在为服务器 构建机/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "连接并加载模型配置" }));
    await waitFor(() => expect(onConnectServer).toHaveBeenCalledWith("gpu-1"));
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));
    expect(await screen.findByText(/正在为服务器 构建机/)).toBeTruthy();
    expect(await screen.findByText("remote-m")).toBeTruthy();
  });

  it("preselects initialTargetSlot and ignores targetServer when the selector is active", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list"
        ? payload({ models: [{ ...ENTRY, name: "RemoteA", model: "remote-m" }], default_model: "RemoteA" })
        : { ok: true },
    );
    const clients: Record<string, RpcClient> = { "gpu-1": fakeClient(remoteCall) };
    render(
      <SettingsModelsTab
        call={localCall}
        targetServer={{ label: "旧目标", host: "old" }}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => clients[slot] ?? null}
      />,
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));
    // 选择器存在时以所选目标为准，不再用旧的 targetServer 横幅。
    expect(await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/)).toBeTruthy();
    expect(screen.queryByText(/旧目标/)).toBeNull();
    expect(callsTo(localCall, "model/list")).toHaveLength(0);
  });

  it("ignores a stale connect result after switching targets mid-connect", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    let rejectGpu!: (error: unknown) => void;
    const gpuConnect = new Promise<RpcClient | null>((_, reject) => {
      rejectGpu = reject;
    });
    const onConnectServer = vi.fn((slot: string) =>
      slot === "gpu-1" ? gpuConnect : Promise.resolve(null),
    );
    render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU, EDGE]}
        getClientForSlot={() => null}
        onConnectServer={onConnectServer}
      />,
    );
    await screen.findByText("m");

    fireEvent.click(screen.getByRole("button", { name: "构建机" }));
    await screen.findByText(/尚未连接/);
    fireEvent.click(screen.getByRole("button", { name: "连接并加载模型配置" }));
    await waitFor(() => expect(onConnectServer).toHaveBeenCalledWith("gpu-1"));

    // A 机连接还在飞行中切到 B 机：B 机的连接按钮不能被 A 的 connecting 锁死。
    fireEvent.click(screen.getByRole("button", { name: "边缘机" }));
    const edgeButton = await screen.findByRole("button", { name: "连接并加载模型配置" });
    expect((edgeButton as HTMLButtonElement).disabled).toBe(false);

    // A 机的失败回包不得写到 B 机界面上。
    rejectGpu(new Error("gpu boom"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByText("gpu boom")).toBeNull();
  });

  it("falls back to local when initialTargetSlot becomes null", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const clients: Record<string, RpcClient> = { "gpu-1": fakeClient(remoteCall) };
    const { rerender } = render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => clients[slot] ?? null}
      />,
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));

    rerender(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot={null}
        getClientForSlot={(slot) => clients[slot] ?? null}
      />,
    );
    await waitFor(() => expect(callsTo(localCall, "model/list")).toHaveLength(1));
    expect(screen.getByRole("button", { name: "本机" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
  });

  it("falls back to local and notifies the host when the selected server disappears", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const onTargetChange = vi.fn();
    const clients: Record<string, RpcClient> = { "gpu-1": fakeClient(remoteCall) };
    const { rerender } = render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU, EDGE]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => clients[slot] ?? null}
        onTargetChange={onTargetChange}
      />,
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));

    rerender(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[EDGE]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => clients[slot] ?? null}
        onTargetChange={onTargetChange}
      />,
    );
    await waitFor(() => expect(onTargetChange).toHaveBeenCalledWith("local"));
    expect(screen.getByRole("button", { name: "本机" }).getAttribute("aria-pressed")).toBe(
      "true",
    );
  });

  it("hides the selector when no servers are configured and keeps the local view", async () => {
    const localCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    render(<SettingsModelsTab call={localCall} remoteEnabled remoteServers={[]} />);
    await screen.findByText("m");
    expect(screen.queryByRole("button", { name: "本机" })).toBeNull();
    expect(screen.getByText("管理本机全局模型清单及默认分配。")).toBeTruthy();
  });
});

describe("SettingsModelsTab (en)", () => {
  it("renders headings and section labels in English", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      return {};
    });
    render(
      <I18nProvider language="en">
        <SettingsModelsTab call={call} />
      </I18nProvider>,
    );
    expect(await screen.findByRole("heading", { name: "Models" })).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Add model" }),
    ).toBeTruthy();
    expect(screen.getByText("Default assignments")).toBeTruthy();
  });
});

describe("SettingsModelsTab ChatGPT subscription flag", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };

  const FLAG_ON = {
    flags: [
      {
        name: "chatgpt_subscription_oauth",
        summary: "ChatGPT 订阅",
        enabled: true,
        expires_on: null,
        source: "file",
      },
    ],
  };
  const LOGGED_OUT_STATUS = {
    logged_in: false,
    email: null,
    account_id_masked: null,
    plan_type: null,
    token_state: "logged_out",
    reauth_reason: null,
    login_pending: false,
  };
  const CARD_NAME = "ChatGPT 订阅（实验）";

  it("renders the card when flags/list reports the flag enabled on the local slot", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    render(<SettingsModelsTab call={call} />);

    expect(await screen.findByRole("region", { name: CARD_NAME })).toBeTruthy();
    // 只问一次开关；卡片自己再去读一次登录态。
    expect(callsTo(call, "flags/list")).toHaveLength(1);
    await waitFor(() => expect(call).toHaveBeenCalledWith("chatgptAuth/status", {}));
  });

  it("renders no card (and asks nothing further) when the flag is off", async () => {
    const call = vi.fn(async (method: string) => (method === "model/list" ? payload() : {}));
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    await waitFor(() => expect(callsTo(call, "flags/list")).toHaveLength(1));
    expect(screen.queryByRole("region", { name: CARD_NAME })).toBeNull();
    expect(callsTo(call, "chatgptAuth/status")).toHaveLength(0);
  });

  it("stays silent when flags/list answers -32601, as on non-dev builds", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") {
        throw Object.assign(new Error("method_not_found: flags/list"), { code: -32601 });
      }
      return {};
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByText("m");

    await waitFor(() => expect(callsTo(call, "flags/list")).toHaveLength(1));
    expect(screen.queryByRole("region", { name: CARD_NAME })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("renders the card only for the local slot and re-reads the flag after switching back", async () => {
    const localCall = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    const remoteCall = vi.fn(async (method: string, _params: unknown) =>
      method === "model/list" ? payload() : { ok: true },
    );
    const clients: Record<string, RpcClient> = {
      "gpu-1": { request: remoteCall } as unknown as RpcClient,
    };
    render(
      <SettingsModelsTab
        call={localCall}
        remoteEnabled
        remoteServers={[GPU]}
        initialTargetSlot="gpu-1"
        getClientForSlot={(slot) => clients[slot] ?? null}
      />,
    );
    await waitFor(() => expect(remoteCall).toHaveBeenCalledWith("model/list", {}));

    // 远端目标：卡片不出现，也不去问本机的 flags/list。
    expect(screen.queryByRole("region", { name: CARD_NAME })).toBeNull();
    expect(callsTo(localCall, "flags/list")).toHaveLength(0);

    fireEvent.click(screen.getByRole("button", { name: "本机" }));
    expect(await screen.findByRole("region", { name: CARD_NAME })).toBeTruthy();
  });

  it("offers the openai_chatgpt provider in the add form only when the flag is on", async () => {
    const flagOn = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    render(<SettingsModelsTab call={flagOn} />);
    await screen.findByRole("region", { name: CARD_NAME });
    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    expect(
      Array.from((screen.getByLabelText("API 格式") as HTMLSelectElement).options).map(
        (o) => o.value,
      ),
    ).toContain("openai_chatgpt");
    cleanup();

    const flagOff = vi.fn(async (method: string) => (method === "model/list" ? payload() : {}));
    render(<SettingsModelsTab call={flagOff} />);
    await screen.findByText("m");
    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    expect(
      Array.from((screen.getByLabelText("API 格式") as HTMLSelectElement).options).map(
        (o) => o.value,
      ),
    ).toEqual(["anthropic", "openai"]);
  });

  it("saves an openai_chatgpt entry without an api_key", async () => {
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByRole("region", { name: CARD_NAME });

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("名称"), { target: { value: "chatgpt/gpt-5" } });
    fireEvent.change(screen.getByLabelText("模型标识"), { target: { value: "gpt-5" } });
    fireEvent.change(screen.getByLabelText("API 格式"), {
      target: { value: "openai_chatgpt" },
    });
    // 选中订阅 provider 后连接字段整块消失。
    expect(screen.queryByLabelText("API 密钥")).toBeNull();
    expect(screen.queryByLabelText("API 地址")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          name: "chatgpt/gpt-5",
          provider: "openai_chatgpt",
          model: "gpt-5",
          api_url: "",
        }),
      ),
    );
    // 显式空串：宿主侧语义是「清空」，订阅条目绝不带密钥。
    expect(callsTo(call, "model/upsert")[0][1]).toHaveProperty("api_key", "");
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("api_style");
    expect(callsTo(call, "model/upsert")[0][1]).not.toHaveProperty("copy_key_from");
  });

  it("clears the old key and url when switching an existing entry to openai_chatgpt", async () => {
    const keyed: ModelEntryView = {
      name: "Primary",
      provider: "openai",
      api_url: "https://api.openai.com/v1",
      model: "gpt-5",
      has_key: true,
      api_key_masked: "••••9999",
    };
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload({ models: [keyed], default_model: "Primary" });
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByRole("region", { name: CARD_NAME });

    fireEvent.click(screen.getByRole("button", { name: "编辑" }));
    fireEvent.change(screen.getByLabelText("API 格式"), { target: { value: "openai_chatgpt" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          name: "Primary",
          provider: "openai_chatgpt",
          model: "gpt-5",
          api_url: "",
          api_key: "",
        }),
      ),
    );
    const sent = callsTo(call, "model/upsert")[0][1] as Record<string, unknown>;
    // 旧 key 必须被显式清掉，不能靠「省略即保留」留在订阅条目上。
    expect(sent).not.toHaveProperty("copy_key_from");
    expect(sent).not.toHaveProperty("api_style");
  });

  it("drops the copy source when a copied draft is switched to openai_chatgpt", async () => {
    const rich: ModelEntryView = {
      name: "Primary",
      provider: "openai",
      api_url: "https://gw.example/v1",
      model: "gpt-5",
      api_style: "responses",
      has_key: true,
      api_key_masked: "••••9999",
    };
    const call = vi.fn(async (method: string) => {
      if (method === "model/list") return payload({ models: [rich], default_model: "Primary" });
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      if (method === "model/test") return { ok: true, reason: null };
      return {};
    });
    render(<SettingsModelsTab call={call} />);
    await screen.findByRole("region", { name: CARD_NAME });

    fireEvent.click(screen.getByRole("button", { name: "添加模型" }));
    fireEvent.change(screen.getByLabelText("从已有模型复制配置"), {
      target: { value: "Primary" },
    });
    fireEvent.change(screen.getByLabelText("API 格式"), { target: { value: "openai_chatgpt" } });
    fireEvent.click(screen.getByRole("button", { name: "测试" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/test",
        expect.objectContaining({ provider: "openai_chatgpt", api_url: "", api_key: "" }),
      ),
    );
    expect(callsTo(call, "model/test")[0][1]).not.toHaveProperty("name");

    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(call).toHaveBeenCalledWith(
        "model/upsert",
        expect.objectContaining({
          provider: "openai_chatgpt",
          api_url: "",
          api_key: "",
        }),
      ),
    );
    const sent = callsTo(call, "model/upsert")[0][1] as Record<string, unknown>;
    expect(sent).not.toHaveProperty("copy_key_from");
    expect(sent).not.toHaveProperty("api_style");
  });

  it("stops showing the card when a live host drops the flag after a target switch", async () => {
    const flagOn = vi.fn(async (method: string) => {
      if (method === "model/list") return payload();
      if (method === "flags/list") return FLAG_ON;
      if (method === "chatgptAuth/status") return LOGGED_OUT_STATUS;
      return {};
    });
    const { rerender } = render(<SettingsModelsTab call={flagOn} />);
    await screen.findByRole("region", { name: CARD_NAME });

    const flagOff = vi.fn(async (method: string) => (method === "model/list" ? payload() : {}));
    rerender(<SettingsModelsTab call={flagOff} />);
    await waitFor(() =>
      expect(screen.queryByRole("region", { name: CARD_NAME })).toBeNull(),
    );
  });
});
