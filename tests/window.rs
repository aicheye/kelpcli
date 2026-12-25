//! The window itself, in a pseudo-terminal: keys go in, and the screen and
//! the repository are checked.
use portable_pty::{native_pty_system, Child, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Window {
    dir: PathBuf,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
    keys: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn Child + Send + Sync>,
    _pty: Box<dyn portable_pty::MasterPty + Send>,
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A home folder with a repository `repo` in it.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kelp-window-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    let dir = dir.canonicalize().unwrap();
    std::fs::write(dir.join(".gitconfig"), "[user]\nname = t\nemail = t@t\n[init]\ndefaultBranch = main\n").unwrap();
    git(&dir, &["init", "-q"]);
    dir
}

/// A program run in the repository, without the settings of whoever runs the tests.
fn command(program: &str, home: &std::path::Path) -> Command {
    let mut c = Command::new(program);
    c.current_dir(home.join("repo")).env_clear().env("PATH", std::env::var_os("PATH").unwrap()).env("HOME", home).env("GIT_CONFIG_NOSYSTEM", "1");
    c
}

fn git(home: &std::path::Path, args: &[&str]) -> String {
    let o = command("git", home).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn write(home: &std::path::Path, name: &str, body: &str) {
    std::fs::write(home.join("repo").join(name), body).unwrap();
}

fn commit(home: &std::path::Path) {
    git(home, &["add", "-A"]);
    git(home, &["commit", "-q", "-m", "first"]);
}

impl Window {
    fn open(dir: PathBuf, args: &[&str], env: &[(&str, &str)]) -> Window {
        Self::open_in(dir, "repo", args, env)
    }

    fn open_in(dir: PathBuf, from: &str, args: &[&str], env: &[(&str, &str)]) -> Window {
        let pty = native_pty_system().openpty(PtySize { rows: 36, cols: 120, pixel_width: 0, pixel_height: 0 }).unwrap();
        let mut c = CommandBuilder::new(env!("CARGO_BIN_EXE_kelp"));
        c.env_clear();
        c.args(args);
        c.cwd(dir.join(from));
        for (k, v) in [("PATH", std::env::var("PATH").unwrap().as_str()), ("HOME", dir.to_str().unwrap()), ("TERM", "xterm-256color"), ("GIT_CONFIG_NOSYSTEM", "1")].iter().chain(env) {
            c.env(k, v);
        }
        let child = pty.slave.spawn_command(c).unwrap();
        drop(pty.slave);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(36.try_into().unwrap(), 120.try_into().unwrap(), 0)));
        let raw = Arc::new(Mutex::new(vec![]));
        let keys = Arc::new(Mutex::new(pty.master.take_writer().unwrap()));
        let mut out = pty.master.try_clone_reader().unwrap();
        let (s, r, k) = (screen.clone(), raw.clone(), keys.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                s.lock().unwrap().process(&buf[..n]);
                r.lock().unwrap().extend_from_slice(&buf[..n]);
                // kelp asks what the terminal is and waits for an answer: a plain one
                if buf[..n].windows(3).any(|w| w == b"\x1b[c") {
                    let _ = k.lock().unwrap().write_all(b"\x1b[?62c");
                }
            }
        });
        Window { dir, screen, raw, keys, child, _pty: pty.master }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn wait(&self, what: &str, ok: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !ok(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "no {what}. The screen:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn see(&self, text: &str) {
        self.wait(text, |w| w.text().contains(text));
    }

    fn press(&self, keys: &str) {
        self.keys.lock().unwrap().write_all(keys.as_bytes()).unwrap();
    }

    /// Quits and checks that the terminal is left as it was.
    fn quit(&mut self) {
        self.press("q");
        let start = Instant::now();
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "still open:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status:?}");
        self.wait("end of the mouse reports", |w| w.raw.lock().unwrap().windows(8).any(|b| b == b"\x1b[?1000l"));
        let locks = std::fs::read_dir(self.dir.join(".claude/ide")).map_or(0, |d| d.count());
        assert_eq!(locks, 0, "the lock file is still there");
    }
}

