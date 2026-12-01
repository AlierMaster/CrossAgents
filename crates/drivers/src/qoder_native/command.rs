use std::path::Path;

use crossagents_core::CoreError;

use crate::claude_native::wire::Flavor;

/// Reject a known launch entry for the other region. Unknown executable and script
/// names are left to the user's wrapper. No process or package manager is run here.
pub fn validate_command(flavor: Flavor, argv: &[String]) -> Result<(), CoreError> {
    let other = if flavor == Flavor::QoderCn {
        Flavor::Qoder
    } else {
        Flavor::QoderCn
    };
    if argv.is_empty() {
        return Err(CoreError::Agent("empty Qoder CLI command".into()));
    }
    let args: Vec<_> = argv.iter().map(String::as_str).collect();
    if launches_region(&args, other) {
        return Err(CoreError::Conflict(
            "Qoder CLI executable belongs to the other region".into(),
        ));
    }
    Ok(())
}

fn launches_region(args: &[&str], region: Flavor) -> bool {
    effective_entry(args)
        .is_some_and(|args| entry_region(args[0]) == Some(region) || npm_runner(args, region))
}

fn command_entry_region(args: &[&str]) -> Option<Flavor> {
    entry_region(effective_entry(args)?[0])
}

fn effective_entry<'a>(args: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let (&program, rest) = args.split_first()?;
    if matches!(stem(program).as_str(), "node" | "nodejs") {
        return node_entry(rest);
    }
    Some(args)
}

fn npm_runner(args: &[&str], region: Flavor) -> bool {
    let Some((&program, rest)) = args.split_first() else {
        return false;
    };
    match stem(program).as_str() {
        "npx" | "npx-cli" => npm_exec(rest, true, region),
        "npm" | "npm-cli" => npm_exec(rest, false, region),
        _ => false,
    }
}

fn stem(path: &str) -> String {
    let basename = path.rsplit(['/', '\\']).next().unwrap_or_default();
    Path::new(basename)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

// Both official npm manifests at 1.1.103 list a dispatcher and a legacy JS bin.
// Their bin aliases also name native programs and npm shims.
fn entry_region(entry: &str) -> Option<Flavor> {
    match stem(entry).as_str() {
        "qoder" | "qodercli" | "qoder-npm-dispatcher" => Some(Flavor::Qoder),
        "qodercn" | "qoderclicn" | "qodercn-npm-dispatcher" => Some(Flavor::QoderCn),
        _ => None,
    }
}

fn package_region(spec: &str) -> Option<Flavor> {
    let spec = spec
        .split_once("@npm:")
        .map(|(_, target)| target)
        .or_else(|| spec.strip_prefix("npm:"))
        .unwrap_or(spec);
    let start = usize::from(spec.starts_with('@'));
    let name_end = spec[start..]
        .find('@')
        .map(|index| index + start)
        .unwrap_or(spec.len());
    match &spec[..name_end] {
        "@qoder-ai/qodercli" | "qoder" | "qodercli" => Some(Flavor::Qoder),
        "@qodercn-ai/qoderclicn" | "qodercn" | "qoderclicn" => Some(Flavor::QoderCn),
        _ => None,
    }
}

fn node_entry<'a>(mut args: &'a [&str]) -> Option<&'a [&'a str]> {
    while let Some((&arg, rest)) = args.split_first() {
        match arg {
            "--" => return (!rest.is_empty()).then_some(rest),
            "-" | "--eval" | "--print" => return None,
            _ if !arg.starts_with('-') => return Some(args),
            _ if arg.starts_with("--eval=") || arg.starts_with("--print=") => return None,
            _ if arg.starts_with("-e") || arg.starts_with("-p") => return None,
            "-r"
            | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "-C"
            | "--conditions"
            | "--env-file"
            | "--env-file-if-exists"
            | "--inspect-port"
            | "--inspect-publish-uid"
            | "--icu-data-dir"
            | "--diagnostic-dir"
            | "--redirect-warnings"
            | "--title"
            | "--experimental-config-file" => {
                args = rest.get(1..)?;
            }
            _ => args = rest,
        }
    }
    None
}

