mod graph;
mod jumps;

use self::jumps::{Jumps, Position};

use self::graph::GraphLayout;
use super::utils::{
	local_now,
	logitems::{ItemBatch, LogEntry},
	LOCAL_ZONE,
};
use crate::{
	app::Environment,
	components::{
		utils::string_width_align, CommandBlocking, CommandInfo,
		Component, DrawableComponent, EventState, ScrollType,
	},
	keys::{key_match, KeyScope, Navigation, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	strings::{self, symbol},
	try_or_popup,
	ui::{
		calc_scroll_top, draw_scrollbar,
		style::{LogRefKind, SharedTheme},
		Orientation,
	},
};
use anyhow::Result;
use asyncgit::{
	graph::GraphRow,
	sync::{self, checkout_commit, CommitId, LogRefs, RepoPathRef},
};
use crossterm::event::Event;
use indexmap::IndexSet;
use itertools::Itertools;
use jiff::Zoned;
use ratatui::{
	layout::{Alignment, Rect},
	text::{Line, Span},
	widgets::{Block, Borders, Paragraph},
	Frame,
};
use std::{cell::Cell, cmp, rc::Rc, sync::Arc, time::Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const ELEMENTS_PER_LINE: usize = 9;
const MIN_SCROLL_MARGIN: usize = 64;
const WINDOW_MARGINS: usize = 4;
// A subject decoded in the details pane should still fit when it closes.
const MIN_SUBJECT_WIDTH: usize = 256;

/// Renders the log with a graph between the author and the subject.
pub struct CommitList {
	repo: RepoPathRef,
	title: Box<str>,
	selection: usize,
	match_positions: Vec<usize>,
	jumps: Jumps,
	items: ItemBatch,
	subject_width: usize,
	highlights: Option<Rc<IndexSet<CommitId>>>,
	commits: IndexSet<CommitId>,
	/// Marks and scroll positions use global indices, not offsets into
	/// the sliding metadata window.
	marked: Vec<(usize, CommitId)>,
	scroll_state: (Instant, f32),
	refs: Arc<LogRefs>,
	current_size: Cell<Option<(u16, u16)>>,
	scroll_top: Cell<usize>,
	/// Automatic jumps only center targets outside the current viewport.
	center_next_scroll: Cell<bool>,
	theme: SharedTheme,
	queue: Queue,
	key_config: SharedKeyConfig,
	show_graph: bool,
}

impl CommitList {
	///
	pub fn new(
		env: &Environment,
		title: &str,
		show_graph: bool,
	) -> Self {
		std::sync::LazyLock::force(&LOCAL_ZONE);
		Self {
			repo: env.repo.clone(),
			items: ItemBatch::default(),
			subject_width: MIN_SUBJECT_WIDTH,
			marked: Vec::with_capacity(2),
			selection: 0,
			match_positions: Vec::new(),
			jumps: Jumps::default(),
			commits: IndexSet::new(),
			highlights: None,
			scroll_state: (Instant::now(), 0_f32),
			refs: Arc::default(),
			current_size: Cell::new(None),
			scroll_top: Cell::new(0),
			center_next_scroll: Cell::new(false),
			theme: env.theme.clone(),
			queue: env.queue.clone(),
			key_config: env.key_config.clone(),
			title: title.into(),
			show_graph,
		}
	}

	pub const fn toggle_graph(&mut self) {
		self.show_graph = !self.show_graph;
	}

	/// Whether the commit graph column is currently visible.
	pub const fn is_graph_visible(&self) -> bool {
		self.show_graph
	}

	/// Whether the loaded window already has up-to-date graph rows.
	pub const fn is_graph_ready(&self) -> bool {
		self.items.graph_ready
	}

	///
	pub fn get_loaded_slice(&self) -> (Vec<CommitId>, usize) {
		let offset = self.items.index_offset();
		let ids = self.items.iter().map(|e| e.id).collect();
		(ids, offset)
	}

	///
	pub fn set_graph_rows(&mut self, rows: Vec<GraphRow>) {
		self.items.set_graph_rows(rows);
	}

	pub fn refs(&self) -> &LogRefs {
		&self.refs
	}

	pub fn replace_log(
		&mut self,
		refs: Arc<LogRefs>,
		commits: Vec<CommitId>,
		preview: Vec<asyncgit::sync::CommitInfo>,
	) {
		let previous = self.selected_entry().map(|e| e.id);
		self.refs = refs;
		self.subject_width = self.window_size().1;
		self.items.set_items(0, preview);
		self.commits = commits.into_iter().collect();
		self.selection = previous
			.and_then(|id| self.commits.get_index_of(&id))
			.unwrap_or(0);
		self.marked.clear();
		self.match_positions.clear();
		self.highlights = None;
		self.fetch_commits();
	}

	///
	pub fn copy_items(&self) -> Vec<CommitId> {
		self.commits.iter().copied().collect_vec()
	}

	///
	pub fn selected_entry(&self) -> Option<&LogEntry> {
		let index =
			self.selection.checked_sub(self.items.index_offset())?;
		self.items.iter().nth(index)
	}

	///
	pub const fn marked_count(&self) -> usize {
		self.marked.len()
	}

	///
	pub fn clear_marked(&mut self) {
		self.marked.clear();
	}

	///
	pub fn marked_commits(&self) -> Vec<CommitId> {
		let (_, commits): (Vec<_>, Vec<CommitId>) =
			self.marked.iter().copied().unzip();

		commits
	}

	/// Build string of marked or selected (if none are marked) commit ids
	fn concat_selected_commit_ids(&self) -> Option<String> {
		match self.marked.as_slice() {
			[] => self.selected_entry().map(|e| e.id.to_string()),
			marked => Some(
				marked
					.iter()
					.map(|(_idx, commit)| commit.to_string())
					.join(" "),
			),
		}
	}

	/// Copy currently marked or selected (if none are marked) commit ids
	/// to clipboard
	pub fn copy_commit_hash(&self) -> Result<()> {
		if let Some(yank) = self.concat_selected_commit_ids() {
			crate::clipboard::copy_string(&yank)?;
			self.queue.push(InternalEvent::ShowInfoLabeledMsg(
				strings::POPUP_SUCCESS_COPY.to_string(),
				strings::copy_success(&yank),
			));
		}
		Ok(())
	}

	///
	pub fn checkout(&self) {
		if let Some(commit_hash) =
			self.selected_entry().map(|entry| entry.id)
		{
			try_or_popup!(
				self,
				"failed to checkout commit:",
				checkout_commit(&self.repo.borrow(), commit_hash)
			);
			self.queue.push(InternalEvent::Update(NeedsUpdate::ALL));
		}
	}

	///
	pub fn set_commits(&mut self, commits: IndexSet<CommitId>) {
		if commits != self.commits {
			self.items.clear();
			self.commits = commits;
			self.index_matches(0);
			self.fetch_commits();
		}
	}

	///
	pub fn refresh_extend_data(&mut self, commits: Vec<CommitId>) {
		let new_commits = !commits.is_empty();
		let start = self.commits.len();
		self.commits.extend(commits);
		if new_commits {
			self.index_matches(start);
		}

		self.fetch_commits();
	}

	///
	pub fn set_highlighting(
		&mut self,
		highlighting: Option<Rc<IndexSet<CommitId>>>,
	) {
		//note: set highlights to none if there is no highlight
		self.highlights = if highlighting
			.as_ref()
			.is_some_and(|set| set.is_empty())
		{
			None
		} else {
			highlighting
		};

		self.index_matches(0);
		if let Some(&closest) =
			self.match_positions.iter().min_by_key(|&&i| {
				(i.abs_diff(self.selection), i < self.selection)
			}) {
			self.jump(closest, true);
		}

		self.fetch_commits();
	}

	///
	pub fn select_commit(&mut self, id: CommitId) -> Result<()> {
		let index = self.commits.get_index_of(&id);

		if let Some(index) = index {
			self.jump(index, true);
			self.fetch_commits();
			Ok(())
		} else {
			anyhow::bail!("Commit is not in the loaded history yet.");
		}
	}

	///
	pub fn highlighted_selection_info(&self) -> (usize, usize) {
		(
			self.match_positions
				.partition_point(|&i| i <= self.selection),
			self.match_positions.len(),
		)
	}

	fn index_matches(&mut self, start: usize) {
		if start == 0 {
			self.match_positions.clear();
		}
		if let Some(highlights) = &self.highlights {
			if start == 0 {
				self.match_positions.extend(
					highlights.iter().filter_map(|id| {
						self.commits.get_index_of(id)
					}),
				);
				self.match_positions.sort_unstable();
			} else {
				self.match_positions.extend(
					(start..self.commits.len()).filter(|&i| {
						highlights.contains(&self.commits[i])
					}),
				);
			}
		}
	}
	pub const fn selection(&self) -> usize {
		self.selection
	}

	/// will return view size or None before the first render
	const fn current_size(&self) -> Option<(u16, u16)> {
		self.current_size.get()
	}

	fn selection_max(&self) -> usize {
		self.commits.len().saturating_sub(1)
	}

	fn selected_entry_marked(&self) -> bool {
		self.selected_entry()
			.and_then(|e| self.is_marked(&e.id))
			.unwrap_or_default()
	}

	fn position(&self) -> Option<Position> {
		Some(Position {
			id: *self.commits.get_index(self.selection)?,
			screen_row: self
				.selection
				.saturating_sub(self.scroll_top.get()),
		})
	}

	fn jump(&mut self, target: usize, center: bool) -> bool {
		if target == self.selection {
			return false;
		}
		if let Some(here) = self.position() {
			self.jumps.record(here);
		}
		self.selection = target;
		self.center_next_scroll.set(center);
		true
	}

	pub fn can_go_forward(&self) -> bool {
		self.commits.get_index(self.selection).is_some_and(|&id| {
			self.jumps.can_go_forward(id, &self.commits)
		})
	}

	fn history(&mut self, action: Navigation) -> bool {
		let Some(here) = self.position() else {
			return false;
		};
		let Some((index, row)) =
			self.jumps.step(action, here, &self.commits)
		else {
			return false;
		};
		let height = usize::from(
			self.current_size.get().unwrap_or_default().1,
		);
		self.selection = index;
		self.scroll_top.set(
			index
				.saturating_sub(row.min(height.saturating_sub(1)))
				.min(self.commits.len().saturating_sub(height)),
		);
		self.center_next_scroll.set(false);
		true
	}

	pub fn jump_match(&mut self, forward: bool) -> bool {
		let positions = &self.match_positions;
		if positions.is_empty() {
			return false;
		}
		let i = if forward {
			positions.partition_point(|&p| p <= self.selection)
				% positions.len()
		} else {
			positions
				.partition_point(|&p| p < self.selection)
				.checked_sub(1)
				.unwrap_or(positions.len() - 1)
		};
		self.jump(positions[i], true)
	}

	fn move_selection(&mut self, scroll: ScrollType) -> Result<bool> {
		self.update_scroll_speed();

		#[allow(clippy::cast_possible_truncation)]
		let speed = self.scroll_state.1 as i64;
		let speed_int = usize::try_from(speed)?.max(1);

		let page_offset = usize::from(
			self.current_size.get().unwrap_or_default().1,
		)
		.saturating_sub(1);

		let new_selection = match scroll {
			ScrollType::Up => {
				self.selection.saturating_sub(speed_int)
			}
			ScrollType::Down => {
				self.selection.saturating_add(speed_int)
			}
			ScrollType::PageUp => {
				self.selection.saturating_sub(page_offset)
			}
			ScrollType::PageDown => {
				self.selection.saturating_add(page_offset)
			}
			ScrollType::Home => 0,
			ScrollType::End => self.selection_max(),
		};

		let new_selection =
			cmp::min(new_selection, self.selection_max());
		if matches!(scroll, ScrollType::Home | ScrollType::End) {
			return Ok(self.jump(new_selection, false));
		}
		let needs_update = new_selection != self.selection;
		self.selection = new_selection;

		Ok(needs_update)
	}

	fn mark(&mut self) {
		if let Some(e) = self.selected_entry() {
			let id = e.id;
			if self.is_marked(&id).unwrap_or_default() {
				self.marked.retain(|marked| marked.1 != id);
			} else {
				self.marked.push((self.selection, id));

				self.marked.sort_unstable_by(|first, second| {
					first.0.cmp(&second.0)
				});
			}
		}
	}

	fn update_scroll_speed(&mut self) {
		const REPEATED_SCROLL_THRESHOLD_MILLIS: u128 = 300;
		const SCROLL_SPEED_START: f32 = 0.1_f32;
		const SCROLL_SPEED_MAX: f32 = 10_f32;
		const SCROLL_SPEED_MULTIPLIER: f32 = 1.05_f32;

		let now = Instant::now();

		let since_last_scroll =
			now.duration_since(self.scroll_state.0);

		self.scroll_state.0 = now;

		let speed = if since_last_scroll.as_millis()
			< REPEATED_SCROLL_THRESHOLD_MILLIS
		{
			self.scroll_state.1 * SCROLL_SPEED_MULTIPLIER
		} else {
			SCROLL_SPEED_START
		};

		self.scroll_state.1 = speed.min(SCROLL_SPEED_MAX);
	}

	fn is_marked(&self, id: &CommitId) -> Option<bool> {
		if self.marked.is_empty() {
			None
		} else {
			let found =
				self.marked.iter().any(|entry| entry.1 == *id);
			Some(found)
		}
	}

	fn get_entry_to_add<'a>(
		&self,
		e: &'a LogEntry,
		selected: bool,
		width: usize,
		now: &Zoned,
		marked: Option<bool>,
		graph: &GraphLayout,
	) -> Line<'a> {
		let mut txt: Vec<Span> = Vec::with_capacity(
			ELEMENTS_PER_LINE
				+ graph.width()
				+ usize::from(marked.is_some()) * 2,
		);

		let theme = &self.theme;
		let normal = self
			.highlights
			.as_ref()
			.is_none_or(|ids| ids.contains(&e.id));

		let (style_hash, style_time, style_author, style_msg) =
			if normal {
				(
					theme.commit_hash(selected),
					theme.commit_time(selected),
					theme.commit_author(selected),
					theme.text(true, selected),
				)
			} else {
				let s = theme.commit_unhighlighted(selected);
				(s, s, s, s)
			};

		let splitter = Span::styled(symbol::EMPTY_SPACE, style_msg);
		if let Some(marked) = marked {
			let mark = if marked {
				symbol::CHECKMARK
			} else {
				symbol::EMPTY_SPACE
			};
			txt.push(Span::styled(mark, theme.log_marker(selected)));
			txt.push(splitter.clone());
		}

		txt.push(Span::styled(e.hash_short.as_ref(), style_hash));
		txt.push(splitter.clone());

		let (time, author_width) = match width {
			0..=72 => (e.time.strftime("%m-%d").to_string(), 8),
			73..=109 => (e.time_to_string(now), 12),
			_ => (e.time.strftime("%F %T").to_string(), 14),
		};
		txt.push(Span::styled(time, style_time));
		txt.push(splitter.clone());

		let author = string_width_align(&e.author, author_width);

		// commit author
		txt.push(Span::styled(author, style_author));
		txt.push(splitter.clone());

		let mut message_width = width.saturating_sub(
			txt.iter().map(Span::width).sum::<usize>()
				+ graph.width()
				+ 1,
		);
		if self.show_graph {
			if let Some(row) = &e.graph {
				graph.append(row, &mut txt);
				if !row.is_mainline {
					let indent = graph.indent(row, message_width);
					txt.push(Span::styled(
						" ".repeat(indent),
						style_msg,
					));
					message_width -= indent;
				}
			} else {
				txt.push(Span::raw(" ".repeat(graph.width())));
			}
		}
		// Leave room for the subject and its separator, even with many refs on a tip.
		for (index, (label, kind)) in self.labels(e.id).enumerate() {
			let budget = message_width.saturating_sub(11);
			if budget < 6 || (index > 0 && label.width() > budget) {
				break;
			}
			let label = Self::fit_label(label, kind, budget);
			let style = if normal {
				theme.log_ref(kind, selected)
			} else {
				style_msg
			};
			message_width -= label.width() + 1;
			txt.push(splitter.clone());
			txt.push(Span::styled(label, style));
		}
		txt.push(splitter);

		txt.push(Span::styled(e.msg.as_ref(), style_msg));
		// Only the selected row has a background to fill. Terminal cells,
		// not Unicode scalar values, determine how far it extends.
		if selected {
			let padding = message_width.saturating_sub(e.msg.width());
			if padding > 0 {
				txt.push(Span::styled(
					" ".repeat(padding),
					style_msg,
				));
			}
		}
		Line::from(txt)
	}

	fn fit_label(
		label: String,
		kind: LogRefKind,
		budget: usize,
	) -> String {
		if label.width() <= budget {
			return label;
		}
		let prefix = if kind == LogRefKind::Head {
			if budget < 14 {
				return "{HEAD}".into();
			}
			"{HEAD → "
		} else {
			label.graphemes(true).next().unwrap_or_default()
		};
		let mut remaining = budget.saturating_sub(prefix.width() + 1);
		if let Some((_, name)) = label.rsplit_once('/') {
			if name.width() < remaining {
				return format!("{prefix}…/{name}");
			}
		}
		let mut start = label.len();
		for (i, g) in label.grapheme_indices(true).rev() {
			if g.width() > remaining {
				break;
			}
			remaining -= g.width();
			start = i;
		}
		format!("{prefix}…{}", &label[start..])
	}

	fn get_text(&self, height: usize, width: usize) -> Vec<Line<'_>> {
		let now = local_now();
		let offset = self.items.index_offset();
		let top = self.scroll_top.get().max(offset);
		let view = self.items.iter().skip(top - offset).take(height);
		let graph = if self.show_graph {
			GraphLayout::new(
				view.clone().filter_map(|e| e.graph.as_ref()),
				self.refs.head.is_some(),
				width,
			)
		} else {
			GraphLayout::default()
		};

		view.enumerate()
			.map(|(index, entry)| {
				self.get_entry_to_add(
					entry,
					index + top == self.selection,
					width,
					&now,
					self.is_marked(&entry.id),
					&graph,
				)
			})
			.collect()
	}

	fn labels(
		&self,
		id: CommitId,
	) -> impl Iterator<Item = (String, LogRefKind)> + '_ {
		let refs = &self.refs;
		let head = refs.head.as_ref().filter(|h| h.id == id);
		let active =
			head.and_then(|h| h.name.strip_prefix("refs/heads/"));
		let label = head.map(|_| {
			let name = active.map_or_else(
				|| "{HEAD}".into(),
				|name| format!("{{HEAD → {name}}}"),
			);
			(name, LogRefKind::Head)
		});
		let branches = refs
			.local
			.get(&id)
			.into_iter()
			.flatten()
			.filter(move |name| Some(name.as_str()) != active)
			.map(|name| (format!("{{{name}}}"), LogRefKind::Local));
		let tags = refs
			.tags
			.get(&id)
			.into_iter()
			.flatten()
			.map(|t| (format!("<{}>", t.name), LogRefKind::Tag));
		let remotes =
			refs.remote.get(&id).into_iter().flatten().map(|name| {
				(format!("[{name}]"), LogRefKind::Remote)
			});
		let other = refs
			.other
			.get(&id)
			.into_iter()
			.flatten()
			.map(|name| (format!("[{name}]"), LogRefKind::Other));
		label
			.into_iter()
			.chain(branches)
			.chain(tags)
			.chain(remotes)
			.chain(other)
	}

	pub fn window_size(&self) -> (usize, usize) {
		// A restored Log tab starts its first fetch before the first draw.
		let (width, height) = self
			.current_size()
			.or_else(|| crossterm::terminal::size().ok())
			.unwrap_or((100, 0));
		let margin = usize::from(height).max(MIN_SCROLL_MARGIN);
		// Growing a terminal by one column must not cause a Git read at every step.
		let budget = usize::from(width).next_power_of_two();
		(margin * WINDOW_MARGINS, self.subject_width.max(budget))
	}

	pub fn fetch_commits(&mut self) {
		let count = self.commits.len();
		if count == 0 {
			return;
		}
		let (size, width) = self.window_size();
		let margin = size / WINDOW_MARGINS;
		let selection = self.selection().min(count - 1);
		let loaded = self.items.index_offset();
		// List replacements clear the batch; appended IDs cannot move earlier rows.
		if width == self.subject_width
			&& loaded <= selection.saturating_sub(margin)
			&& loaded + self.items.iter().len()
				>= (selection + margin + 1).min(count)
		{
			return;
		}
		let start = selection
			.saturating_sub(size / 2)
			.min(count.saturating_sub(size));
		let ids = self
			.commits
			.iter()
			.skip(start)
			.take(size)
			.copied()
			.collect_vec();
		let load = |ids: &[CommitId]| {
			sync::get_commits_info(&self.repo.borrow(), ids, width)
		};
		let result = if width > self.subject_width {
			// Shorter cached subjects cannot fill a wider terminal.
			load(&ids).map(|rows| self.items.set_items(start, rows))
		} else {
			self.items.load_window(start, ids, load)
		};
		match result {
			Ok(()) => self.subject_width = width,
			Err(err) => {
				log::debug!("Cannot load commit window: {err}");
			}
		}
	}
}

