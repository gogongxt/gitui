use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo,
		CommitDetailsComponent, CommitList, Component,
		DrawableComponent, EventState,
	},
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	options::SharedOptions,
	popups::{CheckoutTarget, FileTreeOpen, InspectCommitOpen},
	queue::{Action, InternalEvent, Queue, StackablePopupOpen},
	strings::{self, order},
	try_or_popup,
	ui::style::{SharedTheme, Theme},
};
use anyhow::Result;
use asyncgit::{
	asyncjob::AsyncSingleJob,
	sync::{
		self, filter_commit_by_search, CommitId, LogFilterSearch,
		LogFilterSearchOptions, RepoPathRef, SearchFields,
	},
	AsyncCommitFilterJob, AsyncGitNotification, AsyncLog,
	CommitFilesParams, LogLandmark, LogScope, ProgressPercent,
};
use crossbeam_channel::Sender;
use crossterm::event::{Event, KeyEvent};
use indexmap::IndexSet;
use ratatui::{
	layout::{Alignment, Constraint, Direction, Layout, Rect},
	text::Span,
	widgets::{Block, Borders, Paragraph},
	Frame,
};
use std::{
	collections::HashSet,
	rc::Rc,
	sync::{
		atomic::{AtomicBool, Ordering},
		Arc,
	},
	time::Duration,
};
use sync::CommitTags;

enum LogSearch {
	Off,
	WaitingForLog,
	Searching {
		job: AsyncSingleJob<AsyncCommitFilterJob>,
		cancel: Arc<AtomicBool>,
		progress: Option<ProgressPercent>,
		scope: LogScope,
	},
	Results {
		matches: Rc<IndexSet<CommitId>>,
		duration: Duration,
		scope: LogScope,
	},
}

impl LogSearch {
	fn cancel(&mut self) {
		if let Self::Searching { cancel, .. } = self {
			cancel.store(true, Ordering::Relaxed);
		}
		*self = Self::Off;
	}

	fn restart(&mut self) {
		self.cancel();
		*self = Self::WaitingForLog;
	}

	fn on_log_replaced(
		&mut self,
		same_walk: bool,
		scope: LogScope,
	) -> Option<Rc<IndexSet<CommitId>>> {
		let (searched, matches) = match self {
			Self::Off | Self::WaitingForLog => return None,
			Self::Searching { scope, .. } => (*scope, None),
			Self::Results { scope, matches, .. } => {
				(*scope, Some(Rc::clone(matches)))
			}
		};
		// HEAD is a subset of the all-refs walk, never the reverse.
		if same_walk
			&& (searched == scope || searched == LogScope::AllRefs)
		{
			matches
		} else {
			self.restart();
			None
		}
	}
}

enum JumpTarget {
	Commit(CommitId),
	NearestMatch,
}

/// Top-level revlog tab that ties together the commit list, details, and search.
pub struct Revlog {
	repo: RepoPathRef,
	commit_details: CommitDetailsComponent,
	list: CommitList,
	git_log: AsyncLog,
	query: LogFilterSearchOptions,
	search: LogSearch,
	pending_jump: Option<JumpTarget>,
	queue: Queue,
	visible: bool,
	key_config: SharedKeyConfig,
	sender: Sender<AsyncGitNotification>,
	theme: SharedTheme,
	options: SharedOptions,
}

