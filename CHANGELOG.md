# Changelog

## 0.2.0 (2026-12-24)

- `kelp edit` opens an untitled file, and saving asks for its name.
- `kelp edit <file>` edits a file even when a branch or command has its name.
- `kelp +12 <file>` opens a file on line 12, and `+12,5` on column 5 too. Programs
  that open your `$EDITOR` on a line do this.
- Each command has its own help, such as `kelp setup --help`.

## 0.1.1 (2026-12-24)

- Staged changes now show in the editor and in the Files preview. A staged file
  said "no changes in this file".

## 0.1.0 (2026-12-23)

First release.