impl DrawableComponent for CommitList {
	fn draw(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let current_size = (
			area.width.saturating_sub(2),
			area.height.saturating_sub(2),
		);
		self.current_size.set(Some(current_size));

		let height_in_lines = current_size.1 as usize;
		let selection = self.selection;
		let current_top = self.scroll_top.get();
		let in_view = current_top <= selection
			&& selection
				< current_top.saturating_add(height_in_lines);

		let new_top = if self.center_next_scroll.take() && !in_view {
			selection.saturating_sub(height_in_lines / 2)
		} else {
			calc_scroll_top(current_top, height_in_lines, selection)
		};
		let last_top =
			self.commits.len().saturating_sub(height_in_lines);
		self.scroll_top.set(new_top.min(last_top));

		let title = format!(
			"{} {}/{}",
			if self.show_graph {
				strings::LOG_GRAPH_TITLE
			} else {
				&self.title
			},
			self.commits.len().saturating_sub(self.selection),
			self.commits.len(),
		);

		f.render_widget(
			Paragraph::new(
				self.get_text(
					height_in_lines,
					current_size.0 as usize,
				),
			)
			.block(
				Block::default()
					.borders(Borders::ALL)
					.title(Span::styled(
						title.as_str(),
						self.theme.title(true),
					))
					.border_style(self.theme.block(true)),
			)
			.alignment(Alignment::Left),
			area,
		);

		draw_scrollbar(
			f,
			area,
			&self.theme,
			self.commits.len(),
			self.selection,
			Orientation::Vertical,
		);

		Ok(())
	}
}

