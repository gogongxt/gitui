use super::wrap_line;
use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		DrawableComponent, EventState,
	},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	strings::commands as cmd,
	try_or_popup,
	ui::{
		self,
		style::{LogRefKind, SharedTheme},
	},
};
use anyhow::Result;
use asyncgit::sync::{
	self, branch::checkout_remote_branch, status, BranchInfo,
	CommitId, RepoPathRef,
};
use crossterm::event::{Event, KeyCode};
use ratatui::{
	layout::{Constraint, Margin, Rect},
	style::Style,
	text::{Line, Span},
	widgets::{Block, BorderType, Clear, Padding},
	Frame,
};

/// Log and ref lists can refresh while the confirmation is open.
pub enum CheckoutTarget {
	Commit { id: CommitId, subject: Box<str> },
	Tag { name: String, id: CommitId },
	Branch(BranchInfo),
	NewBranch(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Changes {
	Clean,
	Keep,
	Discard,
}

pub struct CheckoutPopup {
	queue: Queue,
	repo: RepoPathRef,
	target: Option<CheckoutTarget>,
	changes: Changes,
	key_config: SharedKeyConfig,
	theme: SharedTheme,
}

impl CheckoutPopup {
	pub fn new(env: &Environment) -> Self {
		Self {
			queue: env.queue.clone(),
			repo: env.repo.clone(),
			target: None,
			changes: Changes::Clean,
			key_config: env.key_config.clone(),
			theme: env.theme.clone(),
		}
	}

	pub fn open(&mut self, target: CheckoutTarget) -> Result<()> {
		self.changes = if matches!(target, CheckoutTarget::Branch(_))
			&& !status::get_status(
				&self.repo.borrow(),
				status::StatusType::WorkingDir,
				None,
			)?
			.is_empty()
		{
			Changes::Keep
		} else {
			Changes::Clean
		};
		self.target = Some(target);
		Ok(())
	}

	fn confirm(&mut self) -> Result<()> {
		let repo = self.repo.borrow();
		match self.target.take() {
			None => return Ok(()),
			Some(CheckoutTarget::Commit { id, .. }) => {
				sync::checkout_commit(&repo, id)?;
			}
			Some(CheckoutTarget::Tag { name, id }) => {
				sync::checkout_tag(&repo, &name, id)?;
			}
			Some(CheckoutTarget::Branch(branch)) => {
				let tip = CommitId::from_revision(
					&repo,
					&branch.reference,
				)?;
				anyhow::ensure!(
					tip == branch.top_commit,
					"Branch changed. Reopen Branches to refresh."
				);
				if self.changes == Changes::Discard {
					status::discard_status(&repo)?;
				}
				if branch.is_local() {
					sync::checkout_branch(&repo, &branch.name)?;
				} else {
					checkout_remote_branch(&repo, &branch)?;
				}
			}
			Some(CheckoutTarget::NewBranch(name)) => {
				sync::create_branch(&repo, &name)?;
				self.queue.push(InternalEvent::BranchCreated);
				return Ok(());
			}
		}
		self.queue.push(InternalEvent::CheckedOut);
		Ok(())
	}

	fn prompt<'a>(
		&self,
		target: &'a CheckoutTarget,
	) -> (&'static str, Line<'a>) {
		let reference = |name: &'a str, kind| {
			Span::styled(name, self.theme.log_ref(kind, false))
		};
		let (title, id, label) = match target {
			CheckoutTarget::Commit { id, subject } => (
				" Check out commit? ",
				*id,
				Span::raw(subject.as_ref()),
			),
			CheckoutTarget::Tag { name, id } => (
				" Check out tag? ",
				*id,
				reference(name, LogRefKind::Tag),
			),
			CheckoutTarget::Branch(branch) => {
				let (title, kind) = if branch.is_local() {
					(" Switch branch? ", LogRefKind::Local)
				} else {
					(" Track and switch branch? ", LogRefKind::Remote)
				};
				(
					title,
					branch.top_commit,
					reference(&branch.name, kind),
				)
			}
			CheckoutTarget::NewBranch(name) => {
				return (
					" Create and switch to branch? ",
					Line::from(reference(name, LogRefKind::Local)),
				)
			}
		};
		let hash = Span::styled(
			id.get_short_string(),
			self.theme.commit_hash(false),
		);
		(title, Line::from(vec![hash, Span::raw("  "), label]))
	}
}

