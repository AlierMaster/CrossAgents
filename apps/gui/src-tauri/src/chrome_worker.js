const attached = new Set();
const openedByAgent = new Set();
const logs = new Map();
const networkLogs = new Map();
const pendingRequests = new Map();
let polling = false;

function pushLog(tabId, level, text, ts) {
  const entries = logs.get(tabId) ?? [];
  entries.push({ level: String(level ?? "log"), text: String(text ?? "").slice(0, 1000), ts: Number(ts) || Date.now() });
  if (entries.length > 150) entries.shift();
  logs.set(tabId, entries);
}

function cleanUrl(raw) {
  try {
    const parsed = new URL(String(raw ?? ""));
    parsed.username = "";
    parsed.password = "";
    return parsed.href.slice(0, 1000);
  } catch {
    return String(raw ?? "").slice(0, 1000);
  }
}

function pushNetwork(tabId, entry) {
  const entries = networkLogs.get(tabId) ?? [];
  entries.push(entry);
  if (entries.length > 150) entries.shift();
  networkLogs.set(tabId, entries);
}

function clearTabState(tabId) {
  attached.delete(tabId);
  logs.delete(tabId);
  networkLogs.delete(tabId);
  pendingRequests.delete(tabId);
}

async function ensureDebugger(tabId) {
  const tab = await chrome.tabs.get(tabId);
  if (!/^https?:\/\//i.test(tab.url || "")) throw new Error("仅可操作 HTTP 或 HTTPS 页面");
  if (!attached.has(tabId)) {
    await chrome.debugger.attach({ tabId }, "1.3");
    attached.add(tabId);
    await chrome.debugger.sendCommand({ tabId }, "Runtime.enable");
    try {
      await chrome.debugger.sendCommand({ tabId }, "Network.enable", {
        maxTotalBufferSize: 0,
        maxResourceBufferSize: 0,
      });
    } catch {
      // Some Chrome channels ignore buffer options; retry bare Network.enable.
      await chrome.debugger.sendCommand({ tabId }, "Network.enable").catch(() => undefined);
    }
  }
  return tab;
}

function normalizeDomain(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed || trimmed.includes("*") || trimmed.includes("?") || /\s/.test(trimmed)) {
    throw new Error(`无效的域名 ${JSON.stringify(raw)}（禁止通配符）`);
  }
  let host = trimmed;
  if (/^https?:\/\//i.test(trimmed)) {
    host = new URL(trimmed).hostname;
  } else {
    host = trimmed.split(/[/?#]/)[0].split("@").pop().split(":")[0];
  }
  const normalized = host.replace(/^\.+|\.+$/g, "").toLowerCase();
  if (!normalized || !/^[a-z0-9.-]+$/.test(normalized)) {
    throw new Error(`无效的域名 ${JSON.stringify(raw)}`);
  }
  return normalized;
}

function domainMatches(queryDomain, cookieDomain) {
  const q = String(queryDomain || "").replace(/^\.+|\.+$/g, "").toLowerCase();
  const c = String(cookieDomain || "").replace(/^\.+|\.+$/g, "").toLowerCase();
  if (!q || !c) return false;
  return q === c || q.endsWith(`.${c}`) || c.endsWith(`.${q}`);
}

function mapSameSite(raw) {
  const v = String(raw || "").toLowerCase();
  if (v === "strict") return "strict";
  if (v === "lax") return "lax";
  if (v === "no_restriction" || v === "none") return "none";
  return "unspecified";
}

async function collectRawCookies({ tabId, domain }) {
  let targetDomain = domain ? normalizeDomain(domain) : "";
  let targetUrl = "";
  if (tabId) {
    const tab = await chrome.tabs.get(tabId);
    if (!/^https?:\/\//i.test(tab.url || "")) throw new Error("当前 Chrome 标签页不是 HTTP 或 HTTPS 页面");
    targetUrl = tab.url;
    if (!targetDomain) targetDomain = new URL(tab.url).hostname.toLowerCase();
  }
  if (!targetDomain && !targetUrl) throw new Error("缺少域名或 Chrome 标签页");

  const dedup = new Map();
  const addAll = (list) => {
    for (const c of list || []) {
      const key = `${c.name}\0${c.domain || ""}\0${c.path || "/"}`;
      if (!dedup.has(key)) dedup.set(key, c);
    }
  };

  if (chrome.cookies?.getAll) {
    if (targetUrl) {
      addAll(await chrome.cookies.getAll({ url: targetUrl }));
    }
    if (targetDomain) {
      addAll(await chrome.cookies.getAll({ url: `https://${targetDomain}/` }));
      addAll(await chrome.cookies.getAll({ url: `http://${targetDomain}/` }));
      addAll(await chrome.cookies.getAll({ domain: targetDomain }));
    }
  } else if (tabId) {
    await ensureDebugger(tabId);
    const urls = targetUrl ? [targetUrl] : [`https://${targetDomain}/`];
    const resp = await chrome.debugger.sendCommand({ tabId }, "Network.getCookies", { urls });
    addAll(resp?.cookies || []);
  } else {
    throw new Error("Chrome 扩展尚未获得 cookies 权限，请在 chrome://extensions 刷新 CrossAgents Chrome Bridge 扩展到 1.3.0");
  }

  const list = [...dedup.values()].filter((c) => !targetDomain || domainMatches(targetDomain, c.domain || targetDomain));
  return { targetDomain, list };
}

async function readChromeCookies({ tabId, domain, names, includeValues }) {
  const { targetDomain, list } = await collectRawCookies({ tabId, domain });
  if (!includeValues) {
    return {
      source: "chrome",
      domain: targetDomain,
      cookies: list.slice(0, 200).map((c) => ({
        name: c.name,
        domain: c.domain || targetDomain,
        path: c.path || "/",
        http_only: Boolean(c.httpOnly),
        secure: Boolean(c.secure),
        same_site: mapSameSite(c.sameSite),
        expires: typeof c.expirationDate === "number" ? Math.round(c.expirationDate) : (typeof c.expires === "number" && c.expires > 0 ? Math.round(c.expires) : null),
        value_len: typeof c.value === "string" ? c.value.length : 0,
      })),
    };
  }

  const wanted = Array.isArray(names)
    ? [...new Set(names.map((n) => String(n || "").trim()).filter(Boolean))]
    : [];
  if (!wanted.length || wanted.length > 20 || wanted.some((n) => n.includes("*") || n.includes("?"))) {
    throw new Error("names 必须包含 1~20 个具体 Cookie 名称（禁止通配符）");
  }
  const found = new Set();
  const cookies = [];
  for (const c of list) {
    if (wanted.includes(c.name)) {
      found.add(c.name);
      cookies.push({
        name: c.name,
        value: c.value,
        domain: c.domain || targetDomain,
        path: c.path || "/",
        http_only: Boolean(c.httpOnly),
        secure: Boolean(c.secure),
        same_site: mapSameSite(c.sameSite),
        expires: typeof c.expirationDate === "number" ? Math.round(c.expirationDate) : (typeof c.expires === "number" && c.expires > 0 ? Math.round(c.expires) : null),
      });
    }
  }
  const missing = wanted.filter((n) => !found.has(n));
  return {
    source: "chrome",
    domain: targetDomain,
    cookies,
    missing,
  };
}

function waitTabComplete(tabId, timeoutMs = 12000) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      chrome.tabs.onUpdated.removeListener(onUpdated);
      chrome.tabs.onRemoved.removeListener(onRemoved);
      resolve();
    };
    const onUpdated = (id, info) => {
      if (id === tabId && info.status === "complete") finish();
    };
    const onRemoved = (id) => {
      if (id === tabId) finish();
    };
    const timer = setTimeout(finish, timeoutMs);
    chrome.tabs.onUpdated.addListener(onUpdated);
    chrome.tabs.onRemoved.addListener(onRemoved);
    chrome.tabs.get(tabId).then((tab) => {
      if (tab?.status === "complete") finish();
    }).catch(finish);
  });
}