impl Component for CommitList {
	fn key_scope(&self) -> KeyScope {
		KeyScope::List
	}

	fn navigate(&mut self, action: Navigation) -> Result<()> {
		if matches!(
			action,
			Navigation::JumpBack
				| Navigation::JumpForward
				| Navigation::LastJump
		) {
			self.history(action);
		} else {
			let height = usize::from(
				self.current_size.get().unwrap_or_default().1,
			);
			let (selected, top) = action.scroll(
				self.selection,
				self.scroll_top.get(),
				height,
				self.commits.len(),
			);
			self.selection = selected;
			self.scroll_top.set(top);
			self.center_next_scroll.set(false);
		}
		Ok(())
	}

	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if let Event::Key(k) = ev {
			let selection_changed =
				if key_match(k, self.key_config.keys.move_up) {
					self.move_selection(ScrollType::Up)?
				} else if key_match(k, self.key_config.keys.move_down)
				{
					self.move_selection(ScrollType::Down)?
				} else if key_match(k, self.key_config.keys.shift_up)
					|| key_match(k, self.key_config.keys.home)
				{
					self.move_selection(ScrollType::Home)?
				} else if key_match(
					k,
					self.key_config.keys.shift_down,
				) || key_match(k, self.key_config.keys.end)
				{
					self.move_selection(ScrollType::End)?
				} else if key_match(k, self.key_config.keys.page_up) {
					self.move_selection(ScrollType::PageUp)?
				} else if key_match(k, self.key_config.keys.page_down)
				{
					self.move_selection(ScrollType::PageDown)?
				} else if key_match(
					k,
					self.key_config.keys.log_mark_commit,
				) {
					self.mark();
					true
				} else if key_match(
					k,
					self.key_config.keys.log_checkout_commit,
				) {
					self.checkout();
					true
				} else {
					false
				};
			return Ok(selection_changed.into());
		}

