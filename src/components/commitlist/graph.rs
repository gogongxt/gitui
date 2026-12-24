use asyncgit::graph::{ConnectionType, GraphCell, GraphRow};
use ratatui::{
	style::{Color, Style},
	text::Span,
};
use std::ops::Range;

const GRAPH_COLORS: &[Color] = &[
	Color::Blue,
	Color::Yellow,
	Color::Magenta,
	Color::Cyan,
	Color::Green,
	Color::Red,
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
	Empty,
	Through,
	Junction,
	Node,
}

impl Lane {
	const fn activity(cell: GraphCell) -> Self {
		match cell {
			None | Some((ConnectionType::MergeBridgeMid, _)) => {
				Self::Empty
			}
			Some((
				ConnectionType::Vertical
				| ConnectionType::VerticalDotted,
				_,
			)) => Self::Through,
			Some((c, _)) if c.is_commit() => Self::Node,
			_ => Self::Junction,
		}
	}
}

/// Each display column represents one lane or an explicitly folded run.
/// All rows in the viewport must use the same mapping.
#[derive(Default)]
pub(super) struct GraphLayout {
	columns: Vec<Range<usize>>,
}

impl GraphLayout {
	pub fn new<'a>(
		rows: impl Iterator<Item = &'a GraphRow>,
		has_head: bool,
		width: usize,
	) -> Self {
		// Even an entire screen above HEAD must leave its column blank.
		let mut lanes = vec![Lane::Node; usize::from(has_head)];
		for row in rows {
			if row.lane_count() > lanes.len() {
				lanes.resize(row.lane_count(), Lane::Empty);
			}
			for (lane, &cell) in lanes.iter_mut().zip(&row.lanes) {
				*lane = (*lane).max(Lane::activity(cell));
			}
		}

		// At two cells per lane the graph gets up to a quarter of the row.
		let limit = (width / 8).max(2);
		let mut columns =
			Vec::with_capacity(lanes.len().min(limit + 1));
		for keep in [Lane::Through, Lane::Junction, Lane::Node] {
			columns.clear();
			let mut visible = lanes
				.iter()
				.copied()
				.enumerate()
				.filter(|(_, l)| *l != Lane::Empty)
				.peekable();
			while let Some((start, lane)) = visible.next() {
				let mut end = start + 1;
				if lane < keep {
					while let Some((i, _)) =
						visible.next_if(|(_, l)| *l < keep)
					{
						end = i + 1;
					}
				}
				columns.push(start..end);
				if columns.len() > limit {
					break;
				}
			}
			if columns.len() <= limit {
				break;
			}
		}
		if columns.len() > limit {
			columns.truncate(limit);
			columns[limit - 1].end = lanes.len();
		}
		Self { columns }
	}

	pub const fn width(&self) -> usize {
		self.columns.len() * 2
	}

	pub fn indent(&self, row: &GraphRow, available: usize) -> usize {
		let lane = usize::from(row.commit_lane);
		let depth = self.columns.partition_point(|c| c.end <= lane);
		(depth.clamp(1, 4) * 4).min(available / 2)
	}

	pub fn append(&self, row: &GraphRow, txt: &mut Vec<Span<'_>>) {
		let commit = usize::from(row.commit_lane);
		for lanes in &self.columns {
			if lanes.len() == 1 || lanes.start >= row.lane_count() {
				txt.extend(row.column(lanes.start).map(span));
			} else {
				// If even the active lanes overflow, keep the actual node
				// next to the ellipsis, not a fabricated connection to it.
				txt.push(Span::raw("…"));
				let cell = if lanes.contains(&commit) {
					row.column(commit)[0]
				} else {
					row.column(lanes.end - 1)[1]
				};
				txt.push(span(cell));
			}
		}
	}
}