#[test]
fn stages_a_hunk_undoes_it_and_quits() {
    let d = scratch("stage");
    write(&d, "a.txt", "one\ntwo\n");
    commit(&d);
    write(&d, "a.txt", "one\nTWO here\n");
    let mut w = Window::open(d, &[], &[]);
    w.see("TWO here");
    w.press("s");
    w.wait("staged file", |w| git(&w.dir, &["diff", "--cached", "--name-only"]) == "a.txt\n");
    // the bytes 26 are ctrl+z
    w.press("\u{1a}");
    w.wait("undo", |w| git(&w.dir, &["diff", "--cached", "--name-only"]).is_empty());
    w.quit();
}

#[test]
fn the_users_git_settings_do_not_break_the_diff() {
    let d = scratch("settings");
    for (k, v) in [
        ("diff.noprefix", "true"),
        ("diff.external", "false"),
        ("diff.relative", "true"),
        ("diff.renames", "false"),
        ("diff.up.textconv", "tr a-z A-Z <"),
        ("color.ui", "always"),
        ("column.ui", "always"),
        ("log.showSignature", "true"),
        ("apply.whitespace", "error-all"),
    ] {
        git(&d, &["config", k, v]);
    }
    write(&d, ".gitattributes", "*.txt diff=up\n");
    write(&d, "a.txt", "one\ntwo\n");
    commit(&d);
    write(&d, "a.txt", "one\nspaces after  \n");
    let mut w = Window::open(d, &[], &[]);
    w.see("spaces after");
    w.see("first");
    w.press("s");
    w.wait("staged line", |w| git(&w.dir, &["show", ":a.txt"]) == "one\nspaces after  \n");
    w.quit();
}

#[test]
fn staging_one_file_leaves_a_file_its_name_matches() {
    let d = scratch("pattern");
    write(&d, "[id].txt", "one\n");
    write(&d, "i.txt", "one\n");
    commit(&d);
    write(&d, "[id].txt", "changed\n");
    write(&d, "i.txt", "mine\n");
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("mine");
    // g goes to the top, which is the first file; a stages all of it
    w.press("ga");
    w.wait("staged file", |w| !git(&w.dir, &["diff", "--cached", "--name-only"]).is_empty());
    assert_eq!(git(&w.dir, &["diff", "--cached", "--name-only"]), "[id].txt\n");
    w.quit();
}

#[test]
fn a_link_to_a_device_does_not_hang() {
    let d = scratch("device");
    std::os::unix::fs::symlink("/dev/zero", d.join("repo/zero")).unwrap();
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("/dev/zero");
    w.quit();
}

#[test]
fn a_repository_with_sha256_ids_opens() {
    let d = scratch("sha256");
    std::fs::remove_dir_all(d.join("repo/.git")).unwrap();
    git(&d, &["init", "-q", "--object-format=sha256"]);
    write(&d, "a.txt", "one\n");
    commit(&d);
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("first");
    // the newest commit has no parent: it is compared with the empty tree
    w.press("L");
    w.see("Log");
    w.press("\r");
    w.see("a.txt");
    w.quit();
}

#[test]
fn paths_after_the_dashes_count_from_the_folder_kelp_starts_in() {
    let d = scratch("prefix");
    std::fs::create_dir_all(d.join("repo/sub")).unwrap();
    write(&d, "sub/b.txt", "one\n");
    write(&d, "a.txt", "one\n");
    commit(&d);
    write(&d, "sub/b.txt", "inside\n");
    write(&d, "a.txt", "outside\n");
    let mut w = Window::open_in(d, "repo/sub", &["diff", "HEAD", "--", "*.txt"], &[]);
    w.see("inside");
    assert!(!w.text().contains("outside"));
    w.quit();
}

#[test]
fn keys_and_colours_come_from_the_settings() {
    let d = scratch("config");
    write(&d, "a file.txt", "hello\n");
    commit(&d);
    std::fs::create_dir_all(d.join(".config/kelp")).unwrap();
    std::fs::write(d.join(".config/kelp/config.toml"), "[keys]\n\"ctrl+t\" = \"?\"\nz = \"q\"\n[theme]\nadded = \"#010203\"\n[ide]\nenabled = false\n").unwrap();
    write(&d, "a file.txt", "hello\nmore\n");
    let w = Window::open(d, &[], &[]);
    w.see("more");
    w.wait("own colour", |w| w.raw.lock().unwrap().windows(10).any(|b| b == b"38;2;1;2;3"));
    assert!(!w.dir.join(".claude/ide").exists());
    // ctrl+t
    w.press("\u{14}");
    w.see("Push");
    // in a list z is only a letter; after it, z stands for q
    w.press("zzz");
    w.see("zzz");
    w.press("\u{1b}");
    w.wait("closed list", |w| !w.text().contains("zzz"));
    w.press("z");
    w.wait("end", |w| w.raw.lock().unwrap().windows(8).any(|b| b == b"\x1b[?1000l"));
}

