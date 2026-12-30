use crate::components::{
	visibility_blocking, CommandBlocking, CommandInfo, Component,
	DrawableComponent, EventState,
};
use crate::{
	app::Environment,
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	strings, ui,
};
use anyhow::Result;
use asyncgit::hash;
use crossterm::event::Event;
use itertools::Itertools;
use ratatui::{
	layout::{Alignment, Constraint, Direction, Layout, Rect},
	style::{Modifier, Style},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear, Paragraph},
	Frame,
};
use std::{borrow::Cow, cell::Cell};
use ui::style::SharedTheme;

///
pub struct HelpPopup {
	cmds: Vec<CommandInfo>,
	visible: bool,
	selection: usize,
	height: Cell<usize>,
	alignment: Option<Navigation>,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
}

impl DrawableComponent for HelpPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.visible {
			let area = ui::centered_rect_absolute(65, 24, rect);

			f.render_widget(Clear, area);
			f.render_widget(
				Block::default()
					.title(strings::help_title(&self.key_config))
					.borders(Borders::ALL)
					.border_type(BorderType::Thick),
				area,
			);

			let chunks = Layout::default()
				.vertical_margin(1)
				.horizontal_margin(1)
				.direction(Direction::Vertical)
				.constraints(
					[Constraint::Min(1), Constraint::Length(1)]
						.as_ref(),
				)
				.split(area);

			let (lines, selected_line) = self.get_text();
			let total = lines.len();
			let height = usize::from(chunks[0].height);
			self.height.set(height);
			// Reserve one row for the command description.
			let top = self
				.alignment
				.and_then(|action| {
					action.position(
						selected_line,
						height.saturating_sub(1),
						lines.len().saturating_sub(1),
					)
				})
				.unwrap_or_else(|| {
					selected_line
						.saturating_sub(height / 3)
						.min(lines.len().saturating_sub(height))
				});
			f.render_widget(
				Paragraph::new(lines)
					.scroll((
						u16::try_from(top).unwrap_or(u16::MAX),
						0,
					))
					.alignment(Alignment::Left),
				chunks[0],
			);

			ui::Scrollbar {
				total,
				visible: height,
				offset: top,
			}
			.vertical(f, chunks[0], &self.theme);

			f.render_widget(
				Paragraph::new(Line::from(vec![Span::styled(
					Cow::from(format!(
						"gitui {}",
						env!("GITUI_BUILD_NAME"),
					)),
					Style::default(),
				)]))
				.alignment(Alignment::Right),
				chunks[1],
			);
		}

		Ok(())
	}
}

