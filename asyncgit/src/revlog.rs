use crate::{
	error::Result,
	graph::{GraphRow, GraphWalker},
	sync::{
		get_commits_info_from_repo, gix_repo, repo, CommitId,
		CommitInfo, LogRefs, LogWalker, LogWalkerWithoutFilter,
		RepoPath, SharedCommitFilterFn, WalkEntry,
	},
	AsyncGitNotification, Error,
};
use crossbeam_channel::Sender;
use scopetime::scope_time;
use std::{
	collections::HashSet,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc, Mutex,
	},
	thread,
	time::{Duration, Instant},
};

///
#[derive(PartialEq, Eq, Debug)]
pub enum FetchStatus {
	/// previous fetch still running
	Pending,
	/// no change expected
	NoChange,
	/// new walk was started
	Started,
}

/// Which commits the log presents from the same topological walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogScope {
	/// Include all commit-valued references.
	AllRefs,
	/// Include every ancestor of HEAD, following all parents of merges.
	Head,
}

/// A kind of commit to jump to in the delivered log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLandmark {
	/// HEAD and its first-parent chain.
	Mainline,
	/// A commit with more than one parent.
	Merge,
	/// A commit pointed to by one or more tags.
	Tag,
}

/// A snapshot replacement or an append to the current history.
pub struct LogBatch {
	/// Present only on replacement.
	pub refs: Option<Arc<LogRefs>>,
	/// IDs in the requested scope.
	pub commits: Vec<CommitId>,
	/// First window decoded by the worker, when it matches the new list.
	pub preview: Vec<CommitInfo>,
}

// All positions refer to `entries`, so no landmark needs a copy of
// its commit ID. `on_head` maps a compact HEAD row back to that walk.
#[derive(Default)]
struct LogIndex {
	on_head: Vec<usize>,
	mainline: Vec<usize>,
	merges: Vec<usize>,
	head_merges: Vec<usize>,
	tags: Vec<usize>,
	head_tags: Vec<usize>,
}

impl LogIndex {
	fn append(&mut self, batch: &mut Self) {
		self.on_head.append(&mut batch.on_head);
		self.mainline.append(&mut batch.mainline);
		self.merges.append(&mut batch.merges);
		self.head_merges.append(&mut batch.head_merges);
		self.tags.append(&mut batch.tags);
		self.head_tags.append(&mut batch.head_tags);
	}

	fn positions(
		&self,
		scope: LogScope,
		kind: LogLandmark,
	) -> &[usize] {
		match (scope, kind) {
			(_, LogLandmark::Mainline) => &self.mainline,
			(LogScope::AllRefs, LogLandmark::Merge) => &self.merges,
			(LogScope::Head, LogLandmark::Merge) => &self.head_merges,
			(LogScope::AllRefs, LogLandmark::Tag) => &self.tags,
			(LogScope::Head, LogLandmark::Tag) => &self.head_tags,
		}
	}
}

#[derive(Default)]
struct AsyncLogResult {
	preview: Vec<CommitInfo>,
	completed_refs: Option<Arc<LogRefs>>,
	refs: Option<Arc<LogRefs>>,
	delivered_scope: Option<LogScope>,
	index: LogIndex,
	last_check: Option<Instant>,
	commits: Vec<CommitId>,
	duration: Duration,
	// The graph consumes parent links lazily, even after the UI drains the IDs.
	entries: Vec<WalkEntry>,
	walker: GraphWalker,
}

/// Drives the background commit-log walker and exposes graph rows.
pub struct AsyncLog {
	current: Arc<Mutex<AsyncLogResult>>,
	current_head: Mutex<Option<CommitId>>,
	sender: Sender<AsyncGitNotification>,
	pending: Arc<AtomicBool>,
	background: Arc<AtomicBool>,
	filter: Option<SharedCommitFilterFn>,
	partial_extract: AtomicBool,
	repo: RepoPath,
}

static LIMIT_COUNT: usize = 3000;
static SLEEP_FOREGROUND: Duration = Duration::from_millis(2);
static SLEEP_BACKGROUND: Duration = Duration::from_secs(1);

impl AsyncLog {
	///
	pub fn new(
		repo: RepoPath,
		sender: &Sender<AsyncGitNotification>,
		filter: Option<SharedCommitFilterFn>,
	) -> Self {
		Self {
			repo,
			current: Arc::default(),
			current_head: Mutex::new(None),
			sender: sender.clone(),
			pending: Arc::new(AtomicBool::new(false)),
			background: Arc::new(AtomicBool::new(false)),
			filter,
			partial_extract: AtomicBool::new(false),
		}
	}

