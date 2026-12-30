use crate::{
	components::HorizontalScrollType,
	ui::{style::SharedTheme, Scrollbar},
};
use ratatui::{layout::Rect, Frame};
use std::cell::Cell;

#[derive(Default)]
pub struct HorizontalScroll {
	state: Cell<Scrollbar>,
}

impl HorizontalScroll {
	pub fn new() -> Self {
		Self::default()
	}

	pub const fn get_right(&self) -> usize {
		self.state.get().offset
	}

	pub fn reset(&self) {
		self.state.set(Scrollbar::default());
	}

	pub fn move_right(
		&self,
		move_type: HorizontalScrollType,
	) -> bool {
		let mut state = self.state.get();
		let old = state.offset;
		let max = state.max_offset();
		state.offset = match move_type {
			HorizontalScrollType::Left => old.saturating_sub(1),
			HorizontalScrollType::Right => {
				old.saturating_add(1).min(max)
			}
			HorizontalScrollType::Home => 0,
			HorizontalScrollType::End => max,
		};
		self.state.set(state);
		state.offset != old
	}

	pub fn update(&self, total: usize, visible: usize) {
		let mut state = Scrollbar {
			total,
			visible,
			offset: self.get_right(),
		};
		state.offset = state.offset.min(state.max_offset());
		self.state.set(state);
	}

	pub fn draw(
		&self,
		f: &mut Frame,
		content: Rect,
		theme: &SharedTheme,
	) {
		self.state.get().horizontal(f, content, theme);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn resize_clamps_the_horizontal_offset() {
		let scroll = HorizontalScroll::new();
		scroll.update(100, 40);
		assert!(scroll.move_right(HorizontalScrollType::End));
		assert_eq!(scroll.get_right(), 60);
		scroll.update(100, 80);
		assert_eq!(scroll.get_right(), 20);
		scroll.update(100, 100);
		assert_eq!(scroll.get_right(), 0);
		assert!(!scroll.move_right(HorizontalScrollType::Right));
		scroll.update(100, 0);
		assert!(!scroll.move_right(HorizontalScrollType::End));
	}
}