async function runEval(tabId, expression, awaitPromise = false) {
  const response = await chrome.debugger.sendCommand({ tabId }, "Runtime.evaluate", {
    expression,
    returnByValue: true,
    awaitPromise,
  });
  if (response.exceptionDetails) {
    const detail = response.exceptionDetails.exception?.description || response.exceptionDetails.text || "Chrome 未能执行页面操作";
    throw new Error(detail);
  }
  if (response.result?.value?.error) throw new Error(response.result.value.error);
  return response.result?.value;
}

async function execute(command) {
  const tabId = command.tabId;
  switch (command.kind) {
    case "open": {
      const tab = tabId
        ? await chrome.tabs.update(tabId, { url: command.url, active: true })
        : await chrome.tabs.create({ url: command.url, active: true });
      if (!tabId && tab?.id) openedByAgent.add(tab.id);
      if (tab?.id) await waitTabComplete(tab.id, 12000);
      const latest = tab?.id ? await chrome.tabs.get(tab.id).catch(() => tab) : tab;
      return {
        tab: `chrome:${latest.id}`,
        url: latest.url || command.url,
        title: latest.title || latest.url || command.url,
      };
    }
    case "activate": {
      const tab = await chrome.tabs.update(tabId, { active: true });
      await chrome.windows.update(tab.windowId, { focused: true });
      return { ok: true };
    }
    case "close": {
      if (!openedByAgent.has(tabId)) {
        throw new Error("不能关闭非 Agent 打开的外部 Chrome 标签页，避免误关用户的页面");
      }
      await chrome.tabs.remove(tabId);
      openedByAgent.delete(tabId);
      return { ok: true };
    }
    case "navigate":
      if (command.action === "reload") await chrome.tabs.reload(tabId);
      else if (command.action === "back") await chrome.tabs.goBack(tabId);
      else if (command.action === "forward") await chrome.tabs.goForward(tabId);
      else throw new Error("未知的导航操作");
      await waitTabComplete(tabId, 10000);
      return { ok: true };
    case "cookies":
      return readChromeCookies({
        tabId: tabId || null,
        domain: command.domain,
        names: command.names,
        includeValues: command.includeValues === true,
      });
    case "network": {
      const tab = await ensureDebugger(tabId);
      const cdpEntries = (networkLogs.get(tabId) ?? []).map((e) => ({ ...e }));
      let perfEntries = [];
      try {
        perfEntries = (await runEval(
          tabId,
          `(() => {
            const origin = Number(performance.timeOrigin) || 0;
            const clean = (raw) => {
              try { const u = new URL(String(raw || "")); u.username = ""; u.password = ""; return u.href.slice(0, 1000); }
              catch { return String(raw || "").slice(0, 1000); }
            };
            return (performance.getEntriesByType?.("resource") || []).slice(-150).map((r) => ({
              kind: String(r.initiatorType || "resource"),
              method: "GET",
              url: clean(r.name),
              ...(typeof r.responseStatus === "number" && r.responseStatus > 0 ? { status: r.responseStatus, ok: r.responseStatus >= 200 && r.responseStatus < 400 } : {}),
              ...(typeof r.contentType === "string" && r.contentType ? { mime: r.contentType.split(";")[0].trim().slice(0, 120) } : {}),
              duration_ms: Math.max(0, Math.round(Number(r.duration) || 0)),
              ...(typeof r.transferSize === "number" && r.transferSize > 0 ? { transfer_bytes: r.transferSize } : {}),
              ts: Math.round(origin + (Number(r.startTime) || 0)),
            }));
          })()`,
          false,
        )) || [];
      } catch {
        perfEntries = [];
      }
      const combined = cdpEntries.slice();
      for (const r of perfEntries) {
        const dup = cdpEntries.some((c) => c.url === r.url && Math.abs((c.ts || 0) - (r.ts || 0)) < 2000);
        if (!dup) combined.push(r);
      }
      combined.sort((a, b) => (Number(a.ts) || 0) - (Number(b.ts) || 0));
      const filter = typeof command.filter === "string" ? command.filter.trim().toLowerCase() : "";
      const filtered = filter
        ? combined.filter((item) => {
            const hay = `${item.method || ""} ${item.url || ""} ${item.status ?? ""} ${item.kind || ""} ${item.mime || ""} ${item.error || ""}`.toLowerCase();
            return hay.includes(filter);
          })
        : combined;
      const limit = Math.min(150, Math.max(1, Number(command.limit) || 50));
      return {
        url: tab.url || "",
        total: filtered.length,
        entries: filtered.slice(-limit),
      };
    }
    case "storage": {
      await ensureDebugger(tabId);
      const pageStorage = await runEval(tabId, command.expression, false);
      if (command.includeValues !== true) {
        try {
          const cookieMeta = await readChromeCookies({ tabId, includeValues: false });
          return { ...pageStorage, cookies: cookieMeta.cookies };
        } catch {
          return pageStorage;
        }
      }
      return pageStorage;
    }
    case "eval": {
      await ensureDebugger(tabId);
      return runEval(tabId, command.expression, true);
    }
    case "evaluate":
    case "console":
    case "screenshot": {
      await ensureDebugger(tabId);
      if (command.kind === "console") return logs.get(tabId) ?? [];
      if (command.kind === "screenshot") {
        const image = await chrome.debugger.sendCommand({ tabId }, "Page.captureScreenshot", { format: "png" });
        return { image_base64: image.data, mime: "image/png" };
      }
      return runEval(tabId, command.expression, false);
    }
    default:
      throw new Error("未知的浏览器操作");
  }
}

