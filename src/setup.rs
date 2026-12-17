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

const EVENTS: [(&str, &str); 2] = [("UserPromptSubmit", "prompt"), ("Stop", "stop")];

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))
}

/// Whether a hook entry runs `kelp hook <mode>`, from any kelp binary.
fn is_ours(h: &Value, mode: &str) -> bool {
    h["command"].as_str().is_some_and(|c| c.contains("kelp") && c.ends_with(&format!("hook {mode}")))
}

/// What `add_hooks` did to a hooks file.
#[derive(PartialEq, Debug)]
enum Done {
    Added,
    /// the hooks were there, calling the kelp binary at this other path
    Updated(String),
    Same,
}

/// Adds `<exe> hook prompt` and `<exe> hook stop` to the hooks JSON at `path`,
/// keeping other hooks. Hooks that call another kelp binary are pointed at this one.
fn add_hooks(path: &Path, exe: &str) -> Result<Done> {
    let mut v = read_json(path)?;
    let mut done = Done::Same;
    for (event, mode) in EVENTS {
        let hooks = v.as_object_mut().context("top level is not an object")?.entry("hooks").or_insert(json!({}));
        let list = hooks.as_object_mut().context("\"hooks\" is not an object")?.entry(event).or_insert(json!([]));
        let list = list.as_array_mut().with_context(|| format!("\"hooks.{event}\" is not a list"))?;
        let want = format!("{exe} hook {mode}");
        let mut found = false;
        for h in list.iter_mut().filter_map(|g| g["hooks"].as_array_mut()).flatten().filter(|h| is_ours(h, mode)) {
            found = true;
            let old = h["command"].as_str().unwrap_or_default().to_string();
            if old != want {
                h["command"] = json!(want);
                done = Done::Updated(old.trim_end_matches(&format!(" hook {mode}")).to_string());
            }
        }
        if !found {
            list.push(json!({ "hooks": [{ "type": "command", "command": want, "timeout": 30 }] }));
            done = Done::Added;
        }
    }
    if done != Done::Same {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_string_pretty(&v)? + "\n")?;
    }
    Ok(done)
}

/// Takes kelp's hooks out of the hooks JSON at `path`, and the lists they
/// leave empty. Returns whether there were any.
fn remove_hooks(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let mut v = read_json(path)?;
    let mut changed = false;
    let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) else { return Ok(false) };
    for (event, mode) in EVENTS {
        let Some(list) = hooks.get_mut(event).and_then(Value::as_array_mut) else { continue };
        for g in list.iter_mut() {
            if let Some(hs) = g["hooks"].as_array_mut() {
                let before = hs.len();
                hs.retain(|h| !is_ours(h, mode));
                changed |= hs.len() != before;
            }
        }
        list.retain(|g| g["hooks"].as_array().is_none_or(|hs| !hs.is_empty()));
        if list.is_empty() {
            hooks.remove(event);
        }
    }
    if hooks.is_empty() {
        v.as_object_mut().unwrap().remove("hooks");
    }
    if changed {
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
    let said = |done: Done, p: &Path| match done {
        Done::Added => format!("hooks added to {}", p.display()),
        Done::Same => format!("hooks already in {}", p.display()),
        Done::Updated(old) => format!("hooks in {} now call this kelp (they called {old})", p.display()),
    };
    Ok(match h {
        "claude" => {
            let p = home().join(".claude/settings.json");
            format!("claude: {}", said(add_hooks(&p, exe)?, &p))
        }
        "codex" => {
            let p = codex_home().join("hooks.json");
            format!("codex: {}; run /hooks in Codex once to trust them", said(add_hooks(&p, exe)?, &p))
        }
        "opencode" => {
            let p = opencode_dir().join("plugins/kelp.js");
            let plugin = opencode_plugin(exe);
            if std::fs::read_to_string(&p).is_ok_and(|t| t == plugin) {
                return Ok(format!("opencode: plugin already in {}", p.display()));
            }
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, plugin)?;
            format!("opencode: plugin written to {}", p.display())
        }
        _ => bail!("unknown agent {h}; kelp supports {}", HARNESSES.join(", ")),
    })
}

fn uninstall(h: &str) -> Result<String> {
    let said = |p: &Path| -> Result<String> {
        Ok(if remove_hooks(p)? { format!("hooks removed from {}", p.display()) } else { format!("no kelp hooks in {}", p.display()) })
    };
    Ok(match h {
        "claude" => format!("claude: {}", said(&home().join(".claude/settings.json"))?),
        "codex" => format!("codex: {}", said(&codex_home().join("hooks.json"))?),
        "opencode" => {
            let p = opencode_dir().join("plugins/kelp.js");
            // only the file setup wrote, not a plugin of the same name
            if std::fs::read_to_string(&p).is_ok_and(|t| t.starts_with("// Written by `kelp setup`")) {
                std::fs::remove_file(&p)?;
                format!("opencode: plugin removed from {}", p.display())
            } else {
                format!("opencode: no kelp plugin in {}", p.display())
            }
        }
        _ => bail!("unknown agent {h}; kelp supports {}", HARNESSES.join(", ")),
    })
}

/// `kelp setup [--remove] [claude|codex|opencode ...]`; with no names,
/// every one installed.
pub fn setup(args: &[String]) -> Result<()> {
    let remove = args.iter().any(|a| a == "--remove");
    let names: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--remove").collect();
    if let Some(flag) = names.iter().find(|n| n.starts_with('-')) {
        bail!("unknown option {flag}; usage: kelp setup [--remove] [agent...]");
    }
    let exe = std::env::current_exe()?.display().to_string();
    let wanted: Vec<&str> = if names.is_empty() { HARNESSES.into_iter().filter(|h| installed(h)).collect() } else { names };
    if wanted.is_empty() {
        bail!("found none of {}; name one: kelp setup <agent>", HARNESSES.join(", "));
    }
    for h in wanted {
        println!("{}", if remove { uninstall(h)? } else { install(h, &exe)? });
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
        use super::Done;
        assert_eq!(super::add_hooks(&p, "/bin/kelp").unwrap(), Done::Added);
        assert_eq!(super::add_hooks(&p, "/bin/kelp").unwrap(), Done::Same);
        let read = || -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap() };
        let v = read();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "/bin/kelp hook prompt");
        // another kelp binary takes the hooks over instead of adding a second pair
        assert_eq!(super::add_hooks(&p, "/opt/kelp").unwrap(), Done::Updated("/bin/kelp".into()));
        assert_eq!(read()["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(read()["hooks"]["Stop"][1]["hooks"][0]["command"], "/opt/kelp hook stop");
        // removing leaves the other hook and the other keys
        assert!(super::remove_hooks(&p).unwrap());
        assert!(!super::remove_hooks(&p).unwrap());
        let v = read();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "other");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert!(v["hooks"].get("UserPromptSubmit").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