fn npm_exec<'a>(mut args: &'a [&'a str], npx: bool, region: Flavor) -> bool {
    let mut exec = npx;
    let mut other_package = false;
    let mut call = None;
    let mut command = Vec::new();
    while let Some((&arg, rest)) = args.split_first() {
        args = rest;
        if arg == "--" {
            if exec {
                command.extend_from_slice(rest);
            } else if let Some((&subcommand, positional)) = rest.split_first() {
                exec = is_npm_exec(subcommand);
                command.extend_from_slice(positional);
            }
            break;
        }
        if npx && !arg.starts_with('-') {
            command.push(arg);
            command.extend_from_slice(rest);
            break;
        }
        if arg.starts_with('-') {
            let (option, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(key, value)| (key, Some(value)));
            match option {
                "--package" | "-p" if option == "--package" || npx => {
                    other_package |=
                        take_value(inline, &mut args).and_then(package_region) == Some(region);
                }
                "--call" | "-c" => call = take_value(inline, &mut args),
                "--cache"
                | "--prefix"
                | "--registry"
                | "--userconfig"
                | "--globalconfig"
                | "--workspace"
                | "-w"
                | "--script-shell"
                | "--shell"
                | "--loglevel"
                | "--location"
                | "--tag"
                | "--otp"
                | "--include"
                | "--omit"
                | "--node-options"
                | "--proxy"
                | "--https-proxy"
                | "--cafile"
                | "--before"
                | "--maxsockets"
                | "--fetch-retries"
                | "--fetch-timeout"
                | "--fetch-retry-factor"
                | "--fetch-retry-mintimeout"
                | "--fetch-retry-maxtimeout" => {
                    take_value(inline, &mut args);
                }
                _ if !npx
                    && inline.is_none()
                    && matches!(args.first(), Some(&"true") | Some(&"false")) =>
                {
                    args = &args[1..];
                }
                _ => {}
            }
        } else if exec {
            command.push(arg);
        } else if is_npm_exec(arg) {
            exec = true;
        } else {
            return false;
        }
    }
    exec && (other_package
        || command.first().and_then(|spec| package_region(spec)) == Some(region)
        || command_entry_region(&command) == Some(region)
        || call.and_then(|call| command_entry_region(&simple_call_args(call))) == Some(region))
}

fn is_npm_exec(command: &str) -> bool {
    matches!(command, "exec" | "exe" | "x" | "npx")
}

fn take_value<'a>(inline: Option<&'a str>, args: &mut &'a [&'a str]) -> Option<&'a str> {
    inline.or_else(|| {
        let (&value, rest) = args.split_first()?;
        if value.starts_with('-') {
            return None;
        }
        *args = rest;
        Some(value)
    })
}

