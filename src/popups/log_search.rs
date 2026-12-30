use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState, InputType, TextInputComponent,
	},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings::{self, POPUP_COMMIT_SHA_INVALID},
	ui::style::SharedTheme,
};
use anyhow::Result;
use asyncgit::sync::{
	CommitId, LogFilterSearchOptions, RepoPathRef, SearchFields,
	SearchOptions,
};
use asyncgit::LogScope;
use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::{
	layout::{Constraint, Layout, Margin, Rect},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear, Paragraph},
	Frame,
};

#[derive(Copy, Clone, PartialEq, Eq)]
enum Selection {
	EnterText,
	FuzzyOption,
	CaseOption,
	SummarySearch,
	MessageBodySearch,
	FilenameSearch,
	AuthorsSearch,
	CommitHashSearch,
}

pub struct LogSearchPopup {
	repo: RepoPathRef,
	queue: Queue,
	selection: Selection,
	scope: LogScope,
	key_config: SharedKeyConfig,
	find_text: TextInputComponent,
	fields: SearchFields,
	options: SearchOptions,
	theme: SharedTheme,
	sha: TextInputComponent,
	jump_commit_id: Option<CommitId>,
}

impl LogSearchPopup {
	pub fn new(env: &Environment) -> Self {
		let input = |placeholder| {
			let mut input =
				TextInputComponent::new(env, "", placeholder, false)
					.with_input_type(InputType::Singleline);
			input.embed();
			input
		};
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			key_config: env.key_config.clone(),
			fields: SearchFields::default(),
			options: SearchOptions::empty(),
			theme: env.theme.clone(),
			find_text: input("search text"),
			sha: input("commit sha"),
			selection: Selection::EnterText,
			scope: LogScope::AllRefs,
			jump_commit_id: None,
		}
	}

	pub fn open(
		&mut self,
		query: LogFilterSearchOptions,
		scope: LogScope,
	) -> Result<()> {
		self.scope = scope;
		self.selection = Selection::EnterText;
		self.fields = query.fields;
		self.options = query.options;
		self.find_text.set_text(query.search_pattern);
		self.find_text.show()?;
		self.find_text.set_cursor(0, u16::MAX);
		Ok(())
	}

	pub const fn set_scope(&mut self, scope: LogScope) {
		self.scope = scope;
	}

	fn has_scope_shortcut(&self) -> bool {
		let keys = &self.key_config.keys;
		let toggle = keys.log_toggle_graph;
		// A printable Log shortcut must remain literal input here.
		toggle != keys.log_clear_search
			&& (matches!(toggle.code, KeyCode::F(_))
				|| toggle.modifiers.intersects(
					KeyModifiers::CONTROL | KeyModifiers::ALT,
				))
	}

	fn scope_title(&self) -> String {
		let scope = match self.scope {
			LogScope::AllRefs => "All refs",
			LogScope::Head => "HEAD",
		};
		if self.has_scope_shortcut() {
			let config = &self.key_config;
			format!(
				" {scope} [{}] ",
				config.get_hint(config.keys.log_toggle_graph)
			)
		} else {
			format!(" {scope} ")
		}
	}

	fn confirm(&mut self) {
		let action = if self.sha.is_visible() {
			let Some(id) = self.jump_commit_id else {
				return;
			};
			InternalEvent::SelectCommitInRevlog(id)
		} else {
			if !self.is_valid() {
				return;
			}
			InternalEvent::CommitSearch(LogFilterSearchOptions {
				fields: self.fields,
				options: self.options,
				search_pattern: self.find_text.get_text().to_owned(),
			})
		};
		self.queue.push(action);
		self.hide();
	}

	fn is_valid(&self) -> bool {
		if self.sha.is_visible() {
			self.jump_commit_id.is_some()
		} else {
			!self.find_text.get_text().trim().is_empty()
		}
	}

	fn get_text_options(&self) -> Vec<Line<'_>> {
		[
			(
				Selection::FuzzyOption,
				"fuzzy search",
				self.options.contains(SearchOptions::FUZZY_SEARCH),
			),
			(
				Selection::CaseOption,
				"case sensitive",
				self.options.contains(SearchOptions::CASE_SENSITIVE),
			),
			(
				Selection::SummarySearch,
				"summary",
				self.fields.contains(SearchFields::MESSAGE_SUMMARY),
			),
			(
				Selection::MessageBodySearch,
				"message body",
				self.fields.contains(SearchFields::MESSAGE_BODY),
			),
			(
				Selection::FilenameSearch,
				"committed files",
				self.fields.contains(SearchFields::FILENAMES),
			),
			(
				Selection::AuthorsSearch,
				"authors",
				self.fields.contains(SearchFields::AUTHORS),
			),
			(
				Selection::CommitHashSearch,
				"commit hash",
				self.fields.contains(SearchFields::COMMIT_HASHES),
			),
		]
		.into_iter()
		.map(|(option, label, enabled)| {
			let mark = if enabled { 'X' } else { ' ' };
			Line::styled(
				format!("[{mark}] {label}"),
				self.theme.text(self.selection == option, false),
			)
		})
		.collect()
	}

	const fn option_selected(&self) -> bool {
		!matches!(self.selection, Selection::EnterText)
	}

	fn toggle_option(&mut self) {
		let (field, fallback) = match self.selection {
			Selection::EnterText => return,
			Selection::FuzzyOption => {
				return self
					.options
					.toggle(SearchOptions::FUZZY_SEARCH);
			}
			Selection::CaseOption => {
				return self
					.options
					.toggle(SearchOptions::CASE_SENSITIVE);
			}
			Selection::SummarySearch => (
				SearchFields::MESSAGE_SUMMARY,
				SearchFields::MESSAGE_BODY,
			),
			Selection::MessageBodySearch => {
				(SearchFields::MESSAGE_BODY, SearchFields::FILENAMES)
			}
			Selection::FilenameSearch => {
				(SearchFields::FILENAMES, SearchFields::AUTHORS)
			}
			Selection::AuthorsSearch => {
				(SearchFields::AUTHORS, SearchFields::COMMIT_HASHES)
			}
			Selection::CommitHashSearch => (
				SearchFields::COMMIT_HASHES,
				SearchFields::MESSAGE_SUMMARY,
			),
		};
		self.fields.toggle(field);
		if self.fields.is_empty() {
			self.fields = fallback;
		}
	}

	fn move_selection(&mut self, up: bool) {
		const ITEMS: [Selection; 8] = [
			Selection::EnterText,
			Selection::FuzzyOption,
			Selection::CaseOption,
			Selection::SummarySearch,
			Selection::MessageBodySearch,
			Selection::FilenameSearch,
			Selection::AuthorsSearch,
			Selection::CommitHashSearch,
		];
		let step = if up { ITEMS.len() - 1 } else { 1 };
		self.selection =
			ITEMS[(self.selection as usize + step) % ITEMS.len()];
		self.find_text.set_focused(!self.option_selected());
	}

	fn edit(&mut self, event: &Event) -> Result<()> {
		let sha = self.sha.is_visible();
		let input = if sha {
			&mut self.sha
		} else if self.option_selected() {
			return Ok(());
		} else {
			&mut self.find_text
		};
		let previous = sha.then(|| input.get_text().to_owned());
		match event {
			Event::Key(key)
				if key_match(
					key,
					self.key_config.keys.log_clear_search,
				) =>
			{
				input.clear();
			}
			Event::Paste(text) => input
				.insert_text(text.lines().next().unwrap_or_default()),
			_ => {
				input.event(event)?;
			}
		}
		if let Some(previous) = previous {
			let revision = input.get_text().trim();
			if revision != previous.trim() {
				self.jump_commit_id = if revision.is_empty() {
					None
				} else {
					CommitId::from_revision(
						&self.repo.borrow(),
						revision,
					)
					.ok()
				};
			}
		}
		Ok(())
	}
}

