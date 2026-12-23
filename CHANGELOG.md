# Changelog

## 0.1.0 (not released yet)

The first release.

- `config.toml`: colours, keys, what the hooks do, checkpoint limits and the
  `/ide` connection. `kelp config init` writes one.
- Kelp builds on macOS.
- Any agent can use the hooks: `kelp hook prompt --agent <name>`. Replies show
  the name of the agent that wrote them. **Run `kelp setup` again** to update
  hooks from an earlier build; in Codex, then run `/hooks` once.
- The selection and the scrollbar are readable on a light background.
- Kelp works whatever the user's git settings or language are, in
  repositories with SHA-256 ids, with a `$CLAUDE_CONFIG_DIR`, and publishes to
  the remote there is when none is called origin.

- `kelp pr` adds only comments by you and by people of the repository, because
  an agent acts on them. `--all` adds the rest, and `pr.trusted` names others.

Fixed:

- A crash or a full disk while the editor saves no longer cuts the file short.
- An agent in Codex's sandbox could not reply to a note.
- Restoring a checkpoint could delete or overwrite files that checkpoints leave
  out: a large one, one in a nested repository, or, on `ctrl+z`, an ignored one.
- Two agents starting together in a large repository could both lose their
  checkpoint.
- `ctrl+z` could overwrite work: in another repository or worktree, after a
  commit, during a merge, in a sparse checkout, or when the file had changed
  since. It now merges the two changes, asks, or says why it cannot.
- `s` in Files or the editor dropped the resolution of a conflict, and a
  conflict over a file that one side deleted was not shown.
- "Unstage all" ended a merge in progress, and unstaging a renamed file left
  half of it staged.
- Discarding a change to `plan b/notes.md` changed `notes.md`.
- Unstaging works before the first commit, a hunk no longer takes a change of
  the file's mode with it, and a branch made from `origin/main` can be pushed.
- An ssh question, such as for a passphrase, no longer hangs the window.
- What a reviewer added on GitHub after the agent's reply never reached it.
- In opencode, kelp's reminder about a note counted as a prompt, so "Rewind"
  went back to after the agent's work.
- `kelp setup` wrote over a settings file it could not read.
- Notes and replies written at the same moment by two processes could be lost.
- Notes were sent again with every prompt in a folder with a space in its path,
  and a new note was not sent when it got the id of a deleted one.
- Staging `[id].txt` also staged `i.txt`.
- An untracked link to a device, such as `/dev/zero`, filled the memory.
- Checkpoints failed without a git name and address, next to a nested
  repository without commits, when two agents started together, and for good
  after a hook was killed halfway.
- Paths after `kelp diff --` count from the current folder.
- The files that hold the `/ide` token can be read only by their owner.
- `kelp note list` does not pass control characters on to the terminal.
