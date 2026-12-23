# kelp

**See what your coding agent changed, ask about it, and undo it, in one terminal window.**

![A diff in kelp, with a note on a line and the agent's reply under it](docs/review.png)

Works with Claude Code, Codex, opencode and t3code, on Linux and macOS.

## Install

You need git 2.31 and Rust 1.90, or newer.

```sh
cargo install --locked --git https://github.com/aicheye/kelpcli
kelp setup   # connects kelp to your agents
kelp         # run it in any repository
```

In Codex, run `/hooks` once to trust kelp.

## Ask about a line

Press `c` on a line and type. The agent gets your note with your next prompt,
and its reply shows up under the line, as in the picture above.

## Go back to before a prompt

Kelp saves your files each time you send a prompt. Press `K` to see what each
one changed, or to restore the files to before it.

![The list of checkpoints, one for each prompt](docs/checkpoints.png)

## Fix it yourself

Press `e` to edit the file. The bars mark the lines that changed.

![The editor, with bars beside added and changed lines](docs/editor.png)

## Keys

| Key | Does |
|---|---|
| `?` | show every key |
| `1` `2` | your files, your changes |
| `s` `a` | stage the hunk, the whole file |
| `d` | discard the hunk |
| `C` `P` `U` | commit, push, pull |
| `ctrl+z` | undo |
| `q` | quit |

The mouse works too.

## More

- [Guide](docs/guide.md): every feature, settings, other agents and limits
- [Changelog](CHANGELOG.md)

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Contributions are
licensed the same way.