fn span(cell: GraphCell) -> Span<'static> {
	match cell {
		Some((connection, color)) => Span::styled(
			connection.symbol(),
			Style::default()
				.fg(GRAPH_COLORS
					[usize::from(color) % GRAPH_COLORS.len()]),
		),
		None => Span::raw(" "),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use ratatui::text::Line;
	use ConnectionType::{
		CommitMerge, CommitNormal, MergeBridgeMid, MergeBridgeStart,
		Vertical,
	};

	fn render(layout: &GraphLayout, row: &GraphRow) -> Line<'static> {
		let mut spans = Vec::new();
		layout.append(row, &mut spans);
		Line::from(spans)
	}

	#[test]
	fn indent_tracks_visible_lanes_and_leaves_message_space() {
		let mut row = GraphRow {
			commit_lane: 3.into(),
			lanes: vec![Some((Vertical, 0.into())); 4],
			..GraphRow::default()
		};
		row.lanes[3] = Some((CommitNormal, 3.into()));
		let layout = GraphLayout::new([&row].into_iter(), true, 80);
		assert_eq!(layout.indent(&row, 80), 12);
		row.lanes[1] = None;
		let layout = GraphLayout::new([&row].into_iter(), true, 80);
		assert_eq!(layout.indent(&row, 80), 8);
		assert_eq!(layout.indent(&row, 6), 3);
	}

	#[test]
	fn blank_head_lane_is_not_a_second_indent() {
		let row = GraphRow {
			commit_lane: 1.into(),
			lanes: vec![None, Some((CommitNormal, 1.into()))],
			..GraphRow::default()
		};
		for (pinned, text) in [(true, "  o "), (false, "o ")] {
			let layout =
				GraphLayout::new([&row].into_iter(), pinned, 80);
			assert_eq!(render(&layout, &row).to_string(), text);
			assert_eq!(layout.indent(&row, 80), 4);
		}
	}

	#[test]
	fn graph_spans_keep_bridge_color_when_empty_columns_are_hidden() {
		let row = GraphRow {
			lanes: vec![
				Some((CommitMerge, 0.into())),
				Some((MergeBridgeMid, 2.into())),
				Some((MergeBridgeStart, 2.into())),
			],
			merge_bridge: Some((0.into(), 2.into())),
			..GraphRow::default()
		};
		let layout = GraphLayout::new([&row].into_iter(), true, 80);
		let line = render(&layout, &row);
		assert_eq!(line.to_string(), "M━┓ ");
		assert_eq!(line.spans[0].style.fg, Some(GRAPH_COLORS[0]));
		assert_eq!(line.spans[1].style.fg, Some(GRAPH_COLORS[2]));
		assert_eq!(line.spans[2].style.fg, Some(GRAPH_COLORS[2]));
	}

	#[test]
	fn folding_pass_through_lanes_keeps_nodes_and_crossing_bridges() {
		let mut merge = GraphRow {
			lanes: vec![Some((Vertical, 1.into())); 100],
			merge_bridge: Some((0.into(), 99.into())),
			..GraphRow::default()
		};
		merge.lanes[0] = Some((CommitMerge, 0.into()));
		merge.lanes[99] = Some((MergeBridgeStart, 3.into()));
		let mut next = GraphRow {
			commit_lane: 99.into(),
			lanes: vec![Some((Vertical, 0.into())); 100],
			..GraphRow::default()
		};
		next.lanes[99] = Some((CommitNormal, 3.into()));
		let rows = [&merge, &next];
		let layout = GraphLayout::new(rows.into_iter(), true, 80);
		assert_eq!(render(&layout, &merge).to_string(), "M━…━┓ ");
		assert_eq!(render(&layout, &next).to_string(), "┃ … o ");
		assert_eq!(
			render(&layout, &next).spans[4].style.fg,
			Some(GRAPH_COLORS[3])
		);
		let wide = GraphLayout::new(rows.into_iter(), true, 800);
		assert_eq!(wide.width(), 200);
		assert!(!render(&wide, &next).to_string().contains('…'));
	}

	#[test]
	fn a_wide_join_does_not_hide_a_lane_of_commits() {
		let mut side = GraphRow {
			commit_lane: 98.into(),
			lanes: vec![Some((Vertical, 0.into())); 99],
			..GraphRow::default()
		};
		side.lanes[98] = Some((CommitNormal, 2.into()));
		let mut join = GraphRow {
			lanes: vec![Some((ConnectionType::TeeUp, 1.into())); 99],
			branches: (1..=98)
				.map(|n| (0.into(), n.into()))
				.collect(),
			..GraphRow::default()
		};
		join.lanes[0] = Some((CommitNormal, 0.into()));
		join.lanes[98] = Some((ConnectionType::BranchUp, 2.into()));
		let layout =
			GraphLayout::new([&side, &join].into_iter(), true, 80);
		assert_eq!(render(&layout, &side).to_string(), "┃ … o ");
		assert_eq!(render(&layout, &join).to_string(), "o━…━┛ ");
	}

	#[test]
	fn active_lane_overflow_keeps_one_marker_per_commit() {
		let rows = (0..36)
			.map(|lane| {
				let mut lanes =
					vec![Some((Vertical, 0.into())); lane];
				lanes.push(Some((CommitNormal, lane.into())));
				GraphRow {
					lanes,
					commit_lane: lane.into(),
					..GraphRow::default()
				}
			})
			.collect::<Vec<_>>();
		let layout = GraphLayout::new(rows.iter(), true, 72);
		assert_eq!(layout.width(), 18);
		for row in &rows {
			let line = render(&layout, row);
			assert_eq!(line.width(), layout.width());
			assert_eq!(line.to_string().matches('o').count(), 1);
		}
		assert!(render(&layout, &rows[35])
			.to_string()
			.ends_with("…o"));
	}
}
