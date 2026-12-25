# Kelp guide

Only remember one key: `?`. It lists everything you can do where you are,
with the key for it. Type a few letters to filter the list, or to find a file by
name, then press `enter`. While you type in the editor, use `ctrl+p` instead.

![The command list over a diff](commands.png)

| I want to | Go to |
|---|---|
| find, move or preview files | [Files](#files) |
| read and stage changes | [Changes](#changes) |
| commit, push, switch branches | [Git](#git) |
| see who changed what, and when | [History](#history) |
| edit | [Editor](#editor) |
| work with a coding agent | [Agents](#agents) |
| change colours, keys or limits | [Settings](#settings) |
| fix a problem | [Troubleshooting](#troubleshooting) |

## Start

| Command | Opens |
|---|---|
| `kelp` | this folder, on your changes if there are any |
| `kelp src` | a folder |
| `kelp src/app.rs` | one file, to edit; a new name is made when you save |
| `kelp edit` | an untitled file; saving asks for its name |
| `kelp +12 src/app.rs` | one file, on line 12 |
| `kelp main` | the changes since a branch or commit |

These work everywhere:

| Key | Does |
|---|---|
| `1` `2` `3` | Files, Changes, the open file |
| `ctrl+z` | undo |
| `esc` | back; in Files, up a folder |
| `q` | quit |

In the editor, press `esc` once before `1`, `2`, `3` or `q`. Otherwise you type them.

The mouse works too: click anything that lights up, and drag the line between
two columns to resize them.

## Files

![The file browser](files.png)

| Key | Does |
|---|---|
| `enter` / `esc` | open / go up a folder |
| `/` | filter this folder |
| `v` | select several |
| `y` `x` `p` | copy, cut, paste |
| `r` `a` `d` | rename, new, move to trash |
| `e` | edit |
| `o` | open in the default app |
| `.` | show hidden files |

Under `?`, **Search in all files** finds text anywhere in the folder, and
**Open folder** switches to another project.

Some previews need another program:

| Preview | Needs |
|---|---|
| PDF | `pdftoppm` |
| video | `ffmpeg` |
| SVG | `rsvg-convert` |
| archives and office files | `unzip`, `tar`, `7z` |

## Changes

![A diff, with the changed files and commits beside it](diff.png)

**Move**

| Key | Goes to |
|---|---|
| `]` `[` | next, previous hunk |
| `}` `{` | next, previous file |
| `tab` | the list on the left, and back |
| `/` | text in the diff |

**Stage**

| Key | Does |
|---|---|
| `s` | stage or unstage the hunk |
| `a` | stage or unstage the file |
| `d` | discard the hunk |
| `v`, then `s` or `d` | only the lines you select |

**See more or less**

| Key | Does |
|---|---|
| `+` `-` | more or fewer lines around the hunk |
| `w` | wrap long lines |
| `←` `→` | fold, unfold the file |

**Layout** under `?` has two columns, and can hide changes that are only spaces.
While those are hidden you can stage whole files, not hunks.

### Keep track of a long review

1. Press `f` when you have read a file. It folds, and you go to the next one.
2. If the file changes later, it opens again and says so.
3. Press `R` to see only what is new since you read it.

Kelp remembers this after you quit.

## Git

![The commit box](commit.png)

| Key | Does |
|---|---|
| `A` | stage all |
| `C` | commit, or continue a merge or rebase |
| `P` `U` `F` | push, pull, fetch |
| `B` | branches: switch, new, merge, delete |
| `S` | stash your changes |
| `W` | worktrees |
| `L` | log |

In the commit box, `tab` goes to the description and `ctrl+s` commits.

In the list on the left, `enter` opens a commit or stash, and `→` shows what
you can do with it.

**What the colours mean**

| Colour | Means |
|---|---|
| green | added |
| red | removed |
| yellow | changed, or not pushed yet |
| cyan | on the remote, not here yet |
| magenta | stashed |
| `✓` | staged |

## History

![The commits that changed one file](history.png)

| Key | Does |
|---|---|
| `H` | list the commits that changed this file or folder |
| `↑` `↓` | step through them |
| `→` | compare with a commit, or bring that version back |
| `d` in a commit | undo that hunk in your files |
| `esc`, then `b` in the editor | show who last changed each line |

## Editor

![The editor](editor.png)

Start typing: there are no modes to learn.

| Key | Does |
|---|---|
| `ctrl+s` | save |
| `ctrl+f` | find; `enter` for the next match, `shift+enter` for the one before |
| `ctrl+r` | replace, in the file or the selected lines |
| `ctrl+g` | go to a line |
| `alt+click`, `ctrl+alt+↑` `↓` | add a cursor; `esc` goes back to one |
| `esc`, then `x` | close the file |

After `esc`, kelp's other keys work here too. Press `enter` to type again.

### Default editor

Add these to your shell's settings, such as `~/.zshrc`:

```sh
export EDITOR=kelp       # git and other programs open files in kelp
alias edit='kelp edit'   # edit notes.md, or edit for an untitled file
```

`ctrl+q` quits. With unsaved text, it asks whether to save first.

`sudoedit` opens a temporary copy of a file. On Linux, kelp shows the real path.
The real file changes when you quit, not when you save.

### Change marks

**Bars beside the lines:** green is added, yellow is changed, and a red foot
means lines below were removed. The scrollbar shows the same for the whole file.

## Agents

```sh
kelp setup            # connect every agent it finds
kelp setup codex      # only this one
kelp setup --remove   # disconnect
```

In Codex, also run `/hooks` once to trust kelp.

### Ask about a line

![A note with the agent's reply](note.png)

1. Press `c` on a line and type your note.
2. Send your next prompt. The agent gets the note with it.
3. The reply shows up under your note.

You can also select lines with `v`. They go with your next prompt.

### Go back to before a prompt

![The checkpoints, one for each prompt](checkpoints.png)

Kelp saves your files each time you send a prompt. Press `K`, then:

| Key | Does |
|---|---|
| `enter` | show what that prompt changed |
| `→` | restore your files to before it |

`ctrl+z` takes a restore back. Your branch, staged files and stashes are not
touched.

### Hand over review comments

`kelp pr` turns the open review comments of your GitHub pull request into
notes, so the agent gets them with your next prompt. It needs `gh`.

| Command | Adds comments from |
|---|---|
| `kelp pr` | this branch's pull request |
| `kelp pr 12` | pull request 12 |
| `kelp pr --all` | strangers too |

Without `--all`, only comments by you and people of the repository are added,
because the agent acts on what they say.

<details>
<summary>Connect another agent</summary>

Your agent must be able to run a command when you send a prompt and when it
stops:

| When | Run |
|---|---|
| you send a prompt | `kelp hook prompt --agent <name>` |
| it stops | `kelp hook stop --agent <name>` |

Give both this JSON on stdin:

```json
{"session_id": "any id", "cwd": "/path/in/the/repository", "prompt": "the prompt"}
```

- Add what `prompt` prints to the agent's context.
- If `stop` prints `{"decision": "block", "reason": "..."}`, send `reason` to
  the agent as its next prompt. A note is still waiting for a reply.

</details>

## Settings

```sh
kelp config init   # write ~/.config/kelp/config.toml, with every setting in it
kelp config        # check it for mistakes
```

For example:

```toml
[theme]
background = "light"

[keys]
"ctrl+t" = "ctrl+p"    # ctrl+t opens the command list too

[hooks]
checkpoints = false    # do not save files at each prompt
```

If the file has a mistake, kelp says what it is and uses the defaults.

## Troubleshooting

| Problem | Do this |
|---|---|
| macOS blocks a downloaded `kelp` | run `xattr -d com.apple.quarantine kelp` |
| Codex never sees your notes | run `/hooks` in Codex and trust kelp |
| `ctrl+z` does not bring back a trashed file on macOS | use Put Back in Finder |
| a file is missing from a checkpoint | untracked files over 50 MB are left out: raise `checkpoints.max_file_mb` |
| an old checkpoint is gone | the newest 200 are kept: raise `checkpoints.keep` |
| the first checkpoint is not saved | about 1 GB of new files can take too long: ignore them in git, or lower `checkpoints.max_file_mb` |
| an untracked file shows no text | it is over 20 MB |
| `kelp pr` misses comments | it reads the first 100 threads |

<details>
<summary>Where kelp keeps its data</summary>

| What | Where |
|---|---|
| settings | `~/.config/kelp/config.toml`, or `$KELP_CONFIG` |
| notes, selection, files kept for undo | `kelp/` in the repository's git folder |
| checkpoints | `refs/worktree/kelp/checkpoints` in git |
| column sizes, recent folders | `~/.local/state/kelp`, or `$XDG_STATE_HOME/kelp` |
| replies from Codex's sandbox, until kelp collects them | `kelp-<your user id>` in the temporary folder |

`kelp setup` adds its hooks to:

| Agent | File |
|---|---|
| Claude Code, t3code | `$CLAUDE_CONFIG_DIR/settings.json` (default `~/.claude`) |
| Codex, t3code | `$CODEX_HOME/hooks.json` (default `~/.codex`) |
| opencode | `~/.config/opencode/plugins/kelp.js` |

</details>

To work on kelp itself, see [Develop](../README.md#develop).
