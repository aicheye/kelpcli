//! Commands that take a while (push, pull, merge, commit, reading a pull
//! request) run on a thread so the window stays usable; the result comes
//! back as one line.
use std::process::Command;
use std::sync::mpsc::{channel, Receiver};

pub struct Job {
    /// what the status line shows while it runs, e.g. "Pushing"
    pub label: String,
    rx: Receiver<Result<String, String>>,
    /// git's output on success says nothing useful, so it is left out
    quiet: bool,
}

impl Job {
    /// Starts `git args`. Git may not prompt or open an editor, so it fails
    /// with a message instead of waiting for input that cannot come.
    pub fn git(label: &str, args: &[&str]) -> Job {
        Self::run(label, "git", args)
    }

    /// Starts `program args`, for a command that is not git: `kelp pr`.
    pub fn run(label: &str, program: &str, args: &[&str]) -> Job {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let program = program.to_string();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut cmd = if program == "git" { crate::git::cmd() } else { Command::new(program) };
            // without a terminal of its own, ssh fails with a message; it would
            // otherwise ask for a passphrase in the middle of the window
            unsafe {
                std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                    let _ = rustix::process::setsid();
                    Ok(())
                });
            }
            let out = cmd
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
        Job { label: label.into(), rx, quiet: false }
    }

    /// Leaves git's output out of the success message.
    pub fn quiet(mut self) -> Job {
        self.quiet = true;
        self
    }

    /// The result, once the command has finished.
    pub fn done(&self) -> Option<Result<String, String>> {
        let res = self.rx.try_recv().ok()?;
        Some(if self.quiet { res.map(|_| String::new()) } else { res })
    }
}

/// One line from git's output: the first error on failure (else the first
/// hint), the last line otherwise.
fn summary(text: &str, failed: bool) -> String {
    let at = |test: &dyn Fn(&str) -> bool| text.lines().position(|l| test(l.trim()));
    let last = text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()).map(|(i, _)| i).last();
    if failed {
        // kelp's own commands start their error with a capital
        let text = &text.replace("\nError: ", "\nerror: ");
        // git's own error after these says only that it could not read from the remote
        if let Some(l) = text.lines().find(|l| l.contains("Host key verification failed") || l.contains("Permission denied (")) {
            return format!("ssh: {}. If it needs an answer, such as a passphrase, run git fetch once in a terminal", l.trim().trim_end_matches('.'));
        }
        let line = crate::git::error_line(text).or(at(&|l| l.starts_with("hint:"))).or(last);
        return line.map_or(String::new(), |i| crate::git::sentence(text, i));
    }
    // git exits 0 when changes it stashed for a pull do not go back cleanly
    let clash = at(&|l| l.contains("resulted in conflicts"));
    // a finished rebase says so on its last line; the lines before it name single commits
    let rebased = at(&|l| l.starts_with("Successfully rebased"));
    // a commit's first line names it: "[main 7b2a7f2] message"
    let line = clash.or(rebased).or(at(&|l| l.starts_with('['))).or(last).and_then(|i| text.lines().nth(i)).unwrap_or("");
    // git pads its columns: "f00434e..4e80538  main       -> origin/main"
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}
