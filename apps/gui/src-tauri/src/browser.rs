use std::sync::Mutex;
use std::time::Duration;

use crate::file_preview::{Previews, is_preview, same_preview};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Webview, WebviewUrl, Window,
    ipc::Channel,
    webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder},
};
use tauri_plugin_opener::OpenerExt;

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Event {
    Started { url: String },
    Finished { url: String },
    Title { title: String },
    Open { url: String },
}

fn label(id: u32) -> String {
    format!("browser-{id}")
}

fn allowed(url: &Url) -> bool {
    url.as_str() == "about:blank"
        || (matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some_and(|host| {
                !matches!(
                    host.trim_end_matches('.'),
                    "tauri.localhost"
                        | "ipc.localhost"
                        | "crossagents-ext.localhost"
                        | "crossagents-preview.localhost"
                )
            })
            && url.username().is_empty()
            && url.password().is_none())
}

fn parse(url: &str) -> Result<Url, String> {
    Url::parse(url)
        .ok()
        .filter(|url| allowed(url) || is_preview(url))
        .ok_or_else(|| "浏览器仅能打开 HTTP 或 HTTPS 地址".into())
}

fn tab(app: &AppHandle, id: u32) -> Result<Webview, String> {
    app.get_webview(&label(id))
        .ok_or_else(|| "浏览器标签已关闭".into())
}

#[tauri::command]
pub async fn browser_create(
    app: AppHandle,
    window: Window,
    id: u32,
    url: String,
    events: Channel<Event>,
) -> Result<(), String> {
    let url = parse(&url)?;
    if window.label() != "main" {
        return Err("浏览器只能从 CrossAgents 主窗口打开".into());
    }
    if let Some(existing) = app.get_webview(&label(id)) {
        existing.close().map_err(|err| err.to_string())?;
    }
    let states = events.clone();
    let titles = events.clone();
    let view_label = label(id);
    let previews = app.state::<Previews>();
    previews.unbind(&view_label);
    let preview = is_preview(&url);
    if preview {
        previews.bind(&view_label, &url)?;
    }
    let initial = url.clone();
    let builder = WebviewBuilder::new(&view_label, WebviewUrl::External(url))
        .initialization_script(include_str!("browser_console.js"))
        .on_navigation(move |url| {
            if preview {
                same_preview(&initial, url)
            } else {
                allowed(url)
            }
        })
        .on_new_window(move |url, _| {
            if allowed(&url) {
                let _ = events.send(Event::Open { url: url.into() });
            }
            NewWindowResponse::Deny
        })
        .on_page_load(move |_, event| {
            let url = event.url().as_str().to_owned();
            let _ = states.send(match event.event() {
                PageLoadEvent::Started => Event::Started { url },
                PageLoadEvent::Finished => Event::Finished { url },
            });
        })
        .on_document_title_changed(move |_, title| {
            let _ = titles.send(Event::Title { title });
        });
    #[cfg(windows)]
    let builder = builder.data_directory(
        app.path()
            .app_data_dir()
            .map_err(|err| err.to_string())?
            .join("browser"),
    );
    #[cfg(target_os = "macos")]
    let builder = builder.data_store_identifier(*b"CrossAgentsWeb01");
    let webview = window
        .add_child(
            builder,
            LogicalPosition::new(-2000.0, -2000.0),
            LogicalSize::new(1024.0, 768.0),
        )
        .map_err(|err| err.to_string())?;
    webview.hide().map_err(|err| err.to_string())
}

#[derive(Deserialize)]
pub struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[tauri::command]
pub fn browser_bounds(app: AppHandle, id: u32, bounds: Option<Bounds>) -> Result<(), String> {
    let tab = tab(&app, id)?;
    let result = if let Some(bounds) = bounds {
        if ![bounds.x, bounds.y, bounds.width, bounds.height]
            .into_iter()
            .all(|value| value.is_finite() && (0.0..=16000.0).contains(&value))
        {
            return Err("浏览器布局无效".into());
        }
        tab.set_position(LogicalPosition::new(bounds.x, bounds.y))
            .and_then(|()| tab.set_size(LogicalSize::new(bounds.width, bounds.height)))
            .and_then(|()| tab.show())
    } else {
        tab.hide()
    };
    result.map_err(|err| err.to_string())
}

