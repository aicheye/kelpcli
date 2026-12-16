# kelp

Browse files, review changes and edit them in one terminal window, next to a
coding agent (Claude Code, Codex, opencode or t3code).

## Install

```sh
cargo install --path .
kelp setup
```

`kelp setup` adds kelp's hooks to each agent it finds:

| Agent | Where the hooks go |
|---|---|
| Claude Code | `~/.claude/settings.json` |
| Codex | `$CODEX_HOME/hooks.json` (default `~/.codex`); run `/hooks` in Codex once to trust them |
| opencode | `~/.config/opencode/plugins/kelp.js` |
| t3code | uses the Claude Code and Codex hooks |

Running it again changes nothing. Name agents to install only those:
`kelp setup codex`.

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
| `u` | undo the last stage, discard or revert |
| `c` | add a note on a line |
| `K` | checkpoints |
| `C` `P` `U` | commit, push, pull |

## With an agent

Each of these goes through the prompt and stop hooks, so it works the same in
every agent.

- **Checkpoints.** Each prompt saves the working tree, untracked files
  included, before the agent starts. `K` lists them: open one to see what that
  prompt changed, or restore it. Kelp stores them under
  `refs/worktree/kelp/checkpoints` and doesn't touch your index, branch or
  stash. Untracked files over 50 MB are left out, and only the newest 200
  checkpoints are kept.
- **Notes.** Add a note on a line with `c`. Your next prompt includes it, and
  the agent replies with `kelp note reply`. If the agent tries to stop without
  replying, the stop hook asks it once to reply. Notes move with their line
  when code above them changes.
- **Selection.** Lines you select with `v`, or in the editor, are added to
  your next prompt, once per selection and up to 200 lines.

In Claude Code, `/ide` with kelp picked also shares the selection directly.

## Files

All inside the repository's git folder (`.git`, or the worktree's own git
folder):

- `kelp/notes.json`: notes
- `kelp/selection.json`: the current selection, removed when cleared
- `kelp/checkpoint-index`: the index used to build checkpoints
