// Account quota at a glance, with management and usage history on demand.

import { useEffect, useRef, useState, type FormEvent } from "react";
import type { AccountProviderMeta } from "@bindings/AccountProviderMeta";
import type { AccountQuota } from "@bindings/AccountQuota";
import type { AccountUsageGroup } from "@bindings/AccountUsageGroup";
import type { CodebuddySite } from "@bindings/CodebuddySite";
import type { ImportableAccount } from "@bindings/ImportableAccount";
import type { LoginStarted } from "@bindings/LoginStarted";
import type { ModelInfo } from "@bindings/ModelInfo";
import type { RateWindow } from "@bindings/RateWindow";
import type { ResetCredit } from "@bindings/ResetCredit";
import type { TokenTotals } from "@bindings/TokenTotals";
import { api, errorText } from "../api";
import { DayColumns, RankBars, compact, dailySeries } from "../charts";
import { ErrorBox, Field, Icon, VendorMark, ago, vendorName } from "../components";
import { onHubEvent, useHubData, usePlugins } from "../hub";
import { creditText, egressOf, level, planLabel, resetText, windowLabel, type Level } from "../lib/quota";
import { prettyModel, providerLabel, regionLabel, vendorRegion } from "../lib/models";
import { cursorMode, usesVariantReasoning } from "../lib/reasoning";
import { EgressPicker } from "../egressPicks";
import { useConnectionState } from "../lib/useConnection";
import { useArmed } from "../parts";

/** Live figures are cached by the hub for a minute; re-read about as often. */
const REFRESH_MS = 60_000;

function quotaWindowActive() {
  return document.visibilityState === "visible" && document.hasFocus();
}

export function useQuota() {
  // Even the sidebar's quota summary can start vendor CLIs through the hub.
  const quota = useHubData(() => api.quota(), [], (e) => e.type.startsWith("account."), quotaWindowActive);
  useEffect(() => {
    const reload = quota.reload;
    const timer = setInterval(reload, REFRESH_MS);
    window.addEventListener("focus", reload);
    document.addEventListener("visibilitychange", reload);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", reload);
      document.removeEventListener("visibilitychange", reload);
    };
  }, [quota.reload]);
  return quota;
}

type ViewLayout = "deck" | "list";
type MeterMode = "remain" | "used";
type AccountHealth = Level | "unknown";

const HEALTH_LABEL: Record<AccountHealth, string> = {
  ok: "充足",
  warn: "偏紧",
  danger: "需关注",
  unknown: "暂无额度数据",
};

function accountHealth({ status, at_risk, egress_block }: AccountQuota): AccountHealth {
  if (!status.logged_in || at_risk || egress_block || status.limit_reached) return "danger";
  const windows = [...status.rate_limits, ...status.limits.slice(1).flatMap((g) => g.windows)];
  return windows.length ? level(Math.max(...windows.map((w) => w.used_percent))) : "unknown";
}

export function QuotaSection() {
  const quota = useQuota();
  const [adding, setAdding] = useState(false);
  const [open, setOpen] = useState<string>();
  const [layout, setLayout] = useState<ViewLayout>("deck");
  const [meterMode, setMeterMode] = useState<MeterMode>("remain");
  const [statusFilter, setStatusFilter] = useState<AccountHealth | "all">("all");
  const [vendorFilter, setVendorFilter] = useState("all");
  // Accounts whose sign-in is running on the hub, tracked from before their row exists: the
  // add form starts a login for an account the list only picks up a moment later, and the row
  // must not offer to start a second one (the hub answers `already running`).
  const [signingIn, setSigningIn] = useState<string[]>([]);
  useEffect(
    () =>
      onHubEvent((e) => {
        if (e.type === "account.login_pending") {
          setSigningIn((ids) => (ids.includes(e.data.id) ? ids : [...ids, e.data.id]));
        } else if (e.type === "account.login_finished") {
          setSigningIn((ids) => ids.filter((id) => id !== e.data.id));
        }
      }),
    [],
  );
  const accounts = quota.data?.accounts ?? [];
  const providerMeta = quota.data?.provider_meta ?? {};
  const vendors = [...new Set(accounts.map(({ account }) => account.provider))];
  const vendor = vendors.includes(vendorFilter) ? vendorFilter : "all";
  const filtered = accounts.filter((a) => vendor === "all" || a.account.provider === vendor);
  const counts = { ok: 0, warn: 0, danger: 0, unknown: 0 };
  for (const a of filtered) counts[accountHealth(a)]++;
  const visible = filtered.filter((a) => statusFilter === "all" || accountHealth(a) === statusFilter);

  return (
    <section className="settings-section quota-section">
      <div className="settings-head quota-header">
        <h2>订阅与额度</h2>
        {accounts.length > 0 && <span className="muted small">{accounts.length} 个账号</span>}
        <div className="spacer" />
        {accounts.length > 0 && (
          <div className="segmented small" role="group" aria-label="账号视图">
            <button className={layout === "deck" ? "active" : ""} aria-pressed={layout === "deck"} onClick={() => setLayout("deck")}>卡片</button>
            <button className={layout === "list" ? "active" : ""} aria-pressed={layout === "list"} onClick={() => setLayout("list")}>列表</button>
          </div>
        )}
        {!adding && <button className="primary" onClick={() => setAdding(true)}>添加账号</button>}
      </div>
      <ErrorBox error={quota.error} />
      {adding && <AddAccount providers={quota.data?.providers ?? []} providerMeta={providerMeta} onDone={() => (setAdding(false), quota.reload())} />}
      {quota.data && !accounts.length && !adding && (
        <p className="muted">还没有账号。已在本机登录过的 CLI 账号会在 hub 启动时自动发现，也可以手动添加。</p>
      )}
      {accounts.length > 0 && (
        <>
          <div className="quota-filters">
            {vendors.length > 1 && (
              <select aria-label="按服务筛选" value={vendor} onChange={(e) => setVendorFilter(e.target.value)}>
                <option value="all">全部服务</option>
                {vendors.map((v) => <option key={v} value={v}>{vendorName(v, providerMeta[v])}</option>)}
              </select>
            )}
            <select aria-label="按额度状态筛选" value={statusFilter} onChange={(e) => setStatusFilter(e.target.value as AccountHealth | "all")}>
              <option value="all">全部状态（{filtered.length}）</option>
              {(Object.keys(counts) as AccountHealth[]).map((key) => (
                <option key={key} value={key}>{HEALTH_LABEL[key]}（{counts[key]}）</option>
              ))}
            </select>
            <div className="spacer" />
            <div className="segmented small" role="group" aria-label="额度显示方式">
              <button className={meterMode === "remain" ? "active" : ""} aria-pressed={meterMode === "remain"} onClick={() => setMeterMode("remain")}>剩余</button>
              <button className={meterMode === "used" ? "active" : ""} aria-pressed={meterMode === "used"} onClick={() => setMeterMode("used")}>已用</button>
            </div>
          </div>

          {visible.length > 0 ? (
            <div className={`accounts accounts-${layout}`}>
              {visible.map((a) => (
                <AccountRow
                  key={a.account.id}
                  quota={a}
                  meta={providerMeta[a.account.provider]}
                  color={seriesColor(accounts.indexOf(a))}
                  meterMode={meterMode}
                  open={open === a.account.id}
                  signingIn={signingIn.includes(a.account.id)}
                  onToggle={() => setOpen(open === a.account.id ? undefined : a.account.id)}
                  onChange={quota.reload}
                />
              ))}
            </div>
          ) : <p className="muted quota-no-match">没有匹配的账号。</p>}
          <AllUsage accounts={accounts} providerMeta={providerMeta} />
        </>
      )}
    </section>
  );
}