	/// Computes graph rows for `commit_slice` starting at `global_start`.
	///
	/// Driven lazily. Processes only as many walked commits as the
	/// viewport requires, resolving their parents on demand.
	///
	/// Returns `None` when the background walk hasn't reached
	/// `global_start + commit_slice.len()` yet.
	pub fn get_graph_rows(
		&self,
		commit_slice: &[CommitId],
		global_start: usize,
		branch_tips: &HashSet<CommitId>,
		stashes: &HashSet<CommitId>,
		head_id: Option<&CommitId>,
	) -> Option<Vec<GraphRow>> {
		let needed_end = global_start + commit_slice.len();

		let mut current = self.current.lock().ok()?;
		let AsyncLogResult {
			walker,
			entries,
			delivered_scope,
			..
		} = &mut *current;
		if *delivered_scope != Some(LogScope::AllRefs) {
			return None;
		}
		// A new walk can replace the graph between extracting a batch and drawing it.
		if !entries
			.get(global_start..needed_end)?
			.iter()
			.map(|(id, _)| id)
			.eq(commit_slice)
		{
			return None;
		}

		// the walker may already be ahead of the requested range
		// (you know, scrolling up), so only feed it entries
		// we know it is yet to have seen
		let processed =
			walker.processed_commit_count().min(needed_end);

		// Parents were already decoded by the walk and are carried
		// along in `entries`, so folding a commit into the graph is
		// pure in-memory work.
		for (id, parents) in &entries[processed..needed_end] {
			walker.process_with_head(*id, parents, head_id);
		}

		Some(walker.compute_rows(
			commit_slice,
			global_start,
			branch_tips,
			stashes,
			head_id,
		))
	}

	///
	pub fn count(&self) -> Result<usize> {
		Ok(self.current.lock()?.commits.len())
	}

	///
	pub fn get_slice(
		&self,
		start_index: usize,
		amount: usize,
	) -> Result<Vec<CommitId>> {
		if self.partial_extract.load(Ordering::Relaxed) {
			return Err(Error::Generic(String::from("Faulty usage of AsyncLog: Cannot partially extract items and rely on get_items slice to still work!")));
		}

		let list = &self.current.lock()?.commits;
		let list_len = list.len();
		let min = start_index.min(list_len);
		let max = min + amount;
		let max = max.min(list_len);
		Ok(list[min..max].to_vec())
	}

	///
	pub fn get_items(&self) -> Result<Vec<CommitId>> {
		if self.partial_extract.load(Ordering::Relaxed) {
			return Err(Error::Generic(String::from("Faulty usage of AsyncLog: Cannot partially extract items and rely on get_items slice to still work!")));
		}

		let list = &self.current.lock()?.commits;
		Ok(list.clone())
	}

	///
	pub fn extract_items(&self) -> Result<Vec<CommitId>> {
		Ok(self.extract_batch(LogScope::AllRefs)?.1)
	}

	/// A change of refs or scope replaces the list; subsequent batches append.
	pub fn extract_batch(
		&self,
		scope: LogScope,
	) -> Result<(Option<Arc<LogRefs>>, Vec<CommitId>)> {
		let batch = self.extract_window(scope)?;
		Ok((batch.refs, batch.commits))
	}

	/// Take the IDs and their prefetched first window under the same lock.
	pub fn extract_window(
		&self,
		scope: LogScope,
	) -> Result<LogBatch> {
		self.partial_extract.store(true, Ordering::Relaxed);
		let mut current = self.current.lock()?;
		let mut commits = std::mem::take(&mut current.commits);
		if current.refs.is_none() {
			return Ok(LogBatch {
				refs: None,
				commits,
				preview: Vec::new(),
			});
		}
		let previous = current.delivered_scope.replace(scope);
		let replace = previous != Some(scope);
		let refs = current.refs.as_ref().filter(|_| replace).cloned();
		if scope == LogScope::Head {
			let start = if replace {
				0
			} else {
				current.entries.len() - commits.len()
			};
			let rows = &current.index.on_head;
			let first = rows.partition_point(|&i| i < start);
			commits.clear();
			commits.extend(
				rows[first..].iter().map(|&i| current.entries[i].0),
			);
		} else if previous == Some(LogScope::Head) && replace {
			commits.clear();
			commits
				.extend(current.entries.iter().map(|entry| entry.0));
		}
		let mut preview = std::mem::take(&mut current.preview);
		if !preview
			.iter()
			.map(|c| &c.id)
			.eq(commits.iter().take(preview.len()))
		{
			preview.clear();
		}
		Ok(LogBatch {
			refs,
			commits,
			preview,
		})
	}

