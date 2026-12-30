use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		CredComponent, DrawableComponent, EventState,
	},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	strings,
	ui::{self, style::SharedTheme},
};
use anyhow::Result;
use asyncgit::{
	sync::{
		cred::{push_credentials, BasicAuthCredential},
		get_branch_remote, hooks_pre_push,
		remotes::get_default_remote_for_push,
		HookResult, PrePushTarget, RepoPathRef,
	},
	AsyncGitNotification, AsyncPush, PushRequest, PushType,
	RemoteProgress, RemoteProgressState,
};
use crossterm::event::Event;
use ratatui::{
	layout::Rect,
	text::Span,
	widgets::{Block, BorderType, Borders, Clear, Gauge},
	Frame,
};

///
pub struct PushPopup {
	repo: RepoPathRef,
	request: PushRequest,
	visible: bool,
	git_push: AsyncPush,
	progress: Option<RemoteProgress>,
	pending: bool,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	input_cred: CredComponent,
}

impl PushPopup {
	///
	pub fn new(env: &Environment) -> Self {
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			request: PushRequest::default(),
			pending: false,
			visible: false,
			git_push: AsyncPush::new(
				env.repo.borrow().clone(),
				&env.sender_git,
			),
			progress: None,
			input_cred: CredComponent::new(env),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
		}
	}

	///
	pub fn push(
		&mut self,
		branch: String,
		force: bool,
	) -> Result<()> {
		let remote =
			match get_branch_remote(&self.repo.borrow(), &branch) {
				Ok(Some(remote)) => remote,
				_ => {
					get_default_remote_for_push(&self.repo.borrow())?
				}
			};
		self.start(PushRequest {
			remote,
			branch,
			force,
			..PushRequest::default()
		})
	}

	pub fn delete(
		&mut self,
		remote: String,
		branch: String,
		push_type: PushType,
	) -> Result<()> {
		self.start(PushRequest {
			remote,
			branch,
			push_type,
			delete: true,
			..PushRequest::default()
		})
	}

	fn start(&mut self, request: PushRequest) -> Result<()> {
		let cred =
			push_credentials(&self.repo.borrow(), &request.remote)?;
		self.request = request;
		if let Some(incomplete) =
			cred.as_ref().filter(|c| !c.is_complete())
		{
			self.input_cred.set_cred(incomplete.clone());
			self.input_cred.show()?;
			self.show()
		} else {
			self.push_to_remote(cred)
		}
	}

	fn push_to_remote(
		&mut self,
		cred: Option<BasicAuthCredential>,
	) -> Result<()> {
		let request = &self.request;
		let target = match request.push_type {
			PushType::Tag => {
				PrePushTarget::DeleteTag(&request.branch)
			}
			PushType::Branch => PrePushTarget::Branch {
				branch: &request.branch,
				delete: request.delete,
			},
		};
		if let HookResult::NotOk(e) = hooks_pre_push(
			&self.repo.borrow(),
			&request.remote,
			&target,
			cred.clone(),
		)? {
			anyhow::bail!("pre-push hook failed:\n{e}");
		}
		self.git_push.request(PushRequest {
			basic_credential: cred,
			..request.clone()
		})?;
		self.pending = true;
		self.progress = None;
		self.show()
	}

	///
	pub fn update_git(
		&mut self,
		ev: AsyncGitNotification,
	) -> Result<()> {
		if self.is_visible() && ev == AsyncGitNotification::Push {
			self.update()?;
		}

		Ok(())
	}

	///
	fn update(&mut self) -> Result<()> {
		self.pending = self.git_push.is_pending()?;
		self.progress = self.git_push.progress()?;

		if !self.pending {
			if let Some(err) = self.git_push.last_result()? {
				self.queue.push(InternalEvent::ShowErrorMsg(
					format!("push failed:\n{err}"),
				));
			} else if self.request.push_type == PushType::Branch {
				self.queue.push(InternalEvent::Update(
					NeedsUpdate::BRANCHES,
				));
			}
			self.hide();
		}

		Ok(())
	}

	///
	pub const fn any_work_pending(&self) -> bool {
		self.pending
	}

	///
	pub fn get_progress(
		progress: Option<&RemoteProgress>,
	) -> (String, u8) {
		progress.as_ref().map_or_else(
			|| (strings::PUSH_POPUP_PROGRESS_NONE.into(), 0),
			|progress| {
				(
					Self::progress_state_name(&progress.state),
					progress.get_progress_percent(),
				)
			},
		)
	}

	fn progress_state_name(state: &RemoteProgressState) -> String {
		match state {
			RemoteProgressState::PackingAddingObject => {
				strings::PUSH_POPUP_STATES_ADDING
			}
			RemoteProgressState::PackingDeltafiction => {
				strings::PUSH_POPUP_STATES_DELTAS
			}
			RemoteProgressState::Pushing => {
				strings::PUSH_POPUP_STATES_PUSHING
			}
			RemoteProgressState::Transfer => {
				strings::PUSH_POPUP_STATES_TRANSFER
			}
			RemoteProgressState::Done => {
				strings::PUSH_POPUP_STATES_DONE
			}
		}
		.into()
	}
}

impl DrawableComponent for PushPopup {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if self.visible {
			let (state, progress) =
				Self::get_progress(self.progress.as_ref());

			let area = ui::centered_rect_absolute(30, 3, f.area());

			f.render_widget(Clear, area);
			f.render_widget(
				Gauge::default()
					.label(state.as_str())
					.block(
						Block::default()
							.title(Span::styled(
								if self.request.force {
									strings::FORCE_PUSH_POPUP_MSG
								} else {
									strings::PUSH_POPUP_MSG
								},
								self.theme.title(true),
							))
							.borders(Borders::ALL)
							.border_type(BorderType::Thick)
							.border_style(self.theme.block(true)),
					)
					.gauge_style(self.theme.push_gauge())
					.percent(u16::from(progress)),
				area,
			);
			self.input_cred.draw(f, rect)?;
		}

		Ok(())
	}
}

impl Component for PushPopup {
	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			if !force_all {
				out.clear();
			}

			if self.input_cred.is_visible() {
				return self.input_cred.commands(out, force_all);
			}
			out.push(CommandInfo::new(
				strings::commands::close_msg(&self.key_config),
				!self.pending,
				self.visible,
			));
		}

		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if self.visible {
			if let Event::Key(e) = ev {
				if self.input_cred.is_visible() {
					self.input_cred.event(ev)?;

					if !self.input_cred.is_visible() {
						self.hide();
					} else if self.input_cred.get_cred().is_complete()
					{
						let cred = self.input_cred.get_cred().clone();
						self.input_cred.hide();
						self.hide();
						crate::try_or_popup!(
							self,
							"Push failed:",
							self.push_to_remote(Some(cred))
						);
					}
				} else if key_match(
					e,
					self.key_config.keys.exit_popup,
				) && !self.pending
				{
					self.hide();
				}
			}
			return Ok(EventState::Consumed);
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

		Ok(())
	}
}
