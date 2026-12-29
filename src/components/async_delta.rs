use asyncgit::sync::{diff::DiffLinePosition, RepoPath};
use asyncgit::AsyncGitNotification;
use asyncgit::FileDiff;
use crossbeam_channel::Sender;
use ratatui::{
	style::{Color, Style},
	text::{Line, Span},
};
use std::{
	borrow::Cow,
	collections::{HashMap, VecDeque},
	sync::{Arc, Mutex},
};

use crate::ansi::ansi_to_lines;
use unicode_width::UnicodeWidthStr;

/// Parameters identifying a delta render request.
///
/// `diff_hash` is the hash of the `FileDiff` (from `asyncgit::hash`).
/// Including it ensures the cache invalidates when the file's diff
/// content changes (stage/unstage, external edits) even though
/// `path`/`diff_type`/`width` stay the same.
#[derive(Clone, PartialEq, Eq)]
pub struct DeltaParams {
	pub path: String,
	pub diff_type: asyncgit::DiffType,
	pub width: u16,
	pub side_by_side: bool,
	pub diff_hash: u64,
}

/// Fully-processed delta output ready to be rendered.
/// Built on the worker thread so the main thread only does assignment.
#[derive(Default)]
pub struct ProcessedDelta {
	pub lines: Vec<Line<'static>>,
	pub hunks: Vec<usize>,
	/// Separate source positions for the old and new sides of each row.
	pub positions: Vec<[Option<DiffLinePosition>; 2]>,
}

struct Job {
	params: DeltaParams,
	repo: RepoPath,
	diff: Arc<FileDiff>,
}

#[derive(Default)]
struct State {
	cache: VecDeque<(DeltaParams, Arc<ProcessedDelta>)>,
	active: Option<DeltaParams>,
	next: Option<Job>,
	wanted: Option<DeltaParams>,
	ready: Option<Arc<ProcessedDelta>>,
}

/// Limit each pane to one subprocess pipeline and the latest queued selection.
pub struct AsyncDelta {
	sender: Sender<AsyncGitNotification>,
	state: Arc<Mutex<State>>,
}
impl AsyncDelta {
	pub fn new(sender: &Sender<AsyncGitNotification>) -> Self {
		Self {
			sender: sender.clone(),
			state: Arc::default(),
		}
	}
	pub fn request(
		&self,
		params: DeltaParams,
		repo: RepoPath,
		diff: Arc<FileDiff>,
	) {
		let Ok(mut state) = self.state.lock() else {
			return;
		};
		state.next = None;
		state.ready = None;
		state.wanted = Some(params.clone());
		if let Some(i) =
			state.cache.iter().position(|(key, _)| key == &params)
		{
			if let Some(entry) = state.cache.remove(i) {
				state.ready = Some(entry.1.clone());
				state.cache.push_back(entry);
			}
			drop(state);
			let _ = self.sender.send(AsyncGitNotification::Delta);
			return;
		}
		let job = Job { params, repo, diff };
		if let Some(active) = &state.active {
			if active != &job.params {
				state.next = Some(job);
			}
			return;
		}
		state.active = Some(job.params.clone());
		drop(state);
		let state = self.state.clone();
		let sender = self.sender.clone();
		rayon_core::spawn(move || {
			let mut job = job;
			loop {
				let result =
					run_delta(&job.repo, &job.params, &job.diff)
						.map(Arc::new);
				let Ok(mut state) = state.lock() else {
					return;
				};
				if let Some(output) = &result {
					if state.cache.len() >= 50 {
						state.cache.pop_front();
					}
					state.cache.push_back((
						job.params.clone(),
						output.clone(),
					));
				}
				if state.wanted.as_ref() == Some(&job.params) {
					state.ready = Some(result.unwrap_or_default());
				}
				if let Some(next) = state.next.take() {
					state.active = Some(next.params.clone());
					job = next;
					continue;
				}
				state.active = None;
				break;
			}
			let _ = sender.send(AsyncGitNotification::Delta);
		});
	}
	pub fn clear(&self) {
		if let Ok(mut state) = self.state.lock() {
			state.next = None;
			state.ready = None;
			state.wanted = None;
		}
	}
	pub fn is_pending(&self) -> bool {
		self.state.lock().is_ok_and(|s| s.wanted.is_some())
	}
	pub fn take(&self) -> Option<Arc<ProcessedDelta>> {
		let mut state = self.state.lock().ok()?;
		let result = state.ready.take()?;
		state.wanted = None;
		drop(state);
		Some(result)
	}
}

