//! `kelp note ...` for agents and `kelp hook prompt|stop` for coding agents
//! (Claude Code and Codex send the same hook JSON; see setup.rs).
use crate::notes::{git_dir, Note, Store};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage:
  kelp note list [--open] [--json]
  kelp note add <file>:<line> [--old] <text>
  kelp note reply <id> <text>
  kelp note rm <id>
options: --repo <dir> (default: current directory), --author <name> (default: claude)";

pub fn note(args: &[String]) -> Result<()> {
    let mut repo = PathBuf::from(".");
    let (mut author, mut old, mut open, mut json) = ("claude".to_string(), false, false, false);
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
                println!("{}", serde_json::to_string_pretty(&notes)?);
            } else {
                for n in notes {
                    let reply = n.parent.as_ref().map_or(String::new(), |p| format!(" (reply to {p})"));
                    println!("{} {} {}{reply}: {}", n.id, n.place(), n.author, n.body);
                }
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
            let note = Note { id: String::new(), file, side: side.into(), line, body: text.join(" "), author, parent: None, anchor: vec![], stale: false, source: None };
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

fn state_file(session: &str) -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("kelp").join(session)
}

/// Most selected lines passed to the agent, so a large selection does not fill its context.
const MAX_SELECTED_LINES: usize = 200;

/// The lines selected in a kelp window, for the prompt, when they changed
/// since this session last saw them; None otherwise.
fn selection_context(gd: &Path, cwd: &Path, sid: &str) -> Option<String> {
    let raw = std::fs::read_to_string(gd.join("kelp/selection.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    // seen once per session: the same selection is not sent with every prompt
    let seen_file = state_file(sid).with_extension("selection");
    let hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        raw.hash(&mut h);
        format!("{:x}", h.finish())
    };
    if std::fs::read_to_string(&seen_file).is_ok_and(|s| s == hash) {
        return None;
    }
    let _ = std::fs::create_dir_all(seen_file.parent()?);
    let _ = std::fs::write(&seen_file, &hash);
    let path = v["path"].as_str()?;
    let top = std::process::Command::new("git").arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output().ok()?;
    let root = String::from_utf8_lossy(&top.stdout).trim().to_string();
    let rel = Path::new(path).strip_prefix(&root).map_or(path.to_string(), |p| p.display().to_string());
    let (start, end) = (v["start"].as_u64()?, v["end"].as_u64()?);
    let lines: Vec<&str> = v["text"].as_str()?.lines().collect();
    let shown = lines.len().min(MAX_SELECTED_LINES);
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
pub fn hook(mode: &str) -> Result<()> {
    if !matches!(mode, "prompt" | "stop") {
        bail!("usage: kelp hook prompt|stop");
    }
    // an agent sends its JSON on stdin; typed by hand there is nothing to read
    if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        bail!("kelp hook {mode} is run by a coding agent, which sends JSON on stdin. To connect one, run: kelp setup");
    }
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let v: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let (Some(sid), Some(cwd)) = (v["session_id"].as_str(), v["cwd"].as_str()) else { return Ok(()) };
    let Ok(gd) = git_dir(Path::new(cwd)) else { return Ok(()) };
    let agents = crate::agents::file(&gd);
    if mode == "prompt" {
        // a checkpoint of the files before the agent works on this prompt;
        // a failure must not block the prompt, so it is only logged
        let checkpoint = crate::checkpoints::create(Path::new(cwd), v["prompt"].as_str().unwrap_or("")).unwrap_or_else(|e| {
            eprintln!("kelp checkpoint: {e:#}");
            String::new()
        });
        crate::agents::prompt(&agents, sid, &checkpoint, v["transcript_path"].as_str().unwrap_or(""));
    }
    if mode == "prompt"
        && let Some(text) = selection_context(&gd, Path::new(cwd), sid) {
            println!("{text}");
        }
    let blocked = notes_hook(mode, &v, &gd, cwd, sid);
    // a stop that the notes block is not one: the agent goes on to reply
    if mode == "stop" && !matches!(blocked, Ok(true)) {
        crate::agents::stop(&agents, sid, Path::new(cwd));
    }
    blocked.map(|_| ())
}

/// The notes part of the hook. Returns whether it blocked the stop.
fn notes_hook(mode: &str, v: &serde_json::Value, gd: &Path, cwd: &str, sid: &str) -> Result<bool> {
    if !gd.join("kelp/notes.json").exists() {
        return Ok(false);
    }
    let store = Store::open(Path::new(cwd))?;
    // the worktree's top folder; in a linked worktree the git dir is not inside it
    let top = std::process::Command::new("git").arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output()?;
    let root = String::from_utf8_lossy(&top.stdout).trim().to_string();
    let key = gd.display().to_string();
    let state = state_file(sid);
    let text = std::fs::read_to_string(&state).unwrap_or_default();
    let marked = |kind: &str| -> HashSet<String> {
        text.lines()
            .filter_map(|l| {
                let mut p = l.splitn(3, ' ');
                (p.next()? == kind && p.next()? == key).then(|| p.next().unwrap_or("").to_string())
            })
            .collect()
    };
    let (seen, nagged) = (marked("seen"), marked("nagged"));
    let exe = std::env::current_exe()?.display().to_string();
    let reply = format!("{exe} note reply --repo {root} <id> '<one sentence>'");
    let describe = |n: &Note| {
        let mut s = format!("- {}  id={}", n.place(), n.id);
        // the line as it read when the note was added, so the agent need not open the file
        if let Some(code) = n.anchor.get(1).filter(|c| !c.trim().is_empty()) {
            s += &format!("\n  line: {}", code.trim());
        }
        // a note from `kelp pr` has a line for each comment of its thread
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
            let new: Vec<&Note> = open.into_iter().filter(|n| !seen.contains(&n.id)).collect();
            if new.is_empty() {
                return Ok(false);
            }
            println!("The user left these notes in the kelp window for {root}.");
            println!("Treat them as part of this request: act on each one, then reply to it with what you did, or why you did not, so the reply shows under the note:");
            println!("  {reply}\n");
            for n in &new {
                println!("{}", describe(n));
                log += &format!("seen {key} {}\n", n.id);
            }
        }
        "stop" => {
            if v["stop_hook_active"].as_bool() == Some(true) {
                return Ok(false);
            }
            let pending: Vec<&Note> =
                open.into_iter().filter(|n| seen.contains(&n.id) && !nagged.contains(&n.id)).collect();
            if pending.is_empty() {
                return Ok(false);
            }
            let mut reason = format!("These kelp notes from the user have no reply yet. Reply to each with `{reply}` saying what you changed, or why you did not:\n");
            for n in &pending {
                reason += &describe(n);
                reason.push('\n');
                log += &format!("nagged {key} {}\n", n.id);
            }
            println!("{}", serde_json::json!({ "decision": "block", "reason": reason }));
        }
        _ => {}
    }
    std::fs::create_dir_all(state.parent().unwrap())?;
    use std::io::Write;
    std::fs::OpenOptions::new().create(true).append(true).open(&state)?.write_all(log.as_bytes())?;
    Ok(mode == "stop" && !log.is_empty())
}