async function api(path, body) {
  const response = await fetch(BRIDGE + path, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: "Bearer " + BRIDGE_KEY },
    body: JSON.stringify(body),
  });
  if (!response.ok) throw new Error("CrossAgents 桥接不可用");
  return response.json();
}

async function poll() {
  if (polling) return;
  polling = true;
  while (true) {
    try {
      const tabs = await chrome.tabs.query({});
      const version = chrome.runtime.getManifest?.().version || "";
      const response = await api("/poll", {
        version,
        tabs: tabs.map(({ id, url, title, active }) => ({ id, url, title, active })),
      });
      for (const command of response.commands) {
        let reply;
        try { reply = { id: command.id, value: await execute(command), ok: true }; }
        catch (error) { reply = { id: command.id, error: error instanceof Error ? error.message : String(error), ok: false }; }
        await api("/reply", reply);
      }
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 2500));
    }
  }
}

chrome.debugger.onEvent.addListener(({ tabId }, method, params) => {
  if (!attached.has(tabId)) return;
  if (method === "Runtime.consoleAPICalled") {
    const text = (params.args ?? []).map(({ value, description }) => String(value ?? description ?? "")).join(" ");
    pushLog(tabId, params.type ?? "log", text, params.timestamp);
  } else if (method === "Runtime.exceptionThrown") {
    const details = params.exceptionDetails || {};
    const text = details.exception?.description || details.text || "Uncaught exception";
    pushLog(tabId, "error", text, params.timestamp);
  } else if (method === "Network.requestWillBeSent") {
    const req = params.request || {};
    let map = pendingRequests.get(tabId);
    if (!map) {
      map = new Map();
      pendingRequests.set(tabId, map);
    }
    if (map.size > 300) {
      const firstKey = map.keys().next().value;
      if (firstKey !== undefined) map.delete(firstKey);
    }
    map.set(params.requestId, {
      method: String(req.method || "GET").toUpperCase(),
      url: cleanUrl(req.url || ""),
      kind: String(params.type || "other").toLowerCase(),
      startedAt: Date.now(),
    });
  } else if (method === "Network.responseReceived") {
    const map = pendingRequests.get(tabId);
    const meta = map?.get(params.requestId);
    map?.delete(params.requestId);
    const res = params.response || {};
    const status = Number(res.status) || 0;
    const now = Date.now();
    pushNetwork(tabId, {
      kind: String(params.type || meta?.kind || "other").toLowerCase(),
      method: meta?.method || "GET",
      url: cleanUrl(res.url || meta?.url || ""),
      status,
      ok: status >= 200 && status < 400,
      mime: String(res.mimeType || "").split(";")[0].trim().slice(0, 120),
      duration_ms: meta ? Math.max(0, now - meta.startedAt) : 0,
      ts: now,
    });
  } else if (method === "Network.loadingFailed") {
    const map = pendingRequests.get(tabId);
    const meta = map?.get(params.requestId);
    map?.delete(params.requestId);
    if (meta) {
      const now = Date.now();
      pushNetwork(tabId, {
        kind: String(params.type || meta.kind || "other").toLowerCase(),
        method: meta.method,
        url: meta.url,
        status: 0,
        ok: false,
        mime: "",
        duration_ms: Math.max(0, now - meta.startedAt),
        error: String(params.errorText || (params.canceled ? "canceled" : "failed")).slice(0, 300),
        ts: now,
      });
    }
  }
});
chrome.debugger.onDetach.addListener(({ tabId }) => {
  clearTabState(tabId);
});
chrome.tabs.onRemoved.addListener((tabId) => {
  openedByAgent.delete(tabId);
  clearTabState(tabId);
});
chrome.alarms.create("crossagents-keepalive", { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener(() => void poll());
void poll();