fn git_patch(
	repo: &RepoPath,
	work_dir: &str,
	params: &DeltaParams,
	diff: &FileDiff,
) -> Option<Vec<u8>> {
	use asyncgit::DiffType;
	let untracked = matches!(params.diff_type, DiffType::WorkDir)
		&& diff.untracked;
	let run = |args: &[&str]| {
		let mut git = std::process::Command::new("git");
		git.current_dir(work_dir)
			.arg("--literal-pathspecs")
			.args(args)
			.args(["--no-color", "--no-ext-diff"]);
		if untracked {
			git.args(["--no-index", "--", "/dev/null"]);
		} else {
			git.arg("--");
		}
		let output = git.arg(&params.path).output().ok()?;
		(output.status.success()
			|| untracked && output.status.code() == Some(1))
		.then_some(output.stdout)
	};
	match &params.diff_type {
		DiffType::WorkDir => run(&["diff"]),
		DiffType::Stage => run(&["diff", "--cached"]),
		DiffType::Commit(id) => {
			// --diff-merges controls formatting, not path simplification.
			// A staged file can match the stash's second (index) parent.
			let show = |rev: &str| {
				run(&[
					"show",
					"--format=",
					"--root",
					"--first-parent",
					"--diff-merges=first-parent",
					rev,
				])
			};
			let patch = show(&id.to_string())?;
			// The built-in diff also includes untracked files from
			// a stash's third parent, unlike an ordinary merge.
			if patch.is_empty()
				&& !diff.hunks.is_empty()
				&& asyncgit::sync::get_stashes(repo)
					.ok()?
					.contains(id)
			{
				show(&format!("{id}^3"))
			} else {
				Some(patch)
			}
		}
		DiffType::Commits(ids) => {
			run(&["diff", &ids.old.to_string(), &ids.new.to_string()])
		}
	}
}

/// Run `git diff | delta`, parse output, and build display lines.
/// `None` on failure or empty diff.
fn run_delta(
	repo: &RepoPath,
	params: &DeltaParams,
	diff: &FileDiff,
) -> Option<ProcessedDelta> {
	let path = &params.path;
	if path.is_empty() {
		return None;
	}

	let work_dir = asyncgit::sync::utils::repo_work_dir(repo).ok()?;
	let stdin_data = git_patch(repo, &work_dir, params, diff)?;
	if stdin_data.is_empty() {
		return None;
	}
	let mut delta_args = vec![
		"--file-style".to_string(),
		"omit".to_string(),
		"--line-numbers".to_string(),
	];
	if params.side_by_side {
		delta_args.push("--width".to_string());
		delta_args.push(params.width.max(20).to_string());
		delta_args.push("--side-by-side".to_string());
	}

	let delta_bytes = if let Ok(mut child) =
		std::process::Command::new("delta")
			.args(&delta_args)
			.current_dir(&work_dir)
			.stdin(std::process::Stdio::piped())
			.stdout(std::process::Stdio::piped())
			.stderr(std::process::Stdio::null())
			.spawn()
	{
		let mut child_stdin = child.stdin.take();
		let stdin_thread = std::thread::spawn(move || {
			if let Some(ref mut stdin) = child_stdin {
				use std::io::Write;
				let _ = stdin.write_all(&stdin_data);
			}
		});
		let output = child.wait_with_output().ok();
		let _ = stdin_thread.join();
		output.filter(|o| o.status.success()).map(|o| o.stdout)
	} else {
		log::error!("delta: failed to spawn delta process");
		None
	};

	if delta_bytes.is_none() {
		log::error!(
			"delta: delta process failed or produced no output for {:?} {path}",
			params.diff_type
		);
	}

	let bytes = delta_bytes?;
	let (mut raw_lines, mut line_level_bgs) =
		ansi_to_lines(&String::from_utf8_lossy(&bytes));
	let first =
		raw_lines.iter().position(|line| !line.spans.is_empty())?;
	raw_lines.drain(..first);
	line_level_bgs.drain(..first);
	Some(rebuild(
		raw_lines,
		&line_level_bgs,
		diff,
		usize::from(params.width),
		params.side_by_side,
	))
}