	/// Find the nearest matching commit strictly after (`forward`) or
	/// before `from`, a global row in the last delivered scope.
	/// Returns `None` for an invalid row or at either end; never wraps.
	pub fn landmark(
		&self,
		from: usize,
		kind: LogLandmark,
		forward: bool,
	) -> Option<CommitId> {
		let current = self.current.lock().ok()?;
		let scope = current.delivered_scope?;
		// The worker indexes whole batches, but the undrained suffix
		// of the walk is not yet part of the displayed list.
		let end = current
			.entries
			.len()
			.checked_sub(current.commits.len())?;
		let from = match scope {
			LogScope::AllRefs => from,
			LogScope::Head => *current.index.on_head.get(from)?,
		};
		if from >= end {
			return None;
		}
		let positions = current.index.positions(scope, kind);
		let target = if forward {
			positions.partition_point(|&i| i <= from)
		} else {
			positions.partition_point(|&i| i < from).checked_sub(1)?
		};
		let &row = positions.get(target)?;
		(row < end).then(|| current.entries[row].0)
	}

	///
	pub fn get_last_duration(&self) -> Result<Duration> {
		Ok(self.current.lock()?.duration)
	}

	///
	pub fn is_pending(&self) -> bool {
		self.pending.load(Ordering::Relaxed)
	}

	///
	pub fn set_background(&self) {
		self.background.store(true, Ordering::Relaxed);
	}

	///
	pub fn fetch(&self) -> Result<FetchStatus> {
		self.fetch_with_preview(0, 0)
	}

	/// Prefetch at most one display window when the history changes.
	pub fn fetch_with_preview(
		&self,
		rows: usize,
		width: usize,
	) -> Result<FetchStatus> {
		let resumed = self.background.swap(false, Ordering::Relaxed);
		if self.is_pending() {
			return Ok(FetchStatus::Pending);
		}

		if self.filter.is_some() {
			let head = repo(&self.repo)?
				.head()
				.ok()
				.and_then(|r| r.target())
				.map(CommitId::new);
			let mut current_head = self.current_head.lock()?;
			if head == *current_head {
				return Ok(FetchStatus::NoChange);
			}
			*current_head = head;
			self.current.lock()?.commits.clear();
			self.partial_extract.store(false, Ordering::Relaxed);
			if head.is_none() {
				return Ok(FetchStatus::NoChange);
			}
		} else {
			let mut current = self.current.lock()?;
			if !resumed
				&& current.last_check.is_some_and(|time| {
					time.elapsed() < Duration::from_secs(2)
				}) {
				return Ok(FetchStatus::NoChange);
			}
			current.last_check = Some(Instant::now());
		}
		self.pending.store(true, Ordering::Relaxed);
		let arc_current = Arc::clone(&self.current);
		let sender = self.sender.clone();
		let arc_pending = Arc::clone(&self.pending);
		let arc_background = Arc::clone(&self.background);
		let filter = self.filter.clone();
		let repo_path = self.repo.clone();

		rayon_core::spawn(move || {
			scope_time!("async::revlog");
			let result = filter.map_or_else(
				|| {
					Self::fetch_helper_without_filter(
						&repo_path,
						&arc_current,
						&arc_background,
						&sender,
						(rows, width),
					)
				},
				|filter| {
					Self::fetch_helper_with_filter(
						&repo_path,
						&arc_current,
						&arc_background,
						&sender,
						filter,
					)
				},
			);
			if let Err(err) = result {
				log::error!("log walk failed: {err}");
			}

			arc_pending.store(false, Ordering::Relaxed);

			Self::notify(&sender);
		});

		Ok(FetchStatus::Started)
	}

	/// A filtered walk yields a disconnected subset of the history,
	/// which the graph cannot represent, so no topology entries are
	/// collected here.
	fn fetch_helper_with_filter(
		repo_path: &RepoPath,
		arc_current: &Arc<Mutex<AsyncLogResult>>,
		arc_background: &Arc<AtomicBool>,
		sender: &Sender<AsyncGitNotification>,
		filter: SharedCommitFilterFn,
	) -> Result<()> {
		let r = repo(repo_path)?;
		let mut walker =
			LogWalker::new(&r, LIMIT_COUNT)?.filter(Some(filter));

		Self::walk_loop(
			|out, _| walker.read(out),
			arc_current,
			arc_background,
			sender,
			None,
		)?;

		log::trace!("revlog visited: {}", walker.visited());

		Ok(())
	}