		Ok(EventState::NotConsumed)
	}

	fn commands(
		&self,
		out: &mut Vec<CommandInfo>,
		_force_all: bool,
	) -> CommandBlocking {
		out.push(CommandInfo::new(
			strings::commands::scroll(&self.key_config),
			self.selected_entry().is_some(),
			true,
		));
		out.push(CommandInfo::new(
			strings::commands::commit_list_mark(
				&self.key_config,
				self.selected_entry_marked(),
			),
			true,
			true,
		));
		CommandBlocking::PassingOn
	}
}

#[cfg(test)]
mod tests {
	use asyncgit::{graph::ConnectionType, sync::CommitInfo};

	use super::*;

	impl Default for CommitList {
		fn default() -> Self {
			Self {
				title: String::new().into_boxed_str(),
				selection: 0,
				match_positions: Vec::new(),
				jumps: Jumps::default(),
				highlights: Option::None,
				refs: Arc::default(),
				items: ItemBatch::default(),
				subject_width: MIN_SUBJECT_WIDTH,
				commits: IndexSet::default(),
				marked: Vec::default(),
				scroll_top: Cell::default(),
				center_next_scroll: Cell::default(),
				theme: SharedTheme::default(),
				key_config: SharedKeyConfig::default(),
				scroll_state: (Instant::now(), 0.0),
				current_size: Cell::default(),
				repo: RepoPathRef::new(sync::RepoPath::Path(
					std::path::PathBuf::default(),
				)),
				queue: Queue::default(),
				show_graph: true,
			}
		}
	}