#[test]
fn a_mistake_in_the_settings_is_said_and_the_window_still_opens() {
    let d = scratch("mistake");
    write(&d, "a.txt", "hello\n");
    let conf = d.join("mine.toml");
    std::fs::write(&conf, "[theme]\nadded = \"greeen\"\n").unwrap();
    let path = conf.to_str().unwrap().to_string();
    let mut w = Window::open(d, &[], &[("KELP_CONFIG", &path)]);
    w.see("The settings are not used");
    w.see("hello");
    w.quit();
}

#[test]
fn commits_with_a_message_and_pushes() {
    let d = scratch("commit");
    write(&d, "a.txt", "one\n");
    commit(&d);
    git(&d, &["init", "-q", "--bare", "../remote.git"]);
    git(&d, &["remote", "add", "origin", "../remote.git"]);
    git(&d, &["push", "-q", "-u", "origin", "main"]);
    write(&d, "a.txt", "one\nnew line\n");
    write(&d, "left.txt", "not staged\n");
    git(&d, &["add", "a.txt"]);
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("new line");
    w.press("C");
    w.see("tab: description");
    w.press("The subject\tand a body\u{13}");
    w.wait("commit", |w| git(&w.dir, &["log", "-1", "--format=%s|%b"]).trim() == "The subject|and a body");
    assert_eq!(git(&w.dir, &["show", "--name-only", "--format="]), "a.txt\n");
    assert_eq!(git(&w.dir, &["status", "--porcelain"]), "?? left.txt\n");
    w.see("Committed");
    w.press("P");
    w.wait("push", |w| git(&w.dir, &["rev-parse", "main"]) == git(&w.dir, &["--git-dir=../remote.git", "rev-parse", "main"]));
    w.quit();
}

#[test]
fn an_edited_file_is_saved_as_it_was_otherwise() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("edit");
    write(&d, "run.sh", "echo one\r\necho two\r\n");
    std::fs::set_permissions(d.join("repo/run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    commit(&d);
    let mut w = Window::open(d, &["run.sh"], &[]);
    w.see("echo two");
    w.press("ls; ");
    w.see("ls; echo one");
    w.press("\u{13}");
    let file = w.dir.join("repo/run.sh");
    w.wait("saved file", |_| std::fs::read_to_string(&file).unwrap() == "ls; echo one\r\necho two\r\n");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o755);
    // nothing is left beside it
    assert_eq!(std::fs::read_dir(w.dir.join("repo")).unwrap().count(), 2);
    // ctrl+z takes the edit back, and the save writes that
    // (it goes back word by word)
    w.press("\u{1a}\u{1a}");
    w.wait("undone edit", |w| !w.text().contains("ls"));
    w.press("\u{13}");
    w.wait("saved undo", |_| std::fs::read_to_string(&file).unwrap() == "echo one\r\necho two\r\n");
    w.press("\u{1b}");
    w.see("READ");
    w.quit();
}

#[test]
fn staged_changes_are_marked_in_the_editor() {
    let d = scratch("staged-marks");
    write(&d, "a.txt", "one\ntwo\nthree\nfour\n");
    commit(&d);
    write(&d, "a.txt", "one\nTWO\nthree\nfour\n");
    git(&d, &["add", "a.txt"]);
    let mut w = Window::open(d, &[], &[]);
    w.see("TWO");
    w.press("e");
    w.see("1 line changed");
    w.press("\u{1b}");
    w.see("READ");
    w.quit();
    // renamed too: only the changed line is marked, not the whole file
    git(&w.dir, &["mv", "a.txt", "b.txt"]);
    let mut w = Window::open(std::mem::take(&mut w.dir), &["b.txt"], &[]);
    w.see("1 line changed");
    w.press("\u{1b}");
    w.see("READ");
    w.quit();
}

