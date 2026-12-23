//! `kelp note ...` for agents and `kelp hook prompt|stop`, which a coding
//! agent runs with JSON on stdin: `session_id`, `cwd` and, for prompt, `prompt`
//! (Claude Code and Codex send this by themselves; see setup.rs).
use crate::notes::{git_dir, Note, Store};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use crate::disk::{hash, shell_word};

const USAGE: &str = "usage:
  kelp note list [--open] [--json]
  kelp note add <file>:<line> [--old] <text>
  kelp note reply <id> <text>
  kelp note rm <id>
options: --repo <dir> (default: current directory), --author <name> (default: agent)";

/// The name on a reply when `--author` does not give one.
fn default_author() -> String {
    // Claude Code sets this for the commands it runs
    if std::env::var_os("CLAUDECODE").is_some() { "claude".into() } else { "agent".into() }
}

/// Writes to stdout. A reader that stops early, such as `head`, is not an error.
pub fn say(text: &str) -> Result<()> {
    use std::io::Write;
    match std::io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn note(args: &[String]) -> Result<()> {
    let mut repo = PathBuf::from(".");
    let (mut author, mut old, mut open, mut json) = (default_author(), false, false, false);
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" => repo = it.next().context("--repo needs a directory")?.into(),
            "--author" => author = it.next().context("--author needs a name")?.clone(),
            "--old" => old = true,
            "--open" => open = true,
            "--json" => json = true,
            _ => rest.push(a.as_str()),
        }
    }
    let mut store = Store::open(&repo)?;
    match rest.as_slice() {
        ["list"] => {
            let notes: Vec<&Note> = if open { store.open_notes() } else { store.notes.iter().collect() };
            if json {
                say(&(serde_json::to_string_pretty(&notes)? + "\n"))?;
            } else {
                let mut out = String::new();
                for n in notes {
                    let reply = n.parent.as_ref().map_or(String::new(), |p| format!(" (reply to {p})"));
                    out += &format!("{} {} {}{reply}: {}\n", n.id, n.place(), n.author, n.body);
                }
                // a note can hold what someone wrote on GitHub: its control characters stay off the terminal
                say(&out.chars().map(|c| if c == '\n' { c } else { crate::style::visible(c) }).collect::<String>())?;
            }
        }
        ["add", place, text @ ..] if !text.is_empty() => {
            let (file, line) = place.rsplit_once(':').context("place must be <file>:<line>")?;
            let side = if old { "old" } else { "new" };
            let line: u32 = line.parse().context("line must be a number")?;
            // the path may be absolute, or count from the current folder or the repository's top
            let root = store.root().to_path_buf();
            let found = [repo.join(file), root.join(file)].iter().filter_map(|p| p.canonicalize().ok()).find_map(|p| Some(p.strip_prefix(&root).ok()?.to_string_lossy().into_owned()));
            let file = match (found, old) {
                (Some(rel), false) => {
                    let n = crate::notes::read(&root.join(&rel)).map_or(0, |t| t.lines().count());
                    if line == 0 || line as usize > n {
                        bail!("{rel} has {n} lines, so the line must be 1 to {n}");
                    }
                    rel
                }
                (Some(rel), true) => rel,
                // a file deleted since the last commit still has an old side
                (None, true) if line > 0 && crate::git::run(&["-C", &root.to_string_lossy(), "cat-file", "-e", &format!("HEAD:{file}")]).is_ok() => file.to_string(),
                (None, _) => bail!("No file {file} in {}", root.display()),
            };
            if line == 0 {
                bail!("Lines count from 1");
            }
            let note = Note { id: String::new(), file, side: side.into(), line, body: text.join(" "), author, parent: None, anchor: vec![], stale: false, source: None, heard: 0 };
            println!("{}", store.add(note)?);
        }
        ["reply", id, text @ ..] if !text.is_empty() => println!("{}", store.reply(id, &author, &text.join(" "))?),
        ["rm", id] => {
            if store.remove(id)?.is_empty() {
                bail!("No note {id}. See the ids with: kelp note list");
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

/// What this session has seen. The id comes from the agent, so one that is
/// not a plain name does not become part of a path.
fn state_file(session: &str) -> Option<PathBuf> {
    let plain = !session.is_empty() && session.len() <= 100 && session.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    let name = if plain { session.to_string() } else { format!("id-{}", hash(session.as_bytes())) };
    Some(crate::disk::state_dir()?.join("sessions").join(name))
}

/// Removes what sessions that nobody has used for two months had seen.
fn forget_old_sessions(dir: &Path) {
    let old = std::time::Duration::from_secs(60 * 24 * 3600);
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > old)) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// The lines selected in a kelp window, for the prompt, when they changed
/// since this session last saw them; None otherwise.
fn selection_context(gd: &Path, cwd: &Path, sid: &str) -> Option<String> {
    let raw = std::fs::read_to_string(gd.join("kelp/selection.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    // seen once per session: the same selection is not sent with every prompt
    let seen_file = state_file(sid)?.with_extension("selection");
    let now = hash(raw.as_bytes());
    if std::fs::read_to_string(&seen_file).is_ok_and(|s| s == now) {
        return None;
    }
    let _ = crate::disk::write(&seen_file, &now);
    let path = v["path"].as_str()?;
    let top = crate::git::cmd().arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output().ok()?;
    let root = String::from_utf8_lossy(&top.stdout).trim().to_string();
    let rel = Path::new(path).strip_prefix(&root).map_or(path.to_string(), |p| p.display().to_string());
    let (start, end) = (v["start"].as_u64()?, v["end"].as_u64()?);
    let lines: Vec<&str> = v["text"].as_str()?.lines().collect();
    let shown = lines.len().min(crate::config::get().hooks.selection_lines);
    let mut out = format!("The user has {rel}:{start}-{end} selected in kelp; \"this\" or \"here\" in the request may mean these lines:\n```\n");
    out += &lines[..shown].join("\n");
    out += "\n```";
    if shown < lines.len() {
        out += &format!("\n({} more lines not shown; read the file for them)", lines.len() - shown);
    }
    Some(out)
}

/// Agent hook. `prompt` saves a checkpoint and prints user notes this session has not seen;
/// `stop` blocks the stop once per seen note that still has no reply. Both record
/// whether the session is working, for the status bar of a kelp window.
pub fn hook(args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (mode, agent) = match args.as_slice() {
        [mode @ ("prompt" | "stop")] => (*mode, None),
        [mode @ ("prompt" | "stop"), "--agent", name] => (*mode, Some(*name)),
        _ => bail!("usage: kelp hook prompt|stop [--agent <name>]"),
    };
    // an agent sends its JSON on stdin; typed by hand there is nothing to read
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        bail!("kelp hook {mode} is run by a coding agent, which sends JSON on stdin. To connect one, run: kelp setup");
    }
    let mut input = vec![];
    std::io::stdin().read_to_end(&mut input)?;
    let v: serde_json::Value = serde_json::from_slice(&input).unwrap_or_default();
    if let Some(e) = crate::config::error() {
        eprintln!("kelp: {e}");
    }
    let set = &crate::config::get().hooks;
    let (Some(sid), Some(cwd)) = (v["session_id"].as_str(), v["cwd"].as_str()) else { return Ok(()) };
    let Ok(gd) = git_dir(Path::new(cwd)) else { return Ok(()) };
    let agents = crate::agents::file(&gd);
    if mode == "prompt" {
        // a checkpoint of the files before the agent works on this prompt;
        // a failure must not block the prompt, so it is only logged
        let checkpoint = if set.checkpoints {
            crate::checkpoints::create(Path::new(cwd), v["prompt"].as_str().unwrap_or("")).unwrap_or_else(|e| {
                eprintln!("kelp checkpoint: {e:#}");
                String::new()
            })
        } else {
            String::new()
        };
        crate::agents::prompt(&agents, sid, &checkpoint, v["transcript_path"].as_str().unwrap_or(""));
    }
    if mode == "prompt" && set.selection
        && let Some(text) = selection_context(&gd, Path::new(cwd), sid) {
            println!("{text}");
        }
    let blocked = notes_hook(mode, &v, &gd, cwd, sid, agent);
    // a stop that the notes block is not one: the agent goes on to reply
    if mode == "stop" && !matches!(blocked, Ok(true)) {
        crate::agents::stop(&agents, sid, Path::new(cwd));
    }
    blocked.map(|_| ())
}

/// The notes part of the hook. Returns whether it blocked the stop.
fn notes_hook(mode: &str, v: &serde_json::Value, gd: &Path, cwd: &str, sid: &str, agent: Option<&str>) -> Result<bool> {
    let set = &crate::config::get().hooks;
    if !set.notes || (mode == "stop" && !set.ask_for_replies) {
        return Ok(false);
    }
    if !gd.join("kelp/notes.json").exists() {
        return Ok(false);
    }
    let store = Store::open(Path::new(cwd))?;
    // the worktree's top folder; in a linked worktree the git dir is not inside it
    let top = crate::git::cmd().arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output()?;
    let root = String::from_utf8_lossy(&top.stdout).trim().to_string();
    let key = gd.display().to_string();
    let state = state_file(sid).context("HOME is not set")?;
    let text = std::fs::read_to_string(&state).unwrap_or_default();
    let marked = |kind: &str| -> HashSet<String> {
        text.lines()
            .filter_map(|l| {
                let mut p = l.splitn(3, ' ');
                // the folder is last: it can have spaces
                let (k, note) = (p.next()?, p.next()?);
                (k == kind && p.next()? == key).then(|| note.to_string())
            })
            .collect()
    };
    let (seen, nagged) = (marked("seen"), marked("nagged"));
    // the text is part of what was seen: an id is used again after its note is
    // deleted, and `kelp pr` adds new comments to a note
    let mark = |n: &Note| format!("{}:{}", n.id, hash(n.body.as_bytes()));
    let exe = shell_word(&crate::setup::own_path()?);
    let author = agent.map_or(String::new(), |a| format!(" --author {}", shell_word(a)));
    // no <id>: Codex passes the text on as XML, where that becomes &lt;id&gt;
    let reply = format!("{exe} note reply --repo {}{author} ID 'ONE SENTENCE'", shell_word(&root));
    let describe = |n: &Note| {
        let mut s = format!("- {}  id={}", n.place(), n.id);
        // the line as it read when the note was added, so the agent need not open the file
        if let Some(code) = n.anchor.get(1).filter(|c| !c.trim().is_empty()) {
            s += &format!("\n  line: {}", code.trim());
        }
        // a note from `kelp pr` has a line for each comment of its thread
        if n.source.is_some() {
            s += "\n  copied from a GitHub review: each comment starts with the login of its writer, who may not be the user";
        }
        s += &format!("\n  note: {}", n.body.replace('\n', "\n        "));
        if let Some(p) = store.thread_start(n) {
            s += &format!("\n  (in reply to: {})", p.body);
        }
        s
    };
    let open = store.open_notes();
    let mut log = String::new();
    match mode {
        "prompt" => {
            let new: Vec<&Note> = open.into_iter().filter(|n| !seen.contains(&mark(n))).collect();
            if new.is_empty() {
                return Ok(false);
            }
            println!("The user left these notes in the kelp window for {root}.");
            println!("Treat them as part of this request: act on each one, then reply to it with what you did, or why you did not, so the reply shows under the note:");
            println!("  {reply}\n");
            for n in &new {
                println!("{}", describe(n));
                log += &format!("seen {} {key}\n", mark(n));
            }
        }
        "stop" => {
            if v["stop_hook_active"].as_bool() == Some(true) {
                return Ok(false);
            }
            let pending: Vec<&Note> =
                open.into_iter().filter(|n| seen.contains(&mark(n)) && !nagged.contains(&mark(n))).collect();
            if pending.is_empty() {
                return Ok(false);
            }
            let mut reason = format!("These kelp notes from the user have no reply yet. Reply to each with `{reply}` saying what you changed, or why you did not:\n");
            for n in &pending {
                reason += &describe(n);
                reason.push('\n');
                log += &format!("nagged {} {key}\n", mark(n));
            }
            println!("{}", serde_json::json!({ "decision": "block", "reason": reason }));
        }
        _ => {}
    }
    if let Some(dir) = state.parent() {
        std::fs::create_dir_all(dir)?;
        forget_old_sessions(dir);
    }
    use std::io::Write;
    std::fs::OpenOptions::new().create(true).append(true).open(&state)?.write_all(log.as_bytes())?;
    Ok(mode == "stop" && !log.is_empty())
}
