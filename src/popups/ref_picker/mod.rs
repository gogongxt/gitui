mod actions;
#[cfg(test)]
mod tests;
mod view;
mod worker;

use self::worker::Worker;
use crate::{
	app::Environment,
	components::{
		visibility_blocking, CommandBlocking, CommandInfo, Component,
		EventState, InputType, TextInputComponent, VerticalScroll,
	},
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	queue::{InternalEvent, Queue},
	try_or_popup,
	ui::style::SharedTheme,
};
use anyhow::Result;
use asyncgit::{
	sync::{
		self, BranchInfo, CommitId, RefCommit, RepoPath, RepoPathRef,
		TagWithMetadata,
	},
	AsyncGitNotification,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use std::{
	cmp::Reverse,
	collections::{HashSet, VecDeque},
};

const PREVIEW_LIMIT: usize = 80;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
	Local,
	Remote,
	Tags,
}

#[derive(Clone, Copy)]
pub enum TagTarget {
	Head,
	Log(Option<CommitId>),
}

enum Item {
	Branch(BranchInfo),
	Tag(TagWithMetadata),
}

impl Item {
	fn name(&self) -> &str {
		match self {
			Self::Branch(b) => &b.name,
			Self::Tag(t) => &t.name,
		}
	}

	const fn tip(&self) -> CommitId {
		match self {
			Self::Branch(b) => b.top_commit,
			Self::Tag(t) => t.commit_id,
		}
	}

	fn current(&self) -> bool {
		matches!(self, Self::Branch(b) if b.local_details().is_some_and(|d| d.is_head))
	}
}

#[derive(Default)]
struct Refs {
	items: Vec<Item>,
	head: Option<CommitId>,
	has_remotes: bool,
	name_width: usize,
}

impl Refs {
	fn load(
		repo: &RepoPath,
		source: Source,
	) -> asyncgit::Result<Self> {
		let items: Vec<_> = match source {
			Source::Tags => sync::get_tags_with_metadata(repo)?
				.into_iter()
				.map(Item::Tag)
				.collect(),
			Source::Local | Source::Remote => {
				let mut branches = sync::get_branches_info(
					repo,
					source == Source::Local,
				)?;
				if source == Source::Local {
					if let Some(i) = branches.iter().position(|b| {
						b.local_details().is_some_and(|l| l.is_head)
					}) {
						branches[..=i].rotate_right(1);
					}
				} else {
					branches.retain(|b| !b.name.ends_with("/HEAD"));
				}
				branches.into_iter().map(Item::Branch).collect()
			}
		};
		let name_width = items
			.iter()
			.map(|item| {
				unicode_width::UnicodeWidthStr::width(item.name())
			})
			.max()
			.unwrap_or_default();
		Ok(Self {
			items,
			name_width,
			head: if source == Source::Tags {
				sync::get_head(repo).ok()
			} else {
				None
			},
			has_remotes: if source == Source::Tags {
				sync::get_default_remote(repo).is_ok()
			} else {
				sync::get_remotes(repo).is_ok_and(|r| !r.is_empty())
			},
		})
	}
}

struct Hit {
	index: usize,
	positions: Vec<usize>,
}

/// The cursor always indexes hits, never the underlying Git list.
pub struct RefPicker {
	repo: RepoPathRef,
	queue: Queue,
	theme: SharedTheme,
	key_config: SharedKeyConfig,
	source: Source,
	input: TextInputComponent,
	actions: bool,
	refs: Refs,
	list_job: Worker<Refs>,
	hits: Vec<Hit>,
	cursor: usize,
	scroll: VerticalScroll,
	history: Worker<Vec<RefCommit>>,
	preview: Vec<RefCommit>,
	preview_tip: Option<CommitId>,
	preview_scroll: VerticalScroll,
	cache: VecDeque<(CommitId, Vec<RefCommit>)>,
	target: TagTarget,
	remote_check: Worker<HashSet<String>>,
	missing: Option<HashSet<String>>,
}

impl RefPicker {
	pub fn new(env: &Environment) -> Self {
		let mut input = TextInputComponent::new(
			env,
			"",
			"Type to filter…",
			false,
		)
		.with_input_type(InputType::Singleline);
		input.embed();
		Self {
			repo: env.repo.clone(),
			queue: env.queue.clone(),
			theme: env.theme.clone(),
			key_config: env.key_config.clone(),
			source: Source::Local,
			input,
			actions: false,
			refs: Refs::default(),
			list_job: Worker::new(&env.sender_git),
			hits: Vec::new(),
			cursor: 0,
			scroll: VerticalScroll::new(),
			history: Worker::new(&env.sender_git),
			preview: Vec::new(),
			preview_tip: None,
			preview_scroll: VerticalScroll::new(),
			cache: VecDeque::new(),
			target: TagTarget::Head,
			remote_check: Worker::new(&env.sender_git),
			missing: None,
		}
	}