	#[test]
	fn test_string_width_align() {
		assert_eq!(string_width_align("123", 3), "123");
		assert_eq!(string_width_align("123", 2), "..");
		assert_eq!(string_width_align("123", 3), "123");
		assert_eq!(string_width_align("12345", 6), "12345 ");
		assert_eq!(string_width_align("1234556", 4), "12..");
	}

	#[test]
	fn test_string_width_align_unicode() {
		assert_eq!(string_width_align("小林", 6), "小林  ");
		assert_eq!(string_width_align("开发团队", 5), "开.. ");
		assert_eq!(string_width_align("äste", 3), "ä..");
		assert_eq!(
			string_width_align("wüsten äste", 10),
			"wüsten ä.."
		);
		assert_eq!(
			string_width_align("Jon Grythe Stødle", 19),
			"Jon Grythe Stødle  "
		);
	}

	/// Build a commit list with a few commits loaded
	fn build_commit_list_with_some_commits() -> CommitList {
		let mut items = ItemBatch::default();
		let basic_commit_info = CommitInfo {
			message: String::default(),
			time: 0,
			author: String::default(),
			id: CommitId::default(),
			parents: Vec::default().into(),
		};
		// This just creates a sequence of fake ordered ids
		// 0000000000000000000000000000000000000000
		// 0000000000000000000000000000000000000001
		// 0000000000000000000000000000000000000002
		// ...
		items.set_items(
			2, /* randomly choose an offset */
			(0..20)
				.map(|idx| CommitInfo {
					id: CommitId::from_str_unchecked(&format!(
						"{idx:040}",
					))
					.unwrap(),
					..basic_commit_info.clone()
				})
				.collect(),
		);
		CommitList {
			items,
			selection: 4, // Randomly select one commit
			..Default::default()
		}
	}