#[tauri::command]
pub fn browser_navigate(app: AppHandle, id: u32, url: String) -> Result<(), String> {
    let view = tab(&app, id)?;
    let next = parse(&url)?;
    let current = view.url().map_err(|err| err.to_string())?;
    if (is_preview(&next) || is_preview(&current)) && !same_preview(&current, &next) {
        return Err("请在新标签页打开其他地址".into());
    }
    view.navigate(next).map_err(|err| err.to_string())
}

#[tauri::command]
pub fn browser_step(app: AppHandle, id: u32, action: String) -> Result<(), String> {
    let script = match action.as_str() {
        "back" => "history.back()",
        "forward" => "history.forward()",
        "reload" => "location.reload()",
        "stop" => "window.stop()",
        _ => return Err("未知的浏览器操作".into()),
    };
    tab(&app, id)?.eval(script).map_err(|err| err.to_string())
}

#[tauri::command]
pub fn browser_style(app: AppHandle, id: u32, css: String) -> Result<(), String> {
    let css = serde_json::to_string(&css).map_err(|err| err.to_string())?;
    tab(&app, id)?.eval(format!("(() => {{ const style = document.createElement('style'); style.textContent = {css}; document.head?.append(style); }})()"))
        .map_err(|err| err.to_string())
}

#[tauri::command]
pub fn browser_open_external(app: AppHandle, url: String) -> Result<Value, String> {
    let parsed = Url::parse(url.trim())
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https") && allowed(parsed))
        .ok_or_else(|| "只允许在外部浏览器打开 http 或 https 链接".to_owned())?;
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|err| err.to_string())?;
    Ok(serde_json::json!({ "ok": true }))
}

#[tauri::command]
pub fn browser_close(app: AppHandle, id: u32) -> Result<(), String> {
    app.state::<Previews>().unbind(&label(id));
    if let Some(tab) = app.get_webview(&label(id)) {
        tab.close().map_err(|err| err.to_string())?;
    }
    Ok(())
}

pub fn close_all(app: &AppHandle) {
    for (label, view) in app.webviews() {
        if label.starts_with("browser-") {
            app.state::<Previews>().unbind(&label);
            let _ = view.close();
        }
    }
}

