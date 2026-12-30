# Key Config

The default keys are based on arrow keys to navigate.

However popular demand lead to fully customizability of the key bindings.

Create a `key_bindings.ron` file like this:
```
(
    move_left: Some(( code: Char('h'), modifiers: "")),
    move_right: Some(( code: Char('l'), modifiers: "")),
    move_up: Some(( code: Char('k'), modifiers: "")),
    move_down: Some(( code: Char('j'), modifiers: "")),

    stash_open: Some(( code: Char('l'), modifiers: "")),
    open_help: Some(( code: F(1), modifiers: "")),

    status_reset_item: Some(( code: Char('U'), modifiers: "SHIFT")),
)
```

The config file format based on the [Ron file format](https://github.com/ron-rs/ron).
The location of the file depends on your OS:
* `$HOME/.config/gitui/key_bindings.ron` (mac)
* `$XDG_CONFIG_HOME/gitui/key_bindings.ron` (linux using XDG)
* `$HOME/.config/gitui/key_bindings.ron` (linux)
* `%APPDATA%/gitui/key_bindings.ron` (Windows)

See [the binding list](src/keys/key_list.rs) for the single-key actions and their defaults.

Possible values for:
* `code` are defined by the type `KeyCode` in crossterm: [here](https://docs.rs/crossterm/latest/crossterm/event/enum.KeyCode.html)
* `modifiers` are defined by the type `KeyModifiers` in crossterm: [here](https://docs.rs/crossterm/latest/crossterm/event/struct.KeyModifiers.html)

Here is a [vim style key config](vim_style_key_config.ron) with `h`, `j`, `k`, `l` to navigate. Use it to copy the content into `key_bindings.ron` to get vim style key bindings.

## Branches and tags

Press `b` (`select_branch`) or `t` (`tags`) to open a floating picker over the current tab. The current branch comes first. Tags are sorted newest first by tagger date for annotated tags and commit date for lightweight tags. Opening either list only reads local data.

Start typing a name immediately. For example, `t` then `v3.2` filters tags; the period is part of the name. Letters like `j`, `k`, `D` and `p` are text here, even with Vim bindings. The lower pane previews up to 80 commits from the highlighted ref.

| Keys | Action | RON fields |
| --- | --- | --- |
| `↓` / `↑` or `Ctrl+n` / `Ctrl+p` | Next / previous result | `popup_down` / `popup_up`, `ref_next` / `ref_prev` |
| `Tab` / `Shift+Tab` | Switch between local and remote branches, keeping the filter | `tab_toggle` / `tab_toggle_reverse` |
| `Ctrl+d` / `Ctrl+u` or `Shift+PageDown` / `Shift+PageUp` | Page down / up in the history preview without moving the selection, in both search and actions mode | `ref_preview_down` / `ref_preview_up` |
| `Enter` | Review the selected branch or tag before checkout. Selecting the current branch just closes the picker. | `enter` |
| `Space` | Switch between typing and actions | `ref_actions` |
| `Esc` | Close the picker | `exit_popup` |

In **Log**, `c` (`log_checkout_commit`) opens the checkout confirmation for the selected commit. `Enter` in Log still toggles details. In the confirmation, press `Enter` to proceed or `Esc` / `exit_popup` to cancel. Canceling preserves the picker filter and selection. Checking out a commit or tag detaches HEAD and requires a clean working tree and index. When switching branches with local edits, the confirmation defaults to **Keep local changes**.

`PageDown` / `PageUp` move through the results. `Ctrl+d` / `Ctrl+u` scroll the preview by a full page instead of moving the list by half a page. Setting `ref_preview_down` or `ref_preview_up` replaces both shortcuts for that direction in the picker only.

In **actions** mode, `gg` / `G` and your list motions work. Press `.` to see more commands, or `Space` to resume typing.

- **Branches:** `c` opens the new branch editor. Confirm the name to create and switch to the branch. `r` renames a branch, and `→` inspects the selected tip. `D` asks for confirmation before deleting a branch.
- **Tags:** `t` replaces the old `T` overview. To create a tag, press `t`, `Space`, `c` (`log_tag_commit`). The target is the selected commit in Log or HEAD on other tabs. Enter a name and press `Enter` for a lightweight tag, or `Ctrl+a` to add an annotation and `Ctrl+d` to save. `s` (`select_tag`) jumps to the tag in Log **without** checking it out. `→` shows the annotation. `F` checks which tags are missing from the remote (`↑`); `p` and `D` ask before pushing tags or deleting a tag.

## Key sequences

In both layouts, type `gg` quickly to jump to the top without changing the command bar. Pause for about 200 ms after a prefix such as `g`, `z`, `[` or `]` to see completions for the focused pane. The action runs as soon as you finish the sequence.

Press `Esc` or your `exit_popup` key to cancel. A sequence times out one second after the last key, not one second after the hint appears. A mistyped printable suffix won't run a separate command. Text fields receive the characters as typed.

| Where | Keys | Action | RON sequence targets |
| --- | --- | --- | --- |
| Lists and documents | `gg` / `G` | Go to the top / bottom (`Home` / `End` still work) | `Home` / `End` |
| Panes with a selected row | `zz` / `zt` / `zb` | Keep the selection and place it at the center / top / bottom, as far as the edges allow | `ViewCenter` / `ViewTop` / `ViewBottom` |
| Log | `gh` | Select HEAD, like `Alt+h`, without checking anything out | `LogJumpHead` |
| Log | `''` | Swap the current and last jump positions | `LastJump` |
| Log | `]m` / `[m` | Next / previous commit on HEAD's first-parent chain | `NextMainline` / `PreviousMainline` |
| Log | `]M` / `[M` | Next / previous merge commit | `NextMerge` / `PreviousMerge` |
| Log | `]t` / `[t` | Next / previous tagged commit | `NextTag` / `PreviousTag` |
| Diff | `]c` / `[c` | Next / previous hunk | `NextHunk` / `PreviousHunk` |
| Multi-file Diff | `]f` / `[f` | Next / previous visible file, keeping Diff focused and staged and unstaged changes separate | `NextFile` / `PreviousFile` |
| File trees | `za` / `zo` / `zc` | Toggle / open / close a directory | `FoldToggle` / `FoldOpen` / `FoldClose` |
| File trees | `zO` / `zC` | Open / close a subtree recursively | `FoldOpenRecursive` / `FoldCloseRecursive` |
| File trees | `zR` / `zM` | Open / close all directories | `FoldOpenAll` / `FoldCloseAll` |

In Log and Diff, `]` moves down and `[` moves up, without wrapping. Log jumps use the loaded history in the current `Alt+p` scope. The first-parent chain is independent of graph columns: `]m` skips merged side branches without hiding them. Directory commands work in Status, Files, Stashing and commit file lists. On a file they target its parent directory. `zM` leaves the Files root (`.`) open.

### Single-key motions

| Keys | Action | RON fields |
| --- | --- | --- |
| `Ctrl+d` / `Ctrl+u` | Down / up half a pane | `half_page_down` / `half_page_up` |
| `Ctrl+f` / `Ctrl+b` | Down / up one pane | `full_page_down` / `full_page_up` |
| `n` or `Ctrl+n` | Next Log search result / next Diff hunk | `log_match_next` / `diff_hunk_next` |
| `N`, `p` or `Ctrl+p` | Previous Log search result / previous Diff hunk | `log_match_prev` / `diff_hunk_prev` |
| `Ctrl+o` / `Ctrl+i` | Back / forward in Log jump history | `log_jump_back` / `log_jump_forward` |

`PageUp` and `PageDown` remain available. `1`–`6` switch tabs immediately.

Open Log search with `f` (or your `log_find` key, such as `/`). The editor remembers the last confirmed text and options for this session. Type to append, or press `Ctrl+u` (`log_clear_search`) to clear the input. `Enter` runs the search. `Esc` or `exit_popup` cancels edits without changing the active search. `Ctrl+j` opens the commit hash field; cancel it to return to your draft.

`Alt+p` switches between all refs and HEAD history without clearing the search. Matches and counts follow the visible history. Results wrap at both ends. While a search is active, `p` goes to the previous result instead of opening Push Tags. Use `exit_popup` in Log to exit the search and restore Push Tags.

Diff hunks stop at the first and last hunk. In the Vim layout, `Ctrl+n` / `Ctrl+p` jump between hunks when the Diff has focus and move down / up in popups. Setting any of the four Log match or Diff hunk fields above replaces just that action's default keys. Popup keys (`popup_down` / `popup_up`) are independent.

Log remembers up to 100 jump positions by commit ID and screen row, not every cursor or page movement. Jumps include `gg`, `G`, HEAD, a commit hash, search results and bracket motions. A new jump after going back clears forward history. Entries missing from the current history are skipped.

**Tab and Ctrl+i:** Many terminals send the same key for both. With the default bindings, `Tab` in Log goes forward only when there is a forward jump to restore. Otherwise it switches tabs. A distinct `Ctrl+i` never switches tabs. Remap `log_jump_forward` to keep `Tab` exclusively for tab switching.

### Custom sequences

The `sequences` list in `key_bindings.ron` **replaces** the default sequences, not the single-key motions. This minimal example keeps only the top, bottom and HEAD aliases and adds `gpg` to toggle the graph in Log:

```ron
(
    sequences: Some([
        ("gg", Home),
        ("G", End),
        ("gh", LogJumpHead),
        ("gpg", LogToggleGraph),
    ]),
)
```

Additional sequence targets: `HalfPageUp`, `HalfPageDown`, `PageUp`, `PageDown`, `JumpBack`, `JumpForward` and `LogToggleGraph`. Sequences are case-sensitive strings of printable characters. Single-key bindings take priority over sequences starting with that key. If one sequence is identical to or a prefix of another, the first valid entry wins. GitUI skips aliases whose remapped target key could run another command.

Older Vim configurations that bind `home` to `g` and `end` to `G` get the new defaults in memory without changing the file. Add `sequences: Some([])` to keep single-press `g` and disable sequences. To define your own `g` sequences, remove those two old bindings first. Old `page_up` / `page_down` pairs of `Ctrl+u` / `Ctrl+d` or `Ctrl+b` / `Ctrl+f` are recognized as half- or full-page motions unless the corresponding new fields are explicitly set.

# Key Symbols

Similar to the above GitUI allows you to change the way the UI visualizes key combos containing special keys like `enter`(default: `⏎`) and `shift`(default: `⇧`).

If we can find a file `key_symbols.ron` in the above folders we apply the overwrites in it.

Example content of this file looks like:

```
(
    enter: Some("enter"),
    shift: Some("shift-")
)
```
This example will only overwrite two symbols. Find all possible symbols to overwrite in `symbols.rs` in the type `KeySymbolsFile` ([src/keys/symbols.rs](https://github.com/gitui-org/gitui/blob/master/src/keys/symbols.rs))