	pub fn open_branches(&mut self) -> Result<()> {
		self.open(Source::Local, TagTarget::Head)
	}

	pub fn open_tags(&mut self, target: TagTarget) -> Result<()> {
		self.open(Source::Tags, target)
	}

	const fn tag_target(&self) -> Option<CommitId> {
		match self.target {
			TagTarget::Head => self.refs.head,
			TagTarget::Log(id) => id,
		}
	}

	fn open(
		&mut self,
		source: Source,
		target: TagTarget,
	) -> Result<()> {
		self.hide();
		self.actions = false;
		self.target = target;
		self.input.clear();
		self.input.show()?;
		self.load(source);
		Ok(())
	}

	fn load(&mut self, source: Source) {
		self.source = source;
		self.refs = Refs::default();
		self.hits.clear();
		self.cursor = 0;
		self.scroll.reset();
		self.request_preview();
		let repo = self.repo.borrow().clone();
		self.list_job.request(move || Refs::load(&repo, source));
	}

	pub fn refresh_branches(&mut self) {
		if self.is_visible() && self.source != Source::Tags {
			self.load(self.source);
		}
	}

	pub fn clear_remote_tags(&mut self) {
		self.remote_check.cancel();
		self.missing = None;
	}

	pub fn refresh_tags(&mut self) {
		if self.is_visible() && self.source == Source::Tags {
			self.clear_remote_tags();
			self.load(Source::Tags);
		}
	}

	pub const fn any_work_pending(&self) -> bool {
		self.list_job.pending()
			|| self.history.pending()
			|| self.remote_check.pending()
	}

	pub fn update_git(&mut self, ev: AsyncGitNotification) {
		if ev != AsyncGitNotification::RefPicker {
			return;
		}
		if let Some(result) = self.list_job.take() {
			match result {
				Ok(refs) => {
					self.refs = refs;
					self.filter();
				}
				Err(err) => self.queue.push(
					InternalEvent::ShowErrorMsg(err.to_string()),
				),
			}
		}
		if let Some(result) = self.history.take() {
			match result {
				Ok(rows) => self.preview = rows,
				Err(err) => log::warn!("Ref preview: {err}"),
			}
		}
		if let Some(result) = self.remote_check.take() {
			match result {
				Ok(missing) => self.missing = Some(missing),
				Err(err) => self.queue.push(
					InternalEvent::ShowErrorMsg(err.to_string()),
				),
			}
		}
	}

	fn selected(&self) -> Option<&Item> {
		self.refs.items.get(self.hits.get(self.cursor)?.index)
	}

	fn filter(&mut self) {
		let query = self.input.get_text();
		let items = &self.refs.items;
		self.hits.clear();
		if query.is_empty() {
			self.hits.extend((0..items.len()).map(|index| Hit {
				index,
				positions: Vec::new(),
			}));
		} else {
			let matcher = SkimMatcherV2::default()
				.smart_case()
				.element_limit(100_000);
			let mut ranked: Vec<_> = items
				.iter()
				.enumerate()
				.filter_map(|(index, item)| {
					let (score, positions) =
						matcher.fuzzy_indices(item.name(), query)?;
					Some((Reverse(score), Hit { index, positions }))
				})
				.collect();
			ranked.sort_by_key(|(score, _)| *score);
			self.hits.extend(ranked.into_iter().map(|(_, hit)| hit));
		}
		self.scroll.reset();
		self.select(0);
	}

	fn select(&mut self, index: usize) {
		self.cursor = index.min(self.hits.len().saturating_sub(1));
		self.request_preview();
	}

	fn request_preview(&mut self) {
		let next = self.selected().map(Item::tip);
		if next == self.preview_tip {
			return;
		}
		self.history.cancel();
		self.preview_scroll.reset();
		if let Some(id) = self.preview_tip {
			if !self.preview.is_empty() {
				self.cache.push_front((
					id,
					std::mem::take(&mut self.preview),
				));
				self.cache.truncate(12);
			}
		}
		self.preview_tip = next;
		if let Some(tip) = next {
			if let Some((_, rows)) = self
				.cache
				.iter()
				.position(|(id, _)| *id == tip)
				.and_then(|i| self.cache.remove(i))
			{
				self.preview = rows;
			} else {
				let repo = self.repo.borrow().clone();
				self.history.request(move || {
					sync::ref_history(&repo, tip, PREVIEW_LIMIT)
				});
			}
		}
	}

