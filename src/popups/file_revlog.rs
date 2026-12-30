use crate::{
	app::Environment,
	components::{
		event_pump, visibility_blocking, CommandBlocking,
		CommandInfo, Component, DiffComponent, DrawableComponent,
		EventState, ItemBatch, ScrollType,
	},
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	options::SharedOptions,
	queue::{InternalEvent, NeedsUpdate, Queue, StackablePopupOpen},
	strings,
	ui::{style::SharedTheme, Scrollbar},
};
use anyhow::Result;
use asyncgit::{
	sync::{
		diff_contains_file, get_commits_info, CommitId, RepoPathRef,
	},
	AsyncDiff, AsyncGitNotification, AsyncLog, DiffParams, DiffType,
};
use crossbeam_channel::Sender;
use crossterm::event::Event;
use ratatui::{
	layout::{Constraint, Direction, Layout, Rect},
	text::{Line, Span, Text},
	widgets::{Block, Borders, Cell, Clear, Row, Table, TableState},
	Frame,
};

use super::{BlameFileOpen, InspectCommitOpen};

const SCROLL_MARGIN: usize = 100;
const ROW_HEIGHT: u16 = 2;

#[derive(Clone, Debug)]
pub struct FileRevOpen {
	pub file_path: String,
	pub selection: Option<usize>,
}

impl FileRevOpen {
	pub const fn new(file_path: String) -> Self {
		Self {
			file_path,
			selection: None,
		}
	}
}

///
pub struct FileRevlogPopup {
	git_log: Option<AsyncLog>,
	git_diff: AsyncDiff,
	theme: SharedTheme,
	queue: Queue,
	sender: Sender<AsyncGitNotification>,
	diff: DiffComponent,
	visible: bool,
	repo_path: RepoPathRef,
	open_request: Option<FileRevOpen>,
	table_state: std::cell::Cell<TableState>,
	items: ItemBatch,
	key_config: SharedKeyConfig,
	options: SharedOptions,
	current_width: std::cell::Cell<usize>,
	visible_rows: std::cell::Cell<usize>,
}