impl Revlog {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			commit_details: CommitDetailsComponent::new(env),
			list: CommitList::new(env, strings::LOG_HEAD_TITLE, true),
			git_log: AsyncLog::new(
				env.repo.borrow().clone(),
				&env.sender_git,
				None,
			),
			query: LogFilterSearchOptions {
				// Searching filenames requires a diff per commit.
				fields: SearchFields::MESSAGE_SUMMARY
					| SearchFields::MESSAGE_BODY
					| SearchFields::AUTHORS
					| SearchFields::COMMIT_HASHES,
				..LogFilterSearchOptions::default()
			},
			search: LogSearch::Off,
			pending_jump: None,
			visible: false,
			key_config: env.key_config.clone(),
			sender: env.sender_git.clone(),
			theme: env.theme.clone(),
			options: env.options.clone(),
		}
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.git_log.is_pending()
			|| (self.visible && self.is_search_pending())
			|| self.commit_details.any_work_pending()
	}

	const fn is_search_pending(&self) -> bool {
		matches!(
			self.search,
			LogSearch::WaitingForLog | LogSearch::Searching { .. }
		)
	}

	pub fn toggle_graph(&mut self) -> Result<()> {
		self.pending_jump = self
			.is_in_search_mode()
			.then_some(JumpTarget::NearestMatch);
		self.list.toggle_graph();
		self.update_view()
	}

	///
	pub fn update(&mut self) -> Result<()> {
		if self.is_visible() {
			let (rows, width) = self.list.window_size();
			self.git_log.fetch_with_preview(rows, width)?;
			self.update_view()?;
		}
		Ok(())
	}

	pub const fn scope(&self) -> LogScope {
		if self.list.is_graph_visible() {
			LogScope::AllRefs
		} else {
			LogScope::Head
		}
	}

	// Receiving the end of a slow walk must not start another ref scan.
	fn update_view(&mut self) -> Result<()> {
		let scope = self.scope();
		// A walk may finish between taking a batch and checking the target.
		let pending = self.git_log.is_pending();
		let batch = self.git_log.extract_window(scope)?;
		if let Some(refs) = batch.refs {
			// Both scopes share one ref snapshot until a new walk starts.
			let same_walk = Arc::ptr_eq(&refs, self.list.refs());
			let matches =
				self.search.on_log_replaced(same_walk, scope);
			self.list.replace_log(
				refs,
				batch.commits,
				batch.preview,
				matches,
			);
		} else {
			self.list.refresh_extend_data(batch.commits);
		}

		if !pending && matches!(self.search, LogSearch::WaitingForLog)
		{
			self.start_search(scope);
		}

		// A ref or hash jump takes precedence over a background search.
		match self.pending_jump {
			Some(JumpTarget::Commit(id)) => {
				if let Err(error) = self.select_commit(id) {
					if !pending {
						self.pending_jump = None;
						self.queue.push(InternalEvent::ShowErrorMsg(
							error.to_string(),
						));
					}
				}
			}
			Some(JumpTarget::NearestMatch)
				if !self.is_search_pending() =>
			{
				self.pending_jump = None;
				self.list.jump_to_nearest_match();
			}
			_ => (),
		}
		self.list.fetch_commits();

		if self.list.is_graph_visible() && !self.list.is_graph_ready()
		{
			self.update_graph_rows();
		}

		if self.commit_details.is_visible() {
			let commit = self.selected_commit();
			let tags = self.selected_commit_tags(commit.as_ref());

			self.commit_details.set_commits(
				commit.map(CommitFilesParams::from),
				tags.as_ref(),
			)?;
		}

		Ok(())
	}

	/// Build graph rows for the current window, not on every cursor move.
	fn update_graph_rows(&mut self) {
		let (slice, global_start) = self.list.get_loaded_slice();
		if slice.is_empty() {
			return;
		}

		let refs = self.list.refs();
		let head_id = refs.head.as_ref().map(|h| h.id);
		let branch_tips: HashSet<_> = refs
			.local
			.keys()
			.chain(refs.remote.keys())
			.copied()
			.chain(head_id)
			.collect();
		let stashes = refs
			.other
			.iter()
			.filter_map(|(id, names)| {
				names
					.iter()
					.any(|name| name == "stash")
					.then_some(*id)
			})
			.collect();

		if let Some(rows) = self.git_log.get_graph_rows(
			&slice,
			global_start,
			&branch_tips,
			&stashes,
			head_id.as_ref(),
		) {
			self.list.set_graph_rows(rows);
		}
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.visible {
			match ev {
				AsyncGitNotification::CommitFiles
				| AsyncGitNotification::Log => self.update_view()?,
				AsyncGitNotification::CommitFilter => {
					if self.update_search_state() {
						self.update_view()?;
					}
				}
				_ => (),
			}
		}

		Ok(())
	}

	// Most terminals encode Ctrl+i as Tab. Only reinterpret the default
	// binding when the current scope contains a forward destination.
	pub fn tab_is_forward(&self) -> bool {
		self.visible
			&& self.key_config.keys.tab_aliases_forward()
			&& self.list.can_go_forward()
	}

	pub fn selected_commit(&self) -> Option<CommitId> {
		self.list.selected_entry().map(|e| e.id)
	}

	fn selected_commit_tags(
		&self,
		commit: Option<&CommitId>,
	) -> Option<CommitTags> {
		self.list.refs().tags.get(commit?).cloned()
	}

	///
	pub fn select_commit(&mut self, id: CommitId) -> Result<()> {
		self.list.select_commit(id)?;
		self.pending_jump = None;
		Ok(())
	}

	/// A ref may live outside the current branch or in a later walk batch.
	pub fn show_ref(&mut self, id: CommitId) -> Result<()> {
		if self.select_commit(id).is_err() {
			if !self.list.is_graph_visible() {
				self.list.toggle_graph();
			}
			self.pending_jump = Some(JumpTarget::Commit(id));
		}
		self.update_view()
	}

	const fn cancel_ref_jump(&mut self) {
		if matches!(self.pending_jump, Some(JumpTarget::Commit(_))) {
			self.pending_jump = None;
		}
	}

	fn revert_commit(&self) -> Result<()> {
		if let Some(c) = self.selected_commit() {
			sync::revert_commit(&self.repo.borrow(), c)?;
			self.queue.push(InternalEvent::TabSwitchStatus);
		}

		Ok(())
	}

	fn inspect_commit(&self) {
		if let Some(commit_id) = self.selected_commit() {
			let tags =
				self.selected_commit_tags(Some(commit_id).as_ref());
			self.queue.push(InternalEvent::OpenPopup(
				StackablePopupOpen::InspectCommit(
					InspectCommitOpen::new_with_tags(commit_id, tags),
				),
			));
		}
	}

	pub fn search(
		&mut self,
		query: LogFilterSearchOptions,
	) -> Result<()> {
		self.search.restart();
		self.pending_jump = Some(JumpTarget::NearestMatch);
		self.query = query;
		self.list.set_highlighting(None);
		self.update_view()
	}

	fn start_search(&mut self, scope: LogScope) {
		let filter = filter_commit_by_search(LogFilterSearch::new(
			self.query.clone(),
		));
		let cancel = Arc::new(AtomicBool::new(false));
		// Each query owns its result slot. Late notifications from a
		// canceled job can only wake the current one.
		let job = AsyncSingleJob::new(self.sender.clone());
		job.spawn(AsyncCommitFilterJob::new(
			self.repo.borrow().clone(),
			self.list.copy_items(),
			filter,
			Arc::clone(&cancel),
		));
		self.search = LogSearch::Searching {
			job,
			cancel,
			progress: None,
			scope,
		};
	}

	fn update_search_state(&mut self) -> bool {
		let LogSearch::Searching {
			job,
			progress,
			scope,
			..
		} = &mut self.search
		else {
			return false;
		};
		// The final notification is sent before the worker releases its pending lock.
		let Some(result) =
			job.take_last().and_then(|job| job.result())
		else {
			*progress = job.progress();
			return false;
		};
		self.search = match result {
			Ok(result) => {
				let matches =
					Rc::new(result.result.into_iter().collect());
				self.list.set_highlighting(Some(Rc::clone(&matches)));
				LogSearch::Results {
					matches,
					duration: result.duration,
					scope: *scope,
				}
			}
			Err(err) => {
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("search error: {err}"),
				));
				LogSearch::Off
			}
		};
		true
	}

	const fn is_in_search_mode(&self) -> bool {
		!matches!(self.search, LogSearch::Off)
	}

	fn match_direction(&self, key: &KeyEvent) -> Option<bool> {
		if !self.is_in_search_mode() {
			return None;
		}
		let keys = &self.key_config.keys;
		if keys.log_match_next.matches(key) {
			Some(true)
		} else {
			keys.log_match_prev.matches(key).then_some(false)
		}
	}

	fn draw_search(&self, f: &mut Frame, area: Rect) {
		let pattern = &self.query.search_pattern;
		let (text, title) = match &self.search {
			LogSearch::WaitingForLog => (
				format!("'{pattern}'"),
				String::from("(loading history)"),
			),
			LogSearch::Searching { progress, .. } => (
				format!("'{pattern}'"),
				format!(
					"({}%)",
					progress
						.map(|progress| progress.progress)
						.unwrap_or_default()
				),
			),
			LogSearch::Results { duration, .. } => {
				let info = self.list.highlighted_selection_info();
				let keys = &self.key_config.keys;

				(
					format!("'{pattern}' (duration: {duration:?})"),
					format!(
						"({}/{}) Prev [{}] Next [{}]",
						info.0,
						info.1,
						self.key_config
							.get_hints(&keys.log_match_prev),
						self.key_config
							.get_hints(&keys.log_match_next)
					),
				)
			}
			LogSearch::Off => (String::new(), String::new()),
		};

		f.render_widget(
			Paragraph::new(text)
				.block(
					Block::default()
						.title(Span::styled(
							format!(
								"{} {}",
								strings::POPUP_TITLE_LOG_SEARCH,
								title
							),
							self.theme.title(true),
						))
						.borders(Borders::ALL)
						.border_style(Theme::attention_block()),
				)
				.alignment(Alignment::Left),
			area,
		);
	}
}

