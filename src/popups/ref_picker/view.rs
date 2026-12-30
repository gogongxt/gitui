use super::{Hit, Item, RefPicker, Source, TagTarget};
use crate::{
	components::{time_to_string, Component, DrawableComponent},
	strings,
	ui::style::LogRefKind,
};
use anyhow::Result;
use asyncgit::sync::{BranchDetails, RefCommit};
use ratatui::{
	layout::{Constraint, Margin, Rect},
	style::{Modifier, Style},
	text::{Line, Span},
	widgets::{Block, BorderType, Borders, Clear},
	Frame,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_truncate::UnicodeTruncateStr;
use unicode_width::UnicodeWidthStr;

impl Item {
	fn kind(&self) -> LogRefKind {
		match self {
			Self::Tag(_) => LogRefKind::Tag,
			Self::Branch(b) if !b.is_local() => LogRefKind::Remote,
			Self::Branch(_) if self.current() => LogRefKind::Head,
			Self::Branch(_) => LogRefKind::Local,
		}
	}
}

impl DrawableComponent for RefPicker {
	fn draw(&self, f: &mut Frame, rect: Rect) -> Result<()> {
		if !self.is_visible() || rect.is_empty() {
			return Ok(());
		}
		// The command bar is already excluded; the first row belongs
		// to the tabs and the independently drawn spinner.
		let bounds = Rect::new(
			rect.x,
			rect.y + 1,
			rect.width,
			rect.height - 1,
		);
		let width = (bounds.width - bounds.width / 5).clamp(76, 136);
		let height = (bounds.height - bounds.height / 5).min(38);
		let area = bounds.inner(Margin::new(3, 1)).centered(
			Constraint::Length(width),
			Constraint::Length(height),
		);
		if area.is_empty() {
			return Ok(());
		}
		f.buffer_mut().set_style(
			bounds,
			Style::reset().patch(self.theme.block(false)),
		);
		// A wide glyph in the backdrop can occupy the cell just
		// outside the border. Keep the rows above and below intact.
		f.render_widget(
			Clear,
			area.outer(Margin::new(2, 0)).intersection(bounds),
		);
		let frame = self.frame(area.width.into());
		let inner = frame.inner(area);
		f.render_widget(frame, area);
		if inner.is_empty() {
			return Ok(());
		}
		self.draw_prompt(f, Rect { height: 1, ..inner })?;
		let available = inner.height - 1;
		let count =
			u16::try_from(self.hits.len()).unwrap_or(u16::MAX);
		let rows = (available.saturating_mul(3) / 10)
			.max(3)
			.min(count.max(1))
			.min(available);
		let list = Rect {
			y: inner.y + 1,
			height: rows,
			..inner
		};
		self.draw_list(f, list);
		self.draw_history(
			f,
			Rect {
				y: list.bottom(),
				height: available - rows,
				..inner
			},
		);
		Ok(())
	}
}

impl RefPicker {
	fn legend(&self) -> &'static str {
		match self.source {
			Source::Local => " * HEAD  ↑ has upstream ",
			Source::Remote => " ↓ tracked locally ",
			Source::Tags if self.remote_check.pending() => {
				" Checking remote… "
			}
			Source::Tags => match &self.missing {
				None => " * HEAD  @ annotated ",
				Some(names) if names.is_empty() => {
					" All tags on remote "
				}
				Some(_) => " * HEAD  @ annotated  ↑ local only ",
			},
		}
	}

	fn frame(&self, width: usize) -> Block<'static> {
		let theme = &self.theme;
		let title = self.title();
		let mut frame =
			Block::bordered().border_type(BorderType::Rounded);
		if !self.list_job.pending() {
			let count = format!(
				" {}/{} ",
				self.hits.len(),
				self.refs.items.len()
			);
			if title.width() + count.width() + 4 <= width {
				frame = frame.title(
					Line::styled(count, theme.title(true))
						.right_aligned(),
				);
			}
		}
		let config = &self.key_config;
		let movement = strings::commands::ref_move(config).name;
		let preview =
			strings::commands::ref_preview(config, true).name;
		let navigation =
			if movement.width() + preview.width() + 6 <= width {
				format!(" {movement}  {preview} ")
			} else {
				format!(" {movement} ")
			};
		let legend = self.legend();
		if legend.width() + navigation.width() + 4 <= width {
			frame = frame.title_bottom(legend);
		}
		frame.title(title).title_bottom(
			Line::styled(navigation, theme.title(true))
				.right_aligned(),
		)
	}

	fn title(&self) -> Line<'static> {
		let mut title = vec![Span::raw(" ")];
		let theme = &self.theme;
		if self.source == Source::Tags {
			title.push(Span::styled(
				strings::title_tags(),
				theme.title(true),
			));
			title.push(Span::styled(
				"  Checkout detaches HEAD",
				theme.text(true, false),
			));
		} else {
			title.push(Span::styled(
				strings::title_branches(),
				theme.title(true),
			));
			for (source, label) in
				[(Source::Local, "Local"), (Source::Remote, "Remote")]
			{
				let active = self.source == source;
				title.push(Span::styled(
					if active {
						format!("  [{label}]")
					} else {
						format!("  {label}")
					},
					theme.tab(active),
				));
			}
		}
		title.push(Span::raw(" "));
		Line::from(title)
	}

	fn draw_prompt(&self, f: &mut Frame, area: Rect) -> Result<()> {
		let config = &self.key_config;
		let theme = &self.theme;
		if self.actions {
			let mut spans =
				vec![Span::styled(" Actions ", theme.title(true))];
			if let Some(target) = self.tag_target() {
				if self.source == Source::Tags {
					let from =
						if matches!(self.target, TagTarget::Log(_)) {
							"Log"
						} else {
							"HEAD"
						};
					spans.push(Span::raw(format!(
						" New tag [{}] at {from} ",
						config.get_hint(config.keys.log_tag_commit)
					)));
					spans.push(Span::styled(
						target.get_short_string(),
						theme.commit_hash(false),
					));
				}
			}
			if !self.input.get_text().is_empty() {
				spans.push(Span::styled(
					format!("  Filter: {}", self.input.get_text()),
					theme.text(false, false),
				));
			}
			f.render_widget(Line::from(spans), area);
		} else {
			f.render_widget(
				Span::styled(" / ", theme.title(true)),
				area,
			);
			if area.width > 3 {
				self.input.draw(
					f,
					Rect {
						x: area.x + 3,
						width: area.width - 3,
						..area
					},
				)?;
			}
		}
		Ok(())
	}

	fn draw_list(&self, f: &mut Frame, area: Rect) {
		if area.is_empty() {
			return;
		}
		if self.hits.is_empty() {
			let msg = if self.list_job.pending() {
				"Loading…"
			} else if !self.refs.items.is_empty() {
				"No matches"
			} else {
				match self.source {
					Source::Tags => "No tags yet",
					Source::Remote => "No remote branches",
					Source::Local => "No local branches",
				}
			};
			f.render_widget(
				Span::styled(
					format!("   {msg}"),
					self.theme.text(false, false),
				),
				area,
			);
			return;
		}
		let top = self.scroll.update(
			self.cursor,
			self.hits.len(),
			area.height.into(),
		);
		let content = area.inner(Margin::new(1, 0));
		for (y, hit) in
			(content.y..content.bottom()).zip(&self.hits[top..])
		{
			let selected =
				usize::from(y - area.y) + top == self.cursor;
			let row =
				self.ref_line(hit, content.width.into(), selected);
			let buffer = f.buffer_mut();
			if selected {
				buffer.set_style(
					Rect {
						y,
						height: 1,
						..area
					},
					self.theme.text(true, true),
				);
			}
			buffer.set_line(content.x, y, &row, content.width);
		}
		self.scroll.draw(
			f,
			area.outer(Margin::new(1, 1)),
			&self.theme,
		);
	}

	fn ref_line(
		&self,
		hit: &Hit,
		width: usize,
		selected: bool,
	) -> Line<'_> {
		let item = &self.refs.items[hit.index];
		let theme = &self.theme;
		let (marker, subject) = match item {
			Item::Branch(branch) => {
				let mark = match &branch.details {
					BranchDetails::Local(b) if b.has_upstream => '↑',
					BranchDetails::Remote(b) if b.has_tracking => '↓',
					_ => ' ',
				};
				(mark, branch.top_commit_message.as_str())
			}
			Item::Tag(tag) => {
				let marker =
					if self.missing.as_ref().is_some_and(|names| {
						names.contains(&tag.name)
					}) {
						'↑'
					} else if tag.annotation.is_some() {
						'@'
					} else {
						' '
					};
				let msg = tag
					.annotation
					.as_deref()
					.and_then(|s| s.lines().next())
					.filter(|s| !s.is_empty())
					.unwrap_or(&tag.message);
				(marker, msg)
			}
		};
		let head = item.current()
			|| self.source == Source::Tags
				&& Some(item.tip()) == self.refs.head;
		let style = theme.log_ref(item.kind(), selected);
		let mut line = Line::from(vec![
			Span::styled(
				if selected { "❯ " } else { "  " },
				theme.title(true),
			),
			Span::styled(
				if head { "*" } else { " " },
				theme.log_ref(LogRefKind::Head, selected),
			),
			Span::styled(
				format!("{marker} "),
				theme.commit_author(selected),
			),
		]);
		let name_width = if width < 42 {
			width.saturating_sub(5)
		} else {
			self.refs.name_width.clamp(12, (width * 2 / 5).min(38))
		};
		push_name(
			&mut line,
			item.name(),
			name_width,
			&hit.positions,
			style,
		);
		if width >= 42 {
			line.push_span(Span::styled(
				format!("  {}  ", item.tip().get_short_string()),
				theme.commit_hash(selected),
			));
			if let Item::Tag(tag) = item {
				if width >= 70 {
					line.push_span(Span::styled(
						format!(
							"{}  ",
							time_to_string(tag.time, true)
						),
						theme.commit_time(selected),
					));
				}
			}
			line.push_span(Span::styled(
				subject,
				theme.text(true, selected),
			));
		}
		line
	}

	fn draw_history(&self, f: &mut Frame, area: Rect) {
		if area.is_empty() {
			return;
		}
		let Some(item) = self.selected() else {
			return;
		};
		let theme = &self.theme;
		let mut title = vec![
			Span::styled(" History · ", theme.title(true)),
			Span::styled(
				item.name(),
				theme.log_ref(item.kind(), false),
			),
		];
		if item.current() {
			title.push(Span::styled(
				"  HEAD",
				theme.log_ref(LogRefKind::Head, false),
			));
		}
		if let Item::Branch(b) = item {
			if let Some(upstream) =
				b.local_details().and_then(|d| d.upstream.as_ref())
			{
				let name = upstream
					.reference
					.strip_prefix("refs/remotes/")
					.unwrap_or(&upstream.reference);
				title.push(Span::styled(
					format!(" → {name}"),
					theme.log_ref(LogRefKind::Remote, false),
				));
			}
		}
		title.push(Span::raw(" "));
		let block = Block::default()
			.borders(Borders::TOP)
			.border_style(theme.block(false))
			.title(Line::from(title));
		let rows = block.inner(area);
		f.render_widget(block, area);
		if self.preview.is_empty() {
			let msg = if self.history.pending() {
				" Loading history…"
			} else {
				" History unavailable"
			};
			f.render_widget(
				Span::styled(msg, theme.text(false, false)),
				rows,
			);
			return;
		}
		let top = self.preview_scroll.update_no_selection(
			self.preview.len(),
			rows.height.into(),
		);
		let content = rows.inner(Margin::new(1, 0));
		for (y, entry) in
			(content.y..content.bottom()).zip(&self.preview[top..])
		{
			let line = self.commit_line(entry, content.width.into());
			f.buffer_mut().set_line(
				content.x,
				y,
				&line,
				content.width,
			);
		}
		self.preview_scroll.draw(
			f,
			rows.outer(Margin::new(1, 1)),
			theme,
		);
	}

	fn commit_line<'a>(
		&self,
		commit: &'a RefCommit,
		width: usize,
	) -> Line<'a> {
		let theme = &self.theme;
		let mut line = Line::from(Span::styled(
			format!("{}  ", commit.id.get_short_string()),
			theme.commit_hash(false),
		));
		if width >= 46 {
			line.push_span(Span::styled(
				format!(
					"{}  ",
					time_to_string(commit.time, width < 83)
				),
				theme.commit_time(false),
			));
		}
		if width >= 58 {
			let col = (width / 6).min(22);
			let (name, used) = commit.committer.unicode_truncate(col);
			line.push_span(Span::styled(
				name,
				theme.commit_author(false),
			));
			line.push_span(" ".repeat(col - used + 2));
		}
		line.push_span(commit.subject.as_str());
		line
	}
}

fn push_name<'a>(
	line: &mut Line<'a>,
	name: &'a str,
	width: usize,
	matches: &[usize],
	style: Style,
) {
	let (text, used) = if name.width() > width && width > 1 {
		line.push_span(Span::styled("…", style));
		let (tail, used) = name.unicode_truncate_start(width - 1);
		(tail, used + 1)
	} else {
		name.unicode_truncate(width)
	};
	if matches.is_empty() {
		line.push_span(Span::styled(text, style));
	} else {
		// Skim indexes Unicode scalars, not bytes or terminal cells.
		let mut start =
			name[..name.len() - text.len()].chars().count();
		for grapheme in text.graphemes(true) {
			let end = start + grapheme.chars().count();
			let hit = matches
				.get(matches.partition_point(|&i| i < start))
				.is_some_and(|&i| i < end);
			let style = if hit {
				style.add_modifier(Modifier::UNDERLINED)
			} else {
				style
			};
			line.push_span(Span::styled(grapheme, style));
			start = end;
		}
	}
	line.push_span(" ".repeat(width.saturating_sub(used)));
}