impl Component for HelpPopup {
	fn key_scope(&self) -> KeyScope {
		KeyScope::List
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		self.alignment = Some(action);
		self.selection = action
			.page_offset(self.selection, self.height.get())
			.min(self.cmds.len().saturating_sub(1));
		Ok(())
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		// only if help is open we have no other commands available
		if self.visible && !force_all {
			out.clear();
		}

		if self.visible {
			out.push(CommandInfo::new(
				strings::commands::scroll(&self.key_config),
				true,
				true,
			));

			out.push(CommandInfo::new(
				strings::commands::close_popup(&self.key_config),
				true,
				true,
			));
		}

		if !self.visible || force_all {
			out.push(
				CommandInfo::new(
					strings::commands::help_open(&self.key_config),
					true,
					true,
				)
				.order(99),
			);
		}

		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if let Event::Key(e) = ev {
				self.alignment = None;
				if key_match(e, self.key_config.keys.exit_popup) {
					self.hide();
				} else if key_match(e, self.key_config.keys.page_down)
				{
					self.navigate(Navigation::PageDown)?;
				} else if key_match(e, self.key_config.keys.page_up) {
					self.navigate(Navigation::PageUp)?;
				} else if key_match(e, self.key_config.keys.home) {
					self.selection = 0;
				} else if key_match(e, self.key_config.keys.end) {
					self.selection =
						self.cmds.len().saturating_sub(1);
				} else if key_match(e, self.key_config.keys.move_down)
					|| key_match(e, self.key_config.keys.popup_down)
				{
					self.move_selection(true);
				} else if key_match(e, self.key_config.keys.move_up)
					|| key_match(e, self.key_config.keys.popup_up)
				{
					self.move_selection(false);
				}
			}

			Ok(EventState::Consumed)
		} else if let Event::Key(k) = ev {
			if key_match(k, self.key_config.keys.open_help) {
				self.show()?;
				Ok(EventState::Consumed)
			} else {
				Ok(EventState::NotConsumed)
			}
		} else {
			Ok(EventState::NotConsumed)
		}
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

impl HelpPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			cmds: vec![],
			visible: false,
			selection: 0,
			height: Cell::new(0),
			alignment: None,
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
		}
	}
	///
	pub fn set_cmds(&mut self, cmds: Vec<CommandInfo>) {
		self.cmds = cmds
			.into_iter()
			.filter(|e| !e.text.hide_help)
			.collect::<Vec<_>>();
		self.cmds.sort_by_key(|e| e.text.clone());
		self.cmds.dedup_by_key(|e| e.text.clone());
		self.cmds.sort_by_key(|e| hash(&e.text.group));
		self.selection =
			self.selection.min(self.cmds.len().saturating_sub(1));
	}

	fn move_selection(&mut self, inc: bool) {
		self.selection = if inc {
			(self.selection + 1)
				.min(self.cmds.len().saturating_sub(1))
		} else {
			self.selection.saturating_sub(1)
		};
	}

	// Group headings occupy rows but are not selectable commands.
	fn get_text(&self) -> (Vec<Line<'_>>, usize) {
		let mut txt: Vec<Line> = Vec::new();
		let mut selected_line = 0;
		let mut processed = 0;

		for (key, group) in
			&self.cmds.iter().chunk_by(|e| e.text.group)
		{
			txt.push(Line::from(Span::styled(
				Cow::from(key.to_string()),
				Style::default().add_modifier(Modifier::REVERSED),
			)));

			for command_info in group {
				let is_selected = self.selection == processed;

				processed += 1;

				txt.push(Line::from(Span::styled(
					Cow::from(if is_selected {
						format!(">{}", command_info.text.name)
					} else {
						format!(" {}", command_info.text.name)
					}),
					self.theme.text(true, is_selected),
				)));

				if is_selected {
					selected_line = txt.len() - 1;
					txt.push(Line::from(Span::styled(
						Cow::from(format!(
							"  {}\n",
							command_info.text.desc
						)),
						self.theme.text(true, is_selected),
					)));
				}
			}
		}

		(txt, selected_line)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::components::CommandText;
	use ratatui::{backend::TestBackend, Terminal};

	#[test]
	fn short_help_keeps_both_endpoints_visible() -> Result<()> {
		let env = Environment::test_env();
		let mut help = HelpPopup::new(&env);
		help.set_cmds(
			(0..20)
				.map(|i| {
					let group = if i < 10 { "a" } else { "b" };
					let text = CommandText::new(
						format!("Command {i:02}"),
						"Details",
						group,
					);
					CommandInfo::new(text, true, true)
				})
				.collect(),
		);
		help.show()?;
		let mut terminal = Terminal::new(TestBackend::new(68, 14))?;
		for (binding, index) in [
			(env.key_config.keys.end, help.cmds.len() - 1),
			(env.key_config.keys.home, 0),
		] {
			help.event(&Event::Key((&binding).into()))?;
			terminal.draw(|f| {
				help.draw(f, Rect::new(0, 0, 68, 13))
					.expect("draw help");
			})?;
			let screen = terminal.backend().to_string();
			let expected = format!(">{}", help.cmds[index].text.name);
			assert!(screen.contains(&expected));
			assert!(screen.contains("Details"));
			assert_eq!(
				terminal.backend().buffer()[(1, 13)].symbol(),
				" "
			);
		}
		Ok(())
	}
}
