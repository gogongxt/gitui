use asyncgit::{
	asyncjob::{AsyncJob, AsyncSingleJob, RunParams},
	AsyncGitNotification, Result,
};
use crossbeam_channel::{bounded, Receiver, Sender};
use std::sync::Arc;

#[derive(Clone)]
struct Read(Arc<dyn Fn() + Send + Sync>);

impl AsyncJob for Read {
	type Notification = AsyncGitNotification;
	type Progress = ();

	fn run(
		&mut self,
		_params: RunParams<Self::Notification, Self::Progress>,
	) -> Result<Self::Notification> {
		(self.0)();
		Ok(AsyncGitNotification::RefPicker)
	}
}

/// Each request owns its reply channel. A late notification can never
/// deliver an old list or preview into a new selection.
pub(super) struct Worker<T> {
	jobs: AsyncSingleJob<Read>,
	reply: Option<Receiver<Result<T>>>,
}

impl<T: Send + 'static> Worker<T> {
	pub fn new(sender: &Sender<AsyncGitNotification>) -> Self {
		Self {
			jobs: AsyncSingleJob::new(sender.clone()),
			reply: None,
		}
	}

	pub fn request(
		&mut self,
		read: impl Fn() -> Result<T> + Send + Sync + 'static,
	) {
		let (tx, rx) = bounded(1);
		self.reply = Some(rx);
		self.jobs.spawn(Read(Arc::new(move || {
			let _ = tx.send(read());
		})));
	}

	pub fn take(&mut self) -> Option<Result<T>> {
		self.jobs.take_last();
		let result = self.reply.as_ref()?.try_recv().ok()?;
		self.reply = None;
		Some(result)
	}

	pub const fn pending(&self) -> bool {
		self.reply.is_some()
	}

	pub fn cancel(&mut self) {
		self.reply = None;
		self.jobs.cancel();
	}
}