pub fn hide_all(app: &AppHandle) {
    for (label, view) in app.webviews() {
        if label.starts_with("browser-") {
            let _ = view.hide();
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Action {
    Snapshot {
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        max_chars: Option<u32>,
    },
    Console,
    Network {
        #[serde(default)]
        filter: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    Storage {
        #[serde(default)]
        include_values: bool,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        keys: Option<Vec<String>>,
    },
    Click {
        reference: u32,
    },
    Type {
        reference: u32,
        text: String,
        submit: bool,
        #[serde(default = "default_true")]
        clear: bool,
    },
    Select {
        reference: u32,
        value: String,
    },
    Press {
        key: String,
    },
    Scroll {
        dy: f64,
        #[serde(default)]
        reference: Option<u32>,
    },
    Probe {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        text_gone: Option<String>,
        #[serde(default)]
        selector: Option<String>,
        #[serde(default)]
        url: Option<String>,
    },
}

#[tauri::command]
pub async fn browser_action(app: AppHandle, id: u32, action: Action) -> Result<Value, String> {
    let tab = tab(&app, id)?;
    if !tab
        .url()
        .as_ref()
        .is_ok_and(|url| allowed(url) || is_preview(url))
    {
        return Err("浏览器页面不可用".into());
    }
    let action = serde_json::to_string(&action).map_err(|err| err.to_string())?;
    let source = format!("({})({action})", include_str!("browser_page.js"));
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    tab.eval_with_callback(source, move |raw| {
        if let Some(send) = send.lock().expect("browser evaluation").take() {
            let _ = send.send(raw);
        }
    })
    .map_err(|err| err.to_string())?;
    let raw = tokio::time::timeout(Duration::from_secs(8), receive)
        .await
        .map_err(|_| "浏览器页面没有回应".to_owned())?
        .map_err(|err| err.to_string())?;
    let result: Value =
        serde_json::from_str(&raw).map_err(|_| "浏览器返回了无效的结果".to_owned())?;
    if let Some(error) = result["error"].as_str() {
        return Err(error.to_owned());
    }
    if result.is_null() {
        return Err("浏览器页面没有返回结果".into());
    }
    Ok(result)
}

pub(crate) fn build_eval_script(expression: &str, allow_async: bool) -> Result<String, String> {
    let trimmed = expression.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err("browser_eval 需要提供非空的 expression".into());
    }
    if trimmed.chars().count() > 8000 {
        return Err("browser_eval 的 expression 不能超过 8000 字符".into());
    }
    let body = if allow_async {
        format!(
            "(async () => {{\n  const __max = 16000;\n  const __serialize = (val) => {{\n    if (val === undefined) return {{ ok: true, value_type: \"undefined\", output: \"undefined\" }};\n    if (val === null) return {{ ok: true, value_type: \"null\", output: \"null\" }};\n    if (typeof val === \"string\") {{\n      const clipped = val.length > __max ? val.slice(0, __max) + \"\\n... [truncated]\" : val;\n      return {{ ok: true, value_type: \"string\", output: clipped }};\n    }}\n    if (typeof val === \"number\" || typeof val === \"boolean\" || typeof val === \"bigint\") {{\n      return {{ ok: true, value_type: typeof val, output: String(val) }};\n    }}\n    const seen = new WeakSet();\n    const replacer = (_k, v) => {{\n      if (typeof v === \"bigint\") return String(v);\n      if (typeof v === \"function\") return `[Function ${{v.name || \"anonymous\"}}]`;\n      if (typeof Node !== \"undefined\" && v instanceof Node) {{\n        if (v.nodeType === 1) {{\n          const id = v.id ? `#${{v.id}}` : \"\";\n          const cls = typeof v.className === \"string\" && v.className.trim() ? \".\" + v.className.trim().split(/\\s+/).slice(0, 3).join(\".\") : \"\";\n          return `<${{v.tagName.toLowerCase()}}${{id}}${{cls}}>`;\n        }}\n        return `[Node ${{v.nodeName}}]`;\n      }}\n      if (v && typeof v === \"object\") {{\n        if (seen.has(v)) return \"[Circular]\";\n        seen.add(v);\n      }}\n      return v;\n    }};\n    let text;\n    try {{ text = JSON.stringify(val, replacer, 2); }} catch {{ text = String(val); }}\n    if (typeof text !== \"string\") text = String(val);\n    if (text.length > __max) text = text.slice(0, __max) + \"\\n... [truncated]\";\n    return {{ ok: true, value_type: Array.isArray(val) ? \"array\" : typeof val, output: text }};\n  }};\n  try {{\n    const __result = await (\n{trimmed}\n    );\n    return __serialize(__result);\n  }} catch (__err) {{\n    return {{ error: __err instanceof Error ? (__err.stack || __err.message) : String(__err) }};\n  }}\n}})()"
        )
    } else {
        format!(
            "(() => {{\n  const __max = 16000;\n  const __serialize = (val) => {{\n    if (val === undefined) return {{ ok: true, value_type: \"undefined\", output: \"undefined\" }};\n    if (val === null) return {{ ok: true, value_type: \"null\", output: \"null\" }};\n    if (typeof val === \"string\") {{\n      const clipped = val.length > __max ? val.slice(0, __max) + \"\\n... [truncated]\" : val;\n      return {{ ok: true, value_type: \"string\", output: clipped }};\n    }}\n    if (typeof val === \"number\" || typeof val === \"boolean\" || typeof val === \"bigint\") {{\n      return {{ ok: true, value_type: typeof val, output: String(val) }};\n    }}\n    const seen = new WeakSet();\n    const replacer = (_k, v) => {{\n      if (typeof v === \"bigint\") return String(v);\n      if (typeof v === \"function\") return `[Function ${{v.name || \"anonymous\"}}]`;\n      if (typeof Node !== \"undefined\" && v instanceof Node) {{\n        if (v.nodeType === 1) {{\n          const id = v.id ? `#${{v.id}}` : \"\";\n          const cls = typeof v.className === \"string\" && v.className.trim() ? \".\" + v.className.trim().split(/\\s+/).slice(0, 3).join(\".\") : \"\";\n          return `<${{v.tagName.toLowerCase()}}${{id}}${{cls}}>`;\n        }}\n        return `[Node ${{v.nodeName}}]`;\n      }}\n      if (v && typeof v === \"object\") {{\n        if (seen.has(v)) return \"[Circular]\";\n        seen.add(v);\n      }}\n      return v;\n    }};\n    let text;\n    try {{ text = JSON.stringify(val, replacer, 2); }} catch {{ text = String(val); }}\n    if (typeof text !== \"string\") text = String(val);\n    if (text.length > __max) text = text.slice(0, __max) + \"\\n... [truncated]\";\n    return {{ ok: true, value_type: Array.isArray(val) ? \"array\" : typeof val, output: text }};\n  }};\n  try {{\n    const __result = (\n{trimmed}\n    );\n    if (__result && typeof __result.then === \"function\") {{\n      return {{ error: \"内置浏览器 eval 仅支持同步表达式；如需 await 请使用同步表达式或连接外部 Chrome 标签页\" }};\n    }}\n    return __serialize(__result);\n  }} catch (__err) {{\n    return {{ error: __err instanceof Error ? (__err.stack || __err.message) : String(__err) }};\n  }}\n}})()"
        )
    };
    Ok(body)
}

#[tauri::command]
pub async fn browser_eval(app: AppHandle, id: u32, expression: String) -> Result<Value, String> {
    let view = tab(&app, id)?;
    if !view
        .url()
        .as_ref()
        .is_ok_and(|url| allowed(url) || is_preview(url))
    {
        return Err("浏览器页面不可用".into());
    }
    let source = build_eval_script(&expression, false)?;
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    view.eval_with_callback(source, move |raw| {
        if let Some(send) = send.lock().expect("browser eval").take() {
            let _ = send.send(raw);
        }
    })
    .map_err(|err| err.to_string())?;
    let raw = tokio::time::timeout(Duration::from_secs(8), receive)
        .await
        .map_err(|_| "浏览器页面没有回应".to_owned())?
        .map_err(|err| err.to_string())?;
    let result: Value =
        serde_json::from_str(&raw).map_err(|_| "浏览器返回了无效的结果".to_owned())?;
    if let Some(error) = result["error"].as_str() {
        return Err(error.to_owned());
    }
    if result.is_null() {
        return Err(
            "浏览器页面没有返回结果（若表达式包含多条语句，请用 (() => { ... })() 包裹）".into(),
        );
    }
    Ok(result)
}

pub(crate) fn normalize_cookie_domain(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("无效的域名 {raw:?}（禁止通配符）"));
    }
    let host = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    } else if trimmed.contains("://") {
        return Err(format!("域名仅支持主机名或 http/https 地址：{raw:?}"));
    } else {
        trimmed.split(['/', '?', '#']).next().unwrap_or("")
    };
    let host = host.split('@').next_back().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let normalized = host.trim_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.len() > 253
        || !normalized
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err(format!("无效的域名 {raw:?}"));
    }
    Ok(normalized)
}

