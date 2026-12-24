use super::utils::logitems::{ItemBatch, LogEntry};
use crate::{
	app::Environment,
	components::{
		utils::string_width_align, CommandBlocking, CommandInfo,
		Component, DrawableComponent, EventState, ScrollType,
	},
	keys::{key_match, SharedKeyConfig},
	queue::{InternalEvent, NeedsUpdate, Queue},
	strings::{self, symbol},
	try_or_popup,
	ui::style::SharedTheme,
	ui::{calc_scroll_top, draw_scrollbar, Orientation},
};
use anyhow::Result;
use asyncgit::{
	graph::{ConnectionType, GraphRow},
	sync::{self, checkout_commit, CommitId, LogRefs, RepoPathRef},
};
use chrono::{DateTime, Local};
use crossterm::event::Event;
use indexmap::IndexSet;
use itertools::Itertools;
use ratatui::{
	layout::{Alignment, Rect},
	style::{Color, Style},
	text::{Line, Span},
	widgets::{Block, Borders, Paragraph},
	Frame,
};
use std::borrow::Cow;
use std::collections::HashSet;
use std::{cell::Cell, cmp, rc::Rc, sync::Arc, time::Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const ELEMENTS_PER_LINE: usize = 9;
const MIN_SCROLL_MARGIN: usize = 64;
const WINDOW_MARGINS: usize = 4;

const GRAPH_COLORS: &[Color] = &[
	Color::Blue,
	Color::Yellow,
	Color::Magenta,
	Color::Cyan,
	Color::Green,
	Color::Red,
];

/// Renders the log with a graph between the author and the subject.
pub struct CommitList {
	repo: RepoPathRef,
	title: Box<str>,
	selection: usize,
	match_positions: Vec<usize>,
	items: ItemBatch,
	highlights: Option<Rc<IndexSet<CommitId>>>,
	commits: IndexSet<CommitId>,
	/// The marked commits.
	/// `self.marked[].0` holds the commit index into `self.items.items` - used for ordering the list.
	/// `self.marked[].1` is the commit id of the marked commit.
	marked: Vec<(usize, CommitId)>,
	scroll_state: (Instant, f32),
	refs: Arc<LogRefs>,
	current_size: Cell<Option<(u16, u16)>>,
	scroll_top: Cell<usize>,
	/// When set, the next draw centers the selection in the viewport
	/// instead of just scrolling it into view. Used by highlight jumps
	/// (ctrl+n/p) so the target commit lands mid-screen.
	center_next_scroll: Cell<bool>,
	theme: SharedTheme,
	queue: Queue,
	key_config: SharedKeyConfig,
	show_graph: bool,
	graph_col_width: Cell<usize>,
}

impl CommitList {
	///
	pub fn new(
		env: &Environment,
		title: &str,
		show_graph: bool,
	) -> Self {
		Self {
			repo: env.repo.clone(),
			items: ItemBatch::default(),
			marked: Vec::with_capacity(2),
			selection: 0,
			match_positions: Vec::new(),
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
			graph_col_width: Cell::new(0),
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
		self.items.iter().nth(
			self.selection.saturating_sub(self.items.index_offset()),
		)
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
			[] => self
				.items
				.iter()
				.nth(
					self.selection
						.saturating_sub(self.items.index_offset()),
				)
				.map(|e| e.id.to_string()),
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
			self.selection = closest;
		}

		self.fetch_commits();
	}

	///
	pub fn select_commit(&mut self, id: CommitId) -> Result<()> {
		let index = self.commits.get_index_of(&id);

		if let Some(index) = index {
			self.selection = index;
			self.center_next_scroll.set(true);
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
	const fn selection(&self) -> usize {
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

	fn move_selection(&mut self, scroll: ScrollType) -> Result<bool> {
		let positions = &self.match_positions;
		if positions.is_empty() {
			return self.move_selection_normal(scroll);
		}
		let i = match scroll {
			ScrollType::Up => positions
				.partition_point(|&p| p < self.selection)
				.checked_sub(1)
				.unwrap_or(positions.len() - 1),
			ScrollType::Down => {
				positions.partition_point(|&p| p <= self.selection)
					% positions.len()
			}
			_ => return self.move_selection_normal(scroll),
		};
		let changed = self.selection != positions[i];
		self.selection = positions[i];
		self.center_next_scroll.set(changed);
		Ok(changed)
	}
	fn move_selection_normal(
		&mut self,
		scroll: ScrollType,
	) -> Result<bool> {
		self.update_scroll_speed();

		#[allow(clippy::cast_possible_truncation)]
		let speed_int = usize::try_from(self.scroll_state.1 as i64)?.max(1);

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
		let needs_update = new_selection != self.selection;

		self.selection = new_selection;

		Ok(needs_update)
	}

	fn mark(&mut self) {
		if let Some(e) = self.selected_entry() {
			let id = e.id;
			let selected = self
				.selection
				.saturating_sub(self.items.index_offset());
			if self.is_marked(&id).unwrap_or_default() {
				self.marked.retain(|marked| marked.1 != id);
			} else {
				self.marked.push((selected, id));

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

	fn build_graph_spans<'a>(
		row: &'a GraphRow,
		graph_col_width: usize,
		empty_lanes: &HashSet<usize>,
	) -> Vec<Span<'a>> {
		let mut spans = Vec::new();

		for (lane_index, column) in row.columns().enumerate() {
			if empty_lanes.contains(&lane_index) {
				continue;
			}
			for cell in column {
				spans.push(match cell {
					Some((connection, color)) => Span::styled(
						connection.symbol(),
						Style::default()
							.fg(GRAPH_COLORS[usize::from(color)
								% GRAPH_COLORS.len()]),
					),
					None => Span::raw(" "),
				});
			}
		}

		let current_width = spans.len();
		for _ in current_width..graph_col_width {
			spans.push(Span::raw(" "));
		}

		spans
	}

	fn get_entry_to_add<'a>(
		&self,
		e: &'a LogEntry,
		selected: bool,
		width: usize,
		now: DateTime<Local>,
		marked: Option<bool>,
		empty_lanes: &HashSet<usize>,
	) -> Line<'a> {
		let mut txt: Vec<Span> = Vec::with_capacity(
			ELEMENTS_PER_LINE + if marked.is_some() { 2 } else { 0 },
		);

		let theme = &self.theme;
		let normal = self
			.highlights
			.as_ref()
			.is_none_or(|ids| ids.contains(&e.id));

		let splitter = Span::styled(
			Cow::from(symbol::EMPTY_SPACE),
			if normal {
				theme.text(true, selected)
			} else {
				theme.commit_unhighlighted(selected)
			},
		);

		// marker
		if let Some(marked) = marked {
			txt.push(Span::styled(
				Cow::from(if marked {
					symbol::CHECKMARK
				} else {
					symbol::EMPTY_SPACE
				}),
				theme.log_marker(selected),
			));
			txt.push(splitter.clone());
		}

		let (
			style_hash,
			style_time,
			style_author,
			style_tags,
			style_branches,
			style_msg,
		) = if normal {
			(
				theme.commit_hash(selected),
				theme.commit_time(selected),
				theme.commit_author(selected),
				theme.tags(selected),
				theme.branch(selected, true),
				theme.text(true, selected),
			)
		} else {
			let s = theme.commit_unhighlighted(selected);
			(s, s, s, s, s, s)
		};

		// commit hash
		txt.push(Span::styled(Cow::from(&*e.hash_short), style_hash));
		txt.push(splitter.clone());

		let (time, author_width) = match width {
			0..=72 => (e.time.format("%m-%d").to_string(), 8),
			73..=109 => (e.time_to_string(now), 12),
			_ => (e.time.format("%Y-%m-%d %H:%M:%S").to_string(), 14),
		};
		txt.push(Span::styled(time, style_time));
		txt.push(splitter.clone());

		let author = string_width_align(&e.author, author_width);

		// commit author
		txt.push(Span::styled(author, style_author));
		txt.push(splitter.clone());

		if self.show_graph {
			self.add_graph_spans(e, &mut txt, empty_lanes);
		}
		let mut message_width = width.saturating_sub(
			txt.iter().map(Span::width).sum::<usize>() + 1,
		);
		if let Some(row) = e
			.graph
			.as_ref()
			.filter(|r| self.show_graph && !r.is_mainline)
		{
			let indent =
				Self::message_indent(row, empty_lanes, message_width);
			txt.push(Span::styled(" ".repeat(indent), style_msg));
			message_width -= indent;
		}
		// Leave room for the subject and its separator, even with many refs on a tip.
		for (index, (label, style)) in
			self.labels(e.id, style_branches, style_tags).enumerate()
		{
			let budget = message_width.saturating_sub(11);
			if budget < 6 || (index > 0 && label.width() > budget) {
				break;
			}
			let label = Self::fit_label(label, budget);
			message_width -= label.width() + 1;
			txt.push(splitter.clone());
			txt.push(Span::styled(label, style));
		}
		txt.push(splitter);

		// commit msg
		txt.push(Span::styled(
			format!("{:message_width$}", e.msg),
			style_msg,
		));
		Line::from(txt)
	}

	fn fit_label(label: String, budget: usize) -> String {
		if label.width() <= budget {
			return label;
		}
		let prefix =
			if label.starts_with("{HEAD → ") || label == "{HEAD}" {
				if budget < 12 {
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

	fn message_indent(
		row: &GraphRow,
		empty_lanes: &HashSet<usize>,
		available: usize,
	) -> usize {
		let lane = usize::from(row.commit_lane);
		let hidden =
			empty_lanes.iter().filter(|&&index| index < lane).count();
		// Only the first-parent chain is flush left, even if a side lane reuses column zero.
		let depth = (lane - hidden).clamp(1, 4);
		(depth * 4).min(available / 2)
	}

	fn add_graph_spans<'a>(
		&self,
		e: &'a LogEntry,
		txt: &mut Vec<Span<'a>>,
		empty_lanes: &HashSet<usize>,
	) {
		if let Some(ref row) = e.graph {
			txt.extend(Self::build_graph_spans(
				row,
				self.graph_col_width.get(),
				empty_lanes,
			));
		} else {
			txt.push(Span::raw(
				" ".repeat(self.graph_col_width.get()),
			));
		}
	}

	fn get_text(&self, height: usize, width: usize) -> Vec<Line<'_>> {
		let selection = self.relative_selection();
		let now = Local::now();
		let any_marked = !self.marked.is_empty();

		if self.show_graph {
			let view = self
				.items
				.iter()
				.skip(self.scroll_top.get())
				.take(height);

			let max_lane = view
				.clone()
				.filter_map(|e| e.graph.as_ref())
				.map(|row| row.lanes.len())
				.max()
				.unwrap_or(0);

			let empty_lanes: HashSet<usize> = (0..max_lane)
            .filter(|&index| {
                view.clone().filter_map(|entry| entry.graph.as_ref()).all(|row| {
                    row.lanes.get(index).is_none_or(|conn| {
                        matches!(conn, None | Some((ConnectionType::MergeBridgeMid, _)))
                    })
                })
            })
            .collect();

			self.graph_col_width.set(
				((max_lane.saturating_sub(empty_lanes.len())) * 2)
					.max(2),
			);

			self.collect_entries(
				height,
				width,
				selection,
				now,
				any_marked,
				&empty_lanes,
			)
		} else {
			self.graph_col_width.set(0);
			self.collect_entries(
				height,
				width,
				selection,
				now,
				any_marked,
				&HashSet::new(),
			)
		}
	}

	fn collect_entries(
		&self,
		height: usize,
		width: usize,
		selection: usize,
		now: DateTime<Local>,
		any_marked: bool,
		empty_lanes: &HashSet<usize>,
	) -> Vec<Line<'_>> {
		self.items
			.iter()
			.skip(self.scroll_top.get())
			.take(height)
			.enumerate()
			.map(|(index, entry)| {
				let marked = any_marked
					.then(|| self.is_marked(&entry.id))
					.flatten();

				self.get_entry_to_add(
					entry,
					index + self.scroll_top.get() == selection,
					width,
					now,
					marked,
					empty_lanes,
				)
			})
			.collect()
	}

	fn labels(
		&self,
		id: CommitId,
		branch: Style,
		tag: Style,
	) -> impl Iterator<Item = (String, Style)> + '_ {
		let head = self.refs.head.as_ref().filter(|h| h.id == id);
		let active =
			head.and_then(|h| h.name.strip_prefix("refs/heads/"));
		let label = head.map(|_| {
			active.map_or_else(
				|| "{HEAD}".into(),
				|name| format!("{{HEAD → {name}}}"),
			)
		});
		let branches = self
			.refs
			.local
			.get(&id)
			.into_iter()
			.flatten()
			.filter(move |name| Some(name.as_str()) != active)
			.map(|name| format!("{{{name}}}"));
		let tags = self
			.refs
			.tags
			.get(&id)
			.into_iter()
			.flatten()
			.map(move |t| (format!("<{}>", t.name), tag));
		let other = self
			.refs
			.remote
			.get(&id)
			.into_iter()
			.flatten()
			.chain(self.refs.other.get(&id).into_iter().flatten())
			.map(move |name| (format!("[{name}]"), branch));
		label
			.into_iter()
			.chain(branches)
			.map(move |name| (name, branch))
			.chain(tags)
			.chain(other)
	}

	fn relative_selection(&self) -> usize {
		self.selection.saturating_sub(self.items.index_offset())
	}

	pub fn window_size(&self) -> (usize, usize) {
		// A restored Log tab starts its first fetch before the first draw.
		let (width, height) = self
			.current_size()
			.or_else(|| crossterm::terminal::size().ok())
			.unwrap_or((100, 0));
		let margin = usize::from(height).max(MIN_SCROLL_MARGIN);
		(margin * WINDOW_MARGINS, width.into())
	}

	fn fetch_commits(&mut self) {
		let count = self.commits.len();
		if count == 0 {
			return;
		}
		let (size, width) = self.window_size();
		let margin = size / WINDOW_MARGINS;
		let selection = self.selection().min(count - 1);
		let loaded = self.items.index_offset();
		// List replacements clear the batch; appended IDs cannot move earlier rows.
		if loaded <= selection.saturating_sub(margin)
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
		if let Ok(commits) =
			sync::get_commits_info(&self.repo.borrow(), &ids, width)
		{
			self.items.set_items(start, commits);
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
		let selection = self.relative_selection();
		let current_top = self.scroll_top.get();
		let in_view = current_top <= selection
			&& selection
				< current_top.saturating_add(height_in_lines);

		let new_top = if self.center_next_scroll.take() && !in_view {
			selection.saturating_sub(height_in_lines / 2)
		} else {
			calc_scroll_top(current_top, height_in_lines, selection)
		};
		self.scroll_top.set(new_top);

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
	fn event(&mut self, ev: &Event) -> Result<EventState> {
		if let Event::Key(k) = ev {
			let (prev, next) = self.key_config.keys.log_match_keys();
			let selection_changed =
				if key_match(k, self.key_config.keys.move_up) {
					self.move_selection_normal(ScrollType::Up)?
				} else if key_match(k, self.key_config.keys.move_down)
				{
					self.move_selection_normal(ScrollType::Down)?
				} else if key_match(k, prev) {
					self.move_selection(ScrollType::Up)?
				} else if key_match(k, next) {
					self.move_selection(ScrollType::Down)?
				} else if key_match(k, self.key_config.keys.shift_up)
					|| key_match(k, self.key_config.keys.home)
				{
					self.move_selection_normal(ScrollType::Home)?
				} else if key_match(
					k,
					self.key_config.keys.shift_down,
				) || key_match(k, self.key_config.keys.end)
				{
					self.move_selection_normal(ScrollType::End)?
				} else if key_match(k, self.key_config.keys.page_up) {
					self.move_selection_normal(ScrollType::PageUp)?
				} else if key_match(k, self.key_config.keys.page_down)
				{
					self.move_selection_normal(ScrollType::PageDown)?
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
	use asyncgit::sync::CommitInfo;

	use super::*;

	impl Default for CommitList {
		fn default() -> Self {
			Self {
				title: String::new().into_boxed_str(),
				selection: 0,
				match_positions: Vec::new(),
				highlights: Option::None,
				refs: Arc::default(),
				items: ItemBatch::default(),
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
				graph_col_width: Cell::new(0),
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
		let now = Local::now();
		let render = |list: &CommitList, is_mainline| {
			let entry = LogEntry {
				time: now,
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
			list.get_entry_to_add(
				&entry,
				false,
				100,
				now,
				None,
				&HashSet::new(),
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
	fn narrow_labels_keep_head_and_whole_graphemes() {
		for (label, width, expected) in [
			("{HEAD → feature/cart}", 10, "{HEAD}"),
			("{HEAD → feature/cart}", 14, "{HEAD → …cart}"),
			("{experiment/wishlist}", 11, "{…wishlist}"),
			("{experiment/wishlist}", 14, "{…/wishlist}"),
			("{feature/收藏书单}", 8, "{…书单}"),
		] {
			assert_eq!(
				CommitList::fit_label(label.into(), width),
				expected
			);
		}
	}

	#[test]
	fn indent_tracks_visible_lanes_and_leaves_message_space() {
		let row = GraphRow {
			commit_lane: 3.into(),
			..GraphRow::default()
		};
		assert_eq!(
			CommitList::message_indent(&row, &HashSet::new(), 80),
			12
		);
		let hidden = HashSet::from([1, 4]);
		assert_eq!(CommitList::message_indent(&row, &hidden, 80), 8);
		assert_eq!(CommitList::message_indent(&row, &hidden, 6), 3);
	}

	#[test]
	fn test_build_graph_spans() {
		let row = GraphRow {
			commit_lane: 0.into(),
			is_mainline: true,
			is_merge: false,
			is_branch_tip: false,
			is_stash: false,
			lanes: vec![Some((
				ConnectionType::CommitNormal,
				0.into(),
			))],
			merge_bridge: None,
			branches: vec![],
		};
		let spans = CommitList::build_graph_spans(
			&row,
			1,
			&std::collections::HashSet::new(),
		);

		assert_eq!(spans.len(), 2);
		assert_eq!(spans[0].content, Cow::from("o"));
		assert_eq!(spans[1].content, Cow::from(" "));
	}

	#[test]
	fn graph_spans_keep_bridge_color_when_empty_columns_are_hidden() {
		let row = GraphRow {
			commit_lane: 0.into(),
			lanes: vec![
				Some((ConnectionType::CommitMerge, 0.into())),
				Some((ConnectionType::MergeBridgeMid, 2.into())),
				Some((ConnectionType::MergeBridgeStart, 2.into())),
			],
			merge_bridge: Some((0.into(), 2.into())),
			..GraphRow::default()
		};
		let spans = CommitList::build_graph_spans(
			&row,
			6,
			&std::collections::HashSet::from([1]),
		);
		let text: String =
			spans.iter().map(|span| span.content.as_ref()).collect();
		assert_eq!(text, "M━┓   ");
		assert_eq!(spans[0].style.fg, Some(GRAPH_COLORS[0]));
		assert_eq!(spans[1].style.fg, Some(GRAPH_COLORS[2]));
		assert_eq!(spans[2].style.fg, Some(GRAPH_COLORS[2]));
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
		let (prev, next) = list.key_config.keys.log_match_keys();
		list.event(&Event::Key((&next).into()))?;
		assert_eq!(list.selection, 7);
		list.move_selection(ScrollType::Down)?;
		assert_eq!(list.selection, 2);
		list.move_selection_normal(ScrollType::Home)?;
		assert_eq!(list.highlighted_selection_info(), (0, 2));
		list.event(&Event::Key((&prev).into()))?;
		assert_eq!(list.selection, 7);
		Ok(())
	}
}
