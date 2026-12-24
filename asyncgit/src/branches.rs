use crate::{
	asyncjob::{AsyncJob, RunParams},
	error::Result,
	sync::{branch::get_branches_info, BranchInfo, RepoPath},
	AsyncGitNotification,
};
use std::sync::{Arc, Mutex};

type Response = Result<Vec<BranchInfo>>;

/// A branch enumeration and its single-use result.
#[derive(Clone, Default)]
pub struct AsyncBranchesJob {
	request: Option<(RepoPath, bool)>,
	response: Arc<Mutex<Option<Response>>>,
}

impl AsyncBranchesJob {
	///
	pub fn new(repo: RepoPath, local_branches: bool) -> Self {
		Self {
			request: Some((repo, local_branches)),
			response: Arc::default(),
		}
	}

	/// Polling an unfinished job must not consume its request.
	pub fn result(&self) -> Option<Result<Vec<BranchInfo>>> {
		self.response.lock().ok()?.take()
	}
}

impl AsyncJob for AsyncBranchesJob {
	type Notification = AsyncGitNotification;
	type Progress = ();

	fn run(
		&mut self,
		_params: RunParams<Self::Notification, Self::Progress>,
	) -> Result<Self::Notification> {
		if let Some((repo, local)) = self.request.take() {
			let result = get_branches_info(&repo, local);
			*self.response.lock()? = Some(result);
		}
		Ok(AsyncGitNotification::Branches)
	}
}
