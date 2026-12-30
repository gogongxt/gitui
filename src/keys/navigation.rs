use super::key_list::{GituiKeyEvent, KeysList};
use filetreelist::Fold;
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum Navigation {
	Home,
	End,
	LogJumpHead,
	LogToggleGraph,
	PageUp,
	PageDown,
	HalfPageUp,
	HalfPageDown,
	ViewTop,
	ViewCenter,
	ViewBottom,
	JumpBack,
	JumpForward,
	LastJump,
	NextMainline,
	PreviousMainline,
	NextMerge,
	PreviousMerge,
	NextTag,
	PreviousTag,
	NextHunk,
	PreviousHunk,
	NextFile,
	PreviousFile,
	FoldToggle,
	FoldOpen,
	FoldClose,
	FoldOpenRecursive,
	FoldCloseRecursive,
	FoldOpenAll,
	FoldCloseAll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyScope {
	Blocked,
	List,
	RefPicker,
	Log,
	Tree,
	Document,
	Diff,
	SingleFileDiff,
}

impl Navigation {
	pub(super) fn defaults() -> Vec<(String, Self)> {
		[
			("gg", Self::Home),
			("G", Self::End),
			("gh", Self::LogJumpHead),
			("zz", Self::ViewCenter),
			("zt", Self::ViewTop),
			("zb", Self::ViewBottom),
			("''", Self::LastJump),
			("]m", Self::NextMainline),
			("[m", Self::PreviousMainline),
			("]M", Self::NextMerge),
			("[M", Self::PreviousMerge),
			("]t", Self::NextTag),
			("[t", Self::PreviousTag),
			("]c", Self::NextHunk),
			("[c", Self::PreviousHunk),
			("]f", Self::NextFile),
			("[f", Self::PreviousFile),
			("za", Self::FoldToggle),
			("zo", Self::FoldOpen),
			("zc", Self::FoldClose),
			("zO", Self::FoldOpenRecursive),
			("zC", Self::FoldCloseRecursive),
			("zR", Self::FoldOpenAll),
			("zM", Self::FoldCloseAll),
		]
		.into_iter()
		.map(|(keys, action)| (keys.to_owned(), action))
		.collect()
	}

	pub const fn available(self, scope: KeyScope) -> bool {
		if matches!(scope, KeyScope::Blocked) {
			return false;
		}
		match self {
			Self::LogJumpHead
			| Self::LogToggleGraph
			| Self::JumpBack
			| Self::JumpForward
			| Self::LastJump
			| Self::NextMainline
			| Self::PreviousMainline
			| Self::NextMerge
			| Self::PreviousMerge
			| Self::NextTag
			| Self::PreviousTag => matches!(scope, KeyScope::Log),
			Self::NextHunk | Self::PreviousHunk => matches!(
				scope,
				KeyScope::Diff | KeyScope::SingleFileDiff
			),
			Self::NextFile | Self::PreviousFile => {
				matches!(scope, KeyScope::Diff)
			}
			Self::ViewTop | Self::ViewCenter | Self::ViewBottom => {
				!matches!(scope, KeyScope::Document)
			}
			Self::Home
			| Self::End
			| Self::PageUp
			| Self::PageDown
			| Self::HalfPageUp
			| Self::HalfPageDown => true,
			Self::FoldToggle
			| Self::FoldOpen
			| Self::FoldClose
			| Self::FoldOpenRecursive
			| Self::FoldCloseRecursive
			| Self::FoldOpenAll
			| Self::FoldCloseAll => matches!(scope, KeyScope::Tree),
		}
	}

	pub(super) const fn binding(
		self,
		keys: &KeysList,
	) -> Option<GituiKeyEvent> {
		Some(match self {
			Self::Home => keys.home,
			Self::End => keys.end,
			Self::LogJumpHead => keys.log_jump_head,
			Self::LogToggleGraph => keys.log_toggle_graph,
			_ => return None,
		})
	}

	pub const fn fold(self) -> Option<Fold> {
		Some(match self {
			Self::FoldToggle => Fold::Toggle,
			Self::FoldOpen => Fold::Open,
			Self::FoldClose => Fold::Close,
			Self::FoldOpenRecursive => Fold::OpenRecursive,
			Self::FoldCloseRecursive => Fold::CloseRecursive,
			Self::FoldOpenAll => Fold::OpenAll,
			Self::FoldCloseAll => Fold::CloseAll,
			_ => return None,
		})
	}

	pub fn page(self, height: usize) -> Option<(bool, usize)> {
		let rows = match self {
			Self::PageUp | Self::PageDown => height,
			Self::HalfPageUp | Self::HalfPageDown => height / 2,
			_ => return None,
		};
		Some((
			matches!(self, Self::PageDown | Self::HalfPageDown),
			rows.max(1),
		))
	}

	pub const fn file_direction(self) -> Option<bool> {
		match self {
			Self::PreviousFile => Some(false),
			Self::NextFile => Some(true),
			_ => None,
		}
	}

	pub fn page_offset(self, row: usize, height: usize) -> usize {
		match self.page(height) {
			Some((true, rows)) => row.saturating_add(rows),
			Some((false, rows)) => row.saturating_sub(rows),
			None => row,
		}
	}

	// Paging preserves the cursor's screen row until a boundary is reached.
	pub fn scroll(
		self,
		selected: usize,
		top: usize,
		height: usize,
		count: usize,
	) -> (usize, usize) {
		let height = height.max(1);
		let next = self
			.page_offset(selected, height)
			.min(count.saturating_sub(1));
		let top =
			self.position(next, height, count).unwrap_or_else(|| {
				self.page_offset(top, height)
					.min(count.saturating_sub(height))
			});
		(next, top)
	}

	pub fn position(
		self,
		selected: usize,
		height: usize,
		count: usize,
	) -> Option<usize> {
		let offset = match self {
			Self::ViewTop => 0,
			Self::ViewCenter => height / 2,
			Self::ViewBottom => height.saturating_sub(1),
			_ => return None,
		};
		Some(
			selected
				.saturating_sub(offset)
				.min(count.saturating_sub(height)),
		)
	}
}

#[cfg(test)]
mod tests {
	use super::Navigation::*;

	#[test]
	fn alignment_keeps_selection_and_clamps_at_both_ends() {
		assert_eq!(ViewTop.scroll(42, 37, 10, 80), (42, 42));
		assert_eq!(ViewCenter.scroll(42, 42, 10, 80), (42, 37));
		assert_eq!(ViewBottom.scroll(42, 37, 10, 80), (42, 33));
		assert_eq!(ViewBottom.scroll(2, 0, 10, 80), (2, 0));
		assert_eq!(ViewTop.scroll(79, 73, 10, 80), (79, 70));
		assert_eq!(ViewCenter.scroll(1, 1, 10, 2), (1, 0));
		assert_eq!(ViewCenter.scroll(0, 0, 0, 0), (0, 0));
	}

	#[test]
	fn paging_keeps_the_screen_row_and_advances_even_in_tiny_panes() {
		assert_eq!(HalfPageDown.scroll(10, 7, 9, 30), (14, 11));
		assert_eq!(HalfPageUp.scroll(14, 11, 9, 30), (10, 7));
		assert_eq!(PageDown.scroll(10, 7, 9, 30), (19, 16));
		assert_eq!(PageUp.scroll(19, 16, 9, 30), (10, 7));
		assert_eq!(HalfPageDown.scroll(0, 0, 1, 2), (1, 1));
		assert_eq!(PageDown.scroll(27, 21, 9, 30), (29, 21));
		assert_eq!(PageUp.scroll(0, 0, 0, 0), (0, 0));
	}
}