#[test]
fn a_checkpoint_is_restored_and_the_restore_undone() {
    let d = scratch("restore");
    write(&d, "a.txt", "one\n");
    commit(&d);
    write(&d, "a.txt", "mine\n");
    write(&d, "untracked.txt", "mine too\n");
    // the hook that an agent runs at a prompt
    let mut hook = command(env!("CARGO_BIN_EXE_kelp"), &d).args(["hook", "prompt"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
    let input = format!("{{\"session_id\":\"s\",\"cwd\":{:?},\"prompt\":\"break things\"}}", d.join("repo"));
    hook.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    assert!(hook.wait().unwrap().success());
    // what the agent does
    write(&d, "a.txt", "broken\n");
    std::fs::remove_file(d.join("repo/untracked.txt")).unwrap();
    write(&d, "made.txt", "by the agent\n");
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("broken");
    w.press("K");
    w.see("break things");
    // right opens what can be done with the checkpoint
    w.press("\u{1b}[C");
    w.see("Restore files to before this prompt");
    w.press("Restore files\r");
    let read = |w: &Window, f: &str| std::fs::read_to_string(w.dir.join("repo").join(f)).unwrap_or_default();
    w.see("Current files are saved first");
    w.press("\r");
    w.wait("restored files", |w| read(w, "a.txt") == "mine\n" && read(w, "untracked.txt") == "mine too\n" && read(w, "made.txt").is_empty());
    w.see("mine");
    w.press("\u{1a}");
    w.wait("undone restore", |w| read(w, "a.txt") == "broken\n" && read(w, "untracked.txt").is_empty() && read(w, "made.txt") == "by the agent\n");
    w.quit();
}

#[test]
fn a_conflict_is_marked_resolved_and_the_merge_finished() {
    let d = scratch("conflict");
    write(&d, "a.txt", "one\n");
    commit(&d);
    git(&d, &["checkout", "-q", "-b", "other"]);
    write(&d, "a.txt", "theirs\n");
    commit(&d);
    git(&d, &["checkout", "-q", "main"]);
    write(&d, "a.txt", "ours\n");
    commit(&d);
    let _ = command("git", &d).args(["merge", "-q", "other"]).output().unwrap();
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("Merging, 1 conflict");
    write(&w.dir, "a.txt", "both\n");
    w.see("No conflict markers are left");
    w.press("s");
    w.wait("resolved file", |w| git(&w.dir, &["ls-files", "-u"]).is_empty());
    assert_eq!(git(&w.dir, &["show", ":a.txt"]), "both\n");
    w.wait("end of the conflict", |w| !w.text().contains("1 conflict"));
    // the merge has its message already
    w.press("C");
    w.wait("merge commit", |w| git(&w.dir, &["rev-list", "--count", "--merges", "HEAD"]) == "1\n");
    w.quit();
}

#[test]
fn a_tiny_window_and_an_empty_repository_do_not_crash() {
    let d = scratch("tiny");
    let mut w = Window::open(d, &["diff"], &[]);
    std::thread::sleep(Duration::from_millis(500));
    for (rows, cols) in [(1, 1), (2, 5), (3, 10), (5, 200), (4, 20), (60, 20), (36, 120)] {
        w._pty.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).unwrap();
        for keys in ["1", "2", "3", "?", "\u{1b}", "K", "\u{1b}", "C", "\u{1b}", "sadvR+-w"] {
            w.press(keys);
            std::thread::sleep(Duration::from_millis(60));
        }
        assert!(w.child.try_wait().unwrap().is_none(), "it ended at {rows} rows and {cols} columns");
        w.press("\u{1b}");
        std::thread::sleep(Duration::from_millis(100));
    }
    w.quit();
}

fn staged(w: &Window) -> String {
    git(&w.dir, &["diff", "--cached", "--name-status"])
}

#[test]
fn undo_after_a_commit_or_a_change_by_another_program_loses_nothing() {
    let d = scratch("undo");
    write(&d, "a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\n");
    write(&d, "b.txt", "b\n");
    commit(&d);
    write(&d, "a.txt", "1\n2 agent\n3\n4\n5\n6\n7\n8\n9\n");
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("2 agent");
    w.press("a");
    w.wait("staged file", |w| staged(w) == "M\ta.txt\n");
    git(&w.dir, &["commit", "-q", "-m", "second"]);
    w.see("second");
    w.press("\u{1a}");
    w.see("cannot undo it");
    assert_eq!(staged(&w), "");
    // discard, and an agent changes another line before the undo: both stay
    write(&w.dir, "a.txt", "1\n2 again\n3\n4\n5\n6\n7\n8\n9\n");
    w.see("2 again");
    w.press("d");
    w.see("Discard");
    w.press("\r");
    let read = |w: &Window| std::fs::read_to_string(w.dir.join("repo/a.txt")).unwrap();
    w.wait("discarded change", |w| read(w).contains("2 agent"));
    // the message comes once kelp has noted what the discard left behind
    w.see("Discarded changes to");
    write(&w.dir, "a.txt", "1\n2 agent\n3\n4\n5\n6\n7\n8\n9 newer\n");
    w.see("9 newer");
    w.press("\u{1a}");
    w.wait("both changes", |w| read(w) == "1\n2 again\n3\n4\n5\n6\n7\n8\n9 newer\n");
    // the same line changed: it asks, and esc leaves the file
    w.see("2 again");
    w.press("gd");
    w.see("Discard");
    w.press("\r");
    w.wait("discarded change", |w| !read(w).contains("2 again"));
    w.see("Discarded changes to");
    write(&w.dir, "a.txt", "1\n2 other\n3\n4\n5\n6\n7\n8\n9\n");
    w.see("2 other");
    w.press("\u{1a}");
    w.see("lose the newer changes?");
    w.press("\u{1b}");
    w.wait("closed question", |w| !w.text().contains("lose the newer"));
    assert!(read(&w).contains("2 other"));
    w.quit();
}

#[test]
fn undo_in_a_merge_keeps_the_merge() {
    let d = scratch("undomerge");
    write(&d, "a.txt", "one\n");
    commit(&d);
    git(&d, &["checkout", "-q", "-b", "other"]);
    write(&d, "a.txt", "theirs\n");
    write(&d, "n.txt", "new there\n");
    commit(&d);
    git(&d, &["checkout", "-q", "main"]);
    write(&d, "a.txt", "ours\n");
    commit(&d);
    let _ = command("git", &d).args(["merge", "-q", "other"]).output().unwrap();
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("Merging, 1 conflict");
    write(&w.dir, "a.txt", "both\n");
    w.see("No conflict markers are left");
    w.press("gjs");
    w.wait("resolved file", |w| git(&w.dir, &["ls-files", "-u"]).is_empty());
    w.press("\u{1a}");
    w.wait("conflict again", |w| git(&w.dir, &["ls-files", "-u"]).lines().count() == 3);
    assert!(staged(&w).contains("A\tn.txt"), "{}", staged(&w));
    // unstaging everything does not end the merge
    w.press("?");
    w.see("Type a command");
    w.press("Unstage all\r");
    w.wait("nothing staged", |w| staged(w).is_empty());
    assert!(w.dir.join("repo/.git/MERGE_HEAD").exists());
    w.press("\u{1a}");
    w.wait("staged again", |w| staged(w).contains("A\tn.txt"));
    w.quit();
}

#[test]
fn odd_names_and_renames_are_staged_whole() {
    let d = scratch("names");
    std::fs::create_dir_all(d.join("repo/plan b")).unwrap();
    write(&d, "plan b/notes.md", "in the folder\n");
    write(&d, "notes.md", "at the top\n");
    write(&d, "old.txt", "a file to rename\nwith two lines\n");
    commit(&d);
    write(&d, "plan b/notes.md", "changed in the folder\n");
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("changed in the folder");
    write(&w.dir, "notes.md", "mine\n");
    w.see("mine");
    git(&w.dir, &["add", "notes.md"]);
    w.see("Staged 1 file");
    // the last file: the one in the folder
    w.press("Gd");
    w.see("plan b/notes.md?");
    w.press("\r");
    w.wait("discarded change", |w| git(&w.dir, &["diff", "--name-only"]).is_empty());
    assert_eq!(std::fs::read_to_string(w.dir.join("repo/notes.md")).unwrap(), "mine\n");
    git(&w.dir, &["reset", "-q", "--hard"]);
    git(&w.dir, &["mv", "old.txt", "new.txt"]);
    // not only "new.txt", which shows for a moment before git has the new name in its index
    w.see("old.txt → new.txt");
    w.press("ga");
    w.wait("rename unstaged whole", |w| staged(w).is_empty());
    git(&w.dir, &["add", "-A"]);
    git(&w.dir, &["commit", "-q", "-m", "renamed"]);
    // lines of a new file whose name has a tab
    write(&w.dir, "tab\there.txt", "first line\nsecond line\n");
    w.see("second line");
    w.press("gjjvs");
    w.wait("staged line", |w| git(&w.dir, &["diff", "--cached", "--numstat"]).starts_with("1\t0\t"));
    w.quit();
}

#[test]
fn a_file_is_unstaged_before_the_first_commit() {
    let d = scratch("unborn");
    write(&d, "a.txt", "one\n");
    git(&d, &["add", "a.txt"]);
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("Staged 1 file");
    w.press("ga");
    w.wait("unstaged file", |w| git(&w.dir, &["ls-files"]).is_empty());
    w.press("\u{1a}");
    w.wait("staged again", |w| git(&w.dir, &["ls-files"]) == "a.txt\n");
    w.quit();
}

#[test]
fn a_hunk_leaves_the_mode_alone_and_ssh_does_not_ask_in_the_window() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("mode");
    let text = |a: &str, b: &str| format!("{a}\n{}{b}\n", "same\n".repeat(20));
    write(&d, "run.sh", &text("one", "two"));
    commit(&d);
    write(&d, "run.sh", &text("ONE", "TWO"));
    let file = d.join("repo/run.sh");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    // stands for ssh with a key that has a passphrase
    std::fs::write(d.join("ssh"), "#!/bin/sh\nif (echo passphrase? > /dev/tty) 2>/dev/null; then read x < /dev/tty; fi\necho 'git@host: Permission denied (publickey).' >&2\nexit 255\n").unwrap();
    std::fs::set_permissions(d.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&d, &["remote", "add", "origin", "git@host:x.git"]);
    let ssh = d.join("ssh").to_str().unwrap().to_string();
    let mut w = Window::open(d, &["diff"], &[("GIT_SSH", &ssh)]);
    w.see("ONE");
    w.press("gjjd");
    w.see("this hunk");
    w.press("\r");
    w.wait("discarded hunk", |_| std::fs::read_to_string(&file).unwrap() == text("one", "TWO"));
    // git keeps the executable bits; the write bits follow the umask
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o111, 0o111);
    w.press("P");
    w.see("run git fetch once in a terminal");
    assert!(!w.text().contains("passphrase?"));
    w.quit();
}

