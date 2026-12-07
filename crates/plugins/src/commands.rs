//! Declarative slash commands and workspace/user skill discovery for plugins.
//!
//! Configured in `plugin.toml` (built-in `agents/*.toml` or vendor-source overlays in
//! `<home>/plugins/<name>/plugin.toml`) so built-in command catalogs and skill directories
//! can be updated through vendor sources without rebuilding the hub.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crossagents_core::{AgentCommand, AgentCommandKind};
use serde::Deserialize;

/// Declarative slash command catalog and discovery directories in `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct PluginCommandsConfig {
    /// Built-in slash commands / skills declared for this CLI.
    pub builtin: Vec<AgentCommand>,
    /// Directories scanned for `<dir>/*/SKILL.md` skills (relative to workspace `cwd`,
    /// or `~/` relative to user home).
    pub skill_dirs: Vec<String>,
    /// Directories scanned for file-based slash commands (`*.md` or `*.toml`, relative to
    /// workspace `cwd`, or `~/` relative to user home; subdirectories become `sub:name`).
    pub command_dirs: Vec<String>,
}

impl PluginCommandsConfig {
    pub fn is_empty(&self) -> bool {
        self.builtin.is_empty() && self.skill_dirs.is_empty() && self.command_dirs.is_empty()
    }

    /// Merges an overlay manifest's command configuration on top of `self`.
    /// Each non-empty section in `over` replaces the corresponding section in `self`.
    pub fn merge(&mut self, over: &Self) {
        if !over.builtin.is_empty() {
            self.builtin = over.builtin.clone();
        }
        if !over.skill_dirs.is_empty() {
            self.skill_dirs = over.skill_dirs.clone();
        }
        if !over.command_dirs.is_empty() {
            self.command_dirs = over.command_dirs.clone();
        }
    }
}

/// Resolves a plugin's declared built-in commands together with file-based commands and skills
/// found under `cwd` and `home`, deduplicated case-insensitively by command name.
pub fn resolve_commands(
    config: &PluginCommandsConfig,
    cwd: &Path,
    home: Option<&Path>,
) -> Vec<AgentCommand> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    let mut push_unique = |cmd: AgentCommand| {
        let name = normalize_name(&cmd.name);
        if name.is_empty() {
            return;
        }
        if seen.insert(name.to_ascii_lowercase()) {
            out.push(AgentCommand {
                name,
                description: cmd
                    .description
                    .map(|d| d.trim().to_owned())
                    .filter(|d| !d.is_empty()),
                kind: cmd.kind,
            });
        }
    };

    for cmd in &config.builtin {
        push_unique(cmd.clone());
    }
    for raw_dir in &config.command_dirs {
        if let Some(root) = resolve_dir(raw_dir, cwd, home) {
            for cmd in discover_command_files_in(&root) {
                push_unique(cmd);
            }
        }
    }
    for raw_dir in &config.skill_dirs {
        if let Some(root) = resolve_dir(raw_dir, cwd, home) {
            for skill in discover_skills_in(&root) {
                push_unique(skill);
            }
        }
    }
    out
}

/// Combines dynamically reported `live` commands with manifest/filesystem `declared` commands.
/// Live commands come first (authoritative for the running CLI process); any additional
/// declared commands whose name is not already present are appended.
pub fn merge_command_lists(
    live: Vec<AgentCommand>,
    declared: Vec<AgentCommand>,
) -> Vec<AgentCommand> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(live.len() + declared.len());
    for cmd in live.into_iter().chain(declared) {
        let name = normalize_name(&cmd.name);
        if name.is_empty() {
            continue;
        }
        if seen.insert(name.to_ascii_lowercase()) {
            out.push(AgentCommand {
                name,
                description: cmd.description,
                kind: cmd.kind,
            });
        }
    }
    out
}

fn normalize_name(raw: &str) -> String {
    raw.trim().trim_start_matches('/').trim().to_owned()
}

fn resolve_dir(spec: &str, cwd: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    if let Some(rest) = spec
        .strip_prefix("~/")
        .or_else(|| spec.strip_prefix("~\\"))
    {
        return home.map(|h| h.join(rest));
    }
    if spec == "~" {
        return home.map(Path::to_path_buf);
    }
    let path = PathBuf::from(spec);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(cwd.join(path))
    }
}

/// Scans `<root>/*/SKILL.md` for user-invocable skills.
pub fn discover_skills_in(root: &Path) -> Vec<AgentCommand> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter()
        .filter_map(|dir| {
            let content = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
            let fallback = dir.file_name()?.to_str()?;
            parse_skill_command(fallback, &content)
        })
        .collect()
}

/// Scans `<root>` (up to 2 levels deep) for file-based slash commands (`*.md` and `*.toml`).
/// Subdirectories become colon-separated namespaces (e.g. `git/commit.toml` → `git:commit`).
pub fn discover_command_files_in(root: &Path) -> Vec<AgentCommand> {
    let mut out = Vec::new();
    collect_command_files(root, &[], 0, &mut out);
    out
}

