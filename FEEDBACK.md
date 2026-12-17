# kelp feedback log

Found 2026-12-16 on 3447f93 by using kelp as the user and as the agent. All
33 valid items are fixed in the working tree. Each line says what kelp does
now. Item 25 was my mistake and is struck out.

Checked in tmux at 120x36 and 80x24 in scratch repositories, plus
`cargo test` (18 pass) and `cargo clippy` (no warnings).

Not tested: macOS, Codex, opencode, Claude Code's own `/ide` client (round 4
used a test client that speaks the same protocol), terminals other than tmux
(round 4 used a scripted pseudo-terminal), tmux with `allow-passthrough on`.

A second round (items 35 to 46, at the end) covered what the first left out:
terminals down to 2x2, two windows on one repository, pull and publish
against a remote, worktrees, a 2858-line diff, and the Files and Editor tabs.

A fifth round (items 61 to 84) covered a repository with no commits, files
that are not UTF-8, wide and control characters, links and file modes, 2200
changed files, and a 100,000-line file in the editor. Items 74 to 84 come
from a second reader's review of the whole diff.

A fourth round (items 56 to 60) covered a live IDE connection, kelp outside
tmux, restarts, and renamed or oddly named files.

A third round (items 47 to 55) covered merge and rebase conflicts, staging
single lines in files with CRLF endings or no final line break, a 370 KB
single-line file, the stash, log and commit menus, the agent hooks, and the
mouse.

## Fix first

1. **Saving over a change made on disk.** A toast says the file changed while
   it has unsaved edits. Save then asks: cancel, save my edits over the file,
   or load the file from disk. A file removed on disk keeps its text in the
   editor and counts as unsaved.
2. **Changes cursor kept its row number.** The cursor and the selection stay
   on their line when rows are added or removed. After `s` the cursor is on the
   next hunk of the same section, then the next file. The git pane selection
   follows its file or commit the same way.
3. **Enter on an empty commit message.** The prompt stays open and a toast
   says to type a message or press esc. Same for branch names.
4. **Click on "Back to working tree".** It goes back to the working tree. It
   opens the commit prompt only when the box is the commit box.
5. **Killed kelp left its lock file.** SIGTERM, SIGHUP and a closed terminal
   remove `~/.claude/ide/<port>.lock` and kelp's `selection.json`, and no
   process stays behind. The stale-lock check uses `kill -0` where there is no
   `/proc`.

## Changes tab

6. **Left column line numbers.** The old side shows old-file numbers.
7. **Change past the column edge.** A row shifts left so its first changed
   word shows, both sides alike. `…` marks code cut at either end. A sideways
   wheel scrolls the code.
8. **Git pane focus.** Tab selects the row of the file the diff is on. With
   the keys in the pane only the cursor row is filled; a `▎` marks the diff's
   file. Headings can no longer hold the selection.
9. **Header and status text.** The history count is gone. During a merge the
   status bar shows the conflict count and the commit box says "Fix the
   conflicts first". The commit box picks the longest label that fits. A
   renamed file shows `old → new`.
10. **Checkpoints.** A long prompt is cut with `…` two columns before the
    time. The restore question fits 80 columns. The header names the
    checkpoint while its menu is open. Menu wording: "Show what this prompt
    changed", "Show every change from this prompt until now".

## Notes

11. **`kelp note add` checks its place.** A missing file or a line outside
    the file is an error. Paths may be absolute or count from the current
    folder.
12. **Notes outside the hunks.** The box says "on line N" and is drawn once
    for a file that is both staged and changed.
13. **Note on a line that was edited or removed.** The box says "line changed
    since".
14. **Deleting a note.** `u` brings it back with its replies, and a toast
    says so.
15. **`kelp note rm` with an unknown id** is an error.

## Git actions

16. **Failed commit.** The message is kept and comes back on the next `C`.
    Esc keeps it too.
17. **No remote.** `U` and `F` say there is no remote, `U` on an unpublished
    branch says to publish with `P`, and the push and pull buttons are hidden.