impl FileRevlogPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			theme: env.theme.clone(),
			queue: env.queue.clone(),
			sender: env.sender_git.clone(),
			diff: DiffComponent::new(env, true),
			git_log: None,
			git_diff: AsyncDiff::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			visible: false,
			repo_path: env.repo.clone(),
			open_request: None,
			table_state: std::cell::Cell::new(TableState::default()),
			items: ItemBatch::default(),
			key_config: env.key_config.clone(),
			current_width: std::cell::Cell::new(0),
			visible_rows: std::cell::Cell::new(0),
			options: env.options.clone(),
		}
	}

	fn components_mut(&mut self) -> Vec<&mut dyn Component> {
		vec![&mut self.diff]
	}

	///
	pub fn open(&mut self, open_request: FileRevOpen) -> Result<()> {
		self.open_request = Some(open_request.clone());

		let filter = diff_contains_file(open_request.file_path);
		self.git_log = Some(AsyncLog::new(
			self.repo_path.borrow().clone(),
			&self.sender,
			Some(filter),
		));

		self.items.clear();
		self.set_selection(open_request.selection.unwrap_or(0));

		self.show()?;

		self.diff.focus(false);
		self.diff.clear(false);

		self.update()?;

		Ok(())
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.git_diff.is_pending()
			|| self.git_log.as_ref().is_some_and(AsyncLog::is_pending)
	}

	///
	pub fn update(&mut self) -> Result<()> {
		if let Some(git_log) = &self.git_log {
			if matches!(
				git_log.fetch()?,
				asyncgit::FetchStatus::Started
			) {
				self.items.clear();
			}

			self.fetch_commits_if_needed()?;
			self.update_diff()?;
		}

		Ok(())
	}

	///
	pub fn update_git(
		&mut self,
		event: AsyncGitNotification,
	) -> Result<()> {
		if self.visible {
			match event {
				AsyncGitNotification::CommitFiles
				| AsyncGitNotification::Log => self.update()?,
				AsyncGitNotification::Diff => self.update_diff()?,
				AsyncGitNotification::Delta => {
					self.diff.apply_delta();
				}
				_ => (),
			}
		}

		Ok(())
	}

	pub fn update_diff(&mut self) -> Result<()> {
		if self.is_visible() {
			if let Some(commit_id) = self.selected_commit() {
				if let Some(open_request) = &self.open_request {
					let diff_params = DiffParams {
						path: open_request.file_path.clone(),
						diff_type: DiffType::Commit(commit_id),
						options: self.options.borrow().diff_options(),
					};

					if let Some((params, last)) =
						self.git_diff.last()?
					{
						if params == diff_params {
							self.diff.update(
								open_request.file_path.clone(),
								false,
								last,
								diff_params.diff_type,
							);

							return Ok(());
						}
					}

					self.git_diff.request(diff_params)?;
					self.diff.clear(true);

					return Ok(());
				}
			}

			self.diff.clear(false);
		}

		Ok(())
	}

	fn selected_commit(&self) -> Option<CommitId> {
		let index = self
			.get_selection()?
			.checked_sub(self.items.index_offset())?;
		self.items.iter().nth(index).map(|entry| entry.id)
	}

	fn can_focus_diff(&self) -> bool {
		self.selected_commit().is_some()
	}

	fn get_title(&self, revisions: usize) -> String {
		let selected = self.get_selection().unwrap_or_default();

		self.open_request.as_ref().map_or_else(
			|| "<no history available>".into(),
			|open_request| {
				// `selected` is a 0-based index into the commit list;
				// show it 1-based so the title reads (1/total) at the
				// first revision and (total/total) at the last.
				let position = if revisions == 0 {
					0
				} else {
					selected.saturating_add(1).min(revisions)
				};
				strings::file_log_title(
					&open_request.file_path,
					position,
					revisions,
				)
			},
		)
	}

	fn get_rows(&self, row_height: u16) -> Vec<Row<'_>> {
		let now = crate::components::local_now();
		self.items
			.iter()
			.map(|entry| {
				let spans = Line::from(vec![
					Span::styled(
						entry.hash_short.to_string(),
						self.theme.commit_hash(false),
					),
					Span::raw(" "),
					Span::styled(
						entry.time_to_string(&now),
						self.theme.commit_time(false),
					),
					Span::raw(" "),
					Span::styled(
						entry.author.to_string(),
						self.theme.commit_author(false),
					),
				]);

				let mut text = Text::from(spans);
				text.extend(Text::raw(entry.msg.to_string()));

				let cells = vec![Cell::from(""), Cell::from(text)];

				Row::new(cells).height(row_height)
			})
			.collect()
	}

	fn get_revisions_count(&self) -> usize {
		self.git_log
			.as_ref()
			.and_then(|log| log.count().ok())
			.unwrap_or(0)
	}

	fn move_selection(
		&mut self,
		scroll_type: ScrollType,
	) -> Result<()> {
		let old_selection =
			self.table_state.get_mut().selected().unwrap_or(0);
		let max_selection =
			self.get_revisions_count().saturating_sub(1);
		let page = self.visible_rows.get().saturating_sub(1);

		let new_selection = match scroll_type {
			ScrollType::Up => old_selection.saturating_sub(1),
			ScrollType::Down => {
				old_selection.saturating_add(1).min(max_selection)
			}
			ScrollType::Home => 0,
			ScrollType::End => max_selection,
			ScrollType::PageUp => old_selection.saturating_sub(page),
			ScrollType::PageDown => {
				old_selection.saturating_add(page).min(max_selection)
			}
		};

		let needs_update = new_selection != old_selection;

		if needs_update {
			self.queue.push(InternalEvent::Update(NeedsUpdate::DIFF));
		}

		self.set_selection(new_selection);
		self.fetch_commits_if_needed()?;

		Ok(())
	}

	fn set_selection(&mut self, selection: usize) {
		let table = self.table_state.get_mut();
		*table.offset_mut() = crate::ui::calc_scroll_top(
			table.offset(),
			self.visible_rows.get().max(1),
			selection,
		);
		table.select(Some(selection));
	}

	fn fetch_commits_if_needed(&mut self) -> Result<()> {
		let Some(log) = &self.git_log else {
			return Ok(());
		};
		let count = log.count()?;
		if count == 0 {
			self.items.clear();
			return Ok(());
		}
		let selection =
			self.get_selection().unwrap_or(0).min(count - 1);
		let margin = self.visible_rows.get().max(SCROLL_MARGIN);
		if self.items.covers(selection, margin, count) {
			return Ok(());
		}

		// A larger viewport needs rows above the old top even at the end of the file history.
		let size = 4 * margin;
		let start = selection
			.saturating_sub(size / 2)
			.min(count.saturating_sub(size));
		let ids = log.get_slice(start, size)?;
		let width = self.current_width.get().max(256);
		if let Err(err) =
			self.items.load_window(start, ids, |missing| {
				get_commits_info(
					&self.repo_path.borrow(),
					missing,
					width,
				)
			}) {
			log::debug!("Cannot load file history window: {err}");
		}
		Ok(())
	}

	fn get_selection(&self) -> Option<usize> {
		let table_state = self.table_state.take();
		let selection = table_state.selected();
		self.table_state.set(table_state);

		selection
	}

	fn draw_revlog(&self, f: &mut Frame, area: Rect) {
		let constraints = [
			// type of change: (A)dded, (M)odified, (D)eleted
			Constraint::Length(1),
			// commit details
			Constraint::Percentage(100),
		];

		let content = area.inner(ratatui::layout::Margin::new(1, 1));
		let row_height = content.height.clamp(1, ROW_HEIGHT);
		let visible = usize::from(content.height / row_height);
		let revisions = self.get_revisions_count();
		let title = self.get_title(revisions);
		let rows = self.get_rows(row_height);

		let table = Table::new(rows, constraints)
			.column_spacing(1)
			.row_highlight_style(self.theme.text(true, true))
			.block(
				Block::default()
					.borders(Borders::ALL)
					.title(Span::styled(
						title,
						self.theme.title(true),
					))
					.border_style(self.theme.block(true)),
			);

		// Table indices are relative to the decoded batch, not the whole history.
		let mut state = self.table_state.take();
		let base = self.items.index_offset();
		let top =
			state.offset().min(revisions.saturating_sub(visible));
		let mut local = TableState::default()
			.with_selected(
				state.selected().map(|i| i.saturating_sub(base)),
			)
			.with_offset(top.saturating_sub(base));

		f.render_widget(Clear, area);
		f.render_stateful_widget(table, area, &mut local);
		let offset = base + local.offset();
		*state.offset_mut() = offset;
		self.table_state.set(state);
		self.current_width.set(area.width.into());
		self.visible_rows.set(visible);
		Scrollbar {
			total: revisions,
			visible,
			offset,
		}
		.vertical(f, content, &self.theme);
	}

	fn hide_stacked(&mut self, stack: bool) {
		self.hide();

		if stack {
			if let Some(open_request) = self.open_request.clone() {
				self.queue.push(InternalEvent::PopupStackPush(
					StackablePopupOpen::FileRevlog(FileRevOpen {
						file_path: open_request.file_path,
						selection: self.get_selection(),
					}),
				));
			}
		} else {
			self.queue.push(InternalEvent::PopupStackPop);
		}
	}
}