/** Account i's colour in every chart: categorical slot i, in list order. */
const seriesColor = (i: number) => `var(--series-${(i % 8) + 1})`;


/** Cursor lists every mode of a model as its own ID; keep the first of each base model. */
function byBase(models: readonly ModelInfo[]): ModelInfo[] {
  const seen = new Set<string>();
  return models.filter((m) => {
    const base = cursorMode(m.id).base;
    if (seen.has(base)) return false;
    seen.add(base);
    return true;
  });
}

function QuotaMeter({ window: w, reached, mode, group }: { window: RateWindow; reached: boolean; mode: MeterMode; group?: string }) {
  const tone = level(w.used_percent, reached && w.used_percent >= 100);
  const used = Math.max(0, Math.min(100, Math.round(w.used_percent)));
  const value = mode === "used" ? used : 100 - used;
  const label = windowLabel(w).replace(/限额$/, "") || windowLabel(w);
  const name = group && group !== label ? `${group} · ${label}` : label;
  const reset = resetText(w.resets_at);
  const pool = w.total != null && w.remaining != null
    ? `${creditNumber(mode === "used" ? w.total - w.remaining : w.remaining)} / ${creditNumber(w.total)}`
    : undefined;
  const amount = `${mode === "used" ? "已用" : "剩余"} ${pool ?? `${value}%`}`;

  return (
    <div className="account-meter">
      <div className="account-meter-heading">
        <span className="account-meter-name">{name}</span>
        <span className={`account-meter-value ${tone}`}>{amount}</span>
      </div>
      <div className={`quota-bar account-meter-bar ${tone}`} role="progressbar" aria-label={name} aria-valuenow={value} aria-valuetext={amount}>
        <span style={{ width: `${value}%` }} />
      </div>
      {reset && <span className="account-meter-reset" title={w.resets_at ?? undefined}>{reset}</span>}
    </div>
  );
}
function AccountRow({
  quota,
  meta,
  color,
  meterMode,
  open,
  signingIn,
  onToggle,
  onChange,
}: {
  quota: AccountQuota;
  meta?: AccountProviderMeta;
  color: string;
  meterMode: MeterMode;
  open: boolean;
  signingIn: boolean;
  onToggle: () => void;
  onChange: () => void;
}) {
  const { account, status, at_risk: atRisk, egress_block: blocked } = quota;
  const [login, setLogin] = useState<LoginStarted>();
  const [error, setError] = useState<string>();
  const [cancelling, setCancelling] = useState(false);
  const remove = useArmed();
  const plugins = usePlugins();
  const connection = useConnectionState();
  // A discovered CLI only means the program is there; whether the account is signed in is
  // `status`, never `cli.installed`.
  const plugin = plugins.data?.find((p) => p.name === account.provider);
  const cli = plugin?.cli;
  const cliMissing = !!cli && !cli.installed;
  const providerLabelText = vendorName(account.provider, meta ?? plugin);
  const region = vendorRegion(meta ?? plugin);
  // Providers with `local_browser_only` sign in on the hub machine only, and only once the CLI is installed.
  const localBrowserOnly = meta?.local_browser_only ?? false;
  const remoteLocalOnly = localBrowserOnly && connection?.mode === "remote";
  const siteLabel = account.codebuddy_site
    ? (meta?.sites?.find((s) => s.id === account.codebuddy_site)?.label ??
        (account.codebuddy_site === "china" ? "国内站" : "国际站"))
    : undefined;
  const name = account.label || account.id;
  const plan = planLabel(status.plan);
  const credits = status.credits;
  const balance = credits && (credits.has_credits || credits.unlimited)
    ? credits.unlimited ? "不限" : creditText(credits.balance) ?? "—"
    : null;
  const windows = status.rate_limits;
  const extraGroups = status.limits.slice(1).filter((g) => g.windows.length > 0);
  const hasWindows = windows.length > 0 || extraGroups.length > 0;
  const cursor = usesVariantReasoning(plugin);
  const models = cursor ? byBase(quota.models) : quota.models;
  const egress = egressOf(quota.egress);
  const health = accountHealth(quota);
  const stateLabel = atRisk ? "风控暂停" : blocked ? "出口待确认" : !status.logged_in ? "未登录"
    : status.limit_reached ? "已达限额" : health === "danger" ? "快用完" : health === "warn" ? "偏紧" : undefined;
  const detailId = `quota-detail-${account.id}`;

  // 1 while a sign-in this row started is in flight, else 0. The hub can publish
  // `login_finished` before the POST answer comes back (a CLI that fails at once, or one
  // already signed in); the finished handler clears this flag so the late answer cannot put
  // the waiting card back.
  const attempt = useRef(0);
  const cancelRequested = useRef(false);
  // The POST that starts a sign-in, before its answer arrives: a second click must not start
  // another one (the hub would answer `already running`) and steal this row's attempt flag.
  const [starting, setStarting] = useState(false);
  // A personal access token the person pastes for a provider that reads its quota with one
  // (Qoder CN). Never prefilled: the hub does not hand it back.
  const [token, setToken] = useState("");
  const [savingToken, setSavingToken] = useState(false);
  // A local-browser sign-in is already under way for this account (started here, or by the add
  // form): starting another is refused by the hub, so the button waits instead.
  const localSigningIn = localBrowserOnly && (starting || !!login || signingIn);

  const wasLoggedIn = useRef(status.logged_in);
  useEffect(() => {
    if (status.logged_in && !wasLoggedIn.current) setLogin(undefined);
    wasLoggedIn.current = status.logged_in;
  }, [status.logged_in]);

  // The sign-in runs on the hub machine: its end (done, cancelled, failed) arrives here.
  // Only a sign-in this row started counts; another window or the add form may own the event.
  useEffect(
    () =>
      onHubEvent((e) => {
        if (e.type !== "account.login_finished" || e.data.id !== account.id) return;
        if (attempt.current === 0) return;
        attempt.current = 0;
        setLogin(undefined);
        setCancelling(false);
        if (!e.data.ok && !cancelRequested.current) setError(e.data.message ?? "登录没有完成，可以重试。");
        cancelRequested.current = false;
        onChange();
      }),
    [account.id, onChange],
  );

  async function startLogin() {
    // A second request would race the first for this row's attempt flag.
    if (attempt.current !== 0) return;
    setError(undefined);
    cancelRequested.current = false;
    attempt.current = 1;
    setStarting(true);
    try {
      const started = await api.login(account.id);
      // A finish already arrived for this attempt: leave the card down.
      if (attempt.current === 1) setLogin(started);
    } catch (err) {
      if (attempt.current === 1) {
        attempt.current = 0;
        setError(errorText(err));
      }
    } finally {
      setStarting(false);
    }
  }

  async function cancelLogin() {
    setCancelling(true);
    setError(undefined);
    cancelRequested.current = true;
    try {
      await api.cancelLogin(account.id);
      // The hub then publishes `login_finished`; the listener above clears the card.
      setLogin(undefined);
    } catch (err) {
      // Keep the waiting card up so the person can cancel again.
      cancelRequested.current = false;
      setError(errorText(err));
    } finally {
      setCancelling(false);
    }
  }

  async function saveToken(value: string) {
    setSavingToken(true);
    setError(undefined);
    try {
      await api.setAccountToken(account.id, value);
      setToken("");
      onChange();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setSavingToken(false);
    }
  }

  return (
    <article className={`account-row ${open ? "open" : ""} ${atRisk ? "is-risk" : blocked ? "is-blocked" : ""}`}>
      <div className="account-summary">
        <header className="account-heading">
          <span className="account-vendor" style={{ borderColor: color }}>
            <VendorMark plugin={plugin ?? account.provider} size={19} />
          </span>
          <div className="account-identity">
            <h3 className="account-name" title={name}>{name}</h3>
            <p className="account-meta">
              {providerLabelText}
              {region && ` · ${regionLabel(region)}`}
              {siteLabel && ` · ${siteLabel}`}
              {plan && ` · ${plan}`}
            </p>
          </div>
          {stateLabel && <span className={`health ${blocked && !atRisk ? "warn" : health}`}>{stateLabel}</span>}
        </header>

        {status.logged_in && hasWindows && (
          <div className="account-meters">
            {windows.map((w) => <QuotaMeter key={w.name} window={w} reached={status.limit_reached} mode={meterMode} />)}
            {extraGroups.map((g) => g.windows.map((w) => (
              <QuotaMeter key={`${g.id}-${w.name}`} window={w} reached={g.reached} mode={meterMode} group={g.name ?? g.model ?? g.id} />
            )))}
          </div>
        )}
        {status.logged_in && !hasWindows && (
          <div className="account-missing">
            <span>{status.note ? "额度暂不可用" : "暂无额度数据"}</span>
            {models.length > 0 && <span className="muted small">{models.length} 个可用模型</span>}
          </div>
        )}
        {status.logged_in && balance != null && (
          <div className="account-balance" title="限额用完后从额外额度扣费">
            <span>额外额度</span><strong>{balance}</strong>
          </div>
        )}

        <footer className="account-summary-footer">
          <span className="muted small">{quota.agents.length} 个智能体</span>
          <button
            className="ghost small account-who"
            type="button"
            aria-expanded={open}
            aria-controls={open ? detailId : undefined}
            onClick={onToggle}
          >
            {open ? "收起详情" : "账号详情"}
            <span className={`disclose ${open ? "open" : ""}`}><Icon name="chevron" size={13} /></span>
          </button>
        </footer>
      </div>

      {open && (
        <div className="account-detail" id={detailId}>
          <div className="account-detail-heading">
            <h4>账号管理</h4>
            <button
              className="ghost small"
              onClick={startLogin}
              disabled={!!atRisk || remoteLocalOnly || (localBrowserOnly && cliMissing) || localSigningIn}
              title={
                atRisk
                  ? "账号因风控暂停，请先完成厂商验证，再手动解除暂停"
                  : remoteLocalOnly
                    ? `${providerLabelText} 授权只能在本机（Hub 所在电脑）上完成，请到中心电脑发起登录`
                    : localBrowserOnly && cliMissing
                      ? `本机没有找到 ${providerLabelText} CLI，先在「本机的 CLI」里安装，或确认它在 Hub 所在电脑的 PATH 中`
                      : localSigningIn
                        ? `${providerLabelText} 授权正在进行：请在厂商页面上完成，或先取消当前授权`
                        : undefined
              }
            >
              {status.logged_in ? "重新登录" : "登录"}
            </button>
            <button
              className={`ghost small danger ${remove.armed ? "armed" : ""}`}
              onClick={() => remove.click(() => api.deleteAccount(account.id).then(onChange, (err) => setError(errorText(err))))}
              title="从 CrossAgents 移除账号，保留账号目录里的文件"
            >
              {remove.armed ? "再点一次移除" : "移除"}
            </button>
          </div>
          {atRisk && (
            <div className="account-alert danger">
              <span className="account-alert-title">
                <span aria-hidden="true">✕</span> 风控暂停
              </span>
              <span className="account-alert-text">{atRisk}</span>
              <span className="account-alert-hint">
                CrossAgents 不会自动重试这个账号——重试只会让厂家更怀疑。要恢复：先在厂家那边完成身份验证或人机校验，再由人手动解除暂停；界面目前还没有解除按钮。
                {quota.agents.length > 0 && ` 绑在它上面的 ${quota.agents.length} 个智能体已经停下。`}
              </span>
            </div>
          )}
          {blocked && (
            <div className="account-alert warn">
              <span className="account-alert-title">
                <span aria-hidden="true">!</span> 出口变了 · 等你确认
              </span>
              <span className="account-alert-text">{blocked}</span>
              <span className="account-alert-hint">确认前不会用这个出口启动会话。在通知里选「允许」，再重新启动就能解开。</span>
            </div>
          )}
          {remoteLocalOnly && (
            <div className="notice">
              当前是远程连接。{providerLabelText} 授权只能在 Hub 所在电脑的桌面上完成；这里只能查看中心已有的账号，发起或取消登录请到中心电脑。
            </div>
          )}
          {localBrowserOnly && !remoteLocalOnly && signingIn && !login && (
            <div className="notice">
              这个账号的 {providerLabelText} 授权正在进行：请先在厂商页面上完成，或在发起授权的等待提示里取消。
            </div>
          )}

          {login && (
            <div className="notice">
              {login.manual ? (
                <>
                  这个账号要在终端里登录：
                  {login.manual.map((step, i) => (
                    <span key={step}>
                      {i === 0 ? "运行 " : "，再输入 "}
                      <code>{step}</code>
                    </span>
                  ))}
                  。登录好后这里会在一分钟内变成已登录。
                </>
              ) : login.url ? (
                <>
                  在浏览器里完成登录：
                  <a href={login.url} target="_blank" rel="noreferrer">
                    打开登录页
                  </a>
                  ，登录好后这里会自动变成已登录。
                </>
              ) : (
                <div className="account-login-pending">
                  <span title={login.command}>
                    {meta?.login_notice
                      ? `已在 Hub 所在电脑的浏览器打开 ${providerLabelText} 授权页。${meta.login_notice}`
                      : `已在 Hub 所在电脑的浏览器打开 ${providerLabelText} 授权页，完成授权后这里会自动变成已登录。`}
                  </span>
                  <button className="ghost small" onClick={cancelLogin} disabled={cancelling}>
                    {cancelling ? "正在取消…" : "取消登录"}
                  </button>
                </div>
              )}
            </div>
          )}
          <ErrorBox error={error} />
          {status.email && <p className="account-detail-note">{status.email}</p>}
          <div className={`account-egress ${egress.route}`}>
            <span className="account-egress-label" title="最后一次确认到的出口；采集不到时不写新记录，所以它可能来自上一次启动，而不是此刻正在用的">出口</span>
            {egress.known ? (
              <>
                <code className="egress-value" title="出口 IP">{egress.ip}</code>
                <span className="egress-value" title="国家">{egress.country}</span>
                <span className="egress-value muted egress-asn" title="ASN">{egress.asn}</span>
                <span className={`egress-route ${egress.route}`} title={egress.route === "unknown" ? "代理出口无法确认：allow_direct 可能回退直连，NO_PROXY 也可能绕过代理" : undefined}>
                  {egress.routeLabel}
                </span>
                <span className="muted egress-time" title={egress.changed ? `上次变化 ${egress.changed}` : "上次变化时间未知"}>
                  {egress.changed ?? "时间未知"}
                </span>
              </>
            ) : (
              <span className="muted" title="还没有记录到出口；下一次经代理启动会话时会采一次。">未记录（下次启动采集）</span>
            )}
            <EgressPicker
              value={account.proxy ?? null}
              defaultLabel="默认代理"
              onChange={(next) => {
                setError(undefined);
                api
                  .setAccountEgress(account.id, { proxy: next })
                  .then(onChange, (err) => setError(errorText(err)));
              }}
            />
          </div>
          {quota.agents.length > 0 && (
            <div className="account-members">
              <h4>绑定的智能体</h4>
              <div className="models">
                {quota.agents.map((agent) => <span key={agent} className="chip">@{agent}</span>)}
              </div>
            </div>
          )}
          <ResetCredits credits={status.reset_credits} hint={meta?.reset_credit_hint} />
          {meta?.token_hint && (
            <div>
              <p className="account-detail-note">{meta.token_hint}</p>
              <div className="row">
                <input
                  type="password"
                  value={token}
                  autoComplete="off"
                  placeholder="个人访问令牌"
                  onChange={(e) => setToken(e.target.value)}
                />
                <button
                  className="ghost small"
                  disabled={savingToken || !token.trim()}
                  onClick={() => saveToken(token.trim())}
                >
                  {savingToken ? "保存中…" : "保存令牌"}
                </button>
                <button className="ghost small" disabled={savingToken} onClick={() => saveToken("")}>
                  清除
                </button>
              </div>
            </div>
          )}
          {models.length > 0 && (
            <details className="account-models">
              <summary>{models.length} 个可用模型</summary>
              <div className="models">
                {models.map((m) => (
                  <span key={m.id} className="chip" title={m.description ?? undefined}>
                    {cursor ? prettyModel(cursorMode(m.id).base) : m.name || m.id}
                    {m.context_window ? ` · ${Math.round(m.context_window / 1000)}k` : ""}
                    {m.credit_multiplier != null && <span className="muted"> · ×{m.credit_multiplier}</span>}
                  </span>
                ))}
              </div>
            </details>
          )}
          <div className="account-foot">
            <span>
              {status.source === "live" ? "实时" : status.source === "snapshot" ? "来自本地会话记录" : "暂无额度数据"}
              {status.as_of ? ` · ${ago(status.as_of)}更新` : ""}
            </span>
            {status.note && <p className="account-detail-note">{status.note}</p>}
          </div>
          <TokenUsage id={account.id} />
        </div>
      )}
    </article>
  );
}

