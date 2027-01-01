/**
 * 「ChatGPT 订阅（实验）」卡片。
 *
 * 嵌在「设置 → 模型」页里，只有 `chatgpt_subscription_oauth` 开关开着、且当前目标
 * 是本机槽位时才会被 `SettingsModelsTab` 挂载。三块状态机：
 *
 * 1. **未登录**：主按钮「Sign in with ChatGPT」→ `chatgptAuth/loginStart` → 打开
 *    外部浏览器 → 轮询 `chatgptAuth/status`（{@link CHATGPT_AUTH_POLL_MS}）；
 * 2. **等待回调**：轮询 + 「取消登录」+ 可展开的手动粘贴回调链接（本地 1455 端口
 *    被占时 `callback_listening === false`，这时默认展开——那是用户唯一的出路）；
 * 3. **已登录**：邮箱 / 订阅类型 / 令牌状态（`reauth_required` 醒目告警 + 重新
 *    登录）、「拉取订阅模型」一键 `model/upsert`、「退出登录」。
 *
 * **`-32601` 不是错误**：开关关闭的 dev 构建与所有稳定版构建都没有这 6 个方法，
 * 一旦宿主在任意一步回 `-32601`，卡片就静默卸载自己（`absent`）——不弹错、不停在
 * 半截界面上。真正的失败（网络、参数被拒）才用宿主原话显示 `role="alert"`。
 */
import { useEffect, useMemo, useRef, useState } from "react";
import { openUrl as openUrlNative } from "@tauri-apps/plugin-opener";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import { useI18n } from "../lib/i18n";
import {
  chatgptAuthCancel,
  chatgptAuthLoginStart,
  chatgptAuthLogout,
  chatgptAuthModels,
  chatgptAuthStatus,
  chatgptAuthSubmitCallback,
  chatgptModelUpsertInput,
  isChatgptMethodNotFound,
  normalizeChatgptAuthStatus,
  type ChatgptAuthCall,
  type ChatgptTokenState,
} from "../lib/chatgptAuth";
import { upsertModel, type ModelRpc } from "../lib/models";
import type { ChatgptAuthStatusResult } from "../lib/generated/ChatgptAuthStatusResult";
import type { ChatgptModelsResult } from "../lib/generated/ChatgptModelsResult";
import { ALERT_ERROR_CLASS } from "./SettingsModelForm";

/** 登录等待中轮询 `chatgptAuth/status` 的间隔（spec §4.6）。 */
export const CHATGPT_AUTH_POLL_MS = 1500;

export type ChatgptSubscriptionCardProps = {
  /** 模型 RPC 接缝（与本机槽位一致；远端目标下本卡片不渲染）。 */
  call: ChatgptAuthCall;
  /** 成功 `model/upsert` 一条订阅模型后回调，宿主据此重读模型清单。 */
  onModelAdded?: () => void;
  /** 打开外部浏览器的接缝；缺省走 Tauri opener（远程/浏览器构建回落到 window.open）。 */
  openUrl?: (url: string) => void;
};

/** 默认开浏览器：打不开也不该中断登录流程（地址仍可手动复制，回调链接仍可粘贴）。 */
function openInBrowser(url: string): void {
  try {
    void openExternalLink(url, { remote: isRemoteClient(), native: openUrlNative }).catch(() => {});
  } catch {
    // 故意吞掉：Tauri 插件在 jsdom / 浏览器构建里可能根本没有 IPC。
  }
}

/** 一次进行中的登录会话（`loginStart` 的回包去掉 `auth_url`）。 */
type LoginState = { sessionId: string; callbackListening: boolean };

/** 宿主错误优先用它的原话（那里带着「哪一步、为什么」），没有才用兜底文案。 */
function errorText(error: unknown, fallback: string): string {
  const message = (error as { message?: unknown } | null)?.message;
  if (typeof message === "string" && message.length > 0) return message;
  if (error instanceof Error && error.message.length > 0) return error.message;
  return fallback;
}

