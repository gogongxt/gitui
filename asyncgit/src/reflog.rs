use crate::{
	error::Result,
	sync::{get_reflog, repo_dir, ReflogEntry, RepoPath},
	AsyncGitNotification,
};
use crossbeam_channel::Sender;
use std::{
	sync::{Arc, Mutex},
	time::SystemTime,
};

#[derive(Default)]
struct State {
	entries: Arc<[ReflogEntry]>,
	// A missing log is a valid (empty) result, distinct from first load.
	loaded: bool,
	stamp: Option<(SystemTime, u64)>,
	pending: bool,
}

/// Latest HEAD reflog for this worktree.
pub struct AsyncReflog {
	state: Arc<Mutex<State>>,
	sender: Sender<AsyncGitNotification>,
	repo: RepoPath,
}
impl AsyncReflog {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
	) -> Self {
		Self {
			repo,
			state: Arc::default(),
			sender: sender.clone(),
		}
	}
	///
	pub fn is_pending(&self) -> bool {
		self.state.lock().is_ok_and(|s| s.pending)
	}
	/// Return the previous view while a changed log is read off-thread.
	pub fn fetch(&self) -> Result<Arc<[ReflogEntry]>> {
		let mut state = self.state.lock()?;
		let entries = state.entries.clone();
		if state.pending {
			return Ok(entries);
		}
		let repo = self.repo.clone();
		let sender = self.sender.clone();
		let stamp = repo_dir(&repo)?
			.join("logs/HEAD")
			.metadata()
			.and_then(|m| Ok((m.modified()?, m.len())))
			.ok();
		if state.loaded && state.stamp == stamp {
			return Ok(entries);
		}
		state.pending = true;
		drop(state);
		let state = self.state.clone();
		rayon_core::spawn(move || {
			let result = get_reflog(&repo);
			if let Ok(mut state) = state.lock() {
				state.pending = false;
				match result {
					Ok(items) => {
						state.entries = items.into();
						state.loaded = true;
						state.stamp = stamp;
					}
					Err(e) => {
						log::error!("failed to get reflog: {e}");
						return;
					}
				}
			}
			let _ = sender.send(AsyncGitNotification::Reflog);
		});
		Ok(entries)
	}
}