pub(crate) fn cookie_domain_matches(query_domain: &str, cookie_domain: &str) -> bool {
    let q = query_domain.trim().trim_matches('.').to_ascii_lowercase();
    let c = cookie_domain.trim().trim_matches('.').to_ascii_lowercase();
    if q.is_empty() || c.is_empty() {
        return false;
    }
    q == c || q.ends_with(&format!(".{c}")) || c.ends_with(&format!(".{q}"))
}

pub(crate) fn validate_cookie_names(names: &[String]) -> Result<Vec<String>, String> {
    if names.is_empty() || names.len() > 20 {
        return Err("names 必须包含 1~20 个具体 Cookie 名称".into());
    }
    let mut out = Vec::with_capacity(names.len());
    for raw in names {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > 256
            || trimmed.contains('*')
            || trimmed.contains('?')
            || trimmed.chars().any(|c| c.is_control())
        {
            return Err(format!("无效的 Cookie 名称 {raw:?}（禁止通配符）"));
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookiesQuery {
    #[serde(default)]
    pub id: Option<u32>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub names: Option<Vec<String>>,
    #[serde(default)]
    pub include_values: bool,
}

#[tauri::command]
pub async fn browser_cookies(app: AppHandle, query: CookiesQuery) -> Result<Value, String> {
    use tauri::webview::cookie::{Expiration, SameSite};

    let view = match query.id {
        Some(id) => tab(&app, id)?,
        None => app
            .webviews()
            .into_iter()
            .find(|(label, _)| label.starts_with("browser-"))
            .map(|(_, view)| view)
            .ok_or_else(|| {
                "内置浏览器尚未打开标签页；请先打开对应站点或连接本机 Chrome 扩展".to_owned()
            })?,
    };

    let (target_domain, raw_cookies) = if let Some(domain) = query
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = normalize_cookie_domain(domain)?;
        let all = view.cookies().map_err(|err| err.to_string())?;
        let filtered = all
            .into_iter()
            .filter(|c| {
                c.domain()
                    .is_some_and(|d| cookie_domain_matches(&normalized, d))
            })
            .collect::<Vec<_>>();
        (normalized, filtered)
    } else {
        let url = view.url().map_err(|err| err.to_string())?;
        if !matches!(url.scheme(), "http" | "https") || !allowed(&url) {
            return Err("当前标签页不是普通 HTTP/HTTPS 网页，无法读取 Cookie".into());
        }
        let host = url.host_str().unwrap_or("").to_owned();
        let list = view
            .cookies_for_url(url)
            .map_err(|err| err.to_string())?;
        (host, list)
    };

    let same_site_label = |s: Option<SameSite>| match s {
        Some(SameSite::Strict) => "strict",
        Some(SameSite::Lax) => "lax",
        Some(SameSite::None) => "none",
        None => "unspecified",
    };
    let expires_ts = |exp: Option<Expiration>| match exp {
        Some(Expiration::DateTime(dt)) => Some(dt.unix_timestamp()),
        _ => None,
    };

    if !query.include_values {
        let items: Vec<Value> = raw_cookies
            .into_iter()
            .take(200)
            .map(|c| {
                serde_json::json!({
                    "name": c.name(),
                    "domain": c.domain().unwrap_or(&target_domain),
                    "path": c.path().unwrap_or("/"),
                    "http_only": c.http_only().unwrap_or(false),
                    "secure": c.secure().unwrap_or(false),
                    "same_site": same_site_label(c.same_site()),
                    "expires": expires_ts(c.expires()),
                    "value_len": c.value().len(),
                })
            })
            .collect();
        return Ok(serde_json::json!({
            "source": "builtin",
            "domain": target_domain,
            "cookies": items,
        }));
    }

    let wanted = validate_cookie_names(query.names.as_deref().unwrap_or(&[]))?;
    let mut matched = Vec::new();
    let mut found_names = std::collections::HashSet::new();
    for c in raw_cookies {
        if wanted.iter().any(|name| name == c.name()) {
            found_names.insert(c.name().to_owned());
            matched.push(serde_json::json!({
                "name": c.name(),
                "value": c.value(),
                "domain": c.domain().unwrap_or(&target_domain),
                "path": c.path().unwrap_or("/"),
                "http_only": c.http_only().unwrap_or(false),
                "secure": c.secure().unwrap_or(false),
                "same_site": same_site_label(c.same_site()),
                "expires": expires_ts(c.expires()),
            }));
        }
    }
    let missing: Vec<String> = wanted
        .into_iter()
        .filter(|n| !found_names.contains(n))
        .collect();
    Ok(serde_json::json!({
        "source": "builtin",
        "domain": target_domain,
        "cookies": matched,
        "missing": missing,
    }))
}

#[tauri::command]
pub async fn browser_screenshot(app: AppHandle, id: u32) -> Result<Value, String> {
    let tab = tab(&app, id)?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        use base64::{Engine, engine::general_purpose::STANDARD};
        #[cfg(windows)]
        let bytes = capture_windows(tab).await?;
        #[cfg(target_os = "macos")]
        let bytes = capture_macos(tab).await?;
        return Ok(serde_json::json!({ "base64": STANDARD.encode(bytes), "mime": "image/png" }));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = tab;
        Err("这个平台的浏览器截图还未接入".into())
    }
}

#[derive(Deserialize)]
struct BrowserSession {
    origin: String,
    cookies: Vec<SessionCookie>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionCookie {
    name: String,
    value: String,
    path: String,
    http_only: bool,
    same_site: String,
    expiration_date: Option<f64>,
}

#[tauri::command]
pub async fn browser_import_session(
    app: AppHandle,
    id: u32,
    file: String,
    key: String,
) -> Result<Value, String> {
    use tauri::webview::cookie::{Cookie, SameSite};
    let view = tab(&app, id)?;
    let url = view.url().map_err(|err| err.to_string())?;
    if url.scheme() != "https" || !allowed(&url) {
        return Err("请先在内置浏览器打开相同的 HTTPS 网站".into());
    }
    let data: BrowserSession = crate::transfer::open(
        &file,
        &key,
        "crossagents-browser-session-v1",
        2 * 1024 * 1024,
    )?;
    if url.origin().ascii_serialization() != data.origin || data.cookies.len() > 200 {
        return Err("迁移文件与当前网站不匹配".into());
    }
    let domain = url.host_str().ok_or("无效的网站地址")?.to_owned();
    let mut cookies = Vec::new();
    for cookie in data.cookies {
        if cookie.name.is_empty()
            || cookie.name.len() + cookie.value.len() > 4096
            || !cookie
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || !cookie
                .value
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b) && !b"\";,\\".contains(&b))
            || !cookie.path.starts_with('/')
            || cookie.path.contains([';', '\0', '\r', '\n'])
            || (cookie.name.starts_with("__Host-") && cookie.path != "/")
        {
            return Err("迁移文件含有无效的 Cookie".into());
        }
        let same_site = match cookie.same_site.as_str() {
            "strict" => SameSite::Strict,
            "lax" | "unspecified" => SameSite::Lax,
            "no_restriction" => SameSite::None,
            _ => return Err("不支持的 Cookie 设置".into()),
        };
        let mut cookie_builder = Cookie::build((cookie.name, cookie.value))
            .domain(domain.clone())
            .path(cookie.path)
            .secure(true)
            .http_only(cookie.http_only)
            .same_site(same_site);
        if let Some(expires) = cookie.expiration_date {
            let date = time::OffsetDateTime::from_unix_timestamp(expires as i64)
                .map_err(|_| "无效的过期时间")?;
            if date <= time::OffsetDateTime::now_utc() {
                continue;
            }
            cookie_builder = cookie_builder.expires(date);
        }
        cookies.push(cookie_builder.build());
    }
    if view
        .url()
        .as_ref()
        .is_ok_and(|current| current.origin() == url.origin())
    {
        let count = cookies.len();
        for cookie in cookies {
            view.set_cookie(cookie).map_err(|err| err.to_string())?;
        }
        view.eval("location.reload()")
            .map_err(|err| err.to_string())?;
        Ok(serde_json::json!({ "count": count }))
    } else {
        Err("网站已经切换，请重新打开后导入".into())
    }
}