	/// Build a value for cl.marked based on indices into cl.items
	fn build_marked_from_indices(
		cl: &CommitList,
		marked_indices: &[usize],
	) -> Vec<(usize, CommitId)> {
		let offset = cl.items.index_offset();
		marked_indices
			.iter()
			.map(|idx| {
				(*idx, cl.items.iter().nth(*idx - offset).unwrap().id)
			})
			.collect()
	}

	#[test]
	fn cached_subjects_survive_resizing_and_expand_when_needed(
	) -> Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let sig = repo.signature()?;
		let parent = repo.head()?.peel_to_commit()?;
		let subject = "a".repeat(310);
		let id = repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			&subject,
			&parent.tree()?,
			&[&parent],
		)?;
		let mut list = CommitList::default();
		*list.repo.borrow_mut() =
			sync::RepoPath::Path(dir.path().into());
		list.commits.insert(id.into());
		for (width, expected) in
			[(68, 256), (176, 256), (400, 310), (68, 310)]
		{
			list.current_size.set(Some((width, 24)));
			list.fetch_commits();
			assert_eq!(
				list.selected_entry().map(|entry| entry.msg.len()),
				Some(expected)
			);
		}
		Ok(())
	}

	#[test]
	fn sliding_the_loaded_window_preserves_scroll_and_mark_order(
	) -> Result<()> {
		use ratatui::{backend::TestBackend, Terminal};
		let mut list = build_commit_list_with_some_commits();
		let entries: Vec<_> = list
			.items
			.iter()
			.enumerate()
			.map(|(i, e)| CommitInfo {
				id: e.id,
				time: 0,
				author: String::new(),
				message: format!("row {i}"),
				parents: Vec::new().into(),
			})
			.collect();
		list.commits = entries.iter().map(|e| e.id).collect();
		let mut terminal = Terminal::new(TestBackend::new(80, 8))?;
		for (start, selected) in [(0, 10), (6, 11)] {
			list.items.set_items(
				start,
				entries[start..start + 12].to_vec(),
			);
			list.selection = selected;
			list.mark();
			let mut frame = terminal.get_frame();
			list.draw(&mut frame, Rect::new(0, 0, 80, 8))?;
			let buffer = frame.buffer_mut();
			let text: String =
				(0..80).map(|x| buffer[(x, 6)].symbol()).collect();
			assert!(text.contains(&format!("row {selected}")));
		}
		assert_eq!(
			list.marked_commits(),
			[entries[10].id, entries[11].id]
		);
		Ok(())
	}

	#[test]
	fn test_copy_commit_list_empty() {
		assert_eq!(
			CommitList::default().concat_selected_commit_ids(),
			None
		);
	}

	#[test]
	fn test_copy_commit_none_marked() {
		let cl = CommitList {
			selection: 4,
			..build_commit_list_with_some_commits()
		};
		// ids from build_commit_list_with_some_commits() are
		// offset by two, so we expect commit id 2 for
		// selection = 4
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(
				"0000000000000000000000000000000000000002"
			))
		);
	}

	#[test]
	fn test_copy_commit_one_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[3]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(
				"0000000000000000000000000000000000000001",
			))
		);
	}

	#[test]
	fn test_copy_commit_range_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[4, 5, 6, 7]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(concat!(
				"0000000000000000000000000000000000000002 ",
				"0000000000000000000000000000000000000003 ",
				"0000000000000000000000000000000000000004 ",
				"0000000000000000000000000000000000000005"
			)))
		);
	}

	#[test]
	fn test_copy_commit_random_marked() {
		let cl = build_commit_list_with_some_commits();
		let cl = CommitList {
			marked: build_marked_from_indices(&cl, &[4, 7]),
			..cl
		};
		assert_eq!(
			cl.concat_selected_commit_ids(),
			Some(String::from(concat!(
				"0000000000000000000000000000000000000002 ",
				"0000000000000000000000000000000000000005"
			)))
		);
	}

	#[test]
	fn graph_follows_author_and_precedes_refs_and_message() {
		let mut list = CommitList::default();
		let refs = Arc::get_mut(&mut list.refs).expect("only owner");
		refs.local.insert(CommitId::default(), vec!["main".into()]);
		refs.tags.insert(
			CommitId::default(),
			vec![sync::Tag {
				name: "v1".into(),
				annotation: None,
			}],
		);
		let now = local_now();
		let render = |list: &CommitList, is_mainline| {
			let entry = LogEntry {
				time: now.clone(),
				author: "小林".into(),
				msg: "subject".into(),
				hash_short: "abcdef0".into(),
				id: CommitId::default(),
				graph: Some(GraphRow {
					is_mainline,
					lanes: vec![Some((
						ConnectionType::CommitNormal,
						0.into(),
					))],
					..GraphRow::default()
				}),
			};
			let layout =
				GraphLayout::new(entry.graph.iter(), false, 100);
			list.get_entry_to_add(
				&entry, false, 100, &now, None, &layout,
			)
			.to_string()
		};
		let visible = render(&list, true);
		assert!(visible.contains("o  {main} <v1> subject"));
		assert!(render(&list, false)
			.contains("o      {main} <v1> subject"));
		assert_eq!(
			visible.split_whitespace().collect::<Vec<_>>(),
			[
				"abcdef0", "<1m", "ago", "小林", "o", "{main}",
				"<v1>", "subject"
			]
		);
		list.show_graph = false;
		assert_eq!(render(&list, false), render(&list, true));
		assert_eq!(
			render(&list, false)
				.split_whitespace()
				.collect::<Vec<_>>(),
			[
				"abcdef0", "<1m", "ago", "小林", "{main}", "<v1>",
				"subject"
			]
		);
	}

	#[test]
	fn only_the_selected_subject_fills_the_row_in_terminal_cells() {
		let list = CommitList::default();
		let entry = LogEntry {
			time: local_now(),
			author: "小林".into(),
			msg: "组合 e\u{301} 👩‍💻".into(),
			hash_short: "abcdef0".into(),
			id: CommitId::default(),
			graph: None,
		};
		let graph = GraphLayout::new(entry.graph.iter(), true, 80);
		let render = |selected| {
			list.get_entry_to_add(
				&entry,
				selected,
				80,
				&entry.time,
				None,
				&graph,
			)
		};
		assert_eq!(render(true).width(), 80);
		assert_eq!(
			render(false).to_string(),
			render(true).to_string().trim_end()
		);
	}

	#[test]
	fn log_ref_colors_follow_the_ref_kind_on_a_shared_tip() {
		use ratatui::{buffer::Buffer, style::Color};
		let mut list = build_commit_list_with_some_commits();
		let id = list.items.iter().next().unwrap().id;
		let refs = Arc::get_mut(&mut list.refs).unwrap();
		refs.head = Some(sync::Head {
			id,
			name: "refs/heads/main".into(),
		});
		refs.local
			.insert(id, vec!["main".into(), "origin/local".into()]);
		refs.tags.insert(
			id,
			vec![sync::Tag {
				name: "v1".into(),
				annotation: None,
			}],
		);
		refs.remote.insert(
			id,
			vec!["origin/main".into(), "lab/topic".into()],
		);
		refs.other.insert(id, vec!["stash".into()]);
		list.highlights = Some(Rc::new([id].into_iter().collect()));
		for selected in [false, true] {
			list.selection =
				list.items.index_offset() + usize::from(!selected);
			let line = &list.get_text(1, 180)[0];
			let text = line.to_string();
			assert!(text.contains(concat!(
				"{HEAD → main} {origin/local} <v1> ",
				"[origin/main] [lab/topic] [stash]"
			)));
			let mut buffer = Buffer::empty(Rect::new(0, 0, 180, 1));
			buffer.set_line(0, 0, line, 180);
			for (label, fg) in [
				("{HEAD → main}", Color::LightCyan),
				("{origin/local}", Color::LightYellow),
				("<v1>", Color::LightMagenta),
				("[origin/main]", Color::LightGreen),
				("[lab/topic]", Color::LightGreen),
				("[stash]", Color::LightYellow),
			] {
				let start = text.split_once(label).unwrap().0.width();
				for x in start..start + label.width() {
					let cell =
						&buffer[(u16::try_from(x).unwrap(), 0)];
					assert_eq!(cell.fg, fg, "{label}");
					assert_eq!(cell.bg, buffer[(0, 0)].bg, "{label}");
				}
			}
		}
	}

	#[test]
	fn detached_and_shortened_head_respect_search_dimming() {
		let mut list = build_commit_list_with_some_commits();
		list.show_graph = false;
		let id = list.items.iter().next().unwrap().id;
		for name in ["HEAD", "refs/heads/feature/long-name"] {
			Arc::get_mut(&mut list.refs).unwrap().head =
				Some(sync::Head {
					id,
					name: name.into(),
				});
			for dimmed in [false, true] {
				list.highlights = dimmed.then(Rc::default);
				let line = &list.get_text(1, 46)[0];
				let head = line
					.spans
					.iter()
					.find(|s| s.content == "{HEAD}")
					.unwrap();
				let expected = if dimmed {
					list.theme.commit_unhighlighted(false)
				} else {
					list.theme.log_ref(LogRefKind::Head, false)
				};
				assert_eq!(head.style, expected);
			}
		}
	}

	#[test]
	fn narrow_labels_keep_head_and_whole_graphemes() {
		use LogRefKind::{Head, Local};
		for (kind, label, width, expected) in [
			(Head, "{HEAD → feature/cart}", 10, "{HEAD}"),
			(Head, "{HEAD → main}", 12, "{HEAD}"),
			(Head, "{HEAD → feature/cart}", 14, "{HEAD → …cart}"),
			(Local, "{experiment/wishlist}", 11, "{…wishlist}"),
			(Local, "{experiment/wishlist}", 14, "{…/wishlist}"),
			(Local, "{feature/收藏书单}", 8, "{…书单}"),
		] {
			assert_eq!(
				CommitList::fit_label(label.into(), kind, width),
				expected
			);
		}
	}

	#[test]
	fn commits_above_head_stay_in_place_across_viewports() {
		let mut list = build_commit_list_with_some_commits();
		let head = list.items.iter().nth(2).map(|e| e.id);
		let mut refs = LogRefs::default();
		refs.head = head.map(|id| sync::Head {
			name: "refs/heads/main".into(),
			id,
		});
		list.refs = Arc::new(refs);
		let side = GraphRow {
			commit_lane: 1.into(),
			lanes: vec![
				None,
				Some((ConnectionType::CommitNormal, 1.into())),
			],
			..GraphRow::default()
		};
		let main = GraphRow {
			is_mainline: true,
			is_branch_tip: true,
			lanes: vec![
				Some((ConnectionType::CommitBranch, 0.into())),
				Some((ConnectionType::BranchUp, 1.into())),
			],
			branches: vec![(0.into(), 1.into())],
			..GraphRow::default()
		};
		list.set_graph_rows(vec![side.clone(), side, main]);
		let above = list.get_text(2, 100)[1].to_string();
		list.scroll_top.set(list.items.index_offset() + 1);
		let crossing = list.get_text(2, 100);
		assert_eq!(crossing[0].to_string(), above);
		assert_eq!(
			above.find('o'),
			crossing[1].to_string().find('*').map(|x| x + 2)
		);
		assert!(crossing[1]
			.to_string()
			.contains("*━┛  {HEAD → main}"));
	}

	#[test]
	fn history_tracks_jumps_not_ordinary_movement() -> Result<()> {
		let mut list = build_commit_list_with_some_commits();
		list.commits = list.items.iter().map(|e| e.id).collect();
		list.current_size.set(Some((80, 6)));
		list.navigate(Navigation::ViewCenter)?;
		assert_eq!(list.scroll_top.get(), 1);
		assert!(!list.jump_match(true));
		list.move_selection(ScrollType::Down)?;
		list.navigate(Navigation::HalfPageDown)?;
		assert_eq!((list.selection, list.scroll_top.get()), (8, 4));
		assert!(!list.history(Navigation::JumpBack));
		list.move_selection(ScrollType::End)?;
		list.scroll_top.set(14);
		assert!(list.history(Navigation::JumpBack));
		assert_eq!((list.selection, list.scroll_top.get()), (8, 4));
		assert!(!list.history(Navigation::JumpBack));
		assert!(list.history(Navigation::JumpForward));
		assert_eq!((list.selection, list.scroll_top.get()), (19, 14));
		assert!(list.history(Navigation::LastJump));
		assert_eq!(list.selection, 8);
		assert!(list.history(Navigation::LastJump));
		assert_eq!(list.selection, 19);
		assert!(list.history(Navigation::JumpBack));
		list.move_selection(ScrollType::Home)?;
		assert!(!list.history(Navigation::JumpForward));
		Ok(())
	}

	#[test]
	fn history_relocates_ids_skips_missing_entries_and_fits_resizes()
	{
		let mut list = build_commit_list_with_some_commits();
		list.commits = list.items.iter().map(|e| e.id).collect();
		let saved = list.commits[4];
		list.jump(2, true);
		list.jump(12, true);
		list.commits.shift_remove_index(2);
		list.selection = 11;
		list.current_size.set(Some((80, 2)));
		assert!(list.history(Navigation::JumpBack));
		assert!(list.can_go_forward());
		list.commits.shift_remove_index(11);
		assert!(!list.can_go_forward());
		assert_eq!(list.commits[list.selection], saved);
		assert_eq!((list.selection, list.scroll_top.get()), (3, 2));
		assert!(!list.history(Navigation::JumpBack));
	}

	#[test]
	fn history_is_bounded_and_ignores_no_op_jumps() {
		let mut list = build_commit_list_with_some_commits();
		list.commits = list.items.iter().map(|e| e.id).collect();
		for n in 0..150 {
			assert!(list.jump(n % 20, true));
			assert!(!list.jump(n % 20, true));
		}
		for _ in 0..100 {
			assert!(list.history(Navigation::JumpBack));
		}
		assert!(!list.history(Navigation::JumpBack));
	}

	#[test]
	fn match_jumps_wrap_from_an_unmatched_row() -> Result<()> {
		let mut list = build_commit_list_with_some_commits();
		list.commits = list.items.iter().map(|e| e.id).collect();
		list.highlights = Some(Rc::new(
			[list.commits[2], list.commits[7]].into_iter().collect(),
		));
		list.index_matches(0);
		assert_eq!(list.highlighted_selection_info(), (1, 2));
		assert!(list.jump_match(true));
		assert_eq!(list.selection, 7);
		assert!(list.history(Navigation::JumpBack));
		assert_eq!(list.selection, 4);
		assert!(list.history(Navigation::JumpForward));
		assert!(list.jump_match(true));
		assert_eq!(list.selection, 2);
		list.move_selection(ScrollType::Home)?;
		assert_eq!(list.highlighted_selection_info(), (0, 2));
		assert!(list.jump_match(false));
		assert_eq!(list.selection, 7);
		Ok(())
	}
}