/** Every account's tokens per day in one chart, stacked by account in the accounts' colours. */
function AllUsage({ accounts, providerMeta }: { accounts: AccountQuota[]; providerMeta: Record<string, AccountProviderMeta> }) {
  const [metric, setMetric] = useState<Metric>("output");
  const ids = accounts.map((a) => a.account.id);
  const usage = useHubData(() => Promise.all(ids.map((id) => api.accountUsage(id, "day"))), [ids.join(",")], (e) => e.type === "agent.usage");
  const metrics = metricsFor(usage.data?.map((u) => u.total) ?? []);
  const m = metrics.find((x) => x.key === metric) ?? metrics[0];
  const series = accounts.map((a, i) => ({
    key: a.account.id,
    label: `${vendorName(a.account.provider, providerMeta[a.account.provider])} · ${a.account.label || a.account.id}`,
    color: seriesColor(i),
  }));
  const data = usage.data ? dailySeries(usage.data.map((u) => u.rows.map((r) => ({ day: r.key, value: m.of(r.totals) })))) : [];
  const total = usage.data?.reduce((s, u) => s + m.of(u.total), 0) ?? 0;
  return (
    <div className="all-usage">
      <div className="token-usage-bar">
        <h3>全部账号 · Token 用量</h3>
        {usage.data && <span className="chip">{compact(total)}</span>}
        <div className="spacer" />
        <div className="segmented small" aria-label="图上显示">
          {metrics.map((x) => (
            <button key={x.key} className={x.key === m.key ? "active" : ""} onClick={() => setMetric(x.key)}>
              {x.label}
            </button>
          ))}
        </div>
      </div>
      <ErrorBox error={usage.error} />
      {usage.data && !data.length && <p className="muted small">没有会话记录。</p>}
      {data.length > 0 && <DayColumns data={data} series={series} format={(n) => n.toLocaleString()} label={`每天的${m.label}`} />}
    </div>
  );
}

