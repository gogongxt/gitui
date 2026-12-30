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
		LogFilterSearchOptions, RepoPathRef,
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

struct LogSearchResult {
	options: LogFilterSearchOptions,
	duration: Duration,
}

//TODO: deserves its own component
enum LogSearch {
	Off,
	Searching(
		AsyncSingleJob<AsyncCommitFilterJob>,
		LogFilterSearchOptions,
		Option<ProgressPercent>,
		Arc<AtomicBool>,
	),
	Results(LogSearchResult),
}

/// Top-level revlog tab that ties together the commit list, details, and search.
pub struct Revlog {
	repo: RepoPathRef,
	commit_details: CommitDetailsComponent,
	list: CommitList,
	git_log: AsyncLog,
	search: LogSearch,
	ref_target: Option<CommitId>,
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
			search: LogSearch::Off,
			ref_target: None,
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
			|| self.is_search_pending()
			|| self.commit_details.any_work_pending()
	}

	const fn is_search_pending(&self) -> bool {
		matches!(self.search, LogSearch::Searching(_, _, _, _))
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

	// Receiving the end of a slow walk must not start another ref scan.
	fn update_view(&mut self) -> Result<()> {
		let scope = if self.list.is_graph_visible() {
			LogScope::AllRefs
		} else {
			LogScope::Head
		};
		// A walk may finish between taking a batch and checking the target.
		let pending = self.git_log.is_pending();
		let batch = self.git_log.extract_window(scope)?;
		if let Some(refs) = batch.refs {
			self.cancel_search();
			self.search = LogSearch::Off;
			self.list.replace_log(refs, batch.commits, batch.preview);
		} else {
			self.list.refresh_extend_data(batch.commits);
		}

		if let Some(id) = self.ref_target.take() {
			if let Err(error) = self.list.select_commit(id) {
				if pending {
					self.ref_target = Some(id);
				} else {
					self.queue.push(InternalEvent::ShowErrorMsg(
						error.to_string(),
					));
				}
			}
		}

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
					self.update_search_state();
					if !self.is_search_pending() {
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
		self.list.select_commit(id)
	}

	/// A ref may live outside the current branch or in a later walk batch.
	pub fn show_ref(&mut self, id: CommitId) -> Result<()> {
		if self.list.select_commit(id).is_err() {
			if !self.list.is_graph_visible() {
				self.list.toggle_graph();
			}
			self.ref_target = Some(id);
		}
		self.update_view()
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

	pub fn search(&mut self, options: LogFilterSearchOptions) {
		if !self.can_start_search() {
			return;
		}

		if matches!(
			self.search,
			LogSearch::Off | LogSearch::Results(_)
		) {
			log::info!("start search: {options:?}");

			let filter = filter_commit_by_search(
				LogFilterSearch::new(options.clone()),
			);

			let cancellation_flag = Arc::new(AtomicBool::new(false));

			let job = AsyncSingleJob::new(self.sender.clone());
			job.spawn(AsyncCommitFilterJob::new(
				self.repo.borrow().clone(),
				self.list.copy_items(),
				filter,
				Arc::clone(&cancellation_flag),
			));

			self.search = LogSearch::Searching(
				job,
				options,
				None,
				Arc::clone(&cancellation_flag),
			);

			self.list.set_highlighting(None);
		}
	}

	fn cancel_search(&mut self) -> bool {
		if let LogSearch::Searching(_, _, _, cancellation_flag) =
			&self.search
		{
			cancellation_flag.store(true, Ordering::Relaxed);
			self.list.set_highlighting(None);
			return true;
		}

		false
	}

	fn update_search_state(&mut self) {
		match &mut self.search {
			LogSearch::Off | LogSearch::Results(_) => (),
			LogSearch::Searching(
				search,
				options,
				progress,
				cancel,
			) => {
				if search.is_pending() {
					//update progress
					*progress = search.progress();
				} else if let Some(search) = search
					.take_last()
					.and_then(|search| search.result())
				{
					match search {
						Ok(search) => {
							let was_aborted =
								cancel.load(Ordering::Relaxed);

							self.search = if was_aborted {
								LogSearch::Off
							} else {
								self.list.set_highlighting(Some(
									Rc::new(
										search
											.result
											.into_iter()
											.collect::<IndexSet<_>>(),
									),
								));

								LogSearch::Results(LogSearchResult {
									options: options.clone(),
									duration: search.duration,
								})
							};
						}
						Err(err) => {
							self.queue.push(
								InternalEvent::ShowErrorMsg(format!(
									"search error: {err}",
								)),
							);

							self.search = LogSearch::Off;
						}
					}
				}
			}
		}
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
		let (text, title) = match &self.search {
			LogSearch::Searching(_, options, progress, _) => (
				format!("'{}'", options.search_pattern.clone()),
				format!(
					"({}%)",
					progress
						.map(|progress| progress.progress)
						.unwrap_or_default()
				),
			),
			LogSearch::Results(results) => {
				let info = self.list.highlighted_selection_info();
				let keys = &self.key_config.keys;

				(
					format!(
						"'{}' (duration: {:?})",
						results.options.search_pattern.clone(),
						results.duration,
					),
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

	const fn can_close_search(&self) -> bool {
		self.is_in_search_mode() && !self.is_search_pending()
	}

	fn can_start_search(&self) -> bool {
		!self.git_log.is_pending() && !self.is_search_pending()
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
		self.ref_target = None;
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
				self.ref_target = None;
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
					self.list.toggle_graph();
					self.update_view()?;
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
							self.list.select_commit(id)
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
					if self.is_search_pending() {
						self.cancel_search();
					} else if self.can_close_search() {
						self.list.set_highlighting(None);
						self.search = LogSearch::Off;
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
					&& self.can_start_search()
				{
					self.queue
						.push(InternalEvent::OpenLogSearchPopup);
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
				(self.visible
					&& (self.can_close_search()
						|| self.is_search_pending()))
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
			self.can_start_search(),
			self.visible || force_all,
		));

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
		self.ref_target = None;
		self.git_log.set_background();
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		self.update()?;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crossterm::event::{KeyCode, KeyModifiers};

	#[test]
	fn search_owns_match_keys_even_without_a_destination(
	) -> Result<()> {
		let env = Environment::test_env();
		let mut log = Revlog::new(&env);
		log.visible = true;
		log.search = LogSearch::Results(LogSearchResult {
			options: LogFilterSearchOptions::default(),
			duration: Duration::ZERO,
		});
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
