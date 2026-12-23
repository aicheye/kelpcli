# kelp

**Terminal workspace: file browser, diff viewer, git client, text editor.**

![Kelp showing a diff, with the changed files and recent commits beside it](docs/diff.png)

## Install

Runs on Linux and macOS. You need git 2.31 and Rust 1.90, or newer.

```sh
cargo install --locked --git https://github.com/aicheye/kelpcli
kelp
```

Press `?` for every key, or use the mouse.

## Browse files

`1` opens your files, with a preview. Rename, move, copy and trash them, and
undo it with `ctrl+z`.

![The file browser, with a preview of a Python file](docs/files.png)

## Review and commit

`2` opens your changes. `s` stages a hunk, `C` commits, `P` pushes.

![The commit box over a diff](docs/commit.png)

## Edit

`e` opens the file, ready to type. Bars mark the lines that changed.

![The editor, with bars beside added and changed lines](docs/editor.png)

## Works with coding agents

Run `kelp setup` to connect Claude Code, Codex, opencode or t3code. Then:

- `c` leaves a note on a line. The agent gets it with your next prompt and
  replies under it.
- `K` shows what each prompt changed, and can restore your files to before it.

![A note on a line of a diff, with the agent's reply under it](docs/note.png)

## More

- [Guide](docs/guide.md): all features, keys and settings
- [Changelog](CHANGELOG.md)

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Contributions are
licensed the same way.