impl DrawableComponent for LogSearchPopup {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		if !self.is_visible() {
			return Ok(());
		}
		let sha = self.sha.is_visible();
		let popup = area.centered(
			Constraint::Length(60),
			Constraint::Length(if sha { 3 } else { 11 }),
		);
		let mut block = Block::bordered()
			.border_type(BorderType::Rounded)
			.border_style(self.theme.block(true))
			.title(Span::styled(
				format!(" {} ", strings::POPUP_TITLE_LOG_SEARCH),
				self.theme.title(true),
			))
			.title(
				Line::styled(
					self.scope_title(),
					self.theme.title(true),
				)
				.right_aligned(),
			);
		if sha
			&& !self.is_valid()
			&& !self.sha.get_text().trim().is_empty()
		{
			block = block
				.border_style(self.theme.text_danger())
				.title_bottom(
					Line::styled(
						POPUP_COMMIT_SHA_INVALID,
						self.theme.text_danger(),
					)
					.right_aligned(),
				);
		}
		let inner = block.inner(popup);
		f.render_widget(
			Clear,
			popup.outer(Margin::new(2, 0)).intersection(area),
		);
		f.render_widget(block, popup);
		if sha {
			self.sha.draw(f, inner)?;
		} else {
			let [input, options] = Layout::vertical([
				Constraint::Length(1),
				Constraint::Min(0),
			])
			.areas(inner);
			self.find_text.draw(f, input)?;
			f.render_widget(
				Paragraph::new(self.get_text_options()).block(
					Block::default()
						.borders(Borders::TOP)
						.border_style(self.theme.block(true)),
				),
				options,
			);
		}
		Ok(())
	}
}