const BUTTON_BASE = "rounded-md px-3 py-1.5 text-xs disabled:opacity-50";
const PRIMARY_BUTTON_CLASS = `${BUTTON_BASE} bg-fg font-medium text-surface hover:opacity-90`;
const SECONDARY_BUTTON_CLASS = `${BUTTON_BASE} border border-line-strong text-fg-muted hover:text-fg`;

const CONTROL_CLASS =
  "w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-sm text-fg outline-none focus:border-fg-subtle disabled:opacity-50";

/** 令牌状态徽标：只有 `valid` 是绿色，其余都是需要留意的黄/红。 */
function tokenBadgeClass(state: ChatgptTokenState): string {
  if (state === "valid") {
    return "rounded px-1.5 py-0.5 text-[11px] text-trace-success";
  }
  if (state === "reauth_required" || state === "expired") {
    return "rounded px-1.5 py-0.5 text-[11px] text-trace-danger";
  }
  return "rounded px-1.5 py-0.5 text-[11px] text-trace-warning";
}

export function ChatgptSubscriptionCard({
  call,
  onModelAdded,
  openUrl,
}: ChatgptSubscriptionCardProps) {
  const { t } = useI18n();

  const [absent, setAbsent] = useState(false);
  const [status, setStatus] = useState<ChatgptAuthStatusResult | null>(null);
  const [loadingStatus, setLoadingStatus] = useState(true);
  const [signingIn, setSigningIn] = useState(false);
  const [login, setLoginState] = useState<LoginState | null>(null);
  // 进行中登录会话的同步镜像：异步回调（轮询 / 提交回调链接）回来时据此判断
  // 「这次结果还属不属于当前会话」，避免取消或自动回调成功后被迟到的响应覆写。
  const loginRef = useRef<LoginState | null>(null);
  const [manualOpen, setManualOpen] = useState(false);
  const [callbackInput, setCallbackInput] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [models, setModels] = useState<ChatgptModelsResult | null>(null);
  const [loadingModels, setLoadingModels] = useState(false);
  const [adding, setAdding] = useState<string | null>(null);
  const [added, setAdded] = useState<ReadonlySet<string>>(() => new Set());
  const [loggingOut, setLoggingOut] = useState(false);
  const [error, setError] = useState<string | null>(null);

  /** 相当于一次性断言：`ChatgptAuthCall` 与 `ModelRpc` 的差别只在泛型返回类型上。 */
  const rpc = useMemo(() => call as unknown as ModelRpc, [call]);
  const open = openUrl ?? openInBrowser;

  /** 换登录会话：同步镜像与状态一起更新，两步不能分开做。 */
  const updateLogin = (next: LoginState | null): void => {
    loginRef.current = next;
    setLoginState(next);
  };

  /** 统一收口一次 RPC 失败：`-32601` 让整块消失，其余把宿主原话落到 error 横幅。 */
  const fail = (err: unknown, fallback: string): void => {
    if (isChatgptMethodNotFound(err)) {
      // 特性不存在：连进行中的登录会话一起清掉，轮询 effect 立刻收尾，别再多等一个周期。
      updateLogin(null);
      setAbsent(true);
      return;
    }
    setError(errorText(err, fallback));
  };

  // 首屏读一次登录态。`-32601` = 这个构建没有该特性 → 整块静默消失。
  useEffect(() => {
    let cancelled = false;
    setLoadingStatus(true);
    void (async () => {
      try {
        const next = await chatgptAuthStatus(call);
        if (cancelled) return;
        setStatus(next);
        setError(null);
      } catch (err) {
        if (cancelled) return;
        fail(err, t("settings.models.chatgpt.error.status"));
      } finally {
        if (!cancelled) setLoadingStatus(false);
      }
    })();
    return () => {
      cancelled = true;
    };
    // 依赖只留 `call`：`t` 在无 Provider 的单测里每次渲染都是新闭包，放进去会无限重跑。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [call]);

  // 登录等待中轮询状态。**一次只挂一个 `setTimeout`**：等上一次 `chatgptAuth/status`
  // 落定后再排下一次，慢宿主不会攒出重叠的请求、也就不会乱序覆写状态。
  // 卸载 / 取消 / 登录成功 / 出错 / `-32601` 都会停（`login` 转 null 触发清理）。
  const loginSessionId = login?.sessionId ?? null;
  useEffect(() => {
    if (loginSessionId === null) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const schedule = () => {
      if (cancelled) return;
      timer = setTimeout(() => {
        timer = null;
        void poll();
      }, CHATGPT_AUTH_POLL_MS);
    };

    const poll = async () => {
      try {
        const next = await chatgptAuthStatus(call);
        // 会话已经换了（取消 / 重新发起 / 手动提交已成功）：这次结果作废。
        if (cancelled || loginRef.current?.sessionId !== loginSessionId) return;
        if (!next.logged_in) {
          schedule();
          return;
        }
        setStatus(next);
        updateLogin(null);
        setManualOpen(false);
        setCallbackInput("");
        setError(null);
      } catch (err) {
        if (cancelled || loginRef.current?.sessionId !== loginSessionId) return;
        // 任何失败都停止轮询：再问下去只会每 1.5s 重复同一个错误。
        updateLogin(null);
        fail(err, t("settings.models.chatgpt.error.status"));
      }
    };

    schedule();
    return () => {
      cancelled = true;
      if (timer !== null) clearTimeout(timer);
    };
    // 依赖只留会话 id 与 `call`：`t` 在无 Provider 的单测里每次渲染都是新闭包，放进去会无限重跑。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [loginSessionId, call]);

  const startLogin = async () => {
    setError(null);
    setSigningIn(true);
    try {
      const started = await chatgptAuthLoginStart(call);
      if (started.session_id === "") {
        setError(t("settings.models.chatgpt.error.loginStart"));
        return;
      }
      updateLogin({
        sessionId: started.session_id,
        callbackListening: started.callback_listening,
      });
      // 本地端口没绑上 → 手动粘贴是唯一出路，直接展开，别让用户再找一个按钮。
      setManualOpen(!started.callback_listening);
      setCallbackInput("");
      if (started.auth_url !== "") open(started.auth_url);
    } catch (err) {
      fail(err, t("settings.models.chatgpt.error.loginStart"));
    } finally {
      setSigningIn(false);
    }
  };

  const cancelLogin = async () => {
    const sessionId = login?.sessionId ?? null;
    // 先停界面上的等待态（轮询随 effect 清理一起停，`loginRef` 一并失效，
    // 迟到的轮询 / 提交结果都会被丢弃），再通知宿主收拾会话。
    updateLogin(null);
    setManualOpen(false);
    setError(null);
    try {
      await chatgptAuthCancel(call, sessionId);
    } catch (err) {
      fail(err, t("settings.models.chatgpt.error.cancel"));
    }
  };

  const submitCallback = async () => {
    const sessionId = login?.sessionId ?? null;
    if (sessionId === null) return;
    const input = callbackInput.trim();
    if (input === "") {
      setError(t("settings.models.chatgpt.error.submitEmpty"));
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      const next = await chatgptAuthSubmitCallback(call, sessionId, input);
      // 期间被取消，或轮询已先一步确认登录成功：这次结果不再作数，
      // 否则会把已登录界面盖回旧状态 / 在已登录视图上弹一条失败提示。
      if (loginRef.current?.sessionId !== sessionId) return;
      setStatus(next);
      if (next.logged_in) {
        updateLogin(null);
        setManualOpen(false);
        setCallbackInput("");
      } else {
        setError(t("settings.models.chatgpt.submitNotLoggedIn"));
      }
    } catch (err) {
      if (loginRef.current?.sessionId !== sessionId) return;
      fail(err, t("settings.models.chatgpt.error.submit"));
    } finally {
      setSubmitting(false);
    }
  };

  const signOut = async () => {
    setLoggingOut(true);
    setError(null);
    try {
      await chatgptAuthLogout(call);
      setModels(null);
      setAdded(new Set());
      let next: ChatgptAuthStatusResult | null = null;
      try {
        next = await chatgptAuthStatus(call);
      } catch {
        // 读失败也照常落到「未登录」：退出已经成功，界面不该继续声称已登录。
        // （`-32601` 在这里同样说明特性已不存在，交给下一次导航时整块消失即可。）
      }
      setStatus(next ?? normalizeChatgptAuthStatus(null));
    } catch (err) {
      fail(err, t("settings.models.chatgpt.error.logout"));
    } finally {
      setLoggingOut(false);
    }
  };

  const loadModels = async () => {
    setLoadingModels(true);
    setError(null);
    try {
      setModels(await chatgptAuthModels(call));
    } catch (err) {
      fail(err, t("settings.models.chatgpt.error.models"));
    } finally {
      setLoadingModels(false);
    }
  };

  const addModel = async (slug: string) => {
    setAdding(slug);
    setError(null);
    try {
      await upsertModel(rpc, chatgptModelUpsertInput(slug));
      setAdded((prev) => new Set(prev).add(slug));
      onModelAdded?.();
    } catch (err) {
      fail(err, t("settings.models.chatgpt.error.add"));
    } finally {
      setAdding(null);
    }
  };

  // 特性不存在：整块消失，不留半截界面也不报错。
  if (absent) return null;

  const tokenStateLabel = (state: ChatgptTokenState): string =>
    t(`settings.models.chatgpt.tokenState.${state}`);

  return (
    <section
      aria-label={t("settings.models.chatgpt.title")}
      className="space-y-3 rounded-md border border-line bg-raised/40 px-3.5 py-3"
    >
      <div className="min-w-0">
        <h3 className="text-sm font-medium text-fg">{t("settings.models.chatgpt.title")}</h3>
        <p className="mt-0.5 text-xs text-fg-subtle">{t("settings.models.chatgpt.subtitle")}</p>
      </div>

      {error !== null && (
        <p role="alert" className={ALERT_ERROR_CLASS}>
          {error}
        </p>
      )}

      {loadingStatus ? (
        <p className="text-xs text-fg-subtle">{t("settings.models.chatgpt.loadingStatus")}</p>
      ) : login !== null ? (
        // ─── 等待浏览器回调 ────────────────────────────────────────────────
        <div className="space-y-2 text-xs">
          <p role="status" className="text-fg-muted">
            {t("settings.models.chatgpt.waiting")}
          </p>
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={() => void cancelLogin()}
              className={SECONDARY_BUTTON_CLASS}
            >
              {t("settings.models.chatgpt.cancelLogin")}
            </button>
            {!manualOpen && (
              <button
                type="button"
                onClick={() => setManualOpen(true)}
                className={SECONDARY_BUTTON_CLASS}
              >
                {t("settings.models.chatgpt.manualToggle")}
              </button>
            )}
          </div>
          {manualOpen && (
            <div className="space-y-2">
              <p className="text-fg-subtle">{t("settings.models.chatgpt.manualHint")}</p>
              <label className="flex flex-col gap-1.5 text-xs text-fg-muted">
                {t("settings.models.chatgpt.manualLabel")}
                <input
                  value={callbackInput}
                  placeholder={t("settings.models.chatgpt.manualPlaceholder")}
                  onChange={(e) => setCallbackInput(e.target.value)}
                  disabled={submitting}
                  className={`${CONTROL_CLASS} font-mono`}
                />
              </label>
              <button
                type="button"
                onClick={() => void submitCallback()}
                disabled={submitting}
                className={PRIMARY_BUTTON_CLASS}
              >
                {submitting
                  ? t("settings.models.chatgpt.submitting")
                  : t("settings.models.chatgpt.manualSubmit")}
              </button>
            </div>
          )}
        </div>
      ) : status !== null && (status.logged_in || status.token_state === "reauth_required") ? (
        // ─── 已登录（或凭证失效待重登）──────────────────────────────────────
        // 宿主在 `reauth_required` 时返回 `logged_in: false`（凭证已不可用），
        // 但界面必须仍走「已登录」这一支：否则醒目告警与「重新登录」入口永远
        // 显示不出来，用户只会看到普通的未登录页。
        <div className="space-y-3 text-xs">
          {status.token_state === "reauth_required" && (
            <div
              role="alert"
              className="space-y-2 rounded-md border border-trace-danger/35 bg-trace-danger/10 px-3 py-2 text-trace-danger"
            >
              <p className="font-medium">{t("settings.models.chatgpt.reauthTitle")}</p>
              {typeof status.reauth_reason === "string" && status.reauth_reason !== "" && (
                <p>{t("settings.models.chatgpt.reauthReason", { reason: status.reauth_reason })}</p>
              )}
              <button
                type="button"
                onClick={() => void startLogin()}
                disabled={signingIn}
                className="rounded-md border border-trace-danger/40 px-2.5 py-1 text-trace-danger hover:opacity-90 disabled:opacity-50"
              >
                {t("settings.models.chatgpt.relogin")}
              </button>
            </div>
          )}

          <dl className="flex flex-wrap items-center gap-x-4 gap-y-1 text-fg-muted">
            {status.email != null && (
              <div className="flex items-center gap-1.5">
                <dt className="text-fg-subtle">{t("settings.models.chatgpt.accountLabel")}</dt>
                <dd className="min-w-0 truncate text-fg">{status.email}</dd>
              </div>
            )}
            {status.plan_type != null && (
              <div className="flex items-center gap-1.5">
                <dt className="text-fg-subtle">{t("settings.models.chatgpt.planLabel")}</dt>
                <dd className="text-fg">{status.plan_type}</dd>
              </div>
            )}
            <div className="flex items-center gap-1.5">
              <dt className="text-fg-subtle">{t("settings.models.chatgpt.tokenStateLabel")}</dt>
              <dd className={tokenBadgeClass(status.token_state)}>
                {tokenStateLabel(status.token_state)}
              </dd>
            </div>
          </dl>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={() => void loadModels()}
              disabled={loadingModels}
              className={SECONDARY_BUTTON_CLASS}
            >
              {loadingModels
                ? t("settings.models.chatgpt.loadingModels")
                : t("settings.models.chatgpt.loadModels")}
            </button>
            <button
              type="button"
              onClick={() => void signOut()}
              disabled={loggingOut}
              className={SECONDARY_BUTTON_CLASS}
            >
              {loggingOut
                ? t("settings.models.chatgpt.loggingOut")
                : t("settings.models.chatgpt.logout")}
            </button>
          </div>

          {models !== null && (
            <div className="space-y-2">
              {models.is_fallback && (
                <p className="text-trace-warning">
                  {t("settings.models.chatgpt.fallbackHint")}
                </p>
              )}
              {models.models.length === 0 ? (
                <p className="text-fg-subtle">{t("settings.models.chatgpt.emptyModels")}</p>
              ) : (
                <ul className="divide-y divide-line rounded-md border border-line">
                  {models.models.map((model) => (
                    <li
                      key={model.slug}
                      className="flex items-center justify-between gap-3 px-3 py-2"
                    >
                      <div className="min-w-0">
                        <p className="truncate text-sm text-fg">{model.display_name}</p>
                        <p className="truncate font-mono text-[11px] text-fg-subtle">
                          {model.slug}
                        </p>
                        {typeof model.description === "string" && model.description !== "" && (
                          <p className="mt-0.5 truncate text-fg-subtle">{model.description}</p>
                        )}
                      </div>
                      <button
                        type="button"
                        aria-label={t("settings.models.chatgpt.addAria", { slug: model.slug })}
                        onClick={() => void addModel(model.slug)}
                        disabled={adding !== null}
                        className={`${SECONDARY_BUTTON_CLASS} shrink-0`}
                      >
                        {adding === model.slug
                          ? t("settings.models.chatgpt.adding")
                          : added.has(model.slug)
                            ? t("settings.models.chatgpt.added")
                            : t("settings.models.chatgpt.add")}
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
      ) : (
        // ─── 未登录（或首屏读取失败：仍给出登录入口，别让用户无路可走）────────
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => void startLogin()}
            disabled={signingIn}
            className={PRIMARY_BUTTON_CLASS}
          >
            {signingIn
              ? t("settings.models.chatgpt.signingIn")
              : t("settings.models.chatgpt.signIn")}
          </button>
        </div>
      )}
    </section>
  );
}
