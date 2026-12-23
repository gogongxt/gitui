use crate::{
	error::Result,
	sync::{self, diff::DiffOptions, RepoPath},
	AsyncGitNotification,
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

#[derive(Default)]
struct State {
	last: Option<LineStats>,
	pending: bool,
	next: Option<DiffOptions>,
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
		let mut state = self.state.lock()?;
		if state.pending {
			state.next = Some(options);
			return Ok(());
		}
		state.pending = true;
		drop(state);
		let state = self.state.clone();
		let repo = self.repo.clone();
		let sender = self.sender.clone();
		rayon_core::spawn(move || {
			let mut options = options;
			loop {
				let result = Self::compute(&repo, options);
				let Ok(mut state) = state.lock() else {
					return;
				};
				if let Some(next) = state.next.take() {
					options = next;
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
		options: DiffOptions,
	) -> Result<LineStats> {
		Ok(LineStats {
			staged: sync::diff::get_staged_line_stats(
				repo,
				Some(options),
			)?,
			unstaged: sync::diff::get_unstaged_line_stats(
				repo,
				Some(options),
			)?,
		})
	}
}