/** "额度重置券 · 3 张可用 · 最早 11月21日 过期", the titles on hover. */
function ResetCredits({ credits, hint }: { credits: ResetCredit[]; hint?: string }) {
  const available = credits.filter((c) => c.status === "available");
  if (!available.length) return null;
  const soonest = available
    .map((c) => c.expires_at)
    .filter((d): d is string => !!d)
    .sort()[0];
  const date = soonest ? new Date(soonest) : undefined;
  return (
    <div className="account-balance" title={available.map((c) => `${c.title}${c.description ? ` — ${c.description}` : ""}`).join("\n")}>
      <div>
        额度重置券
        <div className="quota-sub">{hint || "用一张可以把限额清零"}</div>
      </div>
      <strong>
        {available.length} 张可用{date ? ` · 最早 ${date.getMonth() + 1}月${date.getDate()}日过期` : ""}
      </strong>
    </div>
  );
}


const USAGE_GROUPS: { by: AccountUsageGroup; label: string }[] = [
  { by: "day", label: "按天" },
  { by: "model", label: "按模型" },
  { by: "agent", label: "按 agent" },
  { by: "origin", label: "按来源" },
];

type Metric = "input" | "output" | "reasoning" | "sessions" | "credits";
const METRICS: { key: Metric; label: string; of: (t: TokenTotals) => number }[] = [
  { key: "output", label: "输出", of: (t) => t.output_tokens },
  { key: "input", label: "输入", of: (t) => t.input_tokens },
  { key: "reasoning", label: "推理", of: (t) => t.reasoning_output_tokens },
  { key: "sessions", label: "会话", of: (t) => t.sessions },
  { key: "credits", label: "积分", of: (t) => t.credits ?? 0 },
];