/// `--call` is a shell string. Recognize a literal command and its simple quoted
/// arguments, without interpreting shell expansions or control flow.
fn simple_call_args(mut text: &str) -> Vec<&str> {
    let mut args = Vec::new();
    while !text.is_empty() {
        text = text.trim_start();
        let Some(first) = text.chars().next() else {
            break;
        };
        let (word, rest) = if matches!(first, '\'' | '"') {
            let Some(parts) = text[1..].split_once(first) else {
                break;
            };
            parts
        } else {
            text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()))
        };
        args.push(word);
        text = rest;
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(flavor: Flavor, args: &[&str]) -> Result<(), CoreError> {
        validate_command(
            flavor,
            &args.iter().map(|arg| (*arg).into()).collect::<Vec<_>>(),
        )
    }

    #[test]
    fn each_official_entry_is_accepted_only_in_its_region() {
        for (region, cases) in [
            (
                Flavor::QoderCn,
                &[
                    &["qodercn.cmd", "--acp"][..],
                    &["C:\\cli\\qoderclicn.exe"],
                    &[
                        "node",
                        "--enable-source-maps",
                        "--",
                        "/bundle/qodercn-npm-dispatcher.cjs",
                    ],
                    &[
                        "node.exe",
                        "-r",
                        "register.cjs",
                        "C:\\bundle\\qoderclicn.js",
                    ],
                    &["npx.cmd", "-y", "@qodercn-ai/qoderclicn@1.1.103", "--acp"],
                    &[
                        "npx",
                        "--cache",
                        "cache path",
                        "-p",
                        "@qodercn-ai/qoderclicn",
                        "qodercn",
                    ],
                    &["npx", "--no-install", "--", "qoderclicn@latest"],
                    &["npm", "--", "exec", "@qodercn-ai/qoderclicn"],
                    &["npm", "exe", "--", "@qodercn-ai/qoderclicn"],
                    &[
                        "npm",
                        "--prefix",
                        "workspace",
                        "exec",
                        "--yes",
                        "--",
                        "@qodercn-ai/qoderclicn",
                    ],
                    &[
                        "npm.cmd",
                        "x",
                        "--package=@qodercn-ai/qoderclicn@latest",
                        "--",
                        "qodercn",
                    ],
                    &[
                        "npm",
                        "exec",
                        "--package",
                        "cn@npm:@qodercn-ai/qoderclicn@1.1.103",
                        "--",
                        "qodercn",
                    ],
                    &[
                        "npm",
                        "exec",
                        "qodercn",
                        "--package",
                        "@qodercn-ai/qoderclicn",
                    ],
                    &[
                        "npm",
                        "exec",
                        "--",
                        "node",
                        "bundle/qodercn-npm-dispatcher.cjs",
                    ],
                    &[
                        "node",
                        "npm/bin/npx-cli.js",
                        "--yes",
                        "@qodercn-ai/qoderclicn",
                    ],
                    &[
                        "node",
                        "npm/bin/npm-cli.js",
                        "exec",
                        "-c",
                        "'C:\\Program Files\\qodercn.exe' --acp",
                    ],
                ][..],
            ),
            (
                Flavor::Qoder,
                &[
                    &["qoder.exe"][..],
                    &["qodercli.cmd"],
                    &["node", "bundle/qoder-npm-dispatcher.cjs"],
                    &["node", "bundle/qodercli.js"],
                    &["npx", "--yes", "@qoder-ai/qodercli@latest"],
                    &["npx", "-p=@qoder-ai/qodercli", "qoder"],
                    &["npm", "exec", "--", "npm:@qoder-ai/qodercli@1.1.103"],
                    &[
                        "npm",
                        "exec",
                        "--call=node 'C:\\Program Files\\qoder-npm-dispatcher.cjs' --acp",
                    ],
                ][..],
            ),
        ] {
            let other = if region == Flavor::Qoder {
                Flavor::QoderCn
            } else {
                Flavor::Qoder
            };
            for &args in cases {
                assert!(validate(region, args).is_ok(), "{args:?}");
                assert!(
                    matches!(validate(other, args), Err(CoreError::Conflict(_))),
                    "{args:?}"
                );
            }
        }
    }

    #[test]
    fn custom_wrappers_and_forwarded_arguments_keep_their_meaning() {
        for args in [
            &["user-wrapper", "qodercn", "@qodercn-ai/qoderclicn"][..],
            &["node", "wrapper.cjs", "bundle/qodercn-npm-dispatcher.cjs"],
            &["node", "-e", "userCode()", "qodercn.mjs"],
            &["node", "--require", "qodercn.js", "wrapper.cjs"],
            &["npm", "run", "local-wrapper", "--", "qodercn"],
            &["npx", "other-wrapper", "--package=@qodercn-ai/qoderclicn"],
            &[
                "npm",
                "exec",
                "--",
                "other-wrapper",
                "--package",
                "@qodercn-ai/qoderclicn",
            ],
            &["npx", "@qodercn-ai/qoderclicn-extension"],
        ] {
            assert!(validate(Flavor::Qoder, args).is_ok(), "{args:?}");
        }
    }
}
