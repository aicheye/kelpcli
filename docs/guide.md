# Kelp guide

Everything kelp does, in detail. The [README](../README.md) is the short version.

[Install](#install) · [Settings](#settings) · [Use](#use) · [With an agent](#with-an-agent) · [Files](#files) · [Limits](#limits) · [Development](#development) · [License](#license)

## Install

Kelp runs on Linux and macOS. It needs git 2.31 or newer, and Rust 1.90 or
newer to build.

```sh
cargo install --locked --git https://github.com/aicheye/kelpcli
kelp setup
```

From a release, unpack the archive for your computer and put `kelp` in a
folder on your `PATH`. The macOS binaries are not notarized by Apple, so macOS
blocks one that a browser downloaded until you run
`xattr -d com.apple.quarantine kelp` on it.

Some features use other programs when they are there: `gh` for review
comments, and `pdftoppm`, `ffmpeg`, `rsvg-convert`, `unzip`, `tar` and `7z`
for previews.

`kelp setup` adds kelp's hooks to each agent it finds:

| Agent | Where the hooks go |
|---|---|
| Claude Code | `$CLAUDE_CONFIG_DIR/settings.json` (default `~/.claude`) |
| Codex | `$CODEX_HOME/hooks.json` (default `~/.codex`); run `/hooks` in Codex once to trust them |
| opencode | `~/.config/opencode/plugins/kelp.js` |
| t3code | uses the Claude Code and Codex hooks |

Running it again changes nothing, unless the hooks call another kelp binary:
then they are pointed at this one. Name agents to install only those:
`kelp setup codex`. `kelp setup --remove` takes the hooks out again.

Another agent works too if it can run a command when a prompt is sent and
when it stops. Have it run `kelp hook prompt --agent <name>` and `kelp hook
stop --agent <name>` with this JSON on stdin:

```json
{"session_id": "any id", "cwd": "/path/in/the/repository", "prompt": "the prompt"}
```

What `prompt` prints belongs in the agent's context. `stop` prints nothing, or
`{"decision": "block", "reason": "..."}` when the agent should go on with
`reason` as its next prompt.

## Settings

```sh
kelp config init   # writes ~/.config/kelp/config.toml, with every setting in it
kelp config        # checks the file
```

The file sets colours, keys, what the hooks do, how many checkpoints are kept
and whether kelp offers itself to Claude Code's `/ide`. `$KELP_CONFIG` names
another file. A file with a mistake is not used: kelp says what is wrong and
runs with the defaults.

```toml
[keys]
"ctrl+t" = "ctrl+p"    # ctrl+t opens the list of commands too

[theme]
background = "light"
added = "#1a7f37"

[hooks]
checkpoints = false
```

## Use

```sh
kelp              # open here; shows Changes when there are any
kelp main         # changes since a branch or commit
kelp src/app.rs   # edit one file
```

Tabs: `1` Files, `2` Changes. Press `?` for every key.

| Key | Does |
|---|---|
| `s` / `a` | stage or unstage the hunk / the file |
| `v` | select lines; then `s` stages and `d` discards only those lines |
| `d` in a commit or checkpoint | revert that hunk (or the selected lines) in your files |
| `ctrl+z` | undo, on every tab: a stage, discard, revert, restore, note delete, stash drop, file move or edit (`u` works too) |
| `c` | add a note on a line |
| `f` | the file is read: fold it and go to the next one you have not read |
| `R` | only what is new since you read each file, on any tab |
| `+` / `-` | more or fewer lines around the hunk |
| `w` | wrap long lines in the diff, or cut them with `…` (kept for the next run) |
| `K` | checkpoints |
| `H` | history of the file or folder under the cursor, on any tab |
| `b` | in the editor, after `esc`: who last changed each line |
| `C` `P` `U` | commit (or continue a merge or rebase), push, pull |
| `←` `→` | fold a file you have read, or open it; a folded file opens again when it changes |

The editor opens ready to type: `ctrl+s` saves, `ctrl+z` undoes, `ctrl+f`
finds. `esc` stops typing, so the keys above work in the editor too. Then
`enter` types again, `x` closes the file and `esc` goes back with the file
still open. `q` quits kelp, as on the other tabs.

`ctrl+f` starts with the selected text when some is selected. `enter` goes to
the next place, `shift+enter` to the one before. The marks on the matches go
when the box closes, on `esc`, or when you edit the file.

`ctrl+r` replaces a text in the file: it asks for the text, shows how many
places have it, then asks what to put there. With lines selected it replaces
only in those lines. One `ctrl+z` takes the whole replace back.

`alt+click` adds a cursor, and `ctrl+alt+up` or `ctrl+alt+down` adds one on
the next line. Typing, deleting, pasting and the arrow keys then work at
every cursor. `esc` goes back to one cursor.

A bar left of a line marks it as added (green) or changed (yellow) and not
staged yet, and a red foot under a line marks lines removed after it. The
status bar counts them for the file you are in ("1 line added  2 changed
2 removed"); an edited line counts once, as changed. The scrollbar on the right shows the same
marks for the whole file. The preview in Files has both too.

**Reviewing an agent's work.** A folded file counts as read: `f` folds it and
goes to the next one, and the top right says "3 of 12 files read". Kelp
remembers this between runs. When the agent changes a file you have read, the
file opens again and its name says "changed since you read it". `R` then shows
only the lines that are new since you read each file, and files you have not
read in full. `f` works there too. Unfolding a file takes its mark back.

`[more lines]` on a hunk's first row does the same as `+`: ten more lines
above and below. Staging the hunk still stages only its changes.

In the commit box `tab` or `↓` goes to the description below the subject,
where `enter` makes a new line. `ctrl+s` commits from either. A pasted
message is split the same way, and Amend opens with the whole message.

In a diff the name of the file you are in stays on the top row. A click on it goes
to the start of the file, and a click on its arrow folds the file.

Every list and view that is longer than its window has a scrollbar on its
right edge: click or drag it to go there. The git pane and a file's history read 50 commits, and
older ones only when you scroll to the end of the list. While older ones
are left, the list ends in "… scroll for older commits"; a click on that row
reads them too.

After `esc`, `b` shows who last changed each line and how long ago, and the
commit of the cursor's line after it. `b` hides it again, and so does
typing. While it is shown, `H` opens the history on the cursor line's commit.

`H` lists the commits that changed a file or a folder in the pane on the
left, through renames, each with the lines it added and removed. Changes you
have not committed are the first row. The diff shows the commit you are on
as you move. `enter` moves the keys
into the diff, `tab` returns to the list and `esc` goes back to where you
were. `→` on a commit offers the file's changes since that commit, and
restoring the file as it was in it (`ctrl+z` undoes the restore).

Drag the line between two columns to resize them: in Files, right of the git
pane, and between the old and new sides of a diff. The line turns bold under
the mouse, and the widths are kept for the next run.

The pane on the left of Changes lists the staged and changed files with
their added and removed lines, your stashes, and the newest commits under
three headings: "To pull" (`↓`, on the remote and not here yet), "Not pushed"
(`↑`) and "Commits". `tab` moves the keys there: `enter` opens a stash or a
commit, `→` lists what you can do with it. While a commit is open, its whole
message is under the list.

Colours: green is added, red is removed, yellow is changed or not pushed,
cyan comes from the remote, magenta is stashed. Staged has a `✓` and no
colour. The counts at the bottom right are files, of the repository the
folder in Files is in; in the editor they are the lines of the open file.

With the mouse, anything a click acts on gets a lighter background under the
pointer, and the buttons (`[stage]`, `[note]`, `▾`) swap their colours.

The list under `?` has one row per thing. What else you can do with branches,
worktrees, stashes, checkpoints or notes is in that thing's own list: a new
branch is the first row of Branches, "Save a checkpoint now" the first row of
Checkpoints. Two keys that go opposite ways share a row ("Next or previous
hunk"). In the list, as in every text box, `ctrl+backspace` deletes a word.

These are in the list (type a few letters, then enter) and have no key yet:

- **Search in all files**: every line that holds a text, tracked or not.
  Enter opens the file on the match; searching again returns to the same row.
  From the editor it starts with the selected text, or the word the cursor
  is in.
- **Open folder**: the folders kelp was opened in, newest first, then the
  repositories next to them. Type part of a name and press enter to open it
  in this window.
- **Hide or show whitespace changes**: leaves out changes that are only
  spaces or tabs, for a file that was re-indented. Hunks cannot be staged
  while they are hidden; `a` still stages the file.

## With an agent

Each of these goes through the prompt and stop hooks, so it works the same in
every agent.

- **Checkpoints.** Each prompt saves the working tree, untracked files
  included, before the agent starts. `K` lists them: `enter` shows what that
  prompt changed, `→` restores the files to before it. "Rewind" in the list
  under `?` restores to before the last prompt in one step. `ctrl+z` takes a
  restore back. The files as they were are also saved as the checkpoint
  "Your files before the last restore". Kelp stores them under
  `refs/worktree/kelp/checkpoints` and doesn't touch your index, branch or
  stash. Untracked files over 50 MB are left out, and only the newest 200
  checkpoints are kept; both numbers are settings.
- **Notes.** Add a note on a line with `c`. Your next prompt includes it, and
  the agent replies with `kelp note reply`. If the agent tries to stop without
  replying, the stop hook asks it once to reply. Notes move with their line
  when code above them changes, and a note whose line was edited or removed
  says so. `?` then "Notes" lists every note and jumps to one.
- **Selection.** Lines you select with `v`, or in the editor, are added to
  your next prompt, once per selection and up to 200 lines.
- **Status.** While an agent works on a prompt, the status bar says "agent
  working 3 min". When it stops, a toast says how long it took and how many
  files it changed. Nothing opens: `K` shows the changes. An interrupt in
  Claude Code clears the status without a toast.
- **Review comments.** `kelp pr` adds the review threads of this branch's
  pull request on GitHub that are not resolved as notes, one note per
  thread, so the next prompt hands them to the agent. `kelp pr 12` reads
  pull request 12. Running it again adds only new threads. Only comments by
  you and by the owner, members and collaborators of the repository are
  added, because an agent acts on them: `--all` adds everyone's, and the
  setting `pr.trusted` names others, such as a review bot. It needs the
  `gh` command. In kelp it is the first row of the list `?` then "Notes" opens.

Codex runs an agent's commands in a sandbox that cannot write to `.git`. A
reply from there waits in `kelp-<your user id>` in the temporary folder, and
the stop hook or an open window moves it to the notes.

In Claude Code, `/ide` with kelp picked also shares the selection directly.

## Files

All inside the repository's git folder (`.git`, or the worktree's own git
folder):

- `kelp/notes.json`: notes
- `kelp/selection.json`: the current selection, removed when cleared
- `kelp/checkpoint-index`: the index used to build checkpoints
- `kelp/originals/`: the files that the last 10 restores replaced, for undo
- `kelp/agents.json`: which agent sessions are working

Pane sizes, the list of opened folders and what each agent session has seen
are in `~/.local/state/kelp` (or `$XDG_STATE_HOME/kelp`).

## Limits

- On macOS, `ctrl+z` cannot bring a file back from the trash: use Put Back in
  Finder.
- An untracked file over 20 MB is listed without its text.
- An agent gives its hook 30 seconds. With about 1 GB of new untracked files
  the first checkpoint can take longer and is then not saved; ignore such
  files or lower `checkpoints.max_file_mb`.
- `kelp pr` reads the first 100 review threads of a pull request.

## Development

```sh
cargo test                                  # runs the window in a pseudo-terminal too
cargo clippy --all-targets -- -D warnings
```

A tag such as `v0.1.0` that matches the version in `Cargo.toml` builds the
binaries and makes a draft release on GitHub.

## License

Kelp is licensed under either of the [Apache License 2.0](../LICENSE-APACHE) or
the [MIT license](../LICENSE-MIT), at your option. The archives of a release hold
the licenses of the crates it is built with in `THIRD-PARTY-LICENSES.txt`, and
`kelp --licenses` prints those of the syntax definitions.

Unless you say otherwise, what you contribute to kelp is licensed the same
way, without other terms.