/// Build display lines, hunk map, and position map from raw delta
/// output. Runs on the worker thread.
#[allow(clippy::too_many_lines)]
fn rebuild(
	raw_lines: Vec<Line<'static>>,
	line_level_bgs: &[Option<Color>],
	diff: &FileDiff,
	panel_width: usize,
	side_by_side: bool,
) -> ProcessedDelta {
	let mut old_lineno_lookup = HashMap::new();
	let mut new_lineno_lookup = HashMap::new();
	for (idx, hunk) in diff.hunks.iter().enumerate() {
		for line in &hunk.lines {
			let pos = line.position;
			if let Some(n) = pos.old_lineno {
				old_lineno_lookup.insert(n, (idx, pos));
			}
			if let Some(n) = pos.new_lineno {
				new_lineno_lookup.insert(n, (idx, pos));
			}
		}
	}
	// Build per-raw-line hunk map and position map
	let mut hunk_map: Vec<usize> =
		Vec::with_capacity(raw_lines.len());
	let mut pos_map = Vec::with_capacity(raw_lines.len());
	{
		let mut current_hunk: usize = 0;
		let mut first_separator_seen = false;
		for line in &raw_lines {
			let text: String = line
				.spans
				.iter()
				.map(|s| s.content.as_ref())
				.collect();
			let trimmed = text.trim();

			let is_top_separator = !trimmed.is_empty()
				&& trimmed.ends_with('\u{2510}')
				&& trimmed.chars().all(|c| {
					matches!(c, '\u{2500}' | '\u{2510}')
						|| c.is_whitespace()
				});
			if is_top_separator {
				if first_separator_seen {
					current_hunk += 1;
				}
				first_separator_seen = true;
			}
			let (old, new) =
				parse_delta_line_numbers(line, side_by_side);
			let old = old.and_then(|n| old_lineno_lookup.get(&n));
			let new = new.and_then(|n| new_lineno_lookup.get(&n));
			if let Some(&(idx, _)) = new.or(old) {
				current_hunk = idx;
			}
			hunk_map.push(current_hunk);
			pos_map.push(
				[old, new].map(|side| side.map(|&(_, pos)| pos)),
			);
		}
	}
	// Side-by-side: display lines = raw lines (no wrapping)
	if side_by_side || panel_width == 0 {
		return ProcessedDelta {
			lines: raw_lines,
			hunks: hunk_map,
			positions: pos_map,
		};
	}

	// Non-SBS: wrap each raw line to panel_width and pad bg
	let mut lines = Vec::new();
	let mut hunks = Vec::new();
	let mut positions = Vec::new();

	for (idx, line) in raw_lines.iter().enumerate() {
		// ansi_to_lines adds a trailing space for \x1b[K (erase-in-line)
		// to make bg visible. When the line already fills the panel width,
		// this extra space causes a spurious wrap. Strip it only in that case.
		let content_len: usize = line
			.spans
			.iter()
			.map(|s| display_width(s.content.as_ref()))
			.sum();
		let trimmed_line = if content_len > panel_width {
			let mut spans: Vec<Span<'static>> = line.spans.clone();
			while spans
				.last()
				.is_some_and(|s| s.content.trim().is_empty())
			{
				spans.pop();
			}
			Line::from(spans)
		} else {
			line.clone()
		};
		let dominant_bg = line_level_bgs.get(idx).copied().flatten();
		let wrapped = wrap_line(&trimmed_line, panel_width);
		for wline in wrapped {
			let padded =
				pad_line_bg(wline, panel_width, false, dominant_bg);
			hunks.push(hunk_map[idx]);
			positions.push(pos_map[idx]);
			lines.push(padded);
		}
	}

	ProcessedDelta {
		lines,
		hunks,
		positions,
	}
}