18. **Error toasts.** They show git's own sentence without the command or the
    hints, and wrap up to 5 lines.
19. **Branch menu for the current branch.** Switch, compare, merge, rebase and
    delete are left out.
20. **Wording.** Prompt footers name the action ("enter: commit"). "Popped
    the stash". Trash toast says "u undoes it".

## Files and editor

21. **`u` on a new file that has text.** It asks first. Undo also removes the
    folders made for the file and closes its editor tab.
22. **Clearing a filter** keeps the selection on the same file.
23. **A kept filter** shows as "filter: text" at the top right.
24. **Editor key list.** "Stage all" has no key there, since `A` appends.
    `--help` says so.

## Command line and setup

25. ~~`kelp --help` does not list `kelp setup`.~~ Wrong: I read the help of an
    older installed binary.
26. **`kelp hook`.** A missing or unknown mode is a usage error. Run from a
    terminal it explains that an agent runs it.
27. **Typos and no terminal.** `kelp stup` suggests `kelp setup` and
    `kelp ./stup` for a new file. Without a terminal kelp prints one line and
    exits 1.
28. **`kelp setup`.** Hooks that call another kelp binary are pointed at this
    one, and the output says which. An unchanged opencode plugin reports
    "already in".
29. **Start time in tmux.** First frame in 47 ms, from 2100 ms. The image
    query is not waited for when tmux has `allow-passthrough` off, since no
    answer can come.

## Ideas, now in

30. **Notes list.** `?` then "Notes" lists every thread and jumps to it.
31. **Changed words** inside a changed line have a stronger tint.
32. **Prompt hook text** includes the line a note is on.
33. **Discard** shows "Discarded changes to <file>; u undoes it".
34. **`kelp setup --remove`** takes the hooks and the plugin out.

Also: `]` `[` `}` `{` `g` `G` space `n` `N` and tab are in the `?` list, and
picking one there runs it.

## Second round

All fixed in the working tree.

35. **`V` in the editor selected nothing.** `V j d` removed the end of one
    line and the next line, and `p` pasted that mid-line. `V` now selects
    whole lines, the status bar says LINES, and `p` puts them back as lines.
36. **A copied folder pasted inside itself** copied its own copy until the
    path was too long. Refused now, before anything moves.
37. **A cut file pasted into its own folder** said "Pasted 1 item" and left
    an undo step that failed. Now: "already in this folder".
38. **Pull over uncommitted changes to the same file** showed half of git's
    message. Kelp now asks "Stash your changes, pull, and put them back?" and
    names the files. When the changes clash with what came in, it says so
    and that the stash keeps a copy.
39. **The find box opened with the last search and typing was added to it**
    ("def" then "zzzz" searched for "defzzzz"). The old text is now shown
    selected and the first key replaces it; an arrow key keeps it.
40. **"No match" was drawn under the find box.** The box now says "no match"
    itself, in the editor and in Changes.
41. **A refused name closed its box**, so the name had to be typed again
    (rename, new file, new branch, go to folder). The box stays open with
    the text.
42. **Rename into a folder that does not exist** showed "No such file or
    directory (os error 2)". Now it names the folder and how to make one.
    Renaming to a hidden name says the file left the list and that `.` shows it.
43. **Unsaved edits, then a change on disk, then undo of the edits** left the
    old text in the editor. It now loads the file.
44. **Lines of wide characters** (CJK) lost their `…` cut mark and the shift
    to the changed word. Widths are counted in columns now.
45. **Toasts** drew over menus; menus are on top now. Git's padded columns
    ("main       -> origin/main") are single-spaced.
46. **Two windows on one repository**: the second window no longer takes
    over the first one's saved port for Claude Code.

No problem found: terminals down to 2x2 (no crash), publish and pull with
incoming commits, worktree create and open, first frame 66 ms and staging
56 ms on a 2858-line diff, trash and undo of two files.

## Third round

