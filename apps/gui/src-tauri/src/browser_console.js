(() => {
  if (window.__crossagentsConsoleInstalled) return;
  Object.defineProperty(window, "__crossagentsConsoleInstalled", { value: true, configurable: false });
  const entries = [];
  Object.defineProperty(window, "__crossagentsConsole", { value: entries, configurable: false });
  const push = (level, text) => {
    entries.push({ level, text: String(text || "").slice(0, 1000), ts: Date.now() });
    if (entries.length > 150) entries.shift();
  };
  const format = (arg) => {
    if (arg instanceof Error) return arg.stack || `${arg.name}: ${arg.message}`;
    if (typeof arg === "string") return arg;
    try {
      return JSON.stringify(arg) ?? String(arg);
    } catch {
      return String(arg);
    }
  };
  for (const level of ["debug", "info", "log", "warn", "error"]) {
    const original = console[level].bind(console);
    console[level] = (...args) => {
      push(level, args.map(format).join(" "));
      original(...args);
    };
  }
  window.addEventListener("error", (event) => {
    const loc = event.filename ? ` (${event.filename}:${event.lineno || 0}:${event.colno || 0})` : "";
    const detail = event.error ? format(event.error) : (event.message || "Uncaught error");
    push("error", `${detail}${loc}`);
  });
  window.addEventListener("unhandledrejection", (event) => {
    push("error", `Unhandled rejection: ${format(event.reason)}`);
  });

  // Network request metadata ring buffer (method, URL, status, timing, MIME, errors).
  // Never captures Cookie, Authorization, or request/response bodies.
  const netEntries = [];
  Object.defineProperty(window, "__crossagentsNetwork", { value: netEntries, configurable: false });
  const pushNet = (entry) => {
    try {
      netEntries.push(entry);
      if (netEntries.length > 150) netEntries.shift();
    } catch {}
  };
  const cleanUrl = (raw) => {
    try {
      const parsed = new URL(String(raw ?? ""), location.href);
      parsed.username = "";
      parsed.password = "";
      return parsed.href.slice(0, 1000);
    } catch {
      return String(raw ?? "").slice(0, 1000);
    }
  };
  const cleanMime = (raw) => String(raw || "").split(";")[0].trim().slice(0, 120);

  if (typeof window.fetch === "function") {
    const origFetch = window.fetch.bind(window);
    window.fetch = function (...args) {
      let method = "GET";
      let url = "";
      const start = performance.now();
      const ts = Date.now();
      try {
        const input = args[0];
        const init = args[1];
        if (typeof input === "string" || input instanceof URL) {
          url = cleanUrl(input);
        } else if (input && typeof input === "object") {
          url = cleanUrl(input.url);
          if (input.method) method = String(input.method).toUpperCase();
        }
        if (init && init.method) method = String(init.method).toUpperCase();
      } catch {}
      return origFetch(...args).then(
        (res) => {
          try {
            pushNet({
              kind: "fetch",
              method,
              url: cleanUrl(res?.url || url),
              status: Number(res?.status) || 0,
              ok: Boolean(res?.ok),
              mime: cleanMime(res?.headers?.get?.("content-type")),
              duration_ms: Math.max(0, Math.round(performance.now() - start)),
              ts,
            });
          } catch {}
          return res;
        },
        (err) => {
          try {
            pushNet({
              kind: "fetch",
              method,
              url,
              status: 0,
              ok: false,
              mime: "",
              duration_ms: Math.max(0, Math.round(performance.now() - start)),
              error: String(err?.message || err || "fetch failed").slice(0, 300),
              ts,
            });
          } catch {}
          throw err;
        },
      );
    };
  }

  if (typeof window.XMLHttpRequest === "function") {
    const xhrMeta = new WeakMap();
    const origOpen = XMLHttpRequest.prototype.open;
    const origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function (method, url, ...rest) {
      try {
        xhrMeta.set(this, {
          method: String(method || "GET").toUpperCase(),
          url: cleanUrl(url),
        });
      } catch {}
      return origOpen.call(this, method, url, ...rest);
    };
    XMLHttpRequest.prototype.send = function (...args) {
      try {
        const meta = xhrMeta.get(this) || { method: "GET", url: "" };
        const start = performance.now();
        const ts = Date.now();
        this.addEventListener(
          "loadend",
          () => {
            try {
              const status = Number(this.status) || 0;
              let mime = "";
              try {
                mime = cleanMime(this.getResponseHeader("content-type"));
              } catch {}
              const entry = {
                kind: "xhr",
                method: meta.method,
                url: cleanUrl(this.responseURL || meta.url),
                status,
                ok: status >= 200 && status < 400,
                mime,
                duration_ms: Math.max(0, Math.round(performance.now() - start)),
                ts,
              };
              if (status === 0) entry.error = "network error or aborted";
              pushNet(entry);
            } catch {}
          },
          { once: true },
        );
      } catch {}
      return origSend.apply(this, args);
    };
  }
})();
