//! `kelp setup`: installs kelp's prompt and stop hooks into each coding
//! agent found on this machine. Claude Code and Codex read the same hook
//! JSON; opencode gets a plugin that calls the same `kelp hook` command.
//! t3code runs Claude Code or Codex, so it uses their hooks.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use crate::disk;

const HARNESSES: [&str; 3] = ["claude", "codex", "opencode"];

fn on_path(cmd: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(cmd)).find(|p| p.is_absolute() && p.is_file())
}

/// The path to call this kelp by. The one on PATH when it is this kelp: a
/// package manager keeps that path in an upgrade, and not the one it links to.
pub fn own_path() -> Result<String> {
    let exe = std::env::current_exe()?;
    let real = exe.canonicalize().unwrap_or_else(|_| exe.clone());
    let found = on_path("kelp").filter(|p| p.canonicalize().is_ok_and(|c| c == real));
    Ok(found.unwrap_or(exe).display().to_string())
}

/// setup() has checked that HOME is set.
fn claude_dir() -> PathBuf {
    disk::claude_dir().unwrap_or_default()
}

fn codex_home() -> PathBuf {
    disk::env_path("CODEX_HOME").unwrap_or_else(|| disk::home().unwrap_or_default().join(".codex"))
}

fn opencode_dir() -> PathBuf {
    disk::config_home().unwrap_or_default().join("opencode")
}

fn installed(h: &str) -> bool {
    match h {
        "claude" => claude_dir().is_dir() || on_path("claude").is_some(),
        "codex" => codex_home().is_dir() || on_path("codex").is_some(),
        "opencode" => opencode_dir().is_dir() || on_path("opencode").is_some(),
        _ => false,
    }
}

const EVENTS: [(&str, &str); 2] = [("UserPromptSubmit", "prompt"), ("Stop", "stop")];

fn read_json(path: &Path) -> Result<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // taking it for an empty file would write over the user's settings
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))
}

/// Whether a hook entry runs `kelp hook <mode>`, from any kelp binary.
fn is_ours(h: &Value, mode: &str) -> bool {
    let words = h["command"].as_str().and_then(|c| c.rsplit_once(" hook "));
    words.is_some_and(|(exe, rest)| exe.contains("kelp") && rest.split(' ').next() == Some(mode))
}

/// The hook lists of the groups in `list`. What is not shaped like a hook is left as it is.
fn hook_lists(list: &mut [Value]) -> impl Iterator<Item = &mut Vec<Value>> {
    list.iter_mut().filter_map(|g| g.get_mut("hooks")?.as_array_mut())
}

/// What `add_hooks` did to a hooks file.
#[derive(PartialEq, Debug)]
enum Done {
    Added,
    /// the hooks were there, with this other command
    Updated(String),
    Same,
}

