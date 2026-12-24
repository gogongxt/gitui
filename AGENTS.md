# Working on GitUI

This is the `gogongxt/gitui` fork. Keep upstream behavior unless a fork feature deliberately changes it. Keep each commit focused on one feature or fix and its tests. Do not rewrite published branches or tag a release without explicit approval.

## Build and verify

Use Rust 1.88 or newer. From the workspace root:

```sh
cargo build --locked
cargo nextest run --workspace --locked <test_name>
cargo nextest run --workspace --locked
make fmt
make clippy
```

- A debug build is enough for development. `make debug` runs with timing instrumentation. Respect Cargo's configured target directory; `cargo metadata --no-deps --format-version 1` reports `target_directory`.
- Use **nextest**, not `cargo test`: tests can change process-wide state such as Git configuration, environment and working directory. The full suite needs `python` on PATH and Git signing tools for signing tests.
- Format with `cargo fmt --all`. Follow `rustfmt.toml` (hard tabs, 70 columns, Unix newlines). Avoid unsafe code, production `unwrap()` and broad lint exemptions.
- `make check` adds Tombi formatting and `cargo deny`. Keep `Cargo.lock` changes scoped to the requested dependencies.
- For UI changes, inspect the actual terminal at narrow and wide widths. Review snapshot diffs in `src/snapshots/`; do not accept unrelated updates. Exercise default keys and `vim_style_key_config.ron`.

## Where to change behavior

- `src/gitui.rs` drives input, notifications and redraws. `src/app.rs` dispatches events; `src/queue.rs` defines internal actions. Tabs live in `src/tabs/`: Status, Log, Files, Stashing, Stashes and Reflog. Modal views in `src/popups/` must consume their own keys before the underlying tab.
- Components in `src/components/` handle input and drawing. Keep key bindings in `src/keys/key_list.rs` and command hints in `src/strings.rs` consistent. `Alt+p` switches log scope in Log and layout in Diff. Explicit user key bindings take precedence over defaults.
- `asyncgit/src/sync/` contains synchronous Git operations. Use the async workers and crossbeam notifications in `asyncgit/src/` for expensive work. Pass `RepoPath` through; support subdirectories, worktrees, `GIT_DIR`, detached HEAD and empty repositories.
- `asyncgit/src/graph/` renders commit relationships. Graph view walks all refs; plain history includes **all** ancestors of HEAD. Only the first-parent chain controls flush-left indentation. A graph lane is not a branch identity.
- `filetreelist` handles tree layout, `git2-hooks` runs hooks, `git2-testing` supplies repository fixtures and `scopetime` provides optional instrumentation.

## Large repositories and network filesystems

Keep filesystem access out of draw paths. Avoid full worktree scans on cursor movement, repeated ref peeling, and per-file diffs for aggregate totals. Bound commit decoding to the visible region plus a scroll margin. Coalesce requests, reject stale results, and release locks before I/O or notifications.

Use disposable repositories for mutation tests and benchmarks, never a user's working checkout. Keep temporary files and Cargo output on a local volume when possible. Report fixture size and whether measurements count syscalls or elapsed time. To check graph invariants with a known test repository:

```sh
git -C "$fixture" rev-list --parents --topo-order --all > "$TMPDIR/parents.txt"
GITUI_GRAPH_PARENTS="$TMPDIR/parents.txt" cargo nextest run --workspace --locked --run-ignored only holds_every_invariant
```

## Fork releases

`build.rs` derives the displayed version from `GITUI_RELEASE` or Git tags. Check `CHANGELOG.md`, the annotated tag target, `.github/workflows/cd.yml` and packaged binary versions. Pushing a tag starts publication; use the fork's remote, not upstream. Verify the release and its assets before reporting success.