	fn fetch_helper_without_filter(
		repo_path: &RepoPath,
		arc_current: &Arc<Mutex<AsyncLogResult>>,
		arc_background: &Arc<AtomicBool>,
		sender: &Sender<AsyncGitNotification>,
		(rows, width): (usize, usize),
	) -> Result<()> {
		// Resolve GIT_DIR and linked worktrees once for both the refs and the walk.
		let mut repo = gix_repo(repo_path)?;
		let previous = arc_current.lock()?.completed_refs.clone();
		let mut objects = git2::Repository::open(repo.git_dir())?;
		if let Some(workdir) = repo_path.workdir() {
			objects.set_workdir(workdir, false)?;
		}
		let Some(refs) =
			LogRefs::read_changed(&objects, previous.as_deref())?
		else {
			return Ok(());
		};

		let mut walker = LogWalkerWithoutFilter::from_tips(
			&mut repo,
			&objects,
			LIMIT_COUNT,
			refs.tips(),
		)?;

		// Reuse libgit2's parsed objects before releasing the walk's repository.
		let mut initial = Some(objects);
		Self::walk_loop(
			|out, preview| {
				let count = walker.read(out)?;
				if let Some(repo) =
					initial.take().filter(|_| rows > 0 && count > 0)
				{
					let ids: Vec<_> =
						out.iter().take(rows).map(|e| e.0).collect();
					*preview = get_commits_info_from_repo(
						&repo, &ids, width,
					)
					.unwrap_or_default();
				}
				Ok(count)
			},
			arc_current,
			arc_background,
			sender,
			Some(Arc::new(refs)),
		)?;

		log::trace!("revlog visited: {}", walker.visited());

		Ok(())
	}

	/// Publish a new ref snapshot and its first batch atomically, including empty histories.
	fn walk_loop(
		mut read: impl FnMut(
			&mut Vec<WalkEntry>,
			&mut Vec<CommitInfo>,
		) -> Result<usize>,
		arc_current: &Arc<Mutex<AsyncLogResult>>,
		arc_background: &Arc<AtomicBool>,
		sender: &Sender<AsyncGitNotification>,
		refs: Option<Arc<LogRefs>>,
	) -> Result<()> {
		let start = Instant::now();
		let mut entries = Vec::with_capacity(LIMIT_COUNT);
		let mut first = true;
		let mut next_mainline = refs
			.as_ref()
			.and_then(|r| r.head.as_ref())
			.map(|head| head.id);
		let mut frontier: HashSet<_> =
			next_mainline.into_iter().collect();
		let mut tags: HashSet<_, foldhash::fast::RandomState> = refs
			.iter()
			.flat_map(|r| r.tags.keys().copied())
			.collect();
		let mut index = LogIndex::default();
		let mut row = 0;
		loop {
			let mut preview = Vec::new();
			let done = read(&mut entries, &mut preview)? == 0;
			if refs.is_some() {
				// Children precede parents. Follow every parent for the
				// HEAD scope, but just the next first parent for mainline.
				for (id, parents) in &entries {
					let reachable = frontier.remove(id);
					if reachable {
						frontier.extend(parents.iter().copied());
						index.on_head.push(row);
						if next_mainline.as_ref() == Some(id) {
							index.mainline.push(row);
							next_mainline = parents.first().copied();
						}
					}
					if parents.len() > 1 {
						index.merges.push(row);
						if reachable {
							index.head_merges.push(row);
						}
					}
					if tags.remove(id) {
						index.tags.push(row);
						if reachable {
							index.head_tags.push(row);
						}
					}
					row += 1;
				}
			}
			let mut current = arc_current.lock()?;
			if first && refs.is_some() {
				current.preview = preview;
				current.completed_refs = None;
				current.refs.clone_from(&refs);
				current.delivered_scope = None;
				current.index = LogIndex::default();
				current.walker = GraphWalker::new();
				current.entries.clear();
				current.commits.clear();
			}
			current.duration = start.elapsed();
			if done {
				current.completed_refs = refs;
				return Ok(());
			}
			first = false;
			current.commits.extend(entries.iter().map(|&(id, _)| id));
			if refs.is_some() {
				current.entries.append(&mut entries);
				current.index.append(&mut index);
			} else {
				entries.clear();
			}
			drop(current);
			Self::notify(sender);
			thread::sleep(Self::pause(arc_background));
		}
	}

	/// The pause between batches
	fn pause(arc_background: &Arc<AtomicBool>) -> Duration {
		if arc_background.load(Ordering::Relaxed) {
			SLEEP_BACKGROUND
		} else {
			SLEEP_FOREGROUND
		}
	}

