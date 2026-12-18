//! Whether a coding agent is working in this repository, for the status bar
//! and the toast when it stops. The hooks keep <git dir>/kelp/agents.json:
//! the prompt hook marks its session as working, the stop hook as stopped.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Agent {
    pub session: String,
    pub working: bool,
    /// when the last prompt was sent, and when the agent stopped after it: seconds since 1970
    pub prompt_at: u64,
    pub stop_at: u64,
    /// the checkpoint saved before the prompt
    #[serde(default)]
    pub checkpoint: String,
    /// files that differ from that checkpoint, counted when the agent stopped
    #[serde(default)]
    pub changed: Option<usize>,
    /// the session's log and its size at the prompt. Claude Code runs no
    /// hook when the user interrupts it, and writes the interrupt there.
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub offset: u64,
    /// the user stopped it, so there is nothing to announce
    #[serde(default)]
    pub interrupted: bool,
}

/// A session not heard from for this long is left out: it ended without a stop.
const FORGET: u64 = 24 * 3600;

pub fn file(git_dir: &Path) -> PathBuf {
    git_dir.join("kelp/agents.json")
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn load(file: &Path) -> Vec<Agent> {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Changes the entry of `session`, adding it when it is new.
fn update(file: &Path, session: &str, change: impl FnOnce(&mut Agent)) {
    let mut all = load(file);
    all.retain(|a| a.session == session || a.prompt_at.max(a.stop_at) + FORGET > now());
    if !all.iter().any(|a| a.session == session) {
        all.push(Agent { session: session.into(), ..Default::default() });
    }
    change(all.iter_mut().find(|a| a.session == session).unwrap());
    let _ = std::fs::create_dir_all(file.parent().unwrap_or(file));
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_string_pretty(&all).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(tmp, file);
    }
}

/// The prompt hook: the session works from now on.
pub fn prompt(file: &Path, session: &str, checkpoint: &str, transcript: &str) {
    let offset = std::fs::metadata(transcript).map_or(0, |m| m.len());
    update(file, session, |a| {
        *a = Agent { session: session.into(), working: true, prompt_at: now(), checkpoint: checkpoint.into(), transcript: transcript.into(), offset, ..Default::default() }
    });
}

/// The stop hook: the session stopped, with `changed` files different from before its prompt.
pub fn stop(file: &Path, session: &str, dir: &Path) {
    let cp = load(file).into_iter().find(|a| a.session == session).map(|a| a.checkpoint).unwrap_or_default();
    let changed = if cp.is_empty() { None } else { crate::checkpoints::changed_since(dir, &cp).ok() };
    update(file, session, |a| {
        a.working = false;
        a.stop_at = now();
        a.changed = changed;
    });
}

/// "40 s", "3 min", "2 h 5 min"
pub fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

/// Claude Code's log line for an interrupt: a user message that starts with
/// this text. Inside a tool result the quotes would be escaped.
const INTERRUPT: &str = "\"text\":\"[Request interrupted by user";

/// The window's view of agents.json, read again when the file changes.
#[derive(Default)]
pub struct Watch {
    file: PathBuf,
    agents: Vec<Agent>,
    mtime: Option<SystemTime>,
    /// how far each session's log has been read for an interrupt
    read_to: HashMap<String, u64>,
}

impl Watch {
    /// `notes` is the notes file, which agents.json is next to; empty outside a repository.
    pub fn new(notes: &Path) -> Self {
        let file = if notes.as_os_str().is_empty() { PathBuf::new() } else { notes.with_file_name("agents.json") };
        let mut w = Watch { file, ..Default::default() };
        // sessions that stopped before the window opened are not announced
        w.poll();
        w
    }

    /// Reads the file when it changed. Returns a sentence for each session that stopped since the last call.
    pub fn poll(&mut self) -> Vec<String> {
        if self.file.as_os_str().is_empty() {
            return vec![];
        }
        let working: Vec<Agent> = self.agents.iter().filter(|a| a.working && !a.transcript.is_empty()).cloned().collect();
        for a in working {
            let from = self.read_to.get(&a.session).copied().unwrap_or(a.offset).max(a.offset);
            let (found, to) = interrupt_after(Path::new(&a.transcript), from);
            self.read_to.insert(a.session.clone(), to);
            if found {
                update(&self.file, &a.session, |a| {
                    a.working = false;
                    a.interrupted = true;
                    a.stop_at = now();
                });
                // read the file again even when its time on disk did not move
                self.mtime = None;
            }
        }
        let mtime = std::fs::metadata(&self.file).and_then(|m| m.modified()).ok();
        if mtime == self.mtime {
            return vec![];
        }
        self.mtime = mtime;
        let new = load(&self.file);
        let mut said = vec![];
        for a in new.iter().filter(|a| !a.working && !a.interrupted) {
            if self.agents.iter().any(|o| o.session == a.session && o.working && o.prompt_at == a.prompt_at) {
                said.push(stopped_text(a));
            }
        }
        self.agents = new;
        said
    }

    /// For the status bar while an agent works: "agent working 3 min".
    pub fn status(&self) -> Option<String> {
        let working: Vec<&Agent> = self.agents.iter().filter(|a| a.working).collect();
        match working.as_slice() {
            [] => None,
            [a] => Some(format!("agent working {}", span(now().saturating_sub(a.prompt_at)))),
            many => Some(format!("{} agents working", many.len())),
        }
    }
}

fn stopped_text(a: &Agent) -> String {
    let took = span(a.stop_at.saturating_sub(a.prompt_at));
    match a.changed {
        Some(0) => format!("Agent stopped after {took}. It changed no files"),
        Some(n) => format!("Agent stopped after {took}. It changed {n} file{}: K shows them", if n == 1 { "" } else { "s" }),
        None => format!("Agent stopped after {took}"),
    }
}

/// Whether the log has an interrupt at or after byte `from`, and where to
/// read from the next time: the end of the last whole line.
fn interrupt_after(log: &Path, from: u64) -> (bool, u64) {
    use std::io::{Read, Seek};
    let Ok(mut f) = std::fs::File::open(log) else { return (false, from) };
    let len = f.metadata().map_or(0, |m| m.len());
    if len <= from || f.seek(std::io::SeekFrom::Start(from)).is_err() {
        return (false, from);
    }
    let mut bytes = Vec::new();
    if f.read_to_end(&mut bytes).is_err() {
        return (false, from);
    }
    let whole = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&bytes[..whole]);
    let found = text.lines().any(|l| l.contains(INTERRUPT) && l.contains("\"type\":\"user\""));
    (found, from + whole as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_after_a_prompt_is_said_once_and_an_interrupt_is_not() {
        let d = std::env::temp_dir().join(format!("kelp-agents-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("kelp")).unwrap();
        let file = d.join("kelp/agents.json");
        let log = d.join("log.jsonl");
        // an interrupt from an earlier turn is before the prompt, so it does not count
        let line = |text: &str| format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}\n");
        std::fs::write(&log, line("[Request interrupted by user]")).unwrap();
        prompt(&file, "s1", "", &log.to_string_lossy());
        let mut w = Watch::new(&d.join("kelp/notes.json"));
        assert!(w.status().is_some_and(|s| s.starts_with("agent working")));
        assert!(w.poll().is_empty());
        // the stop hook ran: one sentence, then none
        update(&file, "s1", |a| {
            a.working = false;
            a.stop_at = a.prompt_at + 125;
            a.changed = Some(2);
        });
        w.mtime = None;
        assert_eq!(w.poll(), ["Agent stopped after 2 min. It changed 2 files: K shows them"]);
        w.mtime = None;
        assert!(w.poll().is_empty() && w.status().is_none());
        // a second session is interrupted: its log says so, quoted text in a tool result does not
        prompt(&file, "s2", "", &log.to_string_lossy());
        w.mtime = None;
        w.poll();
        let mut text = std::fs::read_to_string(&log).unwrap();
        text += "{\"type\":\"user\",\"content\":\"grep: \\\"text\\\":\\\"[Request interrupted by user\"}\n";
        std::fs::write(&log, &text).unwrap();
        w.poll();
        assert!(w.status().is_some());
        std::fs::write(&log, text + &line("[Request interrupted by user for tool use]")).unwrap();
        assert!(w.poll().is_empty());
        assert!(w.status().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn spans_read_in_the_largest_two_units() {
        assert_eq!([span(40), span(185), span(7500)], ["40 s", "3 min", "2 h 5 min"]);
    }
}
