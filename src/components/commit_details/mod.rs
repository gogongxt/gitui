mod compare_details;
mod details;
mod style;

use super::{
	command_pump, event_pump, CommandBlocking, CommandInfo,
	Component, DrawableComponent, EventState, StatusTreeComponent,
};
use crate::{
	accessors,
	app::Environment,
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	strings,
};
use anyhow::Result;
use asyncgit::{
	sync::{commit_files::OldNew, CommitTags},
	AsyncCommitFiles, CommitFilesParams,
};
use compare_details::CompareDetailsComponent;
use crossterm::event::Event;
use details::{DetailsComponent, DetailsFocus};
use ratatui::{
	layout::{Constraint, Direction, Layout, Rect},
	Frame,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
	None,
	Info,
	Message,
	Files,
}

pub struct CommitDetailsComponent {
	commit: Option<CommitFilesParams>,
	single_details: DetailsComponent,
	compare_details: CompareDetailsComponent,
	file_tree: StatusTreeComponent,
	git_commit_files: AsyncCommitFiles,
	visible: bool,
	focus: Focus,
	key_config: SharedKeyConfig,
}

impl CommitDetailsComponent {
	accessors!(self, [single_details, compare_details, file_tree]);

	///
	pub fn new(env: &Environment) -> Self {
		Self {
			single_details: DetailsComponent::new(env, false),
			compare_details: CompareDetailsComponent::new(env, false),
			git_commit_files: AsyncCommitFiles::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			file_tree: StatusTreeComponent::new(env, "", false),
			visible: false,
			focus: Focus::None,
			commit: None,
			key_config: env.key_config.clone(),
		}
	}

	fn get_files_title(&self) -> String {
		let files_count = self.file_tree.file_count();

		format!(
			"{} {}",
			strings::commit::details_files_title(&self.key_config),
			files_count
		)
	}

	///
	pub fn set_commits(
		&mut self,
		params: Option<CommitFilesParams>,
		tags: Option<&CommitTags>,
	) -> Result<()> {
		self.commit = params;
		self.file_tree.set_commit(params.map(|p| p.id));
		let mut line_stats = None;
		if let Some(id) = params {
			if let Some(other) = id.other {
				self.compare_details.set_commits(Some(OldNew {
					new: id.id,
					old: other,
				}));
			} else {
				self.single_details
					.set_commit(Some(id.id), tags.cloned());
			}

			if let Some(result) =
				self.git_commit_files.current_for(id)?
			{
				self.file_tree.update(&result.files)?;
				line_stats = result.line_stats;
			} else {
				self.file_tree.clear()?;
				self.git_commit_files.fetch(id)?;
			}
		} else {
			self.single_details.set_commit(None, None);
			self.compare_details.set_commits(None);
			self.file_tree.update(&[])?;
		}

		self.file_tree.set_title(self.get_files_title(), line_stats);

		Ok(())
	}

	///
	pub fn any_work_pending(&self) -> bool {
		self.git_commit_files.is_pending()
	}

	///
	pub const fn files(&self) -> &StatusTreeComponent {
		&self.file_tree
	}

	fn set_focus(&mut self, focus: Focus) {
		// Unfocus everything first.
		self.single_details.focus(false);
		self.compare_details.focus(false);
		self.file_tree.focus(false);

		match focus {
			Focus::None => {}
			Focus::Info => {
				if self.is_compare() {
					// Compare mode has no Info pane; fall back to
					// Message.
					self.compare_details.focus(true);
					self.focus = Focus::Message;
					return;
				}
				self.single_details.set_focus(DetailsFocus::Info);
			}
			Focus::Message => {
				if self.is_compare() {
					self.compare_details.focus(true);
				} else {
					self.single_details
						.set_focus(DetailsFocus::Message);
				}
			}
			Focus::Files => {
				self.file_tree.focus(true);
				self.file_tree.show_selection(true);
			}
		}

		self.focus = focus;
	}

	/// Inline details share the screen with the focused commit list.
	pub fn clear_focus(&mut self) {
		self.set_focus(Focus::None);
	}

	fn is_compare(&self) -> bool {
		self.commit.is_some_and(|p| p.other.is_some())
	}
}

impl DrawableComponent for CommitDetailsComponent {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.visible {
			return Ok(());
		}

		let constraints = if self.is_compare() {
			[Constraint::Length(10), Constraint::Min(0)]
		} else {
			let percentages = match self.focus {
				Focus::Info | Focus::Message => (60, 40),
				Focus::Files | Focus::None => (40, 60),
			};

			[
				Constraint::Percentage(percentages.0),
				Constraint::Percentage(percentages.1),
			]
		};

		let chunks = Layout::default()
			.direction(Direction::Vertical)
			.constraints(constraints.as_ref())
			.split(rect);

		if self.is_compare() {
			self.compare_details.draw(f, chunks[0])?;
		} else {
			self.single_details.draw(f, chunks[0])?;
		}
		self.file_tree.draw(f, chunks[1])?;