#[test]
fn undo_stays_in_its_repository() {
    let d = scratch("tworepos");
    write(&d, "a.txt", "one\n");
    commit(&d);
    git(&d, &["clone", "-q", ".", "../second"]);
    write(&d, "a.txt", "work here\n");
    std::fs::write(d.join("second/a.txt"), "work there\n").unwrap();
    let second = d.join("second").to_str().unwrap().to_string();
    let first = d.join("repo").to_str().unwrap().to_string();
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("work here");
    w.press("d");
    w.see("Discard");
    w.press("\r");
    let read = |w: &Window, r: &str| std::fs::read_to_string(w.dir.join(r).join("a.txt")).unwrap();
    w.wait("discarded change", |w| read(w, "repo") == "one\n");
    let go = |w: &Window, to: &str| {
        // ctrl+l on Files asks for a folder
        w.press("1\u{c}");
        w.see("Go to");
        w.press(&"\u{7f}".repeat(200));
        w.press(to);
        w.press("\r");
        std::thread::sleep(Duration::from_millis(500));
        w.press("2");
    };
    go(&w, &second);
    w.see("work there");
    w.press("\u{1a}");
    w.see("Nothing to undo here");
    assert_eq!(read(&w, "second"), "work there\n");
    go(&w, &first);
    w.wait("first repository", |w| w.text().contains("~/repo") && !w.text().contains("work there"));
    w.press("\u{1a}");
    w.wait("undone discard", |w| read(w, "repo") == "work here\n");
    w.quit();
}

