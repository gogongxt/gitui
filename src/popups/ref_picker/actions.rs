use super::{Item, RefPicker, Source, TagTarget};
use crate::{
	components::{CommandInfo, Component},
	keys::key_match,
	popups::InspectCommitOpen,
	queue::{Action, InternalEvent, NeedsUpdate, StackablePopupOpen},
	strings::commands as cmd,
};
use anyhow::Result;
use asyncgit::sync::{
	self, branch::checkout_remote_branch, cred, status::StatusType,
	BranchType, RepoState,
};
use crossterm::event::KeyEvent;

impl RefPicker {
	pub(super) fn checkout(&mut self) -> Result<()> {
		match self.selected() {
			None => return Ok(()),
			Some(item) if item.current() => {
				self.hide();
				return Ok(());
			}
			Some(Item::Branch(branch)) => {
				let repo = self.repo.borrow();
				if !sync::status::get_status(
					&repo,
					StatusType::WorkingDir,
					None,
				)?
				.is_empty()
				{
					self.queue.push(InternalEvent::CheckoutOption(
						branch.clone(),
					));
					return Ok(());
				}
				if branch.is_local() {
					sync::checkout_branch(&repo, &branch.name)?;
				} else {
					checkout_remote_branch(&repo, branch)?;
				}
			}
			Some(Item::Tag(tag)) => {
				sync::checkout_tag(
					&self.repo.borrow(),
					&tag.name,
					tag.commit_id,
				)?;
			}
		}
		self.hide();
		self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
		Ok(())
	}

	pub(super) fn show_in_log(&mut self) {
		if let Some(id) = self.selected().map(Item::tip) {
			self.hide();
			self.queue.push(InternalEvent::ShowRefInLog(id));
		}
	}