impl DrawableComponent for Revlog {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let area = if self.is_in_search_mode() {
			Layout::default()
				.direction(Direction::Vertical)
				.constraints(
					[Constraint::Min(1), Constraint::Length(3)]
						.as_ref(),
				)
				.split(area)
		} else {
			Rc::new([area])
		};

		let left_ratio = self.options.borrow().log_left_ratio();
		let right_ratio = 100 - left_ratio;

		let chunks = Layout::default()
			.direction(Direction::Horizontal)
			.constraints(
				[
					Constraint::Percentage(left_ratio),
					Constraint::Percentage(right_ratio),
				]
				.as_ref(),
			)
			.split(area[0]);

		if self.commit_details.is_visible() {
			self.list.draw(f, chunks[0])?;
			self.commit_details.draw(f, chunks[1])?;
			self.commit_details.files().draw_popup(f)?;
		} else {
			self.list.draw(f, area[0])?;
		}

		if self.is_in_search_mode() {
			self.draw_search(f, area[1]);
		}

		Ok(())
	}
}

impl Component for Revlog {
	fn key_scope(&self) -> KeyScope {
		KeyScope::Log
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		self.pending_jump = None;
		let target = match action {
			Navigation::NextMainline => {
				Some((LogLandmark::Mainline, true))
			}
			Navigation::PreviousMainline => {
				Some((LogLandmark::Mainline, false))
			}
			Navigation::NextMerge => Some((LogLandmark::Merge, true)),
			Navigation::PreviousMerge => {
				Some((LogLandmark::Merge, false))
			}
			Navigation::NextTag => Some((LogLandmark::Tag, true)),
			Navigation::PreviousTag => {
				Some((LogLandmark::Tag, false))
			}
			_ => None,
		};
		let old = self.list.selection();
		if let Some((kind, forward)) = target {
			if let Some(id) =
				self.git_log.landmark(old, kind, forward)
			{
				self.list.select_commit(id)?;
			}
		} else {
			self.list.navigate(action)?;
		}
		if old != self.list.selection() {
			self.update_view()?;
		}
		Ok(())
	}