#[cfg(target_os = "macos")]
async fn capture_macos(tab: Webview) -> Result<Vec<u8>, String> {
    use block2::RcBlock;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
    use objc2_foundation::{NSDictionary, NSError};
    use objc2_web_kit::WKWebView;
    use std::cell::RefCell;

    let (send, receive) = tokio::sync::oneshot::channel();
    tab.with_webview(move |view| {
        let send = RefCell::new(Some(send));
        let callback = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
            // WebKit calls back on the main thread. The image is borrowed for this callback.
            let png = unsafe { image.as_ref() }
                .and_then(|image| image.TIFFRepresentation())
                .and_then(|tiff| NSBitmapImageRep::imageRepWithData(&tiff))
                .and_then(|bitmap| unsafe {
                    bitmap.representationUsingType_properties(
                        NSBitmapImageFileType::PNG,
                        &NSDictionary::new(),
                    )
                })
                .map(|data| data.to_vec())
                .filter(|bytes| bytes.len() <= 32 * 1024 * 1024)
                .ok_or_else(|| "系统未能生成浏览器截图".to_owned());
            if let Some(send) = send.borrow_mut().take() {
                let _ = send.send(png);
            }
        });
        // Tauri exposes this WKWebView pointer only on the UI thread.
        let webview = unsafe { &*view.inner().cast::<WKWebView>() };
        unsafe { webview.takeSnapshotWithConfiguration_completionHandler(None, &callback) };
    })
    .map_err(|err| err.to_string())?;
    tokio::time::timeout(Duration::from_secs(8), receive)
        .await
        .map_err(|_| "浏览器截图超时".to_owned())?
        .map_err(|err| err.to_string())?
}

