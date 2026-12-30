use crate::{
	components::ScrollType,
	ui::{style::SharedTheme, Scrollbar},
};
use ratatui::{
	layout::{Margin, Rect},
	Frame,
};
use std::cell::Cell;

#[derive(Default)]
pub struct VerticalScroll {
	state: Cell<Scrollbar>,
}

impl VerticalScroll {
	pub fn new() -> Self {
		Self::default()
	}

	pub const fn get_top(&self) -> usize {
		self.state.get().offset
	}

	fn set_top(&self, offset: usize) {
		self.state.set(Scrollbar {
			offset,
			..self.state.get()
		});
	}

	pub fn reset(&self) {
		// A new selection can receive navigation before the next draw.
		self.state.set(Scrollbar {
			visible: self.state.get().visible,
			..Scrollbar::default()
		});
	}

	pub fn navigate(
		&self,
		action: crate::keys::Navigation,
		selection: usize,
		count: usize,
	) -> usize {
		let state = self.state.get();
		let (next, top) = action.scroll(
			selection,
			state.offset,
			state.visible,
			count,
		);
		self.set_top(top);
		next
	}

	pub fn page(&self, action: crate::keys::Navigation) {
		let state = self.state.get();
		self.set_top(
			action
				.page_offset(state.offset, state.visible)
				.min(state.max_offset()),
		);
	}

	pub fn move_top(&self, move_type: ScrollType) -> bool {
		let state = self.state.get();
		let old = state.offset;
		let max = state.max_offset();

		let top = match move_type {
			ScrollType::Down => old.saturating_add(1),
			ScrollType::Up => old.saturating_sub(1),
			ScrollType::PageDown => {
				old.saturating_sub(1).saturating_add(state.visible)
			}
			ScrollType::PageUp => {
				old.saturating_add(1).saturating_sub(state.visible)
			}
			ScrollType::Home => 0,
			ScrollType::End => max,
		}
		.min(max);
		self.set_top(top);
		top != old
	}

	pub fn move_area_to_visible(&self, start: usize, end: usize) {
		let state = self.state.get();
		// Keep the start visible even when the hunk is taller than the viewport.
		let top = state
			.offset
			.max(end.saturating_sub(state.visible))
			.min(start);
		self.set_top(top.min(state.max_offset()));
	}

	pub fn update(
		&self,
		selection: usize,
		total: usize,
		visible: usize,
	) -> usize {
		let mut state = Scrollbar {
			total,
			visible,
			offset: crate::ui::calc_scroll_top(
				self.get_top(),
				visible,
				selection,
			),
		};
		state.offset = state.offset.min(state.max_offset());
		self.state.set(state);
		state.offset
	}

	pub fn update_no_selection(
		&self,
		line_count: usize,
		visual_height: usize,
	) -> usize {
		self.update(self.get_top(), line_count, visual_height)
	}

	pub fn draw(&self, f: &mut Frame, r: Rect, theme: &SharedTheme) {
		self.draw_content(f, r.inner(Margin::new(1, 1)), theme);
	}

	pub fn draw_content(
		&self,
		f: &mut Frame,
		rows: Rect,
		theme: &SharedTheme,
	) {
		self.state.get().vertical(f, rows, theme);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use pretty_assertions::assert_eq;

	#[test]
	fn resize_clamps_the_vertical_offset() {
		let scroll = VerticalScroll::new();
		assert_eq!(scroll.update(19, 20, 8), 12);
		assert_eq!(scroll.update_no_selection(20, 15), 5);
		assert_eq!(scroll.update_no_selection(20, 20), 0);
		assert_eq!(scroll.update(3, 4, 10), 0);
	}

	#[test]
	fn reset_forgets_content_but_preserves_page_size() {
		let scroll = VerticalScroll::new();
		scroll.update(19, 20, 8);
		scroll.reset();
		assert_eq!(scroll.get_top(), 0);
		assert!(!scroll.move_top(ScrollType::End));
		assert_eq!(
			scroll.navigate(crate::keys::Navigation::PageDown, 0, 40),
			8
		);
	}

	#[test]
	fn test_scroll_zero_height() {
		let scroll = VerticalScroll::new();
		assert_eq!(scroll.update(4, 10, 2), 3);
		assert_eq!(scroll.update(4, 10, 0), 0);
		assert!(!scroll.move_top(ScrollType::End));
	}

	#[test]
	fn test_scroll_bottom_into_view() {
		let scroll = VerticalScroll::new();
		scroll.update_no_selection(20, 10);
		scroll.move_area_to_visible(9, 11);
		assert_eq!(scroll.get_top(), 1);
		scroll.move_area_to_visible(15, 17);
		assert_eq!(scroll.get_top(), 7);
		scroll.move_area_to_visible(8, 20);
		assert_eq!(scroll.get_top(), 8);
		scroll.move_area_to_visible(30, 40);
		assert_eq!(scroll.get_top(), 10);
	}

	#[test]
	fn test_scroll_top_into_view() {
		let scroll = VerticalScroll::new();
		assert_eq!(scroll.update(13, 20, 10), 4);
		scroll.move_area_to_visible(2, 8);
		assert_eq!(scroll.get_top(), 2);
		scroll.move_area_to_visible(0, 2);
		assert_eq!(scroll.get_top(), 0);
	}

	#[test]
	fn test_scroll_with_pageup_pagedown() {
		let scroll = VerticalScroll::new();
		scroll.update_no_selection(18, 8);

		assert!(scroll.move_top(ScrollType::End));
		assert_eq!(scroll.get_top(), 10);

		assert!(!scroll.move_top(ScrollType::PageDown));
		assert_eq!(scroll.get_top(), 10);

		assert!(scroll.move_top(ScrollType::PageUp));
		assert_eq!(scroll.get_top(), 3);

		assert!(scroll.move_top(ScrollType::PageUp));
		assert_eq!(scroll.get_top(), 0);

		assert!(!scroll.move_top(ScrollType::PageUp));
		assert_eq!(scroll.get_top(), 0);
	}
}