/// Delta uses a single `⋮` gutter in unified mode and two `│ n │` gutters in split mode.
fn parse_delta_line_numbers(
	line: &Line<'_>,
	split: bool,
) -> (Option<u32>, Option<u32>) {
	let spans = &line.spans;
	if split {
		let gutter = |w: &[Span<'_>]| {
			w[0].content == "│" && w[2].content == "│"
		};
		let number =
			|w: &[Span<'_>]| w[1].content.trim().parse().ok();
		let Some(left) = spans.get(..3).filter(|w| gutter(w)) else {
			return (None, None);
		};
		let right = spans[3..].windows(3).find(|w| gutter(w));
		return (number(left), right.and_then(number));
	}
	match spans.as_slice() {
		[old, sep, new, ..] if sep.content.trim() == "⋮" => (
			old.content.trim().parse().ok(),
			new.content.trim().parse().ok(),
		),
		_ => (None, None),
	}
}

/// Display width of a string, counting CJK/full-width chars as 2 cells.
fn display_width(s: &str) -> usize {
	UnicodeWidthStr::width(s)
}

pub fn wrap_line(
	line: &Line<'static>,
	width: usize,
) -> Vec<Line<'static>> {
	if width == 0 {
		return vec![line.clone()];
	}

	let mut result = Vec::new();
	let mut current_spans: Vec<Span<'static>> = Vec::new();
	let mut current_width = 0;

	for span in &line.spans {
		let mut remaining = span.content.as_ref();
		let style = span.style;

		loop {
			if remaining.is_empty() {
				break;
			}
			let space = width.saturating_sub(current_width);
			if space == 0 {
				result.push(Line::from(std::mem::take(
					&mut current_spans,
				)));
				current_width = 0;
				continue;
			}

			let w = display_width(remaining);
			if w <= space {
				current_spans.push(Span::styled(
					Cow::Owned(remaining.to_string()),
					style,
				));
				current_width += w;
				break;
			}

			// Find the longest prefix whose display width fits in `space`.
			let mut byte_end = 0;
			let mut acc = 0;
			for (i, ch) in remaining.char_indices() {
				let cw = unicode_width::UnicodeWidthChar::width(ch)
					.unwrap_or(0);
				if acc + cw > space {
					break;
				}
				acc += cw;
				byte_end = i + ch.len_utf8();
			}
			if byte_end == 0 {
				// The very first char is wider than `space` (e.g. a
				// CJK char when space==1). Flush the current line so
				// this char starts a new one, then retry.
				if current_width > 0 {
					result.push(Line::from(std::mem::take(
						&mut current_spans,
					)));
					current_width = 0;
					continue;
				}
				// current_width == 0: force-emit the wide char on its
				// own line. `remaining` is non-empty (checked above).
				let Some((_, ch)) = remaining.char_indices().next()
				else {
					break;
				};
				let take = ch.len_utf8();
				current_spans.push(Span::styled(
					Cow::Owned(remaining[..take].to_string()),
					style,
				));
				remaining = &remaining[take..];
				result.push(Line::from(std::mem::take(
					&mut current_spans,
				)));
				current_width = 0;
				continue;
			}
			current_spans.push(Span::styled(
				Cow::Owned(remaining[..byte_end].to_string()),
				style,
			));
			remaining = &remaining[byte_end..];
			result
				.push(Line::from(std::mem::take(&mut current_spans)));
			current_width = 0;
		}
	}

	if !current_spans.is_empty() {
		result.push(Line::from(current_spans));
	}

	if result.is_empty() {
		result.push(Line::from(""));
	}

	result
}

/// Pad a line's last span with spaces so the bg extends to full width.
#[allow(clippy::too_many_lines)]
pub fn pad_line_bg(
	mut line: Line<'static>,
	width: usize,
	is_sbs: bool,
	dominant_bg: Option<Color>,
) -> Line<'static> {
	let content_width: usize = line
		.spans
		.iter()
		.map(|s| display_width(s.content.as_ref()))
		.sum();
	let bg_idx =
		line.spans.iter().rposition(|s| s.style.bg.is_some());
	let Some(idx) = bg_idx else {
		return line;
	};
	let bg_style = if let Some(dom) = dominant_bg {
		if let Some(s) = line.spans[..=idx]
			.iter()
			.find(|s| s.style.bg == Some(dom))
		{
			s.style
		} else {
			let fg = line.spans[..=idx]
				.iter()
				.rev()
				.find(|s| {
					s.style.bg.is_some() && s.style.fg.is_some()
				})
				.and_then(|s| s.style.fg);
			let mut s = Style::default().bg(dom);
			if let Some(fg) = fg {
				s = s.fg(fg);
			}
			s
		}
	} else {
		line.spans[idx].style
	};

	let inherited_fg = line.spans[..=idx]
		.iter()
		.rev()
		.find(|s| s.style.bg.is_some() && s.style.fg.is_some())
		.and_then(|s| s.style.fg);

	let boundary = if is_sbs {
		line.spans[idx + 1..]
			.iter()
			.position(|s| {
				s.style.bg.is_none()
					&& (matches!(s.style.fg, Some(Color::Indexed(_)))
						|| s.style.fg == Some(Color::Blue)
						|| s.content.chars().any(|c| c == '\u{2502}'))
			})
			.map(|p| idx + 1 + p)
	} else {
		None
	};

	let apply_end = boundary.unwrap_or(line.spans.len());
	for span in &mut line.spans[idx + 1..apply_end] {
		span.style =
			span.style.bg(bg_style.bg.expect("checked above"));
		if let Some(fg) = inherited_fg {
			span.style = span.style.fg(fg);
		}
	}
	let pad_limit = if is_sbs {
		boundary.map_or(content_width, |b| {
			line.spans[..b]
				.iter()
				.map(|s| display_width(s.content.as_ref()))
				.sum()
		})
	} else {
		width
	};
	let left_panel_width: usize = line.spans[..apply_end]
		.iter()
		.map(|s| display_width(s.content.as_ref()))
		.sum();
	if left_panel_width < pad_limit {
		let pad = pad_limit - left_panel_width;
		line.spans.insert(
			apply_end,
			Span::styled(Cow::Owned(" ".repeat(pad)), bg_style),
		);
	}
	line
}