All fixed in the working tree.

47. **Staging one line of a file with CRLF line endings failed** with "Patch
    failed". The parser dropped the carriage returns, so whole-hunk patches
    lost them too. They are kept now.
48. **Staging one added line after a last line with no line break** staged
    the two glued together ("no newline at endsecond line"). The staged copy
    is now what the picked lines say. Unstaging has the same fix.
49. **After a conflict was resolved, `C` said "Nothing to commit"** and the
    way on was only in the command list. `C` and the commit box now read
    "Continue merging" (or rebasing) and do it.
50. **A conflicted file fixed outside kelp** still read "Conflict: fix it in
    your editor". It now says no conflict markers are left and to press `s`.
51. **"Drop" in the stash menu dropped at once.** It asks first, and `u`
    brings the stash back.
52. **The stash preview left out untracked files** that the stash holds.
    They show as added files.
53. **A merge commit in the log** read "Conflict: fix it in your editor (e)".
    It now shows what the merge brought in: the diff from its first parent.
54. **A change inside one 370 KB line** took 713 ms to the first frame and
    the change could not be seen. Lines over 5000 bytes skip syntax colours
    and mark the part between their common start and end: 63 ms, and the
    changed token shows.
55. **After a rebase** the toast named one commit ("[detached HEAD ...]").
    It now says the rebase finished.

No problem found: the prompt hook gives a user note once with its line, the
stop hook holds until the note has a reply, invalid hook input exits 0,
checkpoints keep one entry per prompt that changed files, clicks on tabs,
git pane rows and diff lines, the wheel, and Notes for a file with no
changes (opens the editor on the line).

## Fourth round

All fixed in the working tree.

56. **Unstaging one line or hunk of a staged renamed file undid the rename**
    in the index (`u` did restore it). The rename now stays.
57. **A closed terminal could leave the IDE lock file after all.** When the
    close arrived while kelp read a key, the exit path printed an error to the
    dead terminal, which aborted the process (signal 6) before the lock was
    removed. The lock goes first now and nothing is printed: 9 of 9 closes
    exit 0 with no lock left.
58. **A restart right after a close lost its IDE port.** The old kelp took
    about 1.3 s to exit and still held the port, so the new one took another
    and Claude Code's retries were refused. Exit now takes 53 ms after a kill
    and about 100 ms after the terminal closes, and a starting kelp waits up
    to 350 ms for the port.
59. **The IDE tool `openFile` on a missing file** answered "Opened file" and
    showed an empty new file. It now answers that there is no such file.
60. **File URLs sent to Claude Code** had plain spaces. They are encoded
    (`my%20file.txt`).

No problem found: over a live connection a wrong token gets 401, the tools
list, selection messages on every change, a second client and invalid input
all work. Outside tmux the first frame takes 54 ms. Files with spaces or
non-ASCII names stage by hunk.

## Fifth round

All fixed in the working tree.

61. **Staging a hunk or a line of a file that is not UTF-8 staged the wrong
    bytes.** Each such byte (Latin-1 `é` is E9) went into the index as
    EF BF BD. The bytes now stay exact in stage, unstage, discard and undo,
    and the diff shows them as Latin-1.
62. **Saving such a file in the editor damaged it the same way.** It is now
    read and saved as Latin-1, byte for byte, with a toast that says so. A
    character Latin-1 cannot hold is refused on save.
63. **A file with mixed line endings was saved with CR LF on every line.** A
    CR now stays in its line, drawn as `␍`, and is saved as it was.
64. **The editor dropped every second wide character** (CJK, emoji) on screen,
    and a combining mark took a cell of its own. Both draw correctly, and the
    cursor, selection and mouse use the real widths.
65. **Control bytes in a file reached the terminal as commands** in the
    editor: `ESC [31m` coloured the screen. They are drawn as `␛`, `␇`.
66. **In a file over 65,535 lines the cursor went to the wrong line**: Home on
    line 99,998 moved to 34,462, and `:70000` stopped at 65,536. Home, page
    keys, undo and `:N` now reach every line.