#[test]
fn links_submodules_and_hidden_new_files() {
    let d = scratch("kinds");
    write(&d, "file", "text\n");
    commit(&d);
    git(&d, &["init", "-q", "../lib"]);
    git(&d, &["-C", "../lib", "commit", "-q", "--allow-empty", "-m", "one"]);
    git(&d, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../lib", "sub"]);
    git(&d, &["commit", "-q", "-m", "with sub"]);
    git(&d, &["-C", "sub", "commit", "-q", "--allow-empty", "-m", "two"]);
    git(&d, &["config", "status.showUntrackedFiles", "no"]);
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("Subproject commit");
    w.press("Gd");
    w.see("sub is a submodule");
    w.press("s");
    w.wait("staged submodule", |w| staged(w) == "M\tsub\n");
    git(&w.dir, &["commit", "-q", "-m", "moved sub"]);
    // a file becomes a link: both halves are staged together
    std::fs::remove_file(w.dir.join("repo/file")).unwrap();
    std::os::unix::fs::symlink("sub", w.dir.join("repo/file")).unwrap();
    w.see("+ sub");
    w.press("Gs");
    w.wait("staged link", |w| staged(w) == "T\tfile\n");
    git(&w.dir, &["commit", "-q", "-m", "a link"]);
    w.see("No changes");
    write(&w.dir, "new.txt", "only a new file\n");
    w.see("only a new file");
    w.press("C");
    w.see("tab: description");
    w.press("\u{1b}");
    w.wait("closed box", |w| !w.text().contains("tab: description"));
    // a long list in a window one row high or one column wide
    for (rows, cols) in [(1, 120), (36, 1), (4, 120), (36, 20), (4, 20), (36, 120)] {
        w._pty.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        w.press("?");
        std::thread::sleep(Duration::from_millis(400));
        assert!(w.child.try_wait().unwrap().is_none(), "it ended at {rows} rows and {cols} columns");
        w.press("\u{1b}");
        std::thread::sleep(Duration::from_millis(300));
    }
    w.quit();
}

#[test]
fn a_failed_undo_can_be_tried_again_and_the_newest_step_goes_first() {
    let d = scratch("retry");
    write(&d, "i.txt", "one\n");
    write(&d, "j.txt", "a file to rename\n");
    commit(&d);
    write(&d, "i.txt", "two\n");
    write(&d, "zdraft", "precious text\n");
    let mut w = Window::open(d, &["diff"], &[]);
    w.see("precious text");
    let file = w.dir.join("repo/zdraft");
    w.press("Gd");
    w.see("Discard");
    w.press("\r");
    w.wait("discarded file", |_| !file.exists());
    std::fs::create_dir(&file).unwrap();
    w.press("\u{1a}");
    w.see("directory");
    std::fs::remove_dir(&file).unwrap();
    w.press("\u{1a}");
    w.wait("the draft", |_| std::fs::read_to_string(&file).is_ok_and(|t| t == "precious text\n"));
    // git's lock stands for a git command that runs at the same time
    w.see("precious text");
    w.press("ga");
    w.wait("staged file", |w| staged(w) == "M\ti.txt\n");
    let lock = w.dir.join("repo/.git/index.lock");
    std::fs::write(&lock, "").unwrap();
    w.press("\u{1a}");
    w.see("Another git command");
    std::fs::remove_file(&lock).unwrap();
    // a rename in Files is newer than the stage: it is undone first, from Changes too
    w.press("1");
    w.see("j.txt");
    w.press("/j.txt\r");
    std::thread::sleep(Duration::from_millis(300));
    w.press("r");
    w.see("Rename");
    w.press("k\r");
    let at = |w: &Window, f: &str| w.dir.join("repo").join(f).exists();
    w.wait("renamed file", |w| !at(w, "j.txt"));
    w.press("2");
    w.see("Staged 1 file");
    w.press("\u{1a}");
    w.wait("name from before", |w| at(w, "j.txt"));
    assert_eq!(staged(&w), "M\ti.txt\n");
    w.press("\u{1a}");
    w.wait("undone stage", |w| staged(w).is_empty());
    w.quit();
}

#[test]
fn conflicts_are_resolved_from_the_editor_and_when_one_side_deleted_the_file() {
    let d = scratch("sides");
    write(&d, "a.txt", "one\n");
    write(&d, "gone.txt", "one\n");
    commit(&d);
    git(&d, &["checkout", "-q", "-b", "other"]);
    write(&d, "a.txt", "theirs\n");
    write(&d, "gone.txt", "changed there\n");
    commit(&d);
    git(&d, &["checkout", "-q", "main"]);
    write(&d, "a.txt", "ours\n");
    git(&d, &["rm", "-q", "gone.txt"]);
    commit(&d);
    let _ = command("git", &d).args(["merge", "-q", "other"]).output().unwrap();
    write(&d, "a.txt", "ours and theirs\n");
    let mut w = Window::open(d, &[], &[]);
    w.see("Merging, 2 conflicts");
    w.press("2");
    w.see("Deleted or renamed on one side");
    // delete it, and say so
    std::fs::remove_file(w.dir.join("repo/gone.txt")).unwrap();
    w.press("gjs");
    w.wait("resolved deletion", |w| !git(&w.dir, &["ls-files", "-u"]).contains("gone.txt"));
    w.see("1 conflict");
    w.see("No conflict markers are left");
    w.press("gje");
    w.see("ours and theirs");
    w.press("\u{1b}");
    w.see("READ");
    w.press("s");
    w.see("Staged a.txt");
    assert_eq!(git(&w.dir, &["show", ":a.txt"]), "ours and theirs\n");
    assert!(git(&w.dir, &["ls-files", "-u"]).is_empty());
    // ctrl+s from habit in Files leaves it staged
    w.press("1");
    w.see("1 Files");
    std::thread::sleep(Duration::from_millis(300));
    w.press("\u{13}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(git(&w.dir, &["show", ":a.txt"]), "ours and theirs\n");
    // a merge does not go on without changes that are not staged, unless told to
    write(&w.dir, "a.txt", "one more edit\n");
    w.press("2");
    w.see("one more edit");
    // ctrl+s, ctrl+a and ctrl+u
    w.press("\u{13}\u{1}\u{15}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(git(&w.dir, &["show", ":a.txt"]), "ours and theirs\n");
    w.press("C");
    w.see("Continue without these changes?");
    w.press("\u{1b}");
    w.wait("closed question", |w| !w.text().contains("Continue without"));
    assert!(w.dir.join("repo/.git/MERGE_HEAD").exists());
    w.quit();
}

#[test]
fn an_untitled_file_gets_its_name_when_it_is_saved() {
    let d = scratch("untitled");
    write(&d, "taken.txt", "old\n");
    // a file with the stand-in name is not the one being edited
    write(&d, "untitled", "not this\n");
    commit(&d);
    write(&d, "taken.txt", "changed\n");
    let read = |w: &Window, name: &str| std::fs::read_to_string(w.dir.join("repo").join(name)).unwrap_or_default();
    let mut w = Window::open(d, &["edit"], &[]);
    w.see("untitled: ctrl+s names it");
    assert!(!w.text().contains("not this"));
    w.press("hello");
    w.see("hello");
    w.press("\x13");
    w.see("Save as");
    // a name that is taken asks first, and no leaves both as they were
    w.press("taken.txt\r");
    w.see("already exists");
    w.press("\x1b");
    w.wait("end of the question", |w| !w.text().contains("already exists"));
    assert_eq!(read(&w, "taken.txt"), "changed\n");
    w.press("\x13");
    w.see("Save as");
    w.press("new/note.txt\r");
    w.see("Saved note.txt");
    assert_eq!(read(&w, "new/note.txt"), "hello\n");
    // it has its name now, so saving again does not ask
    w.press(" again\x13");
    w.wait("the second save", |w| read(w, "new/note.txt") == "hello again\n");
    assert_eq!(read(&w, "untitled"), "not this\n");
    w.press("\x1b");
    std::thread::sleep(Duration::from_millis(200));
    w.quit();
}

#[test]
fn quitting_an_untitled_file_offers_to_save_it() {
    let d = scratch("untitled-quit");
    let mut w = Window::open(d, &["edit"], &[]);
    w.see("untitled: ctrl+s names it");
    w.press("kept\x11");
    w.see("Save changes to untitled?");
    w.press("\r");
    w.see("Save as");
    w.press("kept.txt\r");
    w.wait("the end", |w| w.dir.join("repo/kept.txt").exists());
    let start = Instant::now();
    while w.child.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(20), "still open:\n{}", w.text());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(w.dir.join("repo/kept.txt")).unwrap(), "kept\n");
}

#[test]
fn edit_takes_a_line_and_a_name_that_is_a_branch() {
    let d = scratch("edit-line");
    write(&d, "a.txt", &(1..=90).map(|n| format!("row {n}\n")).collect::<String>());
    commit(&d);
    let w = Window::open(d, &["+60,3", "a.txt"], &[]);
    w.see("row 60");
    w.press("X\x13");
    w.wait("the edit on line 60", |w| std::fs::read_to_string(w.dir.join("repo/a.txt")).unwrap().contains("\nroXw 60\n"));
    let d = scratch("edit-branch");
    write(&d, "a.txt", "one\n");
    commit(&d);
    let w = Window::open(d, &["edit", "main"], &[]);
    w.see("repo/main");
    w.press("text\x13");
    w.wait("the file main", |w| w.dir.join("repo/main").exists());
}