	//TODO: cleanup
	#[allow(clippy::too_many_lines)]
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if let Event::Key(key) = ev {
				self.cancel_ref_jump();
				// Even a search with no other match owns `p` (Push Tags).
				if let Some(forward) = self.match_direction(key) {
					if self.list.jump_match(forward) {
						self.update_view()?;
					}
					return Ok(EventState::Consumed);
				}
				if key_match(key, self.key_config.keys.tab_toggle)
					&& self.tab_is_forward()
				{
					self.navigate(Navigation::JumpForward)?;
					return Ok(EventState::Consumed);
				}
			}
			let event_used = self.list.event(ev)?;

			if event_used.is_consumed() {
				self.pending_jump = None;
				self.update_view()?;
				return Ok(EventState::Consumed);
			}

			if self.commit_details.is_visible() {
				let details_used = self.commit_details.event(ev)?;
				if details_used.is_consumed() {
					self.update_view()?;
					return Ok(EventState::Consumed);
				}
			}

			if let Event::Key(k) = ev {
				if key_match(k, self.key_config.keys.log_toggle_graph)
				{
					self.toggle_graph()?;
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.log_jump_head,
				) {
					if let Some(id) = self
						.list
						.refs()
						.head
						.as_ref()
						.map(|head| head.id)
					{
						try_or_popup!(
							self,
							"Jump to HEAD",
							self.select_commit(id)
						);
						self.update_view()?;
					}
					return Ok(EventState::Consumed);
				} else if key_match(k, self.key_config.keys.enter) {
					self.commit_details.toggle_visible()?;
					if self.commit_details.is_visible() {
						self.commit_details.clear_focus();
					}
					self.update_view()?;
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.exit_popup,
				) {
					if self.is_in_search_mode() {
						self.pending_jump = None;
						self.search.cancel();
						self.list.set_highlighting(None);
						self.update_view()?;
					}
					return Ok(EventState::Consumed);
				} else if key_match(k, self.key_config.keys.copy) {
					try_or_popup!(
						self,
						strings::POPUP_FAIL_COPY,
						self.list.copy_commit_hash()
					);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.log_checkout_commit,
				) {
					if let Some(entry) = self.list.selected_entry() {
						let target = CheckoutTarget::Commit {
							id: entry.id,
							subject: entry.msg.clone(),
						};
						self.queue.push(
							InternalEvent::ConfirmCheckout(target),
						);
					}
					return Ok(EventState::Consumed);
				} else if key_match(k, self.key_config.keys.push) {
					self.queue.push(InternalEvent::ConfirmAction(
						Action::PushTags,
					));
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.move_right,
				) && self.commit_details.is_visible()
				{
					self.inspect_commit();
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.status_reset_item,
				) && !self.is_search_pending()
				{
					try_or_popup!(
						self,
						"revert error:",
						self.revert_commit()
					);

					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.open_file_tree,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::OpenPopup(
									StackablePopupOpen::FileTree(
										FileTreeOpen::new(id),
									),
								),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.log_reset_commit,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::OpenResetPopup(id),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(
					k,
					self.key_config.keys.log_reword_commit,
				) && !self.is_search_pending()
				{
					return self.selected_commit().map_or(
						Ok(EventState::NotConsumed),
						|id| {
							self.queue.push(
								InternalEvent::RewordCommit(id),
							);
							Ok(EventState::Consumed)
						},
					);
				} else if key_match(k, self.key_config.keys.log_find)
				{
					self.queue.push(
						InternalEvent::OpenLogSearchPopup(
							self.query.clone(),
						),
					);
					return Ok(EventState::Consumed);
				} else if key_match(
					k,
					self.key_config.keys.compare_commits,
				) && self.list.marked_count() > 0
					&& !self.is_search_pending()
				{
					if self.list.marked_count() == 1 {
						// compare against head
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::CompareCommits(
								InspectCommitOpen::new(
									self.list.marked_commits()[0],
								),
							),
						));
						return Ok(EventState::Consumed);
					} else if self.list.marked_count() == 2 {
						//compare two marked commits
						let marked = self.list.marked_commits();
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::CompareCommits(
								InspectCommitOpen {
									commit_id: marked[0],
									compare_id: Some(marked[1]),
									tags: None,
								},
							),
						));
						return Ok(EventState::Consumed);
					}
				}
			}
		}

		Ok(EventState::NotConsumed)
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			self.list.commands(out, force_all);
		}

		out.push(
			CommandInfo::new(
				strings::commands::log_close_search(&self.key_config),
				true,
				(self.visible && self.is_in_search_mode())
					|| force_all,
			)
			.order(order::PRIORITY),
		);

		out.push(CommandInfo::new(
			strings::commands::log_toggle_graph(&self.key_config),
			true,
			self.visible || force_all,
		));

		out.push(CommandInfo::new(
			strings::commands::log_jump_head(&self.key_config),
			self.list.refs().head.is_some(),
			self.visible || force_all,
		));

		out.push(CommandInfo::new(
			strings::commands::log_details_toggle(&self.key_config),
			true,
			self.visible,
		));

		out.push(CommandInfo::new(
			strings::commands::commit_details_open(&self.key_config),
			true,
			(self.visible && self.commit_details.is_visible())
				|| force_all,
		));

		out.push(CommandInfo::new(
			strings::commands::compare_with_head(&self.key_config),
			self.list.marked_count() == 1,
			(self.visible
				&& !self.is_search_pending()
				&& self.list.marked_count() <= 1)
				|| force_all,
		));

		out.push(CommandInfo::new(
			strings::commands::compare_commits(&self.key_config),
			true,
			(self.visible
				&& !self.is_search_pending()
				&& self.list.marked_count() == 2)
				|| force_all,
		));

		for command in [
			strings::commands::copy_hash,
			strings::commands::log_checkout_commit,
		] {
			out.push(CommandInfo::new(
				command(&self.key_config),
				self.selected_commit().is_some(),
				self.visible || force_all,
			));
		}

		let push = (&self.key_config.keys.push).into();
		out.push(CommandInfo::new(
			strings::commands::push_tags(&self.key_config),
			true,
			(self.visible && self.match_direction(&push).is_none())
				|| force_all,
		));

		for command in [
			strings::commands::inspect_file_tree,
			strings::commands::revert_commit,
			strings::commands::log_reset_commit,
			strings::commands::log_reword_commit,
		] {
			out.push(CommandInfo::new(
				command(&self.key_config),
				self.selected_commit().is_some(),
				(self.visible && !self.is_search_pending())
					|| force_all,
			));
		}
		out.push(CommandInfo::new(
			strings::commands::log_find_commit(&self.key_config),
			true,
			self.visible || force_all,
		));

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
		self.cancel_ref_jump();
		self.git_log.set_background();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;
		// Filter notifications are ignored while a different tab owns the view.
		self.update_search_state();
		self.update()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossbeam_channel::{unbounded, Receiver};
	use crossterm::event::{KeyCode, KeyModifiers};
	use std::{path::Path, time::Instant};

	fn open_log(
		path: &Path,
	) -> Result<(Revlog, Receiver<AsyncGitNotification>)> {
		let (sender_git, events) = unbounded();
		let env = Environment {
			sender_git,
			..Environment::test_env()
		};
		env.repo.replace(path.to_owned().into());
		let mut log = Revlog::new(&env);
		log.show()?;
		Ok((log, events))
	}

	fn settle(
		log: &mut Revlog,
		events: &Receiver<AsyncGitNotification>,
	) -> Result<()> {
		let deadline = Instant::now() + Duration::from_secs(5);
		while log.git_log.is_pending() {
			log.update_git(events.recv_deadline(deadline)?)?;
		}
		log.update_view()?;
		while log.is_search_pending() {
			log.update_git(events.recv_deadline(deadline)?)?;
		}
		Ok(())
	}

	fn query(pattern: &str) -> LogFilterSearchOptions {
		LogFilterSearchOptions {
			search_pattern: pattern.to_owned(),
			..LogFilterSearchOptions::default()
		}
	}

	#[test]
	fn search_reuses_all_refs_matches_even_when_head_has_none(
	) -> Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		let outside = repo.commit(
			Some("refs/heads/other"),
			&sig,
			&sig,
			"initial outside",
			&head.tree()?,
			&[],
		)?;
		let (mut log, events) = open_log(dir.path())?;
		log.search(query("initial"))?;
		settle(&mut log, &events)?;
		assert_eq!(log.list.highlighted_selection_info().1, 2);
		log.toggle_graph()?;
		assert_eq!(log.list.highlighted_selection_info(), (1, 1));
		assert_eq!(log.selected_commit(), Some(head.id().into()));
		log.toggle_graph()?;
		assert_eq!(log.list.highlighted_selection_info().1, 2);
		assert_eq!(log.selected_commit(), Some(head.id().into()));

		log.search(query("outside"))?;
		log.toggle_graph()?;
		settle(&mut log, &events)?;
		assert!(log.is_in_search_mode());
		assert_eq!(log.list.highlighted_selection_info(), (0, 0));
		log.toggle_graph()?;
		assert_eq!(log.list.highlighted_selection_info(), (1, 1));
		assert_eq!(log.selected_commit(), Some(outside.into()));
		Ok(())
	}

	#[test]
	fn search_expands_from_head_and_refreshes_after_refs_change(
	) -> Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		let outside = repo.commit(
			Some("refs/heads/other"),
			&sig,
			&sig,
			"outside",
			&head.tree()?,
			&[&head],
		)?;
		let (mut log, events) = open_log(dir.path())?;
		log.toggle_graph()?;
		log.search(query("outside"))?;
		settle(&mut log, &events)?;
		assert_eq!(log.list.highlighted_selection_info(), (0, 0));
		log.toggle_graph()?;
		settle(&mut log, &events)?;
		assert_eq!(log.list.highlighted_selection_info(), (1, 1));
		assert_eq!(log.selected_commit(), Some(outside.into()));

		log.hide();
		repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			"outside too",
			&head.tree()?,
			&[&head],
		)?;
		log.show()?;
		settle(&mut log, &events)?;
		assert_eq!(log.list.highlighted_selection_info().1, 2);
		assert_eq!(log.query.search_pattern, "outside");
		Ok(())
	}

	#[test]
	fn search_refresh_does_not_override_an_explicit_ref_jump(
	) -> Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		let outside = repo.commit(
			Some("refs/heads/other"),
			&sig,
			&sig,
			"unrelated",
			&head.tree()?,
			&[&head],
		)?;
		let (mut log, events) = open_log(dir.path())?;
		log.toggle_graph()?;
		log.search(query("initial"))?;
		settle(&mut log, &events)?;
		log.show_ref(outside.into())?;
		settle(&mut log, &events)?;
		assert_eq!(log.scope(), LogScope::AllRefs);
		assert_eq!(log.selected_commit(), Some(outside.into()));
		assert_eq!(log.list.highlighted_selection_info(), (0, 1));
		log.event(&Event::Key(KeyCode::Char('n').into()))?;
		assert_eq!(log.selected_commit(), Some(head.id().into()));
		Ok(())
	}

	#[test]
	fn search_replacement_and_exit_ignore_late_notifications(
	) -> Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let (mut log, events) = open_log(dir.path())?;
		settle(&mut log, &events)?;
		log.search(query("initial"))?;
		let LogSearch::Searching { cancel, .. } = &log.search else {
			panic!("expected a running search");
		};
		let canceled = Arc::clone(cancel);
		log.search(query("not-found"))?;
		assert!(canceled.load(Ordering::Relaxed));
		settle(&mut log, &events)?;
		assert_eq!(log.list.highlighted_selection_info(), (0, 0));
		assert_eq!(log.query.search_pattern, "not-found");

		log.search(query("initial"))?;
		log.event(&Event::Key(KeyCode::Esc.into()))?;
		log.update_git(AsyncGitNotification::CommitFilter)?;
		log.toggle_graph()?;
		assert!(!log.is_in_search_mode());
		assert_eq!(log.list.highlighted_selection_info(), (0, 0));
		assert_eq!(log.query.search_pattern, "initial");
		Ok(())
	}

	#[test]
	fn search_owns_match_keys_even_without_a_destination(
	) -> Result<()> {
		let env = Environment::test_env();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.search = LogSearch::Results {
			matches: Rc::default(),
			duration: Duration::ZERO,
			scope: LogScope::AllRefs,
		};
		for (c, modifiers, forward) in [
			('n', KeyModifiers::NONE, true),
			('n', KeyModifiers::CONTROL, true),
			('N', KeyModifiers::SHIFT, false),
			('p', KeyModifiers::NONE, false),
			('p', KeyModifiers::CONTROL, false),
		] {
			let key = KeyEvent::new(KeyCode::Char(c), modifiers);
			assert_eq!(log.match_direction(&key), Some(forward));
			assert!(log.event(&Event::Key(key))?.is_consumed());
		}
		assert!(env.queue.pop().is_none());
		log.search = LogSearch::Off;
		let p = Event::Key(KeyCode::Char('p').into());
		assert!(log.event(&p)?.is_consumed());
		assert!(matches!(
			env.queue.pop(),
			Some(InternalEvent::ConfirmAction(Action::PushTags))
		));
		Ok(())
	}
}