	fn move_key(&mut self, key: &KeyEvent) -> bool {
		let keys = &self.key_config.keys;
		if key_match(key, keys.ref_preview_down) {
			self.preview_scroll.page(Navigation::PageDown);
		} else if key_match(key, keys.ref_preview_up) {
			self.preview_scroll.page(Navigation::PageUp);
		} else if key_match(key, keys.page_down) {
			self.page(Navigation::PageDown);
		} else if key_match(key, keys.page_up) {
			self.page(Navigation::PageUp);
		} else if key_match(key, keys.move_down)
			|| key_match(key, keys.popup_down)
			|| key_match(key, keys.ref_next)
			|| key.code == KeyCode::Down && key.modifiers.is_empty()
		{
			self.select(self.cursor.saturating_add(1));
		} else if key_match(key, keys.move_up)
			|| key_match(key, keys.popup_up)
			|| key_match(key, keys.ref_prev)
			|| key.code == KeyCode::Up && key.modifiers.is_empty()
		{
			self.select(self.cursor.saturating_sub(1));
		} else if key_match(key, keys.home)
			|| key_match(key, keys.shift_up)
		{
			self.select(0);
		} else if key_match(key, keys.end)
			|| key_match(key, keys.shift_down)
		{
			self.select(self.hits.len());
		} else {
			return false;
		}
		true
	}

	fn page(&mut self, action: Navigation) {
		self.select(self.scroll.navigate(
			action,
			self.cursor,
			self.hits.len(),
		));
	}

	fn edit(&mut self, ev: &Event) -> Result<()> {
		let before = self.input.get_text().to_owned();
		if let Event::Paste(text) = ev {
			self.input.insert_text(
				text.lines().next().unwrap_or_default().trim(),
			);
		} else {
			self.input.event(ev)?;
		}
		if before != self.input.get_text() {
			self.filter();
		}
		Ok(())
	}
}

impl Component for RefPicker {
	fn key_scope(&self) -> KeyScope {
		if self.actions {
			KeyScope::List
		} else {
			KeyScope::Blocked
		}
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		self.page(action);
		Ok(())
	}

	fn is_visible(&self) -> bool {
		self.input.is_visible()
	}

	fn hide(&mut self) {
		self.input.hide();
		self.list_job.cancel();
		self.clear_remote_tags();
		self.history.cancel();
		self.cache.clear();
		self.refs = Refs::default();
		self.hits.clear();
		self.preview.clear();
		self.preview_tip = None;
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		force_all: bool,
	) -> CommandBlocking {
		if self.is_visible() || force_all {
			self.add_commands(out, force_all);
		}
		visibility_blocking(self)
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if !self.is_visible() {
			return Ok(EventState::NotConsumed);
		}
		let Event::Key(key) = ev else {
			if !self.actions {
				self.edit(ev)?;
			}
			return Ok(EventState::Consumed);
		};
		let keys = &self.key_config.keys;
		let printable = matches!(key.code, KeyCode::Char(_))
			&& (key.modifiers - KeyModifiers::SHIFT).is_empty();
		if key_match(key, keys.exit_popup) || key.code == KeyCode::Esc
		{
			self.hide();
		} else if key_match(key, keys.ref_actions) {
			self.actions = !self.actions;
		} else if !self.actions && printable {
			self.edit(ev)?;
		} else if self.source != Source::Tags
			&& (key_match(key, keys.tab_toggle)
				|| key_match(key, keys.tab_toggle_reverse))
		{
			self.load(if self.source == Source::Local {
				Source::Remote
			} else {
				Source::Local
			});
		} else if self.source == Source::Tags
			&& key_match(key, keys.select_tag)
		{
			self.show_in_log();
		} else if key_match(key, keys.enter) {
			try_or_popup!(self, "Checkout failed:", self.checkout());
		} else if self.actions && key_match(key, keys.cmd_bar_toggle)
		{
			self.queue.push(InternalEvent::ToggleCommandBar);
		} else if !self.move_key(key) {
			if self.actions {
				try_or_popup!(
					self,
					"Reference action failed:",
					self.action(key)
				);
			} else {
				self.edit(ev)?;
			}
		}
		Ok(EventState::Consumed)
	}
}