	pub(super) fn action(&mut self, key: &KeyEvent) -> Result<()> {
		let keys = &self.key_config.keys;
		if key_match(key, keys.branch_find) {
			self.actions = false;
		} else if key_match(key, keys.compare_commits) {
			if let Some(id) = self.selected().map(Item::tip) {
				self.hide();
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::CompareCommits(
						InspectCommitOpen::new(id),
					),
				));
			}
		} else if self.source == Source::Tags {
			self.tag_action(key)?;
		} else {
			self.branch_action(key)?;
		}
		Ok(())
	}

	fn branch_action(&mut self, key: &KeyEvent) -> Result<()> {
		let keys = &self.key_config.keys;
		let local = self.source == Source::Local;
		if local && key_match(key, keys.create_branch) {
			self.queue.push(InternalEvent::CreateBranch);
		} else if self.refs.has_remotes && key_match(key, keys.fetch)
		{
			self.queue.push(InternalEvent::FetchRemotes);
		} else if key_match(key, keys.view_remotes) {
			self.queue.push(InternalEvent::ViewRemotes);
		} else if let Some(Item::Branch(branch)) = self.selected() {
			let id = branch.top_commit;
			let current =
				branch.local_details().is_some_and(|b| b.is_head);
			if key_match(key, keys.move_right) {
				self.hide();
				self.queue.push(InternalEvent::OpenPopup(
					StackablePopupOpen::InspectCommit(
						InspectCommitOpen::new(id),
					),
				));
			} else if key_match(key, keys.reset_branch) {
				self.queue.push(InternalEvent::OpenResetPopup(id));
			} else if local && key_match(key, keys.rename_branch) {
				self.queue.push(InternalEvent::RenameBranch(
					branch.reference.clone(),
					branch.name.clone(),
				));
			} else if !current && key_match(key, keys.delete_branch) {
				self.queue.push(InternalEvent::ConfirmAction(
					if local {
						Action::DeleteLocalBranch(
							branch.reference.clone(),
						)
					} else {
						let (remote, name) =
							sync::branch::remote_branch_target(
								&self.repo.borrow(),
								&branch.reference,
							)?;
						Action::DeleteRemoteBranch { remote, name }
					},
				));
			} else if !current
				&& (key_match(key, keys.merge_branch)
					|| key_match(key, keys.rebase_branch))
			{
				let kind = if local {
					BranchType::Local
				} else {
					BranchType::Remote
				};
				if key_match(key, keys.merge_branch) {
					sync::merge_branch(
						&self.repo.borrow(),
						&branch.name,
						kind,
					)?;
				} else {
					sync::rebase_branch(
						&self.repo.borrow(),
						&branch.name,
						kind,
					)?;
				}
				self.hide();
				self.queue
					.push(InternalEvent::Update(NeedsUpdate::ALL));
				if sync::repo_state(&self.repo.borrow())?
					!= RepoState::Clean
				{
					self.queue.push(InternalEvent::TabSwitchStatus);
				}
			}
		}
		Ok(())
	}

	fn tag_action(&mut self, key: &KeyEvent) -> Result<()> {
		let keys = &self.key_config.keys;
		if key_match(key, keys.log_tag_commit) {
			// The create shortcut can arrive before the tag list.
			let id = match self.tag_target() {
				Some(id) => id,
				None if matches!(self.target, TagTarget::Head)
					&& self.list_job.pending() =>
				{
					sync::get_head(&self.repo.borrow())?
				}
				None => anyhow::bail!("No commit to tag yet."),
			};
			self.queue.push(InternalEvent::TagCommit(id));
		} else if self.refs.has_remotes && key_match(key, keys.push) {
			self.queue
				.push(InternalEvent::ConfirmAction(Action::PushTags));
		} else if self.refs.has_remotes && key_match(key, keys.fetch)
		{
			self.check_remote();
		} else if let Some(Item::Tag(tag)) = self.selected() {
			if key_match(key, keys.delete_tag) {
				self.queue.push(InternalEvent::ConfirmAction(
					Action::DeleteTag(tag.name.clone()),
				));
			} else if key_match(key, keys.move_right) {
				if let Some(annotation) = &tag.annotation {
					self.queue.push(InternalEvent::ShowInfoMsg(
						annotation.clone(),
					));
				}
			}
		}
		Ok(())
	}

	fn check_remote(&mut self) {
		if self.remote_check.pending() {
			return;
		}
		let repo = self.repo.borrow().clone();
		self.remote_check.request(move || {
			let remote = sync::get_default_remote(&repo)?;
			let auth = if cred::need_username_password(&repo)? {
				Some(cred::extract_username_password(&repo)?)
					.filter(cred::BasicAuthCredential::is_complete)
			} else {
				None
			};
			let names = sync::remotes::tags_missing_remote(
				&repo, &remote, auth,
			)?;
			Ok(names
				.iter()
				.filter_map(|n| {
					n.strip_prefix("refs/tags/").map(str::to_owned)
				})
				.collect())
		});
	}

	pub(super) fn add_commands(
		&self,
		out: &mut Vec<CommandInfo>,
		all: bool,
	) {
		let config = &self.key_config;
		let selected = self.selected();
		let valid = selected.is_some();
		let other = valid && !selected.is_some_and(Item::current);
		let tags = self.source == Source::Tags;
		let local = self.source == Source::Local;
		let mut push = |text, enabled| {
			out.push(CommandInfo::new(text, enabled, true));
		};
		if !tags || all {
			push(cmd::select_branch_popup(config), valid);
		}
		if tags || all {
			push(cmd::checkout_tag(config), valid);
		}
		push(cmd::ref_actions(config, self.actions), true);
		if !tags || all {
			push(cmd::toggle_branch_popup(config, local), true);
		}
		if self.actions || all {
			if tags || all {
				push(
					cmd::log_tag_commit(config),
					self.tag_target().is_some(),
				);
				push(cmd::select_tag(config), valid);
				push(
					cmd::show_tag_annotation(config),
					matches!(selected, Some(Item::Tag(t)) if t.annotation.is_some()),
				);
				push(cmd::delete_tag_popup(config), valid);
				push(cmd::push_tags(config), self.refs.has_remotes);
				push(
					cmd::check_remote_tags(config),
					self.refs.has_remotes
						&& !self.remote_check.pending(),
				);
			}
			if !tags || all {
				if local || all {
					push(cmd::open_branch_create_popup(config), true);
					push(cmd::rename_branch_popup(config), valid);
				}
				push(cmd::commit_details_open(config), valid);
				push(cmd::delete_branch_popup(config), other);
				push(cmd::merge_branch_popup(config), other);
				push(cmd::branch_popup_rebase(config), other);
				push(cmd::reset_branch(config), valid);
				push(
					cmd::fetch_remotes(config),
					self.refs.has_remotes,
				);
				push(cmd::view_remotes(config), true);
			}
			push(cmd::compare_with_head(config), valid);
			push(cmd::find_branch(config), true);
		}
		push(cmd::close_popup(config), true);
		if all {
			push(cmd::ref_move(config), valid);
			push(cmd::ref_preview(config, false), valid);
		}
	}
}