67. **`o` (open in the default app)** ran `xdg-open` on macOS too, and left a
    finished process in the process list. It runs `open` on macOS and the
    process is collected.
68. **A toast with wide characters** was one column short for each.
69. **The Files preview** showed Latin-1 text as `�` and sent a byte-order
    mark to the terminal. It reads files as the editor does.
70. **Speed.** The editor copied the whole file on every frame: a key in a
    100,000-line file cost 98 ms, now 71 ms. In a large repository the check
    for outside changes runs at most a tenth of the time.

71. **Undoing a discard on a changed link wrote into the file the link
    pointed to**, and the link did not come back. Undoing a discarded mode
    change lost the executable bit. Undo now restores links and modes.
72. **An empty new file and a folder with its own repository** both showed
    "only a mode or name change", and the folder had no name in the git pane.
    Each has its own message now.
73. **`kelp note add` refused a file that is not UTF-8** ("has 0 lines").
74. **Opening another commit, stash or checkpoint** started on the file the
    cursor was on in the one before. It starts at the top.
75. **Deleting the note under the cursor** sent the cursor to the hunk
    header. It goes to the note's line.
76. **Undoing a created file trashed the whole folder made for it**, with any
    files added there since. Only the file goes, and folders that hold nothing
    else. A created folder that has files in it asks first.
77. **`V` then `d` on the last line**, under a line over 65,535 characters,
    also cut that line's end.
78. **The git pane selection moved to the next file** when a file above it
    left the list. It stays on its file.
79. **An unedited open file that was removed and came back** stayed marked
    unsaved and was never read again. It is read again.
80. **`P`, `U` and fetch said "no remote"** after a remote was added in a
    shell. They look at the remote when pressed.
81. **A changed word on a line with tabs** was brought into view 3 columns
    off per tab.
82. **Two notes on a line that left the diff** were each drawn twice.
83. **Undoing a note delete after another note took its id** dropped the
    note and put its replies under the other note. It returns under a new id.
84. **The palette's "Type" item** typed an `i` when already typing.

Known limit, not fixed: the 71 ms per key in a 100,000-line file is spent in
the text area library (`ratatui-textarea` rebuilds its line map for the whole
file on each edit). At 10,000 lines that is about 7 ms.

