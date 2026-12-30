use super::style::SharedTheme;
use ratatui::{
	buffer::Buffer,
	layout::Rect,
	style::Style,
	symbols::{
		block::FULL,
		line::{DOUBLE_HORIZONTAL, DOUBLE_VERTICAL},
	},
	Frame,
};
use std::ops::Range;

/// All three values use the same logical units. The track is measured
/// separately in terminal cells (e.g. a file revision occupies two rows).
#[derive(Clone, Copy, Default)]
pub struct Scrollbar {
	pub total: usize,
	pub visible: usize,
	pub offset: usize,
}

impl Scrollbar {
	pub const fn max_offset(self) -> usize {
		if self.visible == 0 {
			0
		} else {
			self.total.saturating_sub(self.visible)
		}
	}

	/// Draw on the border immediately to the right of the content.
	pub fn vertical(
		self,
		f: &mut Frame,
		content: Rect,
		theme: &SharedTheme,
	) {
		if !content.is_empty() {
			self.render(
				f.buffer_mut(),
				Rect::new(
					content.right(),
					content.y,
					1,
					content.height,
				),
				DOUBLE_VERTICAL,
				theme.scroll_bar_pos(),
			);
		}
	}

	/// Draw on the border immediately below the content.
	pub fn horizontal(
		self,
		f: &mut Frame,
		content: Rect,
		theme: &SharedTheme,
	) {
		if !content.is_empty() {
			self.render(
				f.buffer_mut(),
				Rect::new(
					content.x,
					content.bottom(),
					content.width,
					1,
				),
				DOUBLE_HORIZONTAL,
				theme.scroll_bar_pos(),
			);
		}
	}

	fn render(
		self,
		buf: &mut Buffer,
		track: Rect,
		symbol: &str,
		style: Style,
	) {
		let length = track.width.max(track.height);
		let Some(thumb) = self.thumb(length) else {
			return;
		};
		for (i, pos) in (0..length).zip(track.positions()) {
			if let Some(cell) = buf.cell_mut(pos) {
				if thumb.contains(&i) {
					cell.set_symbol(FULL).set_style(style);
				} else {
					cell.set_symbol(symbol);
				}
			}
		}
	}

	fn thumb(self, length: u16) -> Option<Range<u16>> {
		let max = self.max_offset();
		if length == 0 || max == 0 {
			return None;
		}
		// Keep the thumb length fixed while scrolling and reserve
		// one cell of travel whenever the track allows it.
		let size = scale(self.visible, self.total, length)
			.clamp(1, (length - 1).max(1));
		let start = scale(self.offset.min(max), max, length - size);
		Some(start..start + size)
	}
}

// Only the result fits in terminal coordinates, not the history size.
fn scale(value: usize, total: usize, cells: u16) -> u16 {
	let numerator =
		value as u128 * u128::from(cells) + (total / 2) as u128;
	u16::try_from(numerator / total as u128).unwrap_or(cells)
}

#[cfg(test)]
mod tests {
	use super::*;
	use ratatui::{backend::TestBackend, widgets::Block, Terminal};

	#[test]
	fn no_thumb_without_scrollable_content() {
		for (total, visible) in [(0, 10), (9, 10), (10, 10), (12, 0)]
		{
			let bar = Scrollbar {
				total,
				visible,
				offset: 5,
			};
			assert_eq!(bar.thumb(10), None);
		}
	}

	#[test]
	fn preview_pages_move_between_both_ends_of_the_track() {
		let mut bar = Scrollbar {
			total: 80,
			visible: 10,
			offset: 0,
		};
		assert_eq!(bar.thumb(10), Some(0..1));
		bar.offset = 10;
		assert_eq!(bar.thumb(10), Some(1..2));
		bar.offset = 70;
		assert_eq!(bar.thumb(10), Some(9..10));
		bar.offset = 80;
		assert_eq!(bar.thumb(10), Some(9..10));
	}

	#[test]
	fn thumb_size_is_proportional_and_stable() {
		let mut bar = Scrollbar {
			total: 44,
			visible: 21,
			offset: 0,
		};
		assert_eq!(bar.thumb(21), Some(0..10));
		for offset in 0..=23 {
			bar.offset = offset;
			assert_eq!(bar.thumb(21).unwrap().len(), 10);
		}
		assert_eq!(bar.thumb(21), Some(11..21));
	}

	#[test]
	fn short_tracks_leave_room_to_indicate_overflow() {
		let mut bar = Scrollbar {
			total: 100,
			visible: 99,
			offset: 0,
		};
		assert_eq!(bar.thumb(0), None);
		assert_eq!(bar.thumb(1), Some(0..1));
		assert_eq!(bar.thumb(2), Some(0..1));
		assert_eq!(bar.thumb(10), Some(0..9));
		bar.offset = 1;
		assert_eq!(bar.thumb(1), Some(0..1));
		assert_eq!(bar.thumb(2), Some(1..2));
		assert_eq!(bar.thumb(10), Some(1..10));
	}

	#[test]
	fn history_sizes_are_not_terminal_coordinates() {
		for total in [200_000, usize::MAX] {
			let mut bar = Scrollbar {
				total,
				visible: 21,
				offset: total / 2,
			};
			assert_eq!(bar.thumb(21), Some(10..11));
			bar.offset = bar.max_offset();
			assert_eq!(bar.thumb(21), Some(20..21));
		}
	}

	#[test]
	fn tracks_follow_content_without_overwriting_corners(
	) -> anyhow::Result<()> {
		let mut terminal = Terminal::new(TestBackend::new(8, 6))?;
		let theme = SharedTheme::default();
		let bar = Scrollbar {
			total: 4,
			visible: 2,
			offset: 0,
		};
		terminal.draw(|f| {
			let area = f.area();
			let frame = Block::bordered();
			let content = frame.inner(area);
			f.render_widget(frame, area);
			bar.vertical(f, content, &theme);
			Scrollbar { offset: 2, ..bar }
				.horizontal(f, content, &theme);
			bar.vertical(f, area, &theme);
			bar.horizontal(f, area, &theme);
		})?;
		let buf = terminal.backend().buffer();
		let right: String =
			(0..6).map(|y| buf[(7, y)].symbol()).collect();
		let bottom: String =
			(0..8).map(|x| buf[(x, 5)].symbol()).collect();
		assert_eq!(right, "┐██║║┘");
		assert_eq!(bottom, "└═══███┘");
		Ok(())
	}
}