impl DrawableComponent for FileRevlogPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if self.visible {
			let left_ratio =
				self.options.borrow().detail_left_ratio();
			let percentages = if self.diff.focused() {
				(0, 100)
			} else {
				(left_ratio, 100 - left_ratio)
			};

			let chunks = Layout::default()
				.direction(Direction::Horizontal)
				.constraints(
					[
						Constraint::Percentage(percentages.0),
						Constraint::Percentage(percentages.1),
					]
					.as_ref(),
				)
				.split(area);

			f.render_widget(Clear, area);

			if !chunks[0].is_empty() {
				self.draw_revlog(f, chunks[0]);
			}
			self.diff.draw(f, chunks[1])?;
		}

		Ok(())
	}
}

impl Component for FileRevlogPopup {
	fn key_scope(&self) -> KeyScope {
		if self.diff.focused() {
			KeyScope::SingleFileDiff
		} else {
			KeyScope::List
		}
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		if self.diff.focused() {
			return self.diff.navigate(action);
		}
		let count = self.get_revisions_count();
		if crate::components::navigate_table(
			action,
			self.table_state.get_mut(),
			self.visible_rows.get(),
			count,
		) {
			self.queue.push(InternalEvent::Update(NeedsUpdate::DIFF));
		}
		self.fetch_commits_if_needed()
	}