No problem found: a repository with no commits (stage, unstage, discard, undo
and the first commit work; log, stash and amend show git's own message), and
2200 changed files (first frame 737 ms, 24 MB).

## Features added after the fifth round

Asked for on 2026-12-17 in place of more fixes. All in the list under `?`.

- **Search in all files.** Lists every line that holds a text (`git grep`,
  untracked files too; plain `grep` outside a repository). Enter opens the
  editor on the match. No key is bound.
- **History of this file.** The commits that changed the file under the
  cursor, in Files, Changes or the editor. Follows renames.
- **Hide or show whitespace changes.** `git diff -w` for every diff on
  screen. A file with only whitespace changes stays listed and says so.
- **A folded file opens again when it changes**, with a toast that names it,
  and its name is grey in the git pane while folded. Folding now works as
  "I have read this".


## Asked for on 2026-12-17, after the features above

- **Stashes in the git pane.** A Stashes section lists each stash with its
  name and age; enter opens it, right lists apply, pop and drop. The status
  bar shows the count.
- **Git pane rows were grey.** A right-aligned styled line gave its colour to
  the whole row, in the pane, the header and Files. Commit rows now show a
  dot (yellow when not pushed), the subject and an age; file rows show added
  and removed lines.
- **Filter match in Files** is bold yellow, as in the palette.
- **The editor opens ready to type.** esc stops typing so the keys of the
  other tabs work, enter types again, x closes the file. The vim commands are
  gone, so items 24, 35, 77 and 84 describe keys that no longer exist.
- **History of a file is in the git pane.** `H` on any tab lists the commits
  that changed the file where the newest commits were. The diff follows the
  selection, enter moves the keys into the diff, tab returns, esc goes back
  to the tab it was opened from. The commit that renamed the file shows as a
  rename. It was a list over the diff that closed after one pick.
- **Column borders.** The border in Files moves in the two-column layout of
  windows under 80 columns too. A border is bold under the mouse and while
  dragged. The git pane cannot be dragged under its 16 columns.
- **More in a file's history.** Each commit shows the lines it added and
  removed, and uncommitted changes are the first row. `H` on a folder lists the commits that
  changed anything in it. `→` on a commit offers the changes since it and
  restoring the file as it was in it, which `u` undoes. esc backs out one
  view at a time.
- **`q` quits on every tab.** It closed the file in the editor and quit
  elsewhere. `x` closes the file.
- **Scrollbar and change marks.** The editor has a scrollbar with a mark in
  each row that stands for added, changed or removed lines; a click or drag
  goes there. The Files preview holds the whole file (it stopped at 400
  lines), with the same bars beside changed lines and the same scrollbar.
- **Blame in the editor.** `b` after esc shows who last changed each line
  and when, and `b` hides it. While it is shown, `H` opens the file's
  history on the commit of the cursor's line. The blame is of the text in
  the editor, saved or not, and an edit hides it. `ctrl+b` and `o` were a
  second and third key for this and are gone.
- **Commit message under the list.** It showed whenever the keys rested on a
  commit row and could not be closed. It now shows only while the diff shows
  a commit, and leaves with esc.
- **Commits to pull and to push.** The newest commits are under "To pull"
  (`↓`, cyan), "Not pushed" (`↑`, yellow) and "Commits". The yellow dot for
  a commit that is not pushed had no explanation on screen.
- **Counts in the status bar.** "+0 staged ~10 changed" read as line counts.
  It says "✓ 1 file staged  2 files changed".
- **Staged is not green.** Green meant both staged and added. Staged is the
  text colour with a ✓.
- **Hover.** Rows, tabs, the commit box, Push, Pull and scrollbars get a
  lighter background under the mouse; the stage button, the fold arrow and
  [+] swap their colours. A key press takes the highlight away.
- **Line counts in the editor's status bar.** In a file it shows that
  file's lines in the words and colours of the bars: "1 line added
  2 changed  2 removed". It first showed git's "+1 −1" for one edited line,
  which read as a deleted line with no red mark to match.
- **Deleted lines.** A red foot under a line marks lines removed after it,
  also under a changed line, which had hidden it.
- **Scrollbars everywhere.** The diff (with marks for added and removed
  lines), the git pane, the Files list, folder and text previews and the
  pop-up lists have a scrollbar that takes clicks and drags.
- **All commits, read on scroll.** The git pane listed the newest 30, and a
  file's history read 300 at once. Both read 50, then 100 more each time the
  list is scrolled to its end. Nothing more is read before that.
- **Status bar in Files followed the wrong repository.** The branch and the
  count of changed files stayed those of the last repository until Changes
  was opened. They follow the folder shown.
- **Rewind.** Restoring to before a prompt was two menus deep under `K`.
  "Rewind" in the list under `?` restores to before the last prompt.
- **Taking a restore back.** After a restore there was no visible way to get
  the files back. `ctrl+z` undoes it, and the checkpoint saved before it is named
  "Your files before the last restore".
- **Scrollbars only where something scrolls.** Change marks were drawn in
  the scrollbar column of content that fits its window, which looked like a
  scrollbar that did nothing. The diff's scrollbar has no marks: nearly
  every row of a diff is a change, so the column was solid green.
- **Removed lines in the scrollbar.** A row with changed and removed lines
  shows both: red in its left half.
- **ctrl+z undoes on every tab.** In Changes only `u` did. Messages and the
  key list name ctrl+z; `u` still works.
- **Older commits were not announced.** The list stopped at 50 with nothing
  to say that scrolling reads more. It ends in "… scroll for older commits"
  while older ones are left.