impl DrawableComponent for CheckoutPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		let Some(target) = &self.target else {
			return Ok(());
		};
		let (title, label) = self.prompt(target);
		let width = u16::try_from(label.width() + 4)
			.unwrap_or(72)
			.clamp(44, 72)
			.min(rect.width.saturating_sub(14).max(34))
			.min(rect.width);
		let mut lines =
			wrap_line(&label, usize::from(width.saturating_sub(4)));
		let warning = match (target, self.changes) {
			(
				CheckoutTarget::Commit { .. }
				| CheckoutTarget::Tag { .. },
				_,
			) => Some(Line::styled(
				"This will detach HEAD.",
				self.theme.text_danger(),
			)),
			(_, Changes::Keep) => Some(Line::styled(
				"Keep local changes",
				self.theme.text(true, true),
			)),
			(_, Changes::Discard) => Some(Line::styled(
				"Discard all local changes",
				self.theme.text_danger(),
			)),
			(_, Changes::Clean) => None,
		};
		if let Some(warning) = warning {
			// A long ref or subject must not push the warning off screen.
			lines
				.truncate(usize::from(rect.height.saturating_sub(3)));
			lines.push(warning);
		}
		let height =
			u16::try_from(lines.len() + 2).unwrap_or(rect.height);
		let area = rect.centered(
			Constraint::Length(width),
			Constraint::Length(height),
		);
		let config = &self.key_config;
		let hints = format!(
			" Confirm [{}]  Cancel [{}] ",
			config.get_hint(config.keys.enter),
			config.get_hint(config.keys.exit_popup),
		);
		let block = Block::bordered()
			.border_type(BorderType::Rounded)
			.padding(Padding::horizontal(1))
			.title(Span::styled(title, self.theme.title(true)))
			.title_bottom(
				Line::styled(hints, self.theme.title(true))
					.right_aligned(),
			);
		f.buffer_mut().set_style(
			rect,
			Style::reset().patch(self.theme.block(false)),
		);
		f.render_widget(
			Clear,
			area.outer(Margin::new(2, 0)).intersection(rect),
		);
		ui::render_block_text(f.buffer_mut(), area, block, &lines);
		Ok(())
	}
}

impl Component for CheckoutPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() {
			out.push(CommandInfo::new(
				cmd::confirm_action(&self.key_config),
				true,
				true,
			));
			out.push(CommandInfo::new(
				cmd::close_popup(&self.key_config),
				true,
				true,
			));
		}
		if force_all
			|| self.is_visible() && self.changes != Changes::Clean
		{
			out.push(CommandInfo::new(
				cmd::checkout_changes(&self.key_config),
				true,
				true,
			));
		}
		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if !self.is_visible() {
			return Ok(EventState::NotConsumed);
		}
		if let Event::Key(key) = ev {
			let keys = &self.key_config.keys;
			if key_match(key, keys.exit_popup)
				|| key.code == KeyCode::Esc
			{
				self.hide();
			} else if key_match(key, keys.enter) {
				try_or_popup!(
					self,
					"Checkout failed:",
					self.confirm()
				);
			} else if [
				keys.move_up,
				keys.move_down,
				keys.popup_up,
				keys.popup_down,
			]
			.into_iter()
			.any(|k| key_match(key, k))
			{
				self.changes = match self.changes {
					Changes::Keep => Changes::Discard,
					Changes::Discard => Changes::Keep,
					Changes::Clean => Changes::Clean,
				};
			}
		}
		Ok(EventState::Consumed)
	}

	fn is_visible(&self) -> bool {
		self.target.is_some()
	}

	fn hide(&mut self) {
		self.target = None;
	}
}