	fn event(&mut self, event: &Event) -> Result<EventState> {
		if self.is_visible() {
			if event_pump(
				event,
				self.components_mut().as_mut_slice(),
			)?
			.is_consumed()
			{
				return Ok(EventState::Consumed);
			}

			if let Event::Key(key) = event {
				if key_match(key, self.key_config.keys.exit_popup) {
					if self.diff.focused() {
						self.diff.focus(false);
					} else {
						self.hide_stacked(false);
					}
				} else if key_match(
					key,
					self.key_config.keys.move_right,
				) && self.can_focus_diff()
				{
					self.diff.focus(true);
				} else if key_match(key, self.key_config.keys.enter) {
					if let Some(commit_id) = self.selected_commit() {
						self.hide_stacked(true);
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::InspectCommit(
								InspectCommitOpen::new(commit_id),
							),
						));
					}
				} else if key_match(key, self.key_config.keys.blame) {
					if let Some(open_request) =
						self.open_request.clone()
					{
						self.hide_stacked(true);
						self.queue.push(InternalEvent::OpenPopup(
							StackablePopupOpen::BlameFile(
								BlameFileOpen {
									file_path: open_request.file_path,
									commit_id: self.selected_commit(),
									selection: None,
								},
							),
						));
					}
				} else if key_match(key, self.key_config.keys.move_up)
					|| key_match(key, self.key_config.keys.popup_up)
				{
					self.move_selection(ScrollType::Up)?;
				} else if key_match(
					key,
					self.key_config.keys.move_down,
				) || key_match(
					key,
					self.key_config.keys.popup_down,
				) {
					self.move_selection(ScrollType::Down)?;
				} else if key_match(
					key,
					self.key_config.keys.shift_up,
				) || key_match(
					key,
					self.key_config.keys.home,
				) {
					self.move_selection(ScrollType::Home)?;
				} else if key_match(
					key,
					self.key_config.keys.shift_down,
				) || key_match(
					key,
					self.key_config.keys.end,
				) {
					self.move_selection(ScrollType::End)?;
				} else if key_match(key, self.key_config.keys.page_up)
				{
					self.move_selection(ScrollType::PageUp)?;
				} else if key_match(
					key,
					self.key_config.keys.page_down,
				) {
					self.move_selection(ScrollType::PageDown)?;
				} else if key_match(
					key,
					self.key_config.keys.diff_mode_toggle,
				) {
					self.diff.toggle_diff_mode();
				}
			}

			return Ok(EventState::Consumed);
		}

		Ok(EventState::NotConsumed)
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			out.push(
				CommandInfo::new(
					strings::commands::close_popup(&self.key_config),
					true,
					true,
				)
				.order(1),
			);
			out.push(
				CommandInfo::new(
					strings::commands::log_details_toggle(
						&self.key_config,
					),
					true,
					self.selected_commit().is_some(),
				)
				.order(1),
			);
			out.push(
				CommandInfo::new(
					strings::commands::blame_file(&self.key_config),
					true,
					self.selected_commit().is_some(),
				)
				.order(1),
			);

			out.push(CommandInfo::new(
				strings::commands::diff_focus_right(&self.key_config),
				self.can_focus_diff(),
				!self.diff.focused(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_focus_left(&self.key_config),
				true,
				self.diff.focused(),
			));
			out.push(CommandInfo::new(
				strings::commands::diff_toggle_mode(&self.key_config),
				true,
				true,
			));
		}

		visibility_blocking(self)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}

	fn hide(&mut self) {
		self.visible = false;
	}

	fn show(&mut self) -> Result<()> {
		self.visible = true;

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use ratatui::{backend::TestBackend, Terminal};
	use std::time::{Duration, Instant};

	#[test]
	fn file_history_scrolls_by_revision_and_refills_on_resize(
	) -> Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let sig = repo.signature()?;
		for i in 1..=6 {
			let msg = format!("revision-{i}");
			let mut tree = repo.treebuilder(None)?;
			tree.insert(
				"file",
				repo.blob(msg.as_bytes())?,
				0o100644,
			)?;
			repo.commit(
				Some("HEAD"),
				&sig,
				&sig,
				&msg,
				&repo.find_tree(tree.write()?)?,
				&[&repo.head()?.peel_to_commit()?],
			)?;
		}
		let mut env = Environment::test_env();
		env.repo.replace(dir.path().to_owned().into());
		let (tx, rx) = crossbeam_channel::unbounded();
		env.sender_git = tx;
		let mut popup = FileRevlogPopup::new(&env);
		popup.open(FileRevOpen::new("file".into()))?;
		let deadline = Instant::now() + Duration::from_secs(5);
		while popup.items.iter().len() < 6 || popup.any_work_pending()
		{
			popup.update_git(rx.recv_deadline(deadline)?)?;
		}

		let draw = |popup: &FileRevlogPopup,
		            height,
		            track: &str|
		 -> Result<String> {
			let mut term =
				Terminal::new(TestBackend::new(72, height))?;
			term.draw(|f| popup.draw_revlog(f, f.area()))?;
			let buf = term.backend().buffer();
			let right: String = (1..height - 1)
				.map(|y| buf[(71, y)].symbol())
				.collect();
			assert_eq!(right, track);
			Ok(term.backend().to_string())
		};
		assert!(draw(&popup, 8, "███║║║")?.contains("revision-6"));
		popup.move_selection(ScrollType::Down)?;
		draw(&popup, 8, "███║║║")?;
		popup.move_selection(ScrollType::End)?;
		assert!(draw(&popup, 8, "║║║███")?.contains("revision-1"));
		let all = draw(&popup, 14, "││││││││││││")?;
		assert!(
			all.contains("revision-6") && all.contains("revision-1")
		);
		assert_eq!(popup.get_selection(), Some(5));
		Ok(())
	}
}
