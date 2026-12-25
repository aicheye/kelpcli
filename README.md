# kelp

Terminal workspace for humans and agents: file browser, diff viewer, git client, text editor.

![Kelp showing a diff, with the changed files and recent commits beside it](docs/diff.png)

## Install

Kelp runs on Linux and macOS.

1. Check that you have [git](https://git-scm.com/downloads) 2.31 or newer, and
   [Rust](https://rustup.rs) 1.90 or newer:

   ```sh
   git --version
   cargo --version
   ```

2. Install kelp:

   ```sh
   cargo install --locked kelpcli
   ```

3. Run it in any project:

   ```sh
   kelp
   ```

Press `?` for every key, or use the mouse.

| Later | Run |
|---|---|
| update | the command in step 2 again |
| uninstall | `kelp setup --remove`, then `cargo uninstall kelpcli` |

Without Rust, download a binary from the
[latest release](https://github.com/aicheye/kelpcli/releases/latest), unpack it,
and move `kelp` to a folder on your `PATH`.

If your shell cannot find `kelp`, add `~/.cargo/bin` to your `PATH`. Some previews
need [other programs](docs/guide.md#files).

## Browse files

`1` opens your files, with a preview. Rename, move, copy and trash them, and
undo it with `ctrl+z`.

![The file browser, with a preview of a Python file](docs/files.png)

## Review and commit

`2` opens your changes. `s` stages a hunk, `C` commits, `P` pushes.

![The commit box over a diff](docs/commit.png)

## Edit

`e` opens the file, ready to type. Bars mark the lines that changed.

From the shell, `kelp notes.md` edits one file, and `kelp edit` starts an untitled
one. To make kelp [your default editor](docs/guide.md#default-editor), set `EDITOR=kelp`.

![The editor, with bars beside added and changed lines](docs/editor.png)

## Works with coding agents

Run `kelp setup` to connect Claude Code, Codex, opencode or t3code. Then:

- `c` leaves a note on a line. The agent gets it with your next prompt and
  replies under it.
- `K` shows what each prompt changed, and can restore your files to before it.

![A note on a line of a diff, with the agent's reply under it](docs/note.png)

## Develop

```sh
git clone https://github.com/aicheye/kelpcli
cd kelpcli
cargo run                  # run your version here
cargo run -- ~/project     # or in another folder
```

Before you open a pull request, run what CI runs:

```sh
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

| To change | Look in |
|---|---|
| Files | `src/files.rs`, `src/browse.rs`, `src/preview.rs` |
| Changes | `src/changes.rs`, `src/diff.rs` |
| the editor | `src/edit.rs` |
| git commands | `src/git.rs` |
| what a key or command does | `src/actions.rs` |
| agents | `src/setup.rs`, `src/cli.rs`, `src/notes.rs`, `src/checkpoints.rs` |
| settings | `src/config.rs`, `assets/config.toml` |
| tests | `tests/cli.rs` for commands, `tests/window.rs` for the window |

Commit titles follow [Conventional Commits](https://www.conventionalcommits.org),
such as `fix(editor): keep the cursor in place`.

To release, add the version to `CHANGELOG.md`, then push a signed tag that matches
the version in `Cargo.toml`, such as `git tag -s v0.1.0 -m v0.1.0`.
GitHub then builds the binaries into a draft release, with the changelog as its text.
Publishing that draft also publishes the crate to crates.io, unless it is a pre-release.
The README there leaves out this section.

## More

- [Guide](docs/guide.md): all features, keys and settings
- [Changelog](CHANGELOG.md)

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Contributions are
licensed the same way.