/** The metrics worth offering: 积分 only where some vendor billed in credits (CodeBuddy). */
const metricsFor = (totals: TokenTotals[]) => (totals.some((t) => (t.credits ?? 0) > 0) ? METRICS : METRICS.filter((m) => m.key !== "credits"));

/** "466", "1,234.5": credits as people read them. */
const creditNumber = (x: number) => x.toLocaleString(undefined, { maximumFractionDigits: 2 });

/** Tokens this login spent, from the vendor's own session logs (also outside CrossAgents). */
function TokenUsage({ id }: { id: string }) {
  const [by, setBy] = useState<AccountUsageGroup>("day");
  const [metric, setMetric] = useState<Metric>("output");
  const [table, setTable] = useState(false);
  const usage = useHubData(() => api.accountUsage(id, by), [id, by], (e) => e.type === "agent.usage");
  const rows = usage.data?.by === by ? usage.data.rows : undefined;
  const n = (x: number) => x.toLocaleString();
  const metrics = metricsFor(rows?.map((r) => r.totals) ?? []);
  const credits = metrics.length === METRICS.length;
  const m = metrics.find((x) => x.key === metric) ?? metrics[0];
  return (
    <div className="token-usage">
      <div className="token-usage-bar">
        <div className="segmented small">
          {USAGE_GROUPS.map((g) => (
            <button key={g.by} className={g.by === by ? "active" : ""} onClick={() => setBy(g.by)}>
              {g.label}
            </button>
          ))}
        </div>
        <div className="spacer" />
        <div className="segmented small" aria-label="图上显示">
          {metrics.map((x) => (
            <button key={x.key} className={x.key === m.key ? "active" : ""} onClick={() => setMetric(x.key)}>
              {x.label}
            </button>
          ))}
        </div>
      </div>
      <ErrorBox error={usage.error} />
      {rows && !rows.length && <p className="muted small">没有会话记录。</p>}
      {rows && rows.length > 0 &&
        (by === "day" ? (
          <DayColumns
            data={dailySeries([rows.map((r) => ({ day: r.key, value: m.of(r.totals) }))])}
            series={[{ key: id, label: m.label, color: "var(--accent)" }]}
            format={n}
            label={`每天的${m.label}`}
          />
        ) : (
          <RankBars rows={rows.map((r) => ({ key: r.key, label: r.key, value: m.of(r.totals) }))} format={compact} />
        ))}
      {rows && rows.length > 0 && (
        <button className="ghost small table-toggle" onClick={() => setTable(!table)} aria-expanded={table}>
          {table ? "收起明细" : "查看明细"}
        </button>
      )}
      {rows && rows.length > 0 && table && (
        <table className="table compact">
          <thead>
            <tr>
              <th />
              <th className="num">会话</th>
              <th className="num">输入</th>
              <th className="num">缓存命中</th>
              <th className="num">输出</th>
              <th className="num">推理</th>
              {credits && <th className="num">积分</th>}
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, 30).map((row) => (
              <tr key={row.key}>
                <td>{row.key}</td>
                <td className="num">{row.totals.sessions}</td>
                <td className="num">{n(row.totals.input_tokens)}</td>
                <td className="num">{Math.round(row.cache_hit_rate * 100)}%</td>
                <td className="num">{n(row.totals.output_tokens)}</td>
                <td className="num">{n(row.totals.reasoning_output_tokens)}</td>
                {credits && <td className="num">{creditNumber(row.totals.credits ?? 0)}</td>}
              </tr>
            ))}
          </tbody>
          <tfoot>
            <tr>
              <td>合计</td>
              <td className="num">{usage.data!.total.sessions}</td>
              <td className="num">{n(usage.data!.total.input_tokens)}</td>
              <td className="num">{Math.round(usage.data!.total_cache_hit_rate * 100)}%</td>
              <td className="num">{n(usage.data!.total.output_tokens)}</td>
              <td className="num">{n(usage.data!.total.reasoning_output_tokens)}</td>
              {credits && <td className="num">{creditNumber(usage.data!.total.credits ?? 0)}</td>}
            </tr>
          </tfoot>
        </table>
      )}
    </div>
  );
}

