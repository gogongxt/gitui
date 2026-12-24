use crate::{
	error::Result,
	sync::{
		self, diff::DiffOptions, status::StatusItemType, RepoPath,
	},
	AsyncGitNotification, StatusItem,
};
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};

/// Aggregate staged and unstaged line counts.
#[derive(Default, Hash, Clone, Copy, PartialEq, Eq)]
pub struct LineStats {
	/// total (added, deleted) across all staged files
	pub staged: (usize, usize),
	/// total (added, deleted) across unstaged tracked files
	/// (untracked files excluded)
	pub unstaged: (usize, usize),
}

enum Workdir {
	Clean,
	Paths(Vec<String>),
	All,
}

impl Workdir {
	fn from_changes(items: &[StatusItem]) -> Self {
		// Large pathspec lists can cost more than one bulk scan. Rewrites may
		// omit the old name, and a lossy path cannot be round-tripped to Git.
		if items.is_empty() {
			Self::Clean
		} else if items.len() <= 16
			&& items.iter().all(|item| {
				matches!(
					item.status,
					StatusItemType::Modified
						| StatusItemType::Deleted
						| StatusItemType::New
				) && !item.path.contains(char::REPLACEMENT_CHARACTER)
			}) {
			Self::Paths(
				items.iter().map(|item| item.path.clone()).collect(),
			)
		} else {
			Self::All
		}
	}
}

struct Request {
	options: DiffOptions,
	staged: bool,
	workdir: Workdir,
}

#[derive(Default)]
struct State {
	last: Option<LineStats>,
	pending: bool,
	next: Option<Request>,
}
/// A single worker combines refreshes arriving during a bulk diff.
pub struct AsyncLineStats {
	state: Arc<Mutex<State>>,
	repo: RepoPath,
	sender: Sender<AsyncGitNotification>,
}
impl AsyncLineStats {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			state: Arc::default(),
			repo,
			sender: sender.clone(),
		}
	}
	///
	pub fn last(&self) -> Result<Option<LineStats>> {
		Ok(self.state.lock()?.last)
	}
	///
	pub fn is_pending(&self) -> bool {
		self.state.lock().is_ok_and(|s| s.pending)
	}
	/// A second refresh with identical options may still mean new file contents.
	pub fn fetch(&self, options: DiffOptions) -> Result<()> {
		self.request(Request {
			options,
			staged: true,
			workdir: Workdir::All,
		})
	}

	/// Use a completed status scan to avoid diffing clean panes.
	pub fn fetch_for_status(
		&self,
		options: DiffOptions,
		staged: &[StatusItem],
		workdir: &[StatusItem],
	) -> Result<()> {
		self.request(Request {
			options,
			staged: !staged.is_empty(),
			workdir: Workdir::from_changes(workdir),
		})
	}

	fn request(&self, request: Request) -> Result<()> {
		let mut state = self.state.lock()?;
		if state.pending {
			state.next = Some(request);
			return Ok(());
		}
		state.pending = true;
		drop(state);
		let state = self.state.clone();
		let repo = self.repo.clone();
		let sender = self.sender.clone();
		rayon_core::spawn(move || {
			let mut request = request;
			loop {
				let result = Self::compute(&repo, &request);
				let Ok(mut state) = state.lock() else {
					return;
				};
				if let Some(next) = state.next.take() {
					request = next;
					continue;
				}
				state.pending = false;
				match result {
					Ok(counts) => state.last = Some(counts),
					Err(e) => log::error!("line stats: {e}"),
				}
				break;
			}
			let _ = sender.send(AsyncGitNotification::LineStats);
		});
		Ok(())
	}
	fn compute(
		repo: &RepoPath,
		request: &Request,
	) -> Result<LineStats> {
		let options = Some(request.options);
		let staged = if request.staged {
			sync::diff::get_staged_line_stats(repo, options)?
		} else {
			(0, 0)
		};
		let unstaged = match &request.workdir {
			Workdir::Clean => (0, 0),
			Workdir::Paths(paths) => {
				sync::diff::unstaged_stats_for_paths(
					repo, options, paths,
				)?
			}
			Workdir::All => {
				sync::diff::get_unstaged_line_stats(repo, options)?
			}
		};
		Ok(LineStats { staged, unstaged })
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::{
		status::{get_status, StatusType},
		tests::{repo_init, write_commit_file},
	};
	use std::fs;

	#[test]
	fn clean_panes_do_not_open_the_repository() -> Result<()> {
		let request = Request {
			options: DiffOptions::default(),
			staged: false,
			workdir: Workdir::from_changes(&[]),
		};
		let stats = AsyncLineStats::compute(
			&"nonexistent-repo".into(),
			&request,
		)?;
		assert_eq!(stats.staged, (0, 0));
		assert_eq!(stats.unstaged, (0, 0));
		Ok(())
	}

	#[test]
	fn sparse_stats_match_bulk_for_edits_deletions_and_untracked_files(
	) -> Result<()> {
		let (dir, repo) = repo_init()?;
		let path = RepoPath::from(dir.path().to_owned());
		write_commit_file(&repo, "edited.txt", "a\nb\n", "base");
		write_commit_file(&repo, "removed.txt", "x\n", "base");
		fs::write(dir.path().join("edited.txt"), "a \nb\nc\n")?;
		fs::remove_file(dir.path().join("removed.txt"))?;
		fs::write(dir.path().join("untracked"), "not tracked\n")?;
		let items = get_status(&path, StatusType::WorkingDir, None)?;
		let workdir = Workdir::from_changes(&items);
		assert!(matches!(workdir, Workdir::Paths(_)));
		let options = DiffOptions {
			ignore_whitespace: true,
			..DiffOptions::default()
		};
		let request = Request {
			options,
			staged: false,
			workdir,
		};
		let stats = AsyncLineStats::compute(&path, &request)?;
		assert_eq!(stats.unstaged, (1, 1));
		assert_eq!(
			stats.unstaged,
			sync::diff::get_unstaged_line_stats(
				&path,
				Some(options)
			)?
		);
		Ok(())
	}
}