impl Component for LogSearchPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			let config = &self.key_config;
			let sha = self.sha.is_visible();
			let input = if sha { &self.sha } else { &self.find_text };
			out.push(
				CommandInfo::new(
					strings::commands::close_popup(config),
					true,
					true,
				)
				.order(1),
			);
			out.push(CommandInfo::new(
				strings::commands::confirm_action(config),
				self.is_valid(),
				self.is_visible(),
			));
			if sha || !self.option_selected() || force_all {
				out.push(
					CommandInfo::new(
						strings::commands::log_clear_search(config),
						!input.get_text().is_empty(),
						true,
					)
					.order(1),
				);
			}
			if !sha {
				out.push(
					CommandInfo::new(
						strings::commands::scroll_popup(config),
						true,
						true,
					)
					.order(1),
				);
				out.push(
					CommandInfo::new(
						strings::commands::toggle_option(config),
						self.option_selected(),
						true,
					)
					.order(1),
				);
				out.push(
					CommandInfo::new(
						strings::commands::find_commit_sha(config),
						true,
						true,
					)
					.order(1),
				);
			}
		}
		visibility_blocking(self)
	}

	fn event(&mut self, event: &Event) -> Result<EventState> {
		if !self.is_visible() {
			return Ok(EventState::NotConsumed);
		}
		if let Event::Key(key) = event {
			let keys = &self.key_config.keys;
			let sha = self.sha.is_visible();
			if key.code == KeyCode::Esc
				|| key_match(key, keys.exit_popup)
			{
				if sha {
					self.sha.hide();
				} else {
					self.hide();
				}
			} else if key_match(key, keys.enter) {
				self.confirm();
			} else if !sha && key_match(key, keys.popup_up) {
				self.move_selection(true);
			} else if !sha && key_match(key, keys.popup_down) {
				self.move_selection(false);
			} else if !sha && key_match(key, keys.find_commit_sha) {
				self.jump_commit_id = None;
				self.sha.clear();
				self.sha.show()?;
			} else if !sha
				&& self.option_selected()
				&& key_match(key, keys.log_mark_commit)
			{
				self.toggle_option();
			} else if key_match(key, keys.log_toggle_graph)
				&& self.has_scope_shortcut()
			{
				self.queue.push(InternalEvent::ToggleLogScope);
			} else {
				self.edit(event)?;
			}
		} else if matches!(event, Event::Paste(_)) {
			self.edit(event)?;
		}
		Ok(EventState::Consumed)
	}

	fn is_visible(&self) -> bool {
		self.find_text.is_visible()
	}

	fn hide(&mut self) {
		self.sha.hide();
		self.find_text.hide();
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn search_mutes_the_placeholder_not_the_log_or_input(
	) -> Result<()> {
		let env = Environment::test_env();
		let mut popup = LogSearchPopup::new(&env);
		popup.open(
			LogFilterSearchOptions::default(),
			LogScope::AllRefs,
		)?;
		let mut terminal = Terminal::new(TestBackend::new(62, 15))?;
		let mut draw = |popup: &LogSearchPopup| -> Result<_> {
			terminal.draw(|frame| {
				let hash = Span::styled(
					"abc1234",
					env.theme.commit_hash(false),
				);
				frame.render_widget(hash, frame.area());
				let before = frame.buffer_mut()[(0, 0)].clone();
				popup.draw(frame, frame.area()).unwrap();
				assert_eq!(frame.buffer_mut()[(0, 0)], before);
			})?;
			let input = popup.find_text.get_area();
			Ok(terminal.backend().buffer()[(input.x + 1, input.y)].fg)
		};
		let placeholder = draw(&popup)?;
		assert_eq!(
			Some(placeholder),
			env.theme.text(false, false).fg
		);
		popup
			.event(&Event::Paste("search text\r\nignored".into()))?;
		assert_eq!(popup.find_text.get_text(), "search text");
		assert_ne!(draw(&popup)?, placeholder);
		Ok(())
	}

	#[test]
	fn search_hash_jump_validates_only_the_hash_field() -> Result<()>
	{
		let (dir, repo) = git2_testing::repo_init();
		let env = Environment::test_env();
		env.repo.replace(dir.path().to_owned().into());
		let keys = &env.key_config.keys;
		let mut popup = LogSearchPopup::new(&env);
		popup.open(
			LogFilterSearchOptions::default(),
			LogScope::AllRefs,
		)?;
		popup.event(&Event::Paste("draft".into()))?;
		popup.event(&Event::Key((&keys.find_commit_sha).into()))?;
		popup.event(&Event::Paste("HEAD".into()))?;
		assert!(popup.is_valid());
		popup.event(&Event::Key((&keys.log_clear_search).into()))?;
		popup.event(&Event::Key(KeyCode::Enter.into()))?;
		assert!(popup.sha.is_visible());
		assert!(env.queue.pop().is_none());
		assert_eq!(popup.find_text.get_text(), "draft");
		popup.event(&Event::Paste("HEAD".into()))?;
		popup.event(&Event::Key(KeyCode::Enter.into()))?;
		let head = repo.head()?.peel_to_commit()?.id();
		assert!(
			matches!(env.queue.pop(), Some(InternalEvent::SelectCommitInRevlog(id)) if id == head.into())
		);
		assert!(!popup.is_visible());
		Ok(())
	}
}