#[cfg(test)]
mod tests {
	use super::{run_delta, DeltaParams};
	use asyncgit::sync::RepoPath;
	use std::fs;
	use tempfile::TempDir;

	/// Build a repo with one committed file, then delete the file
	/// from the workdir. Returns (tempdir, repo_path, filename).
	fn setup_deleted_workdir() -> (TempDir, RepoPath, String) {
		let td = TempDir::new().unwrap();
		for args in [
			&["init", "-q"][..],
			&["config", "user.email", "t@t.t"][..],
			&["config", "user.name", "t"][..],
		] {
			let status = std::process::Command::new("git")
				.args(args)
				.current_dir(td.path())
				.status()
				.unwrap();
			assert!(status.success(), "git {:?}", args);
		}

		let file = "foo.txt";
		fs::write(td.path().join(file), b"line1\nline2\nline3\n")
			.unwrap();
		for args in
			[&["add", file][..], &["commit", "-qm", "init"][..]]
		{
			let status = std::process::Command::new("git")
				.args(args)
				.current_dir(td.path())
				.status()
				.unwrap();
			assert!(status.success(), "git {:?}", args);
		}

		fs::remove_file(td.path().join(file)).unwrap();

		let repo_path = RepoPath::Path(td.path().to_path_buf());
		(td, repo_path, file.to_string())
	}

	fn make_params(
		path: &str,
		diff_type: asyncgit::DiffType,
	) -> DeltaParams {
		DeltaParams {
			path: path.to_string(),
			diff_type,
			width: 80,
			side_by_side: false,
			diff_hash: 0,
		}
	}

	fn assert_commit_patch(
		repo: &RepoPath,
		id: asyncgit::sync::CommitId,
		path: &str,
		expected: &str,
	) -> anyhow::Result<()> {
		use asyncgit::{sync, DiffType};

		let diff =
			sync::get_diff_commit(repo, id, path.into(), None)?;
		assert!(!diff.hunks.is_empty(), "{path}");
		let params = make_params(path, DiffType::Commit(id));
		let work_dir = sync::utils::repo_work_dir(repo)?;
		let patch = super::git_patch(repo, &work_dir, &params, &diff)
			.expect("git patch");
		assert!(
			String::from_utf8(patch)?.lines().any(|l| l == expected),
			"{path}: missing {expected}"
		);
		Ok(())
	}

	#[test]
	fn root_patch_ignores_log_show_root() -> anyhow::Result<()> {
		use asyncgit::sync;

		let (dir, git) = git2_testing::repo_init_empty();
		git.config()?.set_bool("log.showRoot", false)?;
		let repo = RepoPath::Path(dir.path().to_owned());
		let file = "-first file.txt";
		fs::write(dir.path().join(file), "initial\n")?;
		sync::stage_add_file(&repo, std::path::Path::new(file))?;
		let id = sync::commit(&repo, "initial")?;
		assert_commit_patch(&repo, id, file, "+initial")
	}

