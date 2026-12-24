use crate::{
	error::Result,
	sync::{
		commit_files::{
			get_commit_files_with_stats, CommitFiles, OldNew,
		},
		CommitId, RepoPath,
	},
	AsyncGitNotification, StatusItem,
};
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct State {
	current: Option<(CommitFilesParams, Arc<CommitFiles>)>,
	requested: Option<CommitFilesParams>,
}

///
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct CommitFilesParams {
	///
	pub id: CommitId,
	///
	pub other: Option<CommitId>,
}

impl From<CommitId> for CommitFilesParams {
	fn from(id: CommitId) -> Self {
		Self { id, other: None }
	}
}

impl From<(CommitId, CommitId)> for CommitFilesParams {
	fn from((id, other): (CommitId, CommitId)) -> Self {
		Self {
			id,
			other: Some(other),
		}
	}
}

impl From<OldNew<CommitId>> for CommitFilesParams {
	fn from(old_new: OldNew<CommitId>) -> Self {
		Self {
			id: old_new.new,
			other: Some(old_new.old),
		}
	}
}

/// Fetch the newest selection without queuing work for every keystroke.
pub struct AsyncCommitFiles {
	state: Arc<Mutex<State>>,
	sender: Sender<AsyncGitNotification>,
	repo: RepoPath,
}
impl AsyncCommitFiles {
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
	pub fn current(
		&self,
	) -> Result<Option<(CommitFilesParams, Vec<StatusItem>)>> {
		let current = self.state.lock()?.current.clone();
		Ok(current.map(|(id, result)| (id, result.files.clone())))
	}

	/// Only expose totals together with the files for this selection.
	pub fn current_for(
		&self,
		params: CommitFilesParams,
	) -> Result<Option<Arc<CommitFiles>>> {
		Ok(self
			.state
			.lock()?
			.current
			.as_ref()
			.filter(|(id, _)| *id == params)
			.map(|(_, result)| Arc::clone(result)))
	}
	///
	pub fn is_pending(&self) -> bool {
		self.state
			.lock()
			.is_ok_and(|state| state.requested.is_some())
	}
	///
	pub fn fetch(&self, params: CommitFilesParams) -> Result<()> {
		let mut state = self.state.lock()?;
		if state.requested.is_some() {
			state.requested = Some(params);
			return Ok(());
		}
		if state.current.as_ref().is_some_and(|c| c.0 == params) {
			return Ok(());
		}
		state.requested = Some(params);
		drop(state);
		let state = self.state.clone();
		let sender = self.sender.clone();
		let repo = self.repo.clone();
		rayon_core::spawn(move || {
			let mut params = params;
			loop {
				let result = get_commit_files_with_stats(
					&repo,
					params.id,
					params.other,
				)
				.map(Arc::new);
				let Ok(mut state) = state.lock() else { return };
				if let Some(newer) =
					state.requested.filter(|p| *p != params)
				{
					params = newer;
					continue;
				}
				state.requested = None;
				match result {
					Ok(items) => {
						state.current = Some((params, items));
					}
					Err(e) => {
						log::error!(
							"failed to load commit files: {e}"
						);
						return;
					}
				}
				break;
			}
			let _ = sender.send(AsyncGitNotification::CommitFiles);
		});
		Ok(())
	}
}
