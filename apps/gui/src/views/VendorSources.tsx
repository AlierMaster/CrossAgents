import { useCallback, useState, type FormEvent } from "react";
import { RefreshCw } from "lucide-react";
import type { PluginInfo } from "@bindings/PluginInfo";
import type { VendorCatalogEntry } from "@bindings/VendorCatalogEntry";
import type { VendorSourceInfo } from "@bindings/VendorSourceInfo";
import { ApiError, api, errorText } from "../api";
import { ErrorBox } from "../components";
import { useHubData, usePlugins } from "../hub";
import { vendorLabel } from "../lib/models";

function shortFp(fp?: string | null): string {
  if (!fp) return "—";
  return fp.length > 14 ? `${fp.slice(0, 12)}…` : fp;
}

function formatSyncTime(iso?: string | null): string {
  if (!iso) return "尚未同步";
  try {
    return `${new Date(iso).toLocaleString("zh-CN", { hour12: false })} 同步`;
  } catch {
    return iso;
  }
}

/**
 * External vendor sources (official signed hot-patches & third-party catalogs) plus snapshot
 * approval controls for local/third-party executable plugin adapters (`account_adapter` /
 * `driver-rpc`).
 */
export function VendorSourcesSection() {
  const plugins = usePlugins();
  const sources = useHubData(
    () =>
      api.vendorSources().catch((err) => {
        // Older hubs without `/v1/vendor-sources` simply hide the catalog card.
        if (err instanceof ApiError && err.status === 404) return null;
        throw err;
      }),
    [],
    (e) => e.type === "plugin.changed",
  );
  const [syncing, setSyncing] = useState(false);
  const [busyKey, setBusyKey] = useState<string>();
  const [actionError, setActionError] = useState<string>();
  const [addingSource, setAddingSource] = useState(false);
  const [srcId, setSrcId] = useState("");
  const [srcName, setSrcName] = useState("");
  const [srcUrl, setSrcUrl] = useState("");
  const [srcPubkey, setSrcPubkey] = useState("");

  const syncAll = useCallback(
    async (sourceId?: string) => {
      setSyncing(true);
      setActionError(undefined);
      try {
        await api.syncVendorSources(sourceId);
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setSyncing(false);
      }
    },
    [sources],
  );

  const installEntry = useCallback(
    async (entry: VendorCatalogEntry) => {
      const key = `install:${entry.source_id}:${entry.name}`;
      setBusyKey(key);
      setActionError(undefined);
      try {
        await api.installVendor({ source_id: entry.source_id, name: entry.name });
        sources.reload();
        plugins.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [sources, plugins],
  );

  const uninstallEntry = useCallback(
    async (name: string) => {
      const key = `uninstall:${name}`;
      setBusyKey(key);
      setActionError(undefined);
      try {
        await api.uninstallVendor({ name });
        sources.reload();
        plugins.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [sources, plugins],
  );

  const submitSource = useCallback(
    async (event: FormEvent) => {
      event.preventDefault();
      setBusyKey("save-source");
      setActionError(undefined);
      try {
        await api.saveVendorSource({
          id: srcId.trim(),
          name: srcName.trim(),
          url: srcUrl.trim(),
          mirrors: [],
          public_key: srcPubkey.trim() || undefined,
          enabled: true,
        });
        setSrcId("");
        setSrcName("");
        setSrcUrl("");
        setSrcPubkey("");
        setAddingSource(false);
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [srcId, srcName, srcUrl, srcPubkey, sources],
  );

  const removeSource = useCallback(
    async (src: VendorSourceInfo) => {
      setBusyKey(`rm-source:${src.id}`);
      setActionError(undefined);
      try {
        await api.removeVendorSource(src.id);
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [sources],
  );

  const approvePlugin = useCallback(
    async (p: PluginInfo) => {
      const fp = p.trust?.pending_fingerprint ?? p.trust?.fingerprint;
      if (!fp) return;
      setBusyKey(`approve:${p.name}`);
      setActionError(undefined);
      try {
        await api.approvePlugin(p.name, fp);
        plugins.reload();
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [plugins, sources],
  );

  const revokePlugin = useCallback(
    async (name: string) => {
      setBusyKey(`revoke:${name}`);
      setActionError(undefined);
      try {
        await api.revokePlugin(name);
        plugins.reload();
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [plugins, sources],
  );

  const toggleAutoTrust = useCallback(
    async (p: PluginInfo) => {
      const next = !p.trust?.auto_trust;
      setBusyKey(`autotrust:${p.name}`);
      setActionError(undefined);
      try {
        await api.setPluginAutoTrust(p.name, next);
        plugins.reload();
        sources.reload();
      } catch (err) {
        setActionError(errorText(err));
      } finally {
        setBusyKey(undefined);
      }
    },
    [plugins, sources],
  );

  const gatedPlugins = (plugins.data ?? []).filter((p) => p.trust);
  const catalog = sources.data;

  if (catalog === null && gatedPlugins.length === 0) return null;

  return (
    <>
      {catalog && (
        <section className="settings-section">
          <div className="settings-head">
            <h2>厂商源与热修补</h2>
            <span className="chip">{catalog.sources.length} 个源</span>
            <div className="spacer" />
            <button
              className="ghost small"
              onClick={() => setAddingSource((v) => !v)}
              disabled={Boolean(busyKey)}
            >
              {addingSource ? "取消添加" : "添加自定义源"}
            </button>
            <button
              className="ghost"
              onClick={() => void syncAll()}
              disabled={syncing || Boolean(busyKey)}
              title="从已启用的厂商源拉取最新 index.json 并校验签名"
            >
              <span style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
                <RefreshCw
                  size={13}
                  aria-hidden
                  style={syncing ? { animation: "spin 1s linear infinite" } : undefined}
                />
                {syncing ? "同步中…" : "同步厂商源"}
              </span>
            </button>
          </div>
          <p className="setting-hint">
            从独立厂商源在线安装新厂商适配，或对内置厂商做热修补（如网关域名、模型列表、探测路径），无需升级主程序。官方源默认校验 Minisign 签名。
          </p>
          <ErrorBox error={sources.error ?? actionError} />

          {addingSource && (
            <form className="setting-card" onSubmit={(e) => void submitSource(e)}>
              <div className="setting-line">
                <label className="setting-label" htmlFor="vs-id">源 ID（slug）</label>
                <input
                  id="vs-id"
                  value={srcId}
                  onChange={(e) => setSrcId(e.target.value)}
                  placeholder="my-team"
                  required
                />
              </div>
              <div className="setting-line">
                <label className="setting-label" htmlFor="vs-name">显示名称</label>
                <input
                  id="vs-name"
                  value={srcName}
                  onChange={(e) => setSrcName(e.target.value)}
                  placeholder="团队自定义厂商源"
                  required
                />
              </div>
              <div className="setting-line">
                <label className="setting-label" htmlFor="vs-url">index.json 地址</label>
                <input
                  id="vs-url"
                  value={srcUrl}
                  onChange={(e) => setSrcUrl(e.target.value)}
                  placeholder="https://raw.githubusercontent.com/.../index.json"
                  required
                />
              </div>
              <div className="setting-line">
                <label className="setting-label" htmlFor="vs-pk">Minisign 公钥（可选）</label>
                <input
                  id="vs-pk"
                  value={srcPubkey}
                  onChange={(e) => setSrcPubkey(e.target.value)}
                  placeholder="留空则按未签名第三方源处理，安装可执行插件需人工审批"
                />
              </div>
              <div className="setting-line">
                <span className="setting-hint">仅支持 https:// 地址（本机调试允许 http://127.0.0.1）。</span>
                <button className="primary small" type="submit" disabled={busyKey === "save-source"}>
                  {busyKey === "save-source" ? "保存中…" : "保存源"}
                </button>
              </div>
            </form>
          )}

          <div className="setting-card">
            {catalog.sources.map((src) => (
              <div className="setting-line" key={src.id}>
                <div className="model-name">
                  <div className="setting-label">
                    {src.name}
                    {src.official && <span className="chip small">官方</span>}
                    {src.signature_verified && <span className="chip small">已验签</span>}
                    {!src.has_public_key && <span className="chip small">未签名</span>}
                  </div>
                  <div className="setting-hint mono">{src.url}</div>
                  <div className="setting-hint">
                    {formatSyncTime(src.last_synced_at)}
                    {src.last_error && ` · 上次失败：${src.last_error}`}
                  </div>
                </div>
                <div className="row">
                  <button
                    className="ghost small"
                    disabled={syncing || Boolean(busyKey)}
                    onClick={() => void syncAll(src.id)}
                  >
                    同步
                  </button>
                  {!src.official && (
                    <button
                      className="ghost small"
                      disabled={Boolean(busyKey)}
                      onClick={() => void removeSource(src)}
                    >
                      删除
                    </button>
                  )}
                </div>
              </div>
            ))}
          </div>

          {catalog.entries.length > 0 ? (
            <div className="setting-card">
              {catalog.entries.map((entry) => {
                const installKey = `install:${entry.source_id}:${entry.name}`;
                const uninstallKey = `uninstall:${entry.name}`;
                const installedFromThis =
                  entry.installed_version &&
                  (!entry.installed_source_id || entry.installed_source_id === entry.source_id);
                return (
                  <div className="setting-line" key={`${entry.source_id}:${entry.name}`}>
                    <div className="model-name">
                      <div className="setting-label">
                        {entry.display_name}
                        <span className="chip small">
                          {entry.kind === "overlay" ? "内置热修" : "外部厂商"}
                        </span>
                        <span className="chip small mono">v{entry.version}</span>
                        {installedFromThis && !entry.update_available && (
                          <span className="chip small">已安装</span>
                        )}
                        {entry.update_available && (
                          <span className="chip small">可更新（当前 v{entry.installed_version}）</span>
                        )}
                        {entry.trust?.status === "pending" && (
                          <span className="chip small danger">待审批</span>
                        )}
                      </div>
                      {entry.description && <div className="setting-hint">{entry.description}</div>}
                      <div className="setting-hint mono">
                        {entry.name} · 来源 {entry.source_id}
                        {entry.min_hub_version ? ` · 需 Hub ≥ ${entry.min_hub_version}` : ""}
                      </div>
                    </div>
                    <div className="row">
                      {(!installedFromThis || entry.update_available) && (
                        <button
                          className={entry.update_available ? "primary small" : "ghost small"}
                          disabled={Boolean(busyKey) || syncing}
                          onClick={() => void installEntry(entry)}
                        >
                          {busyKey === installKey
                            ? "安装中…"
                            : entry.update_available
                              ? "更新"
                              : entry.kind === "overlay"
                                ? "应用热修"
                                : "安装"}
                        </button>
                      )}
                      {entry.installed_version && (
                        <button
                          className="ghost small"
                          disabled={Boolean(busyKey) || syncing}
                          onClick={() => void uninstallEntry(entry.name)}
                        >
                          {busyKey === uninstallKey
                            ? "移除中…"
                            : entry.is_builtin
                              ? "移除热修"
                              : "卸载"}
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <p className="setting-hint">
              还没有同步到目录条目，点击右上角「同步厂商源」拉取可用厂商与热修补。
            </p>
          )}
        </section>
      )}

      {gatedPlugins.length > 0 && (
        <section className="settings-section">
          <div className="settings-head">
            <h2>外部插件审批</h2>
            <span className="chip">{gatedPlugins.length} 个可执行插件</span>
          </div>
          <p className="setting-hint">
            本地或第三方源中的可执行适配器（`account_adapter` / `driver-rpc`）或覆盖内置命令的插件，默认以只读快照隔离，需管理员核对指纹后批准才会运行。
          </p>
          {!catalog && <ErrorBox error={actionError} />}
          <div className="setting-card">
            {gatedPlugins.map((p) => {
              const trust = p.trust!;
              const pending = trust.status === "pending";
              const fp = trust.pending_fingerprint ?? trust.fingerprint;
              const isBusy =
                busyKey === `approve:${p.name}` ||
                busyKey === `revoke:${p.name}` ||
                busyKey === `autotrust:${p.name}`;
              return (
                <div className="setting-line" key={p.name}>
                  <div className="model-name">
                    <div className="setting-label">
                      {vendorLabel(p.name, p)}
                      <span
                        className={`chip small ${
                          trust.status === "error" || pending ? "danger" : ""
                        }`}
                      >
                        {trust.status === "approved"
                          ? "已批准"
                          : trust.status === "pending"
                            ? "待审批"
                            : "异常"}
                      </span>
                      {trust.overrides_builtin && <span className="chip small danger">覆盖内置</span>}
                    </div>
                    <div className="setting-hint mono">
                      {p.name} · SHA-256 {shortFp(fp)}
                      {trust.pending_fingerprint && trust.fingerprint
                        ? `（当前运行 ${shortFp(trust.fingerprint)}）`
                        : ""}
                    </div>
                    {trust.error && <div className="setting-hint">{trust.error}</div>}
                  </div>
                  <div className="row">
                    {pending && fp && (
                      <button
                        className="primary small"
                        disabled={isBusy}
                        onClick={() => void approvePlugin(p)}
                      >
                        {busyKey === `approve:${p.name}` ? "批准中…" : "批准启用"}
                      </button>
                    )}
                    {trust.fingerprint && (
                      <button
                        className="ghost small"
                        disabled={isBusy}
                        onClick={() => void revokePlugin(p.name)}
                      >
                        {busyKey === `revoke:${p.name}` ? "撤销中…" : "撤销"}
                      </button>
                    )}
                    <button
                      role="switch"
                      aria-checked={trust.auto_trust}
                      aria-label={`自动信任 ${p.name}`}
                      className={`toggle ${trust.auto_trust ? "on" : ""}`}
                      disabled={isBusy}
                      title="自动信任后续本地改动（开发自建插件时可用）"
                      onClick={() => void toggleAutoTrust(p)}
                    >
                      <span />
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        </section>
      )}
    </>
  );
}