/// Adds `<exe> hook prompt` and `<exe> hook stop`, for the agent `agent`, to the hooks JSON at `path`,
/// keeping other hooks. Hooks that call another kelp binary are pointed at this one.
fn add_hooks(path: &Path, exe: &str, agent: &str) -> Result<Done> {
    let mut v = read_json(path)?;
    let mut done = Done::Same;
    for (event, mode) in EVENTS {
        let hooks = v.as_object_mut().context("top level is not an object")?.entry("hooks").or_insert(json!({}));
        let list = hooks.as_object_mut().context("\"hooks\" is not an object")?.entry(event).or_insert(json!([]));
        let list = list.as_array_mut().with_context(|| format!("\"hooks.{event}\" is not a list"))?;
        let want = format!("{} hook {mode} --agent {agent}", disk::shell_word(exe));
        let mut found = false;
        for h in hook_lists(list).flatten().filter(|h| is_ours(h, mode)) {
            found = true;
            let old = h["command"].as_str().unwrap_or_default().to_string();
            if old != want {
                h["command"] = json!(want);
                done = Done::Updated(old);
            }
        }
        if !found {
            list.push(json!({ "hooks": [{ "type": "command", "command": want, "timeout": 30 }] }));
            done = Done::Added;
        }
    }
    if done != Done::Same {
        disk::save(path, (serde_json::to_string_pretty(&v)? + "\n").as_bytes()).with_context(|| format!("writing {}", path.display()))?;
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
        let mut emptied = false;
        for hs in hook_lists(list) {
            let before = hs.len();
            hs.retain(|h| !is_ours(h, mode));
            changed |= hs.len() != before;
            emptied |= hs.len() != before && hs.is_empty();
        }
        if emptied {
            list.retain(|g| g["hooks"].as_array().is_none_or(|hs| !hs.is_empty()));
        }
        if list.is_empty() {
            hooks.remove(event);
        }
    }
    if let (true, Some(top)) = (hooks.is_empty(), v.as_object_mut()) {
        top.remove("hooks");
    }
    if changed {
        disk::save(path, (serde_json::to_string_pretty(&v)? + "\n").as_bytes()).with_context(|| format!("writing {}", path.display()))?;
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
    const r = await $`${{KELP}} hook ${{mode}} --agent opencode < ${{new Response(JSON.stringify(input))}}`.quiet().nothrow();
    return r.stdout.toString().trim();
  }};
  // what this plugin itself asked for, by session: not a prompt by the user
  const asked = new Map();
  return {{
    "chat.message": async (input, output) => {{
      const part = output.parts.find((p) => p.type === "text");
      if (part && asked.get(input.sessionID) === part.text) {{
        asked.delete(input.sessionID);
        return;
      }}
      const text = await hook("prompt", {{ session_id: input.sessionID, cwd: directory, prompt: part?.text ?? "" }});
      if (text && part) part.text += "\n\n" + text;
    }},
    event: async ({{ event }}) => {{
      if (event.type !== "session.idle") return;
      const id = event.properties.sessionID;
      const out = await hook("stop", {{ session_id: id, cwd: directory }});
      if (!out) return;
      const {{ reason }} = JSON.parse(out);
      asked.set(id, reason);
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
        Done::Updated(old) => format!("hooks in {} updated (one was: {old})", p.display()),
    };
    Ok(match h {
        "claude" => {
            let p = claude_dir().join("settings.json");
            format!("claude: {}", said(add_hooks(&p, exe, h)?, &p))
        }
        "codex" => {
            let p = codex_home().join("hooks.json");
            format!("codex: {}; run /hooks in Codex once to trust them", said(add_hooks(&p, exe, h)?, &p))
        }
        "opencode" => {
            let p = opencode_dir().join("plugins/kelp.js");
            let plugin = opencode_plugin(exe);
            if std::fs::read_to_string(&p).is_ok_and(|t| t == plugin) {
                return Ok(format!("opencode: plugin already in {}", p.display()));
            }
            disk::write(&p, plugin).with_context(|| format!("writing {}", p.display()))?;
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
        "claude" => format!("claude: {}", said(&claude_dir().join("settings.json"))?),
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
    if disk::home().is_none() {
        bail!("HOME is not set, so the agents' settings cannot be found");
    }
    let exe = own_path()?;
    let wanted: Vec<&str> = if names.is_empty() { HARNESSES.into_iter().filter(|h| installed(h)).collect() } else { names };
    if wanted.is_empty() {
        bail!("found none of {}; name one: kelp setup <agent>", HARNESSES.join(", "));
    }
    // one agent with settings kelp cannot read does not keep the others from theirs
    let mut failed = vec![];
    for h in wanted {
        match if remove { uninstall(h) } else { install(h, &exe) } {
            Ok(said) => println!("{said}"),
            Err(e) => failed.push(format!("{h}: {e:#}")),
        }
    }
    if !failed.is_empty() {
        bail!("{}", failed.join("\n"));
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
        assert_eq!(super::add_hooks(&p, "/bin/kelp", "claude").unwrap(), Done::Added);
        assert_eq!(super::add_hooks(&p, "/bin/kelp", "claude").unwrap(), Done::Same);
        let read = || -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap() };
        let v = read();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "/bin/kelp hook prompt --agent claude");
        // another kelp binary takes the hooks over instead of adding a second pair
        assert_eq!(super::add_hooks(&p, "/opt/my tools/kelp", "claude").unwrap(), Done::Updated("/bin/kelp hook stop --agent claude".into()));
        assert_eq!(read()["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(read()["hooks"]["Stop"][1]["hooks"][0]["command"], "'/opt/my tools/kelp' hook stop --agent claude");
        // removing leaves the other hook and the other keys
        assert!(super::remove_hooks(&p).unwrap());
        assert!(!super::remove_hooks(&p).unwrap());
        let v = read();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "other");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert!(v["hooks"].get("UserPromptSubmit").is_none());
        // hooks from before --agent are updated in place, and entries of another shape stay as they are
        std::fs::write(&p, r#"{"hooks":{"Stop":["odd",{"matcher":"x"},{"hooks":[{"command":"/bin/kelp hook stop"}]}]}}"#).unwrap();
        assert_eq!(super::add_hooks(&p, "/bin/kelp", "codex").unwrap(), Done::Updated("/bin/kelp hook stop".into()));
        assert_eq!(read()["hooks"]["Stop"].to_string(), r#"["odd",{"matcher":"x"},{"hooks":[{"command":"/bin/kelp hook stop --agent codex"}]}]"#);
        assert!(super::remove_hooks(&p).unwrap());
        assert_eq!(read()["hooks"]["Stop"].to_string(), r#"["odd",{"matcher":"x"}]"#);
        // settings that cannot be read are not taken for empty ones
        std::fs::write(&p, b"{\"theme\":\"caf\xe9\"}").unwrap();
        assert!(super::add_hooks(&p, "/bin/kelp", "claude").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"{\"theme\":\"caf\xe9\"}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