	#[test]
	fn stash_patch_matches_the_preview() -> anyhow::Result<()> {
		use asyncgit::sync;
		use std::path::Path;

		let (dir, _repo) = git2_testing::repo_init();
		let root = dir.path();
		let repo = RepoPath::Path(root.to_owned());
		let staged = "staged.txt";
		let unstaged = "worktree.txt";
		for path in [staged, unstaged] {
			fs::write(root.join(path), "base\n")?;
			sync::stage_add_file(&repo, Path::new(path))?;
		}
		sync::commit(&repo, "base")?;
		fs::write(root.join(staged), "in index\n")?;
		sync::stage_add_file(&repo, Path::new(staged))?;
		fs::write(root.join(unstaged), "in worktree\n")?;
		fs::write(root.join("new.txt"), "untracked\n")?;
		let id = sync::stash_save(&repo, None, true, false)?;
		assert_commit_patch(&repo, id, staged, "+in index")?;
		assert_commit_patch(&repo, id, unstaged, "+in worktree")?;
		assert_commit_patch(&repo, id, "new.txt", "+untracked")
	}

	/// `git diff <path>` for a deleted file used to fail with an
	/// "ambiguous argument" error because the path was passed
	/// without a `--` separator. The fix adds `--` so the diff is
	/// produced correctly.
	#[test]
	fn run_delta_deleted_workdir() {
		// Skip if `delta` binary is not on PATH.
		if std::process::Command::new("delta")
			.arg("--version")
			.stdout(std::process::Stdio::null())
			.stderr(std::process::Stdio::null())
			.status()
			.is_err()
		{
			eprintln!("skipping: delta binary not on PATH");
			return;
		}

		let (_td, repo_path, file) = setup_deleted_workdir();
		let diff = asyncgit::sync::diff::get_diff(
			&repo_path, &file, false, None,
		)
		.expect("read diff");
		let params = make_params(&file, asyncgit::DiffType::WorkDir);
		let result = run_delta(&repo_path, &params, &diff);
		assert!(
			result.is_some(),
			"run_delta should produce output for a deleted workdir file"
		);
		let processed = result.unwrap();
		assert!(
			!processed.lines.is_empty(),
			"delta output should not be empty for a deleted workdir file"
		);
	}

	#[test]
	fn split_delta_tracks_both_sides_of_a_replacement() {
		if which::which("delta").is_err() {
			return;
		}
		let (td, repo, file) = setup_deleted_workdir();
		fs::write(
			td.path().join(&file),
			b"line1\nline2 changed\nline3\n",
		)
		.expect("replace second line");
		let diff =
			asyncgit::sync::diff::get_diff(&repo, &file, false, None)
				.expect("read diff");
		let mut params =
			make_params(&file, asyncgit::DiffType::WorkDir);
		params.side_by_side = true;
		let result = run_delta(&repo, &params, &diff)
			.expect("render split delta");
		assert!(result.positions.iter().any(|[old, new]| {
			old.is_some_and(|p| {
				p.old_lineno == Some(2) && p.new_lineno.is_none()
			}) && new.is_some_and(|p| {
				p.new_lineno == Some(2) && p.old_lineno.is_none()
			})
		}));
	}

	#[test]
	fn run_delta_deleted_stage() {
		if std::process::Command::new("delta")
			.arg("--version")
			.stdout(std::process::Stdio::null())
			.stderr(std::process::Stdio::null())
			.status()
			.is_err()
		{
			eprintln!("skipping: delta binary not on PATH");
			return;
		}

		let (td, repo_path, file) = setup_deleted_workdir();

		// stage the deletion via `git rm` (the workdir file is already
		// gone, which is exactly the scenario that used to break).
		let status = std::process::Command::new("git")
			.args(["rm", "--cached", &file])
			.current_dir(td.path())
			.status()
			.unwrap();
		assert!(status.success(), "git rm --cached should succeed");

		let diff = asyncgit::sync::diff::get_diff(
			&repo_path, &file, true, None,
		)
		.expect("read diff");
		let params = make_params(&file, asyncgit::DiffType::Stage);
		let result = run_delta(&repo_path, &params, &diff);
		assert!(
			result.is_some(),
			"run_delta should produce output for a deleted staged file"
		);
		let processed = result.unwrap();
		assert!(
			!processed.lines.is_empty(),
			"delta output should not be empty for a deleted staged file"
		);
	}
}
