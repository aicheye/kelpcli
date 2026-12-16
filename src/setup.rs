//! `kelp setup`: installs kelp's prompt and stop hooks into each coding
//! agent found on this machine. Claude Code and Codex read the same hook
//! JSON; opencode gets a plugin that calls the same `kelp hook` command.
//! t3code runs Claude Code or Codex, so it uses their hooks.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const HARNESSES: [&str; 3] = ["claude", "codex", "opencode"];

/// An environment variable holding a path; unset and empty are the same.
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> PathBuf {
    env_path("HOME").unwrap_or_default()
}

fn on_path(cmd: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
}

fn codex_home() -> PathBuf {
    env_path("CODEX_HOME").unwrap_or_else(|| home().join(".codex"))
}

fn opencode_dir() -> PathBuf {
    env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config")).join("opencode")
}

fn installed(h: &str) -> bool {
    match h {
        "claude" => home().join(".claude").is_dir() || on_path("claude"),
        "codex" => codex_home().is_dir() || on_path("codex"),
        "opencode" => opencode_dir().is_dir() || on_path("opencode"),
        _ => false,
    }
}

/// Adds `<exe> hook prompt` and `<exe> hook stop` to the hooks JSON at
/// `path`, leaving other hooks and keys as they are. Returns false when
/// both were there already.
fn add_hooks(path: &Path, exe: &str) -> Result<bool> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut v: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))?
    };
    let mut changed = false;
    for (event, mode) in [("UserPromptSubmit", "prompt"), ("Stop", "stop")] {
        let hooks = v.as_object_mut().context("top level is not an object")?.entry("hooks").or_insert(json!({}));
        let list = hooks.as_object_mut().context("\"hooks\" is not an object")?.entry(event).or_insert(json!([]));
        let list = list.as_array_mut().with_context(|| format!("\"hooks.{event}\" is not a list"))?;
        let ours = format!("hook {mode}");
        let present = list.iter().any(|g| {
            g["hooks"].as_array().is_some_and(|hs| {
                hs.iter().any(|h| h["command"].as_str().is_some_and(|c| c.contains("kelp") && c.ends_with(&ours)))
            })
        });
        if !present {
            list.push(json!({ "hooks": [{ "type": "command", "command": format!("{exe} {ours}"), "timeout": 30 }] }));
            changed = true;
        }
    }
    if changed {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_string_pretty(&v)? + "\n")?;
    }
    Ok(changed)
}

/// opencode plugin: the user's prompt goes to `kelp hook prompt`, whose
/// output is added to the message; when the session goes idle, `kelp hook
/// stop` may return notes still waiting for a reply, sent as a new prompt.
fn opencode_plugin(exe: &str) -> String {
    let exe = serde_json::to_string(exe).unwrap();
    format!(
        r#"// Written by `kelp setup`; running it again overwrites this file.
const KELP = {exe};

export const Kelp = async ({{ $, directory, client }}) => {{
  const hook = async (mode, input) => {{
    const r = await $`${{KELP}} hook ${{mode}} < ${{new Response(JSON.stringify(input))}}`.quiet().nothrow();
    return r.stdout.toString().trim();
  }};
  return {{
    "chat.message": async (input, output) => {{
      const part = output.parts.find((p) => p.type === "text");
      const text = await hook("prompt", {{ session_id: input.sessionID, cwd: directory, prompt: part?.text ?? "" }});
      if (text && part) part.text += "\n\n" + text;
    }},
    event: async ({{ event }}) => {{
      if (event.type !== "session.idle") return;
      const id = event.properties.sessionID;
      const out = await hook("stop", {{ session_id: id, cwd: directory }});
      if (!out) return;
      const {{ reason }} = JSON.parse(out);
      await client.session.promptAsync({{ path: {{ id }}, body: {{ parts: [{{ type: "text", text: reason }}] }} }});
    }},
  }};
}};
"#
    )
}

fn install(h: &str, exe: &str) -> Result<String> {
    Ok(match h {
        "claude" => {
            let p = home().join(".claude/settings.json");
            let done = if add_hooks(&p, exe)? { "added to" } else { "already in" };
            format!("claude: hooks {done} {}", p.display())
        }
        "codex" => {
            let p = codex_home().join("hooks.json");
            let done = if add_hooks(&p, exe)? { "added to" } else { "already in" };
            format!("codex: hooks {done} {}; run /hooks in Codex once to trust them", p.display())
        }
        "opencode" => {
            let p = opencode_dir().join("plugins/kelp.js");
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, opencode_plugin(exe))?;
            format!("opencode: plugin written to {}", p.display())
        }
        _ => bail!("unknown agent {h}; kelp supports {}", HARNESSES.join(", ")),
    })
}

/// `kelp setup [claude|codex|opencode ...]`; with no names, every one installed.
pub fn setup(names: &[String]) -> Result<()> {
    let exe = std::env::current_exe()?.display().to_string();
    let wanted: Vec<&str> = if names.is_empty() {
        HARNESSES.into_iter().filter(|h| installed(h)).collect()
    } else {
        names.iter().map(String::as_str).collect()
    };
    if wanted.is_empty() {
        bail!("found none of {}; name one: kelp setup <agent>", HARNESSES.join(", "));
    }
    for h in wanted {
        println!("{}", install(h, &exe)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn add_hooks_keeps_other_hooks_and_runs_once() {
        let d = std::env::temp_dir().join(format!("kelp-setup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join("settings.json");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&p, r#"{"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"other"}]}]}}"#).unwrap();
        assert!(super::add_hooks(&p, "/bin/kelp").unwrap());
        assert!(!super::add_hooks(&p, "/bin/kelp").unwrap());
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "/bin/kelp hook prompt");
        let _ = std::fs::remove_dir_all(&d);
    }
}
