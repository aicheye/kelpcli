//! Git commands that take a while (push, pull, merge, commit) run on a
//! thread so the window stays usable; the result comes back as one line.
use std::process::Command;
use std::sync::mpsc::{channel, Receiver};

pub struct Job {
    /// what the status line shows while it runs, e.g. "Pushing"
    pub label: String,
    rx: Receiver<Result<String, String>>,
}

impl Job {
    /// Starts `git args`. Git may not prompt or open an editor, so it fails
    /// with a message instead of waiting for input that cannot come.
    pub fn git(label: &str, args: &[&str]) -> Job {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let out = Command::new("git")
                .args(&args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_EDITOR", "true")
                .output();
            let res = match out {
                Ok(o) => {
                    let text = format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
                    if o.status.success() {
                        Ok(summary(&text, false))
                    } else {
                        Err(summary(&text, true))
                    }
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(res);
        });
        Job { label: label.into(), rx }
    }

    /// The result, once the command has finished.
    pub fn done(&self) -> Option<Result<String, String>> {
        self.rx.try_recv().ok()
    }
}

/// One line from git's output: the first error or hint on failure, the
/// last line otherwise.
fn summary(text: &str, failed: bool) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let pick = if failed {
        lines.iter().find(|l| l.starts_with("error:") || l.starts_with("fatal:") || l.starts_with("CONFLICT") || l.starts_with("hint:"))
    } else {
        None
    };
    // a commit's first line names it: "[main 7b2a7f2] message"
    let named = if failed { None } else { lines.iter().find(|l| l.starts_with('[')) };
    pick.or(named).or(lines.last()).map_or(String::new(), |l| l.to_string())
}