	fn notify(sender: &Sender<AsyncGitNotification>) {
		let _ = sender.send(AsyncGitNotification::Log);
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::AtomicBool;
	use std::sync::{Arc, Mutex};

	use crossbeam_channel::unbounded;
	use serial_test::serial;
	use tempfile::TempDir;

	use crate::sync::tests::{debug_cmd_print, repo_init};
	use crate::sync::{RepoPath, Tag};
	use crate::{AsyncLog, LogLandmark};

	use super::{
		AsyncLogResult, CommitId, LogRefs, LogScope, Result,
	};

	#[test]
	fn incoming_lane_waits_for_head_in_a_later_batch() -> Result<()> {
		use smallvec::smallvec;
		let tip =
			CommitId::from_str_unchecked(&format!("{:040x}", 1))?;
		let head =
			CommitId::from_str_unchecked(&format!("{:040x}", 2))?;
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(".".into(), &tx, None);
		let mut refs = LogRefs::default();
		refs.head = Some(crate::sync::Head {
			name: "refs/heads/main".into(),
			id: head,
		});
		let graph = |ids: &[CommitId], start| {
			log.get_graph_rows(
				ids,
				start,
				&[tip, head].into(),
				&Default::default(),
				Some(&head),
			)
			.ok_or_else(|| {
				crate::Error::Generic("missing graph".into())
			})
		};
		let mut batch = 0;
		AsyncLog::walk_loop(
			|out, _| {
				batch += 1;
				match batch {
					1 => out.push((tip, smallvec![head])),
					2 => {
						let (_, ids) =
							log.extract_batch(LogScope::AllRefs)?;
						assert_eq!(ids, [tip]);
						let first = graph(&ids, 0)?;
						assert_eq!(first[0].lanes[0], None);
						assert_eq!(
							usize::from(first[0].commit_lane),
							1
						);
						out.push((head, smallvec![]));
					}
					_ => (),
				}
				Ok(out.len())
			},
			&log.current,
			&log.background,
			&tx,
			Some(Arc::new(refs)),
		)?;
		let (_, ids) = log.extract_batch(LogScope::AllRefs)?;
		assert_eq!(ids, [head]);
		let second = graph(&ids, 1)?;
		assert_eq!(second[0].branches, [(0.into(), 1.into())]);
		assert_eq!(graph(&[tip, head], 0)?[1], second[0]);
		assert_eq!(log.extract_batch(LogScope::Head)?.1, [head]);
		Ok(())
	}

	#[test]
	fn switching_scope_tracks_all_merge_parents_across_batches(
	) -> Result<()> {
		use smallvec::smallvec;
		use LogLandmark::Mainline;
		let [other, head, left, right, root] =
			[1, 2, 3, 4, 5].map(|i| {
				CommitId::from_str_unchecked(&format!("{i:040}"))
					.expect("test ID")
			});
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(".".into(), &tx, None);
		let mut refs = LogRefs::default();
		refs.head = Some(crate::sync::Head {
			name: "refs/heads/main".into(),
			id: head,
		});
		let mut batch = 0;
		AsyncLog::walk_loop(
			|out, _| {
				batch += 1;
				match batch {
					1 => out.extend([
						(other, smallvec![root]),
						(head, smallvec![left, right]),
					]),
					2 => {
						assert_eq!(
							log.landmark(0, Mainline, true),
							None
						);
						assert_eq!(
							log.extract_batch(LogScope::AllRefs)?.1,
							[other, head]
						);
						assert_eq!(
							log.landmark(0, Mainline, true),
							Some(head)
						);
						let (refs, commits) =
							log.extract_batch(LogScope::Head)?;
						assert!(refs.is_some());
						assert_eq!(commits, [head]);
						out.extend([
							(left, smallvec![root]),
							(right, smallvec![root]),
						]);
					}
					3 => {
						// Neither source nor target can be undelivered.
						assert_eq!(
							log.landmark(0, Mainline, true),
							None
						);
						assert_eq!(
							log.landmark(1, Mainline, false),
							None
						);
						assert_eq!(
							log.extract_batch(LogScope::Head)?,
							(None, vec![left, right])
						);
						assert_eq!(
							log.landmark(0, Mainline, true),
							Some(left)
						);
						out.push((root, smallvec![]));
					}
					_ => (),
				}
				Ok(out.len())
			},
			&log.current,
			&log.background,
			&tx,
			Some(Arc::new(refs)),
		)?;
		assert_eq!(log.landmark(1, Mainline, true), None);
		let (refs, commits) = log.extract_batch(LogScope::AllRefs)?;
		assert!(refs.is_some());
		assert_eq!(commits, [other, head, left, right, root]);
		assert_eq!(log.landmark(2, Mainline, true), Some(root));
		assert_eq!(
			log.extract_batch(LogScope::Head)?.1,
			[head, left, right, root]
		);
		assert_eq!(log.landmark(3, Mainline, false), Some(left));
		assert_eq!(
			log.extract_batch(LogScope::Head)?,
			(None, vec![])
		);
		Ok(())
	}

	#[test]
	fn landmarks_use_only_the_delivered_scope_and_snapshot(
	) -> Result<()> {
		use smallvec::smallvec;
		use LogLandmark::{Mainline, Merge};
		let [head, other, side, first, root] =
			[1, 2, 3, 4, 5].map(|i| {
				CommitId::from_str_unchecked(&format!("{i:040}"))
					.expect("test ID")
			});
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(".".into(), &tx, None);
		let publish = |refs, mut entries: Vec<_>| {
			AsyncLog::walk_loop(
				|out, _| {
					out.append(&mut entries);
					Ok(out.len())
				},
				&log.current,
				&log.background,
				&tx,
				Some(Arc::new(refs)),
			)
		};
		let mut refs = LogRefs::default();
		refs.head = Some(crate::sync::Head {
			name: "HEAD".into(),
			id: head,
		});
		refs.tags.insert(other, vec![Tag::new("topic")]);
		refs.tags
			.insert(side, vec![Tag::new("v2"), Tag::new("alias")]);
		refs.tags.insert(root, vec![Tag::new("v1")]);
		publish(
			refs,
			vec![
				(head, smallvec![first, side]),
				(other, smallvec![side, first]),
				(side, smallvec![root]),
				(first, smallvec![root]),
				(root, smallvec![]),
			],
		)?;
		log.extract_window(LogScope::AllRefs)?;
		assert_eq!(log.landmark(0, Merge, true), Some(other));
		assert_eq!(log.landmark(1, Merge, false), Some(head));
		assert_eq!(log.landmark(1, Merge, true), None);
		assert_eq!(
			log.landmark(0, LogLandmark::Tag, true),
			Some(other)
		);
		assert_eq!(
			log.landmark(2, LogLandmark::Tag, true),
			Some(root)
		);
		assert_eq!(log.landmark(usize::MAX, Merge, false), None);

		log.extract_window(LogScope::Head)?;
		assert_eq!(log.landmark(0, Merge, true), None);
		assert_eq!(log.landmark(1, Merge, false), Some(head));
		assert_eq!(log.landmark(0, Mainline, true), Some(first));
		assert_eq!(
			log.landmark(0, LogLandmark::Tag, true),
			Some(side)
		);
		assert_eq!(log.landmark(1, LogLandmark::Tag, false), None);
		assert_eq!(
			log.landmark(3, LogLandmark::Tag, false),
			Some(side)
		);

		// The replacement has tags, but no HEAD and no merges.
		let mut refs = LogRefs::default();
		refs.tags.insert(root, vec![Tag::new("v1")]);
		publish(
			refs,
			vec![(first, smallvec![root]), (root, smallvec![])],
		)?;
		assert_eq!(log.landmark(0, LogLandmark::Tag, true), None);
		log.extract_window(LogScope::AllRefs)?;
		assert_eq!(
			log.landmark(0, LogLandmark::Tag, true),
			Some(root)
		);
		assert_eq!(log.landmark(1, Merge, false), None);
		assert_eq!(log.landmark(1, Mainline, false), None);
		assert!(log
			.extract_window(LogScope::Head)?
			.commits
			.is_empty());
		assert_eq!(log.landmark(0, LogLandmark::Tag, true), None);
		Ok(())
	}

	fn scan(
		log: &AsyncLog,
	) -> Result<(Option<Arc<LogRefs>>, Vec<CommitId>)> {
		AsyncLog::fetch_helper_without_filter(
			&log.repo,
			&log.current,
			&log.background,
			&log.sender,
			(0, 0),
		)?;
		log.extract_batch(super::LogScope::AllRefs)
	}

	#[test]
	#[serial]
	fn preview_is_bounded_and_never_attached_to_a_different_scope(
	) -> Result<()> {
		let (dir, repo) = repo_init()?;
		let root = repo.head()?.peel_to_commit()?;
		let tree = root.tree()?;
		let sig = repo.signature()?;
		let topic = repo.commit(
			Some("refs/heads/topic"),
			&sig,
			&sig,
			"topic commit",
			&tree,
			&[&root],
		)?;
		let (tx, _rx) = unbounded();
		let load = || -> Result<AsyncLog> {
			let log = AsyncLog::new(
				RepoPath::Path(dir.path().into()),
				&tx,
				None,
			);
			AsyncLog::fetch_helper_without_filter(
				&log.repo,
				&log.current,
				&log.background,
				&tx,
				(1, 5),
			)?;
			Ok(log)
		};
		let log = load()?;
		let all = log.extract_window(LogScope::AllRefs)?;
		assert_eq!(all.commits, [topic.into(), root.id().into()]);
		assert_eq!(all.preview.len(), 1);
		assert_eq!(all.preview[0].id, all.commits[0]);
		assert_eq!(all.preview[0].message, "topic");
		assert!(log
			.extract_window(LogScope::AllRefs)?
			.preview
			.is_empty());
		let head = load()?.extract_window(LogScope::Head)?;
		assert_eq!(head.commits, [root.id().into()]);
		assert!(head.preview.is_empty());
		Ok(())
	}

	#[test]
	#[serial]
	fn all_refs_tracks_newer_unmerged_branch_without_moving_head(
	) -> Result<()> {
		let (dir, repo) = repo_init()?;
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(
			RepoPath::Path(dir.path().into()),
			&tx,
			None,
		);
		let root = repo.head()?.peel_to_commit()?;
		let tree = root.tree()?;
		let sig = repo.signature()?;
		let head = repo
			.commit(
				Some("HEAD"),
				&sig,
				&sig,
				"mainline",
				&tree,
				&[&root],
			)?
			.into();
		let root_id = root.id().into();
		let (_, first) = scan(&log)?;
		assert_eq!(first, [head, root_id]);
		assert_eq!(scan(&log)?, (None, vec![]));

		let later = git2::Signature::new(
			"name",
			"email",
			&git2::Time::new(sig.when().seconds() + 60, 0),
		)?;
		let topic = repo
			.commit(
				Some("refs/heads/experiment/wishlist"),
				&later,
				&later,
				"unmerged",
				&tree,
				&[&root],
			)?
			.into();
		let (refs, ids) = scan(&log)?;
		let refs = refs.expect("new branch");
		assert_eq!(refs.local[&topic], ["experiment/wishlist"]);
		assert_eq!(refs.head.as_ref().map(|h| h.id), Some(head));
		assert_eq!(ids, [topic, head, root_id]);
		let rows = log
			.get_graph_rows(
				&ids,
				0,
				&[topic, head].into(),
				&Default::default(),
				Some(&head),
			)
			.expect("graph");
		assert_eq!(
			rows.iter().map(|r| r.is_mainline).collect::<Vec<_>>(),
			[false, true, true]
		);
		assert_eq!(
			rows.iter()
				.map(|r| usize::from(r.commit_lane))
				.collect::<Vec<_>>(),
			[1, 0, 0]
		);
		assert!(rows[1].branches.is_empty());
		assert_eq!(rows[2].branches, [(0.into(), 1.into())]);
		repo.find_reference("refs/heads/experiment/wishlist")?
			.delete()?;
		let (refs, remaining) = scan(&log)?;
		assert!(refs.is_some());
		assert_eq!(remaining, first);
		assert!(log
			.get_graph_rows(
				&ids,
				0,
				&Default::default(),
				&Default::default(),
				Some(&head)
			)
			.is_none());
		Ok(())
	}

	#[test]
	#[serial]
	fn all_refs_includes_detached_head_remote_and_tag_only_roots_once(
	) -> Result<()> {
		let (dir, repo) = repo_init()?;
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(
			RepoPath::Path(dir.path().into()),
			&tx,
			None,
		);
		let root = repo.head()?.peel_to_commit()?;
		let tree = root.tree()?;
		let sig = repo.signature()?;
		let commit =
			|name| repo.commit(None, &sig, &sig, name, &tree, &[]);
		let remote = commit("remote")?;
		repo.reference(
			"refs/remotes/origin/topic",
			remote,
			false,
			"remote",
		)?;
		repo.reference_symbolic(
			"refs/remotes/origin/HEAD",
			"refs/remotes/origin/topic",
			false,
			"alias",
		)?;
		let tagged = commit("tagged")?;
		let object = repo.find_object(tagged, None)?;
		repo.tag("release", &object, &sig, "notes", false)?;
		repo.tag_lightweight("alias", &object, false)?;
		repo.tag_lightweight("tree", tree.as_object(), false)?;
		let detached = commit("detached")?;
		repo.set_head_detached(detached)?;
		let (refs, ids) = scan(&log)?;
		let refs = refs.expect("initial snapshot");
		assert_eq!(
			refs.head.as_ref().map(|h| h.name.as_str()),
			Some("HEAD")
		);
		let head = CommitId::from(detached);
		let rows = log
			.get_graph_rows(
				&ids,
				0,
				&[head, remote.into()].into(),
				&Default::default(),
				Some(&head),
			)
			.ok_or_else(|| {
				crate::Error::Generic("missing graph".into())
			})?;
		for (row, &id) in rows.iter().zip(&ids) {
			assert_eq!(row.is_mainline, id == head);
			assert_eq!(usize::from(row.commit_lane) == 0, id == head);
			assert!(row.branches.is_empty());
		}
		assert_eq!(refs.remote[&remote.into()], ["origin/topic"]);
		assert_eq!(refs.tags.len(), 1);
		let tags = &refs.tags[&tagged.into()];
		assert_eq!(tags.len(), 2);
		assert!(tags.iter().any(|t| t.name == "release"
			&& t.annotation.as_deref() == Some("notes")));
		assert_eq!(ids.len(), 4);
		for id in [root.id(), detached, remote, tagged] {
			assert!(ids.contains(&id.into()));
		}
		assert_eq!(scan(&log)?, (None, vec![]));
		repo.tag("release", &object, &sig, "revised", true)?;
		let (refs, _) = scan(&log)?;
		assert!(refs.expect("retagged").tags[&tagged.into()]
			.iter()
			.any(|t| t.annotation.as_deref() == Some("revised")));
		Ok(())
	}

	#[test]
	#[serial]
	fn all_refs_with_unborn_head_and_empty_history() -> Result<()> {
		let (dir, repo) = repo_init()?;
		let (tx, _rx) = unbounded();
		let log = AsyncLog::new(
			RepoPath::Path(dir.path().into()),
			&tx,
			None,
		);
		let mut branch = repo.head()?;
		let root = branch.peel_to_commit()?.id();
		repo.set_head("refs/heads/unborn")?;
		let (refs, ids) = scan(&log)?;
		assert!(refs.expect("other branch").head.is_none());
		assert_eq!(ids, [CommitId::from(root)]);
		let rows = log
			.get_graph_rows(
				&ids,
				0,
				&[ids[0]].into(),
				&Default::default(),
				None,
			)
			.ok_or_else(|| {
				crate::Error::Generic("missing graph".into())
			})?;
		assert_eq!(rows[0].lane_count(), 1);
		assert!(!rows[0].is_mainline);
		assert!(log.extract_batch(LogScope::Head)?.1.is_empty());
		branch.delete()?;
		let (refs, ids) = scan(&log)?;
		assert!(refs.expect("empty snapshot").tips().is_empty());
		assert!(ids.is_empty());
		Ok(())
	}

	#[test]
	#[serial]
	fn test_smoke_in_subdir() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: RepoPath =
			root.as_os_str().to_str().unwrap().into();

		let (tx_git, _rx_git) = unbounded();

		debug_cmd_print(&repo_path, "mkdir subdir");

		let subdir = repo.path().parent().unwrap().join("subdir");
		let subdir_path: RepoPath =
			subdir.as_os_str().to_str().unwrap().into();

		let arc_current =
			Arc::new(Mutex::new(AsyncLogResult::default()));
		let arc_background = Arc::new(AtomicBool::new(false));

		let result = AsyncLog::fetch_helper_without_filter(
			&subdir_path,
			&arc_current,
			&arc_background,
			&tx_git,
			(0, 0),
		);

		assert_eq!(result.unwrap(), ());
	}

	#[test]
	#[serial]
	fn test_env_variables() {
		let (_td, repo) = repo_init().unwrap();
		let git_dir = repo.path();

		let (tx_git, _rx_git) = unbounded();

		let empty_dir = TempDir::new().unwrap();
		let empty_path: RepoPath =
			empty_dir.path().to_str().unwrap().into();

		let arc_current =
			Arc::new(Mutex::new(AsyncLogResult::default()));
		let arc_background = Arc::new(AtomicBool::new(false));

		std::env::set_var("GIT_DIR", git_dir);

		let result = AsyncLog::fetch_helper_without_filter(
			// We pass an empty path, thus testing whether `GIT_DIR`, set above, is taken into account.
			&empty_path,
			&arc_current,
			&arc_background,
			&tx_git,
			(0, 0),
		);

		std::env::remove_var("GIT_DIR");

		assert_eq!(result.unwrap(), ());
	}
}
