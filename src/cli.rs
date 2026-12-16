//! `cuvie note ...` for agents and `cuvie hook prompt|stop` for Claude Code.
use crate::notes::{git_dir, Note, Store};
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage:
  cuvie note list [--open] [--json]
  cuvie note add <file>:<line> [--old] <text>
  cuvie note reply <id> <text>
  cuvie note rm <id>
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
            let note = Note {
                id: String::new(),
                file: file.into(),
                side: side.into(),
                line: line.parse().context("line must be a number")?,
                body: text.join(" "),
                author,
                parent: None,
            };
            println!("{}", store.add(note)?);
        }
        ["reply", id, text @ ..] if !text.is_empty() => println!("{}", store.reply(id, &author, &text.join(" "))?),
        ["rm", id] => store.remove(id)?,
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

fn state_file(session: &str) -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    base.join("cuvie").join(session)
}

/// Claude Code hook. `prompt` prints user notes this session has not seen;
/// `stop` blocks the stop once per seen note that still has no reply.
pub fn hook(mode: &str) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let v: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let (Some(sid), Some(cwd)) = (v["session_id"].as_str(), v["cwd"].as_str()) else { return Ok(()) };
    let Ok(gd) = git_dir(Path::new(cwd)) else { return Ok(()) };
    if !gd.join("cuvie/notes.json").exists() {
        return Ok(());
    }
    let store = Store::open(Path::new(cwd))?;
    let root = gd.parent().unwrap_or(&gd).display().to_string();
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
        let mut s = format!("- {}  id={}\n  note: {}", n.place(), n.id, n.body);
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
                return Ok(());
            }
            println!("The user left these notes in the cuvie window for {root}.");
            println!("Treat them as part of this request: act on each one, then reply to it with what you did, or why you did not, so the reply shows under the note:");
            println!("  {reply}\n");
            for n in &new {
                println!("{}", describe(n));
                log += &format!("seen {key} {}\n", n.id);
            }
        }
        "stop" => {
            if v["stop_hook_active"].as_bool() == Some(true) {
                return Ok(());
            }
            let pending: Vec<&Note> =
                open.into_iter().filter(|n| seen.contains(&n.id) && !nagged.contains(&n.id)).collect();
            if pending.is_empty() {
                return Ok(());
            }
            let mut reason = format!("These cuvie notes from the user have no reply yet. Reply to each with `{reply}` saying what you changed, or why you did not:\n");
            for n in &pending {
                reason += &describe(n);
                reason.push('\n');
                log += &format!("nagged {key} {}\n", n.id);
            }
            println!("{}", serde_json::json!({ "decision": "block", "reason": reason }));
        }
        _ => bail!("usage: cuvie hook prompt|stop"),
    }
    std::fs::create_dir_all(state.parent().unwrap())?;
    use std::io::Write;
    std::fs::OpenOptions::new().create(true).append(true).open(&state)?.write_all(log.as_bytes())?;
    Ok(())
}