const MAX_COMMAND_DIR_DEPTH: usize = 2;

fn collect_command_files(
    dir: &Path,
    prefix: &[String],
    depth: usize,
    out: &mut Vec<AgentCommand>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            if depth < MAX_COMMAND_DIR_DEPTH
                && let Some(seg) = path.file_name().and_then(|s| s.to_str())
                && !seg.starts_with('.')
            {
                let mut next = prefix.to_vec();
                next.push(seg.to_owned());
                collect_command_files(&path, &next, depth + 1, out);
            }
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem.is_empty() || stem.eq_ignore_ascii_case("readme") {
            continue;
        }
        let fallback_name = if prefix.is_empty() {
            stem.to_owned()
        } else {
            format!("{}:{stem}", prefix.join(":"))
        };
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let cmd = if ext.eq_ignore_ascii_case("md") {
            parse_markdown_command(&fallback_name, &content)
        } else if ext.eq_ignore_ascii_case("toml") {
            parse_toml_command(&fallback_name, &content)
        } else {
            None
        };
        if let Some(cmd) = cmd {
            out.push(cmd);
        }
    }
}

/// Parses a `SKILL.md` file with YAML frontmatter into an [`AgentCommand`].
/// Returns `None` when frontmatter is absent or opts out via `disable-slash-command: true` or
/// `user-invocable: false`.
pub fn parse_skill_command(fallback_name: &str, content: &str) -> Option<AgentCommand> {
    let (frontmatter, _body) = split_frontmatter(content)?;
    let parsed = parse_frontmatter(frontmatter);
    if parsed.disabled {
        return None;
    }
    let name = parsed
        .name
        .unwrap_or_else(|| normalize_name(fallback_name));
    if name.is_empty() {
        return None;
    }
    Some(AgentCommand {
        name,
        description: parsed.description,
        kind: AgentCommandKind::Skill,
    })
}

/// Parses a markdown slash command file (`.cursor/commands/*.md`, `.claude/commands/*.md`).
fn parse_markdown_command(fallback_name: &str, content: &str) -> Option<AgentCommand> {
    let (parsed, body) = match split_frontmatter(content) {
        Some((fm, body)) => (parse_frontmatter(fm), body),
        None => (Frontmatter::default(), content),
    };
    if parsed.disabled {
        return None;
    }
    let name = parsed
        .name
        .unwrap_or_else(|| normalize_name(fallback_name));
    if name.is_empty() {
        return None;
    }
    let description = parsed.description.or_else(|| first_summary_line(body));
    Some(AgentCommand {
        name,
        description,
        kind: AgentCommandKind::Command,
    })
}

/// Parses a Gemini-style TOML slash command file (`.gemini/commands/*.toml`).
fn parse_toml_command(fallback_name: &str, content: &str) -> Option<AgentCommand> {
    #[derive(Deserialize)]
    struct TomlCommand {
        #[serde(default)]
        description: Option<String>,
    }
    let parsed: TomlCommand = toml::from_str(content).ok()?;
    let name = normalize_name(fallback_name);
    if name.is_empty() {
        return None;
    }
    let description = parsed
        .description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty());
    Some(AgentCommand {
        name,
        description,
        kind: AgentCommandKind::Command,
    })
}

fn first_summary_line(body: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cleaned = trimmed.trim_start_matches('#').trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_owned());
        }
    }
    None
}

fn split_frontmatter(content: &str) -> Option<(Vec<&str>, &str)> {
    let trimmed = content.trim_start_matches('\u{feff}');
    let mut rest = trimmed;
    let first_end = rest.find('\n')?;
    if rest[..first_end].trim() != "---" {
        return None;
    }
    rest = &rest[first_end + 1..];
    let mut lines = Vec::new();
    while !rest.is_empty() {
        let (line, next) = match rest.find('\n') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, ""),
        };
        if line.trim() == "---" {
            return Some((lines, next));
        }
        lines.push(line.trim_end_matches('\r'));
        rest = next;
    }
    None
}

#[derive(Default)]
struct Frontmatter {
    name: Option<String>,
    description: Option<String>,
    disabled: bool,
}

