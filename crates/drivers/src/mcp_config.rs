//! The MCP servers a CLI's own user configuration already has, and the ones the hub passes
//! (docs/research/multica.md §2.10).
//!
//! Stream-json CLIs take `--mcp-config` for the servers a session must have. When a CLI runs
//! with `--strict-mcp-config`, only `--mcp-config` counts, so the vendor hook passes its user
//! config file path into [`merge_config_arg`] to preserve user-configured MCP servers beside
//! the hub's own. When a CLI loads its own user config without strict mode, the hook passes
//! `None` so user servers are not started twice.
//!
//! The hub's own servers (`crossagents` and the `[mcp.*]` entries of `config.toml`) always
//! win on a name: a user file cannot replace the collaboration tools.

use std::path::{Path, PathBuf};

use crossagents_core::McpServerSpec;
use serde_json::{Map, Value, json};

/// What goes in `--mcp-config`, as the JSON string CLIs accept: the hub's servers, plus any
/// servers from `user_config_path` that the hub does not already define. `None` when empty.
pub fn merge_config_arg(
    user_config_path: Option<&Path>,
    hub: &[McpServerSpec],
) -> Option<String> {
    let mut servers = hub_servers(hub);
    if let Some(path) = user_config_path {
        for (name, server) in read_servers(path) {
            servers.entry(name).or_insert(server);
        }
    }
    if servers.is_empty() {
        return None;
    }
    Some(json!({ "mcpServers": servers }).to_string())
}

/// The servers the hub itself adds, in the shape stream-json CLIs read.
pub fn hub_servers(hub: &[McpServerSpec]) -> Map<String, Value> {
    hub.iter()
        .map(|server| {
            (
                server.name.clone(),
                json!({
                    "type": "stdio",
                    "command": server.command.display().to_string(),
                    "args": server.args,
                    "env": server.env,
                }),
            )
        })
        .collect()
}

/// The `mcpServers` object of a CLI config file: empty when the file, the key or the whole
/// JSON is not there.
pub fn read_servers(path: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Map::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    value
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// A path variable from a session's environment: the last non-empty entry wins.
pub fn env_var_path(env: &[(String, String)], key: &str) -> Option<PathBuf> {
    env.iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| PathBuf::from(value))
        .filter(|value| !value.as_os_str().is_empty())
}

/// The user's home directory, for a session that does not override its config dir.
pub fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn hub(name: &str) -> McpServerSpec {
        McpServerSpec {
            name: name.to_owned(),
            command: "/bin/crossagents".into(),
            args: vec!["mcp".into()],
            env: BTreeMap::from([("TOKEN".to_owned(), "t".to_owned())]),
        }
    }

    fn write_config(path: &Path, servers: &str) {
        std::fs::write(
            path,
            format!(r#"{{"numStartups":3,"mcpServers":{servers}}}"#),
        )
        .unwrap();
    }

    fn parsed(arg: &str) -> Map<String, Value> {
        let value: Value = serde_json::from_str(arg).unwrap();
        value["mcpServers"].as_object().unwrap().clone()
    }

    #[test]
    fn merges_user_servers_under_hub_servers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        write_config(
            &file,
            r#"{"playwright":{"type":"stdio","command":"npx","args":["playwright"]},"crossagents":{"type":"stdio","command":"mine","args":[]}}"#,
        );
        let arg = merge_config_arg(Some(&file), &[hub("crossagents")]).unwrap();
        let servers = parsed(&arg);
        assert_eq!(servers["crossagents"]["command"], "/bin/crossagents");
        assert_eq!(servers["playwright"]["command"], "npx");
        assert_eq!(servers.len(), 2);
    }

    #[test]
    fn without_user_config_only_hub_servers_are_emitted() {
        let arg = merge_config_arg(None, &[hub("crossagents")]).unwrap();
        let servers = parsed(&arg);
        assert_eq!(servers.keys().collect::<Vec<_>>(), ["crossagents"]);
        assert!(merge_config_arg(None, &[]).is_none());
    }

    #[test]
    fn a_missing_or_broken_config_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("missing.json");
        let arg = merge_config_arg(Some(&file), &[hub("crossagents")]).unwrap();
        assert_eq!(parsed(&arg).len(), 1, "{arg}");
        std::fs::write(&file, "not json").unwrap();
        let arg = merge_config_arg(Some(&file), &[hub("crossagents")]).unwrap();
        assert_eq!(parsed(&arg).len(), 1, "{arg}");
        assert!(merge_config_arg(Some(&file), &[]).is_none());
    }

    #[test]
    fn env_var_path_matches_case_insensitively_and_last_wins() {
        let env = vec![
            ("CONFIG_DIR".into(), "/first".into()),
            ("config_dir".into(), "/second".into()),
        ];
        assert_eq!(
            env_var_path(&env, "CONFIG_DIR"),
            Some(PathBuf::from("/second"))
        );
    }
}