type LoginWait = { id: string; providerName: string; loginNotice?: string };

function AddAccount({
  providers,
  providerMeta,
  onDone,
}: {
  providers: string[];
  providerMeta: Record<string, AccountProviderMeta>;
  onDone: () => void;
}) {
  const connection = useConnectionState();
  const isRemote = connection?.mode === "remote";
  const plugins = usePlugins();
  const [provider, setProvider] = useState("");
  const [id, setId] = useState("");
  const [label, setLabel] = useState("");
  const [selectedSource, setSource] = useState<"local" | "new" | "copy">("new");
  const [site, setSite] = useState<string>("");
  const [candidates, setCandidates] = useState<ImportableAccount[]>();
  const [confirmed, setConfirmed] = useState(false);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  // A waiting sign-in, or the fixed reason it failed (so the person can go retry in the detail).
  const [waiting, setWaiting] = useState<LoginWait>();
  const [failed, setFailed] = useState<string>();
  // Track the account from before the login starts: the hub can publish `login_finished` ahead
  // of the POST answer, and the late answer must not reopen the waiting card.
  const waitRef = useRef<LoginWait | null>(null);
  const waitDone = useRef(false);
  const cancelRequested = useRef(false);
  const onDoneRef = useRef(onDone);
  onDoneRef.current = onDone;
  const chosen = provider || providers[0] || "";
  const chosenPlugin = plugins.data?.find((p) => p.name === chosen);
  const meta = providerMeta[chosen];
  const chosenLabel = vendorName(chosen, meta ?? chosenPlugin);
  // Older hubs omit `provider_meta`: fall back to allowing all three sources cleanly.
  const supportsNew = meta ? meta.supports_new_home : true;
  const supportsLocal = meta ? meta.supports_local_home : true;
  const supportsCopy = meta ? meta.supports_copy_import : true;
  const localBrowserOnly = meta?.local_browser_only ?? false;
  const sites = meta?.sites ?? [];
  const activeSite = sites.length > 0 ? (sites.some((s) => s.id === site) ? site : sites[0].id) : null;
  const source: "local" | "new" | "copy" =
    selectedSource === "new" && supportsNew
      ? "new"
      : selectedSource === "local" && supportsLocal
        ? "local"
        : selectedSource === "copy" && supportsCopy
          ? "copy"
          : supportsNew
            ? "new"
            : supportsLocal
              ? "local"
              : "copy";
  const candidate = candidates?.find((c) => c.provider === chosen);
  const cli = chosenPlugin?.cli;
  const localCliMissing = localBrowserOnly && !!cli && !cli.installed;
  const localRemote = localBrowserOnly && isRemote;
  const copyImportProviders = providers
    .map((p) => ({ id: p, meta: providerMeta[p] }))
    .filter((x) => x.meta?.supports_copy_import);
  const copyImportNames = copyImportProviders.map((x) => vendorName(x.id, x.meta)).join(" / ");
  const copyImportSummary = copyImportProviders
    .map((x) => x.meta?.copy_import_hint?.trim() || vendorName(x.id, x.meta))
    .join("、");

  // The logins this machine has are only needed once copying is picked.
  useEffect(() => {
    if (source !== "copy" || candidates) return;
    let live = true;
    api.importCandidates().then(
      (found) => live && setCandidates(found.candidates),
      (err) => live && setError(errorText(err)),
    );
    return () => {
      live = false;
    };
  }, [source, candidates]);

  // Listen from before a login starts, not after the POST answers: the hub can publish
  // `login_finished` first (a CLI that fails at once, or one already signed in).
  useEffect(
    () =>
      onHubEvent((e) => {
        if (e.type !== "account.login_finished") return;
        const w = waitRef.current;
        if (!w || e.data.id !== w.id) return;
        waitDone.current = true;
        waitRef.current = null;
        if (e.data.ok || cancelRequested.current) {
          // Signed in, or cancelled by the person: the account stays, close the form.
          cancelRequested.current = false;
          onDoneRef.current();
          return;
        }
        cancelRequested.current = false;
        // A real failure: leave the waiting card and say why, so the detail can retry.
        setWaiting(undefined);
        setFailed(
          e.data.message
            ? `${w.providerName} 授权没有完成：${e.data.message}`
            : `${w.providerName} 授权没有完成，请到账号详情重新登录。`,
        );
      }),
    [],
  );

  async function cancelWait() {
    const w = waitRef.current;
    if (!w) return;
    setCancelling(true);
    setError(undefined);
    cancelRequested.current = true;
    try {
      await api.cancelLogin(w.id);
      // The hub answers with `login_finished`; the listener closes the card. If it never
      // arrives, stay put so the person can try again.
    } catch (err) {
      // Keep waiting: cancelling again is the retry.
      cancelRequested.current = false;
      setError(errorText(err));
    } finally {
      setCancelling(false);
    }
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(undefined);
    try {
      // A copy gets its own home; the original login file is left as it is.
      if (source === "copy") {
        await api.importAccount({ provider: chosen, id: id.trim(), label: label.trim() || null, confirm: confirmed });
        onDone();
        return;
      }
      // Backward compatibility: `CreateAccountRequest` carries `codebuddy_site` for CodeBuddy accounts.
      const codebuddySite: CodebuddySite | null =
        chosen === "codebuddy" && source === "new" && (activeSite === "china" || activeSite === "international")
          ? activeSite
          : null;
      const account = await api.createAccount({
        codebuddy_site: codebuddySite,
        id: id.trim(),
        provider: chosen,
        label: label.trim() || null,
        home: null,
        import_default: source === "local",
      });
      if (codebuddySite && account.codebuddy_site !== codebuddySite) {
        await api.deleteAccount(account.id);
        throw new Error("当前 hub 不支持独立站点登录；请同时更新 hub 和 GUI。此次未启动登录，刚登记的账号已撤回。");
      }
      // A fresh login home starts logged out: open the login right away. With a local-browser
      // CLI missing there is nothing to start; the account's detail says how to install it.
      if (source === "new" && !(localBrowserOnly && localCliMissing)) {
        // Track this account before asking the hub to start: the finish may beat the answer.
        const tracked: LoginWait = { id: account.id, providerName: chosenLabel, loginNotice: meta?.login_notice };
        waitRef.current = tracked;
        waitDone.current = false;
        cancelRequested.current = false;
        let started: LoginStarted;
        try {
          started = await api.login(account.id);
        } catch (err) {
          waitRef.current = null;
          throw err;
        }
        // The listener already handled an early finish (closed the form or showed the reason).
        if (waitDone.current) return;
        if (started.local_browser) {
          // The hub machine opens the vendor page itself; wait here for it to finish.
          setWaiting(tracked);
          setBusy(false);
          return;
        }
        waitRef.current = null;
        if (started.url) window.open(started.url, "_blank");
      }
      onDone();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  if (waiting) {
    return (
      <div className="card form">
        <div className="notice">
          {waiting.loginNotice
            ? `已在 Hub 所在电脑的浏览器打开 ${waiting.providerName} 授权页。${waiting.loginNotice}完成后这里会自动关闭。`
            : `已在 Hub 所在电脑的浏览器打开 ${waiting.providerName} 授权页，完成授权后这里会自动关闭。`}
        </div>
        <div className="row">
          <button type="button" className="ghost" onClick={cancelWait} disabled={cancelling}>
            {cancelling ? "正在取消…" : "取消登录"}
          </button>
        </div>
        <ErrorBox error={error} />
      </div>
    );
  }

  if (failed) {
    return (
      <div className="card form">
        <div className="notice">{failed}</div>
        <div className="row">
          <button type="button" className="primary" onClick={() => { waitRef.current = null; onDone(); }}>
            关闭，到账号详情重试
          </button>
        </div>
        <ErrorBox error={error} />
      </div>
    );
  }

  return (
    <form className="card form" onSubmit={submit}>
      {isRemote && (
        <div className="notice">
          当前处于远程模式：这里管理的是<strong>中心电脑</strong>上的账号（需要 admin 权限）。要使用当前这台电脑本地已登录的 CLI，连上中心后会自动作为执行节点接入，不需要在这里添加账号。
        </div>
      )}
      <div className="row" style={{ alignItems: "flex-start" }}>
        <Field label="服务">
          <select
            value={chosen}
            onChange={(e) => {
              setProvider(e.target.value);
              setConfirmed(false);
            }}
          >
            {providers.map((p) => (
              <option key={p} value={p}>{providerLabel(p, providerMeta[p])}</option>
            ))}
          </select>
        </Field>
        <Field label="账号 id（小写）">
          <input value={id} onChange={(e) => setId(e.target.value)} required placeholder={`${chosen}-${source === "copy" ? "import" : "work"}`} />
        </Field>
        <Field label="显示名">
          <input value={label} onChange={(e) => setLabel(e.target.value)} placeholder="工作账号" />
        </Field>
      </div>
      <div className="choice">
        {supportsNew && (
          <label>
            <input type="radio" checked={source === "new"} onChange={() => setSource("new")} />{" "}
            {localBrowserOnly
              ? `新的独立登录（Hub 所在电脑会打开 ${chosenLabel} 授权页）`
              : "新的独立登录（会打开浏览器登录）"}
          </label>
        )}
        {supportsLocal && (
          <label>
            <input type="radio" checked={source === "local"} onChange={() => setSource("local")} />{" "}
            {localBrowserOnly
              ? `使用本机已有的 ${chosenLabel} 登录（与本机 CLI 共用）`
              : "使用本机已有的登录（与本机共用）"}
          </label>
        )}
        {supportsCopy && (
          <label>
            <input type="radio" checked={source === "copy"} onChange={() => setSource("copy")} />{" "}
            从本机登录复制一份到独立目录
          </label>
        )}
      </div>
      {meta?.login_notice && <div className="notice">{meta.login_notice}</div>}
      {localRemote && (
        <div className="notice">
          当前是远程连接。{chosenLabel} 授权需要在本机（Hub 所在电脑）的桌面上完成，请到中心电脑上添加；这里只显示中心已有的账号。
        </div>
      )}
      {localCliMissing && (
        <div className="notice">
          本机没有检测到 {chosenLabel} CLI。可以先登记账号，再到「本机的 CLI」安装；装好后在账号详情里点「登录」。
        </div>
      )}
      {meta?.shared_login_notice && <p className="muted small">{meta.shared_login_notice}</p>}
      {source === "copy" && (
        <div className="choice">
          {!candidates ? (
            <p className="muted small">
              {copyImportNames ? `正在查找本机的 ${copyImportNames} 登录…` : "正在查找本机可导入的登录…"}
            </p>
          ) : !candidate ? (
            <p className="muted small">
              本机没有找到 {chosenLabel} 的登录。
              {copyImportSummary ? `支持导入：${copyImportSummary}。` : ""}
            </p>
          ) : (
            <>
              <p className="small">
                找到 <code>{candidate.source}</code>，将复制到 CrossAgents 的账号目录。
              </p>
              <div className="notice">{candidate.warning}</div>
              <label className="check">
                <input type="checkbox" checked={confirmed} onChange={(e) => setConfirmed(e.target.checked)} /> 我知道了，仍然导入
              </label>
            </>
          )}
        </div>
      )}
      {sites.length > 0 && source === "new" && (
        <Field label={`${chosenLabel} 站点`}>
          <select value={activeSite ?? ""} onChange={(e) => setSite(e.target.value)}>
            {sites.map((s) => (
              <option key={s.id} value={s.id}>{s.label}</option>
            ))}
          </select>
          <span className="muted">不同站点请分别添加账号。登录页中选择相应站点完成登录，之后可分别绑定给队友。</span>
        </Field>
      )}
      <ErrorBox error={error} />
      <div className="row">
        <button type="submit" className="primary" disabled={busy || localRemote || !id.trim() || !chosen || (source === "copy" && (!candidate || !confirmed))}>
          添加
        </button>
        <button type="button" className="ghost" onClick={onDone}>
          取消
        </button>
      </div>
    </form>
  );
}