		Ok(())
	}
}

impl Component for CommitDetailsComponent {
	fn key_scope(&self) -> KeyScope {
		match self.focus {
			Focus::Files => self.file_tree.key_scope(),
			Focus::Message | Focus::Info => {
				self.single_details.key_scope()
			}
			Focus::None => KeyScope::Blocked,
		}
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		if self.focus == Focus::Files
			|| action.file_direction().is_some()
		{
			self.file_tree.navigate(action)
		} else {
			self.single_details.navigate(action)
		}
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.visible || force_all {
			command_pump(
				out,
				force_all,
				self.components().as_slice(),
			);
		}

		CommandBlocking::PassingOn
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if event_pump(ev, self.components_mut().as_mut_slice())?
			.is_consumed()
		{
			if !self.file_tree.is_visible() {
				self.hide();
			}

			return Ok(EventState::Consumed);
		}

		if self.focused() && !self.is_compare() {
			if let Event::Key(e) = ev {
				let down =
					key_match(e, self.key_config.keys.move_down)
						|| key_match(
							e,
							self.key_config.keys.popup_down,
						);
				let up = key_match(e, self.key_config.keys.move_up)
					|| key_match(e, self.key_config.keys.popup_up);

				if down {
					let next = match self.focus {
						Focus::Info => Some(Focus::Message),
						Focus::Message => Some(Focus::Files),
						Focus::Files | Focus::None => None,
					};
					if let Some(next) = next {
						self.set_focus(next);
						return Ok(EventState::Consumed);
					}
				} else if up {
					let prev = match self.focus {
						Focus::Files => Some(Focus::Message),
						Focus::Message => Some(Focus::Info),
						Focus::Info | Focus::None => None,
					};
					if let Some(prev) = prev {
						self.set_focus(prev);
						return Ok(EventState::Consumed);
					}
				}
			}
		}

		Ok(EventState::NotConsumed)
	}

	fn is_visible(&self) -> bool {
		self.visible
	}
	fn hide(&mut self) {
		self.visible = false;
	}
	fn show(&mut self) -> Result<()> {
		self.visible = true;
		self.file_tree.show()?;
		Ok(())
	}

	fn focused(&self) -> bool {
		self.focus != Focus::None
	}

	fn focus(&mut self, focus: bool) {
		if focus {
			self.set_focus(Focus::Files);
		} else {
			self.set_focus(Focus::None);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use asyncgit::{
		sync::{commit, stage_add_file, RepoPath},
		AsyncGitNotification,
	};
	use ratatui::{backend::TestBackend, Terminal};
	use std::{path::Path, time::Duration};

	fn files_header(
		details: &CommitDetailsComponent,
		width: u16,
	) -> Result<String> {
		let mut terminal = Terminal::new(TestBackend::new(width, 6))?;
		let mut frame = terminal.get_frame();
		details
			.files()
			.draw(&mut frame, Rect::new(0, 0, width, 6))?;
		let buffer = frame.buffer_mut();
		Ok((0..width).map(|x| buffer[(x, 0)].symbol()).collect())
	}

	#[test]
	fn files_title_tracks_whole_commit_and_clears_on_switch(
	) -> Result<()> {
		let (dir, _repo) = git2_testing::repo_init_empty();
		let path = RepoPath::Path(dir.path().to_owned());
		let write = |name: &str, text: &[u8]| -> Result<()> {
			std::fs::write(dir.path().join(name), text)?;
			stage_add_file(&path, Path::new(name))?;
			Ok(())
		};
		write("a.txt", b"one\ntwo\n")?;
		let root = commit(&path, "root")?;
		write("a.txt", b"one\nthree\n")?;
		write("b.txt", b"four\nfive\n")?;
		write("blob.bin", b"\0binary\n")?;
		let next = commit(&path, "multiple files")?;

		let mut env = Environment::test_env();
		*env.repo.borrow_mut() = path;
		let (tx, rx) = crossbeam_channel::unbounded();
		env.sender_git = tx;
		let mut details = CommitDetailsComponent::new(&env);
		details.show()?;
		for (id, files, totals) in
			[(next, 3, "(+3 -1)"), (root, 1, "(+2 -0)")]
		{
			let params = Some(CommitFilesParams::from(id));
			details.set_commits(params, None)?;
			assert!(!files_header(&details, 40)?.contains("(+"));
			assert_eq!(
				rx.recv_timeout(Duration::from_secs(5))?,
				AsyncGitNotification::CommitFiles
			);
			details.set_commits(params, None)?;
			let title = files_header(&details, 40)?;
			assert!(
				title.starts_with(&format!(
					"┌Files: {files} {totals}─"
				)),
				"{title}"
			);
			assert!(!files_header(&details, 14)?.contains("(+"));
		}
		details.set_commits(None, None)?;
		assert!(!files_header(&details, 40)?.contains("(+"));
		Ok(())
	}
}