fn parse_frontmatter(lines: Vec<&str>) -> Frontmatter {
    let mut out = Frontmatter::default();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = rest.trim();
        match key {
            "disable-slash-command" if val.eq_ignore_ascii_case("true") => {
                out.disabled = true;
            }
            "user-invocable" if val.eq_ignore_ascii_case("false") => {
                out.disabled = true;
            }
            "name" => {
                let cleaned = normalize_name(unquote_yaml(val));
                if !cleaned.is_empty() {
                    out.name = Some(cleaned);
                }
            }
            "description" => {
                if matches!(val, ">" | ">-" | "|" | "|-") {
                    let mut parts = Vec::new();
                    while i < lines.len() {
                        let cont = lines[i];
                        if cont.starts_with(' ') || cont.starts_with('\t') {
                            let piece = cont.trim();
                            if !piece.is_empty() {
                                parts.push(piece);
                            }
                            i += 1;
                        } else if cont.trim().is_empty() {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    if !parts.is_empty() {
                        out.description = Some(parts.join(" "));
                    }
                } else {
                    let cleaned = unquote_yaml(val).trim();
                    if !cleaned.is_empty() {
                        out.description = Some(cleaned.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn unquote_yaml(value: &str) -> &str {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_markdown_toml_and_skills_with_dedup() {
        let cwd = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();

        // Workspace markdown commands (including nested namespace).
        let md_dir = cwd.path().join(".cursor").join("commands");
        std::fs::create_dir_all(md_dir.join("git")).unwrap();
        std::fs::write(
            md_dir.join("review.md"),
            "# Code Review\nInspect the diff carefully.\n",
        )
        .unwrap();
        std::fs::write(
            md_dir.join("git").join("commit.md"),
            "---\ndescription: Commit staged changes\n---\nWrite a commit message.\n",
        )
        .unwrap();
        std::fs::write(md_dir.join("README.md"), "# Ignored readme\n").unwrap();

        // Home TOML command (Gemini style).
        let toml_dir = home.path().join(".gemini").join("commands");
        std::fs::create_dir_all(&toml_dir).unwrap();
        std::fs::write(
            toml_dir.join("explain.toml"),
            "description = \"Explain selected code\"\nprompt = \"Explain {{args}}\"\n",
        )
        .unwrap();

        // Workspace skills (including multiline description, opted-out skills, and duplicate).
        let skills = cwd.path().join(".agents").join("skills");
        std::fs::create_dir_all(skills.join("deploy-helper")).unwrap();
        std::fs::write(
            skills.join("deploy-helper").join("SKILL.md"),
            "---\nname: deploy-helper\ndescription: >-\n  Deploy the app\n  safely.\n---\nBody\n",
        )
        .unwrap();
        std::fs::create_dir_all(skills.join("internal-only")).unwrap();
        std::fs::write(
            skills.join("internal-only").join("SKILL.md"),
            "---\nname: internal-only\ndescription: hidden\ndisable-slash-command: true\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(skills.join("non-user")).unwrap();
        std::fs::write(
            skills.join("non-user").join("SKILL.md"),
            "---\nname: non-user\ndescription: hidden\nuser-invocable: false\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(skills.join("dup-goal")).unwrap();
        std::fs::write(
            skills.join("dup-goal").join("SKILL.md"),
            "---\nname: goal\ndescription: duplicate\n---\n",
        )
        .unwrap();

        let cfg = PluginCommandsConfig {
            builtin: vec![AgentCommand {
                name: "/goal".into(),
                description: Some("Run until finished".into()),
                kind: AgentCommandKind::Command,
            }],
            command_dirs: vec![".cursor/commands".into(), "~/.gemini/commands".into()],
            skill_dirs: vec![".agents/skills".into()],
        };
        let resolved = resolve_commands(&cfg, cwd.path(), Some(home.path()));
        assert_eq!(
            resolved,
            vec![
                AgentCommand {
                    name: "goal".into(),
                    description: Some("Run until finished".into()),
                    kind: AgentCommandKind::Command,
                },
                AgentCommand {
                    name: "git:commit".into(),
                    description: Some("Commit staged changes".into()),
                    kind: AgentCommandKind::Command,
                },
                AgentCommand {
                    name: "review".into(),
                    description: Some("Code Review".into()),
                    kind: AgentCommandKind::Command,
                },
                AgentCommand {
                    name: "explain".into(),
                    description: Some("Explain selected code".into()),
                    kind: AgentCommandKind::Command,
                },
                AgentCommand {
                    name: "deploy-helper".into(),
                    description: Some("Deploy the app safely.".into()),
                    kind: AgentCommandKind::Skill,
                },
            ]
        );
    }

    #[test]
    fn merge_command_lists_prefers_live_and_appends_declared_extras() {
        let live = vec![AgentCommand {
            name: "review".into(),
            description: Some("live review".into()),
            kind: AgentCommandKind::Command,
        }];
        let declared = vec![
            AgentCommand {
                name: "REVIEW".into(),
                description: Some("static review".into()),
                kind: AgentCommandKind::Command,
            },
            AgentCommand {
                name: "plan".into(),
                description: Some("plan mode".into()),
                kind: AgentCommandKind::Command,
            },
        ];
        assert_eq!(
            merge_command_lists(live, declared),
            vec![
                AgentCommand {
                    name: "review".into(),
                    description: Some("live review".into()),
                    kind: AgentCommandKind::Command,
                },
                AgentCommand {
                    name: "plan".into(),
                    description: Some("plan mode".into()),
                    kind: AgentCommandKind::Command,
                },
            ]
        );
    }
}