#[cfg(windows)]
async fn capture_windows(tab: Webview) -> Result<Vec<u8>, String> {
    use std::sync::Arc;
    use webview2_com::{
        CapturePreviewCompletedHandler,
        Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
    };
    use windows::Win32::System::Com::{
        IStream, STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal,
    };

    fn read(stream: &IStream) -> windows::core::Result<Vec<u8>> {
        let mut output = Vec::new();
        let mut chunk = [0_u8; 16384];
        // The callback runs on the WebView2 apartment that owns the stream.
        unsafe { stream.Seek(0, STREAM_SEEK_SET, None)? };
        loop {
            let mut count = 0;
            unsafe {
                stream
                    .Read(
                        chunk.as_mut_ptr().cast(),
                        chunk.len() as u32,
                        Some(&mut count),
                    )
                    .ok()?
            };
            if count == 0 {
                break;
            }
            if output.len() + count as usize > 32 * 1024 * 1024 {
                return Err(windows::core::Error::from_hresult(
                    windows::Win32::Foundation::E_OUTOFMEMORY,
                ));
            }
            output.extend_from_slice(&chunk[..count as usize]);
        }
        Ok(output)
    }

    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Arc::new(Mutex::new(Some(send)));
    tab.with_webview(move |webview| {
        let callback_send = send.clone();
        // Both COM objects are created and used on the WebView2 UI thread.
        let capture = unsafe {
            (|| -> windows::core::Result<()> {
                let browser = webview.controller().CoreWebView2()?;
                let stream = CreateStreamOnHGlobal(Default::default(), true)?;
                let callback_stream = stream.clone();
                let handler = CapturePreviewCompletedHandler::create(Box::new(move |status| {
                    let result = status
                        .and_then(|()| read(&callback_stream))
                        .map_err(|err| err.to_string());
                    if let Some(send) = callback_send.lock().expect("browser capture").take() {
                        let _ = send.send(result);
                    }
                    Ok(())
                }));
                browser.CapturePreview(
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    &stream,
                    &handler,
                )
            })()
        };
        if let Err(error) = capture
            && let Some(send) = send.lock().expect("browser capture").take()
        {
            let _ = send.send(Err(error.to_string()));
        }
    })
    .map_err(|err| err.to_string())?;
    tokio::time::timeout(Duration::from_secs(8), receive)
        .await
        .map_err(|_| "浏览器截图超时".to_owned())?
        .map_err(|err| err.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_serializes_new_fields_and_defaults_clear_to_true() {
        let typed: Action = serde_json::from_value(serde_json::json!({
            "action": "type",
            "reference": 2,
            "text": "hello",
            "submit": true
        }))
        .unwrap();
        let json = serde_json::to_value(typed).unwrap();
        assert_eq!(json["action"], "type");
        assert_eq!(json["clear"], true);

        let selected: Action = serde_json::from_value(serde_json::json!({
            "action": "select",
            "reference": 3,
            "value": "pro"
        }))
        .unwrap();
        assert_eq!(serde_json::to_value(selected).unwrap()["action"], "select");

        let probe: Action = serde_json::from_value(serde_json::json!({
            "action": "probe",
            "text": "Done",
            "selector": "#app"
        }))
        .unwrap();
        let probe_json = serde_json::to_value(probe).unwrap();
        assert_eq!(probe_json["action"], "probe");
        assert_eq!(probe_json["text"], "Done");
        assert_eq!(probe_json["selector"], "#app");
    }

    #[test]
    fn parse_allows_http_https_blank_and_rejects_internal_hosts() {
        assert!(parse("https://example.com/a").is_ok());
        assert!(parse("about:blank").is_ok());
        assert!(parse("http://tauri.localhost/index.html").is_err());
        assert!(parse("file:///C:/Windows/win.ini").is_err());
    }

    #[test]
    fn cookie_domain_matching_and_validation_work_strictly() {
        assert_eq!(
            normalize_cookie_domain("https://www.pixiv.net/artworks/1").unwrap(),
            "www.pixiv.net"
        );
        assert_eq!(normalize_cookie_domain(".pixiv.net").unwrap(), "pixiv.net");
        assert!(normalize_cookie_domain("*.pixiv.net").is_err());
        assert!(normalize_cookie_domain("").is_err());

        assert!(cookie_domain_matches("www.pixiv.net", ".pixiv.net"));
        assert!(cookie_domain_matches("www.pixiv.net", "pixiv.net"));
        assert!(cookie_domain_matches("pixiv.net", "www.pixiv.net"));
        assert!(!cookie_domain_matches("www.pixiv.net", "notpixiv.net"));
        assert!(!cookie_domain_matches("notpixiv.net", "pixiv.net"));

        assert!(validate_cookie_names(&["PHPSESSID".into()]).is_ok());
        assert!(validate_cookie_names(&["*".into()]).is_err());
        assert!(validate_cookie_names(&[]).is_err());
    }

    #[test]
    fn eval_script_builder_trims_semicolons_and_guards_empty_or_oversize() {
        let sync_script = build_eval_script("document.title;  ", false).unwrap();
        assert!(sync_script.contains("document.title"));
        assert!(!sync_script.starts_with("(async"));
        let async_script = build_eval_script("await Promise.resolve(1)", true).unwrap();
        assert!(async_script.starts_with("(async () =>"));
        assert!(build_eval_script("   ", false).is_err());
        assert!(build_eval_script(&"a".repeat(8001), false).is_err());
    }
}
