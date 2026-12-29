use crate::{
	error::Result, filetreeitems::FileTreeItems,
	tree_iter::TreeIterator, TreeItemInfo,
};
use std::{cell::Cell, collections::BTreeSet, path::Path};

///
#[derive(Copy, Clone, Debug)]
pub enum MoveSelection {
	Up,
	Down,
	Left,
	Right,
	Top,
	End,
	PageDown,
	PageUp,
}

/// A fold operates on one directory row, its subtree, or the whole tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fold {
	Toggle,
	Open,
	Close,
	OpenRecursive,
	CloseRecursive,
	OpenAll,
	CloseAll,
}

impl Fold {
	pub const fn is_all(self) -> bool {
		matches!(self, Self::OpenAll | Self::CloseAll)
	}

	pub const fn is_recursive(self) -> bool {
		matches!(self, Self::OpenRecursive | Self::CloseRecursive)
			|| self.is_all()
	}

	/// Return the new collapsed state for a targeted directory.
	pub const fn collapsed(self, current: bool) -> bool {
		match self {
			Self::Toggle => !current,
			Self::Open | Self::OpenRecursive | Self::OpenAll => false,
			Self::Close | Self::CloseRecursive | Self::CloseAll => {
				true
			}
		}
	}
}

#[derive(Debug, Clone, Copy)]
pub struct VisualSelection {
	pub count: usize,
	pub index: usize,
}

/// wraps `FileTreeItems` as a datastore and adds selection functionality
#[derive(Default)]
pub struct FileTree {
	items: FileTreeItems,
	selection: Option<usize>,
	// caches the absolute selection translated to visual index
	visual_selection: Option<VisualSelection>,
	pub window_height: Cell<Option<usize>>,
}

impl FileTree {
	///
	pub fn new(
		list: &[&Path],
		collapsed: &BTreeSet<&String>,
	) -> Result<Self> {
		let mut new_self = Self {
			items: FileTreeItems::new(list, collapsed)?,
			selection: if list.is_empty() { None } else { Some(0) },
			visual_selection: None,
			window_height: None.into(),
		};
		new_self.visual_selection = new_self.calc_visual_selection();

		Ok(new_self)
	}

	///
	pub const fn is_empty(&self) -> bool {
		self.items.file_count() == 0
	}

	///
	pub const fn selection(&self) -> Option<usize> {
		self.selection
	}

	///
	pub fn collapse_but_root(&mut self) {
		self.fold(Fold::CloseAll);
	}

	/// Fold the selected directory, or the nearest parent of a file.
	pub fn fold(&mut self, fold: Fold) -> bool {
		let Some(selection) = self.selection else {
			return false;
		};
		let target = if fold.is_all() {
			0
		} else if self.items.tree_items[selection].kind().is_path() {
			selection
		} else if let Some(parent) = self.select_parent(selection) {
			parent
		} else {
			return false;
		};

		if !self.items.fold(target, fold) {
			return false;
		}
		if !self.is_visible_index(selection) {
			self.selection = self.select_parent(selection);
		}
		self.visual_selection = self.calc_visual_selection();
		true
	}

	/// Move by a number of visible rows after the cursor.
	pub fn move_by(&mut self, down: bool, rows: usize) -> bool {
		let Some(current) = self.calc_visual_selection() else {
			return false;
		};
		let next = if down {
			current
				.index
				.saturating_add(rows)
				.min(current.count.saturating_sub(1))
		} else {
			current.index.saturating_sub(rows)
		};
		if current.index == next {
			return false;
		}
		self.selection = self.items.visible.get(next).copied();
		self.visual_selection = Some(VisualSelection {
			index: next,
			..current
		});
		true
	}

	/// iterates visible elements starting from `start_index_visual`
	pub fn iterate(
		&self,
		start_index_visual: usize,
		max_amount: usize,
	) -> TreeIterator<'_> {
		TreeIterator::new(
			self.items.iterate(start_index_visual, max_amount),
			self.selection,
		)
	}

	///
	pub const fn visual_selection(&self) -> Option<&VisualSelection> {
		self.visual_selection.as_ref()
	}

	///
	pub fn selected_file(&self) -> Option<&TreeItemInfo> {
		self.selection.and_then(|index| {
			let item = &self.items.tree_items[index];
			if item.kind().is_path() {
				None
			} else {
				Some(item.info())
			}
		})
	}

	/// Returns the selected item (file or folder)
	pub fn selected_item(&self) -> Option<&TreeItemInfo> {
		self.selection
			.map(|index| self.items.tree_items[index].info())
	}

	///
	pub fn collapse_recursive(&mut self) {
		if self.selected_file().is_none() {
			self.fold(Fold::CloseRecursive);
		}
	}

	///
	pub fn expand_recursive(&mut self) {
		if self.selected_file().is_none() {
			self.fold(Fold::OpenRecursive);
		}
	}

	///
	pub fn move_selection(&mut self, dir: MoveSelection) -> bool {
		let Some(current) = self.selection else {
			return false;
		};
		let next = match dir {
			MoveSelection::Up | MoveSelection::Down => {
				return self
					.move_by(matches!(dir, MoveSelection::Down), 1)
			}
			MoveSelection::PageUp | MoveSelection::PageDown => {
				let rows = self
					.window_height
					.get()
					.unwrap_or_default()
					.saturating_sub(1);
				return self.move_by(
					matches!(dir, MoveSelection::PageDown),
					rows,
				);
			}
			MoveSelection::Left => {
				let kind = self.items.tree_items[current].kind();
				if kind.is_path() && !kind.is_path_collapsed() {
					return self.fold(Fold::Close);
				}
				self.select_parent(current)
			}
			MoveSelection::Right => {
				let kind = self.items.tree_items[current].kind();
				if kind.is_path_collapsed() {
					return self.fold(Fold::Open);
				}
				return kind.is_path() && self.move_by(true, 1);
			}
			MoveSelection::Top => self.items.visible.first().copied(),
			MoveSelection::End => self.items.visible.last().copied(),
		};
		if next.is_none() {
			return false;
		}
		self.selection = next;
		self.visual_selection = self.calc_visual_selection();
		true
	}

	pub fn select_file(&mut self, path: &Path) -> bool {
		let new_selection = self
			.items
			.tree_items
			.iter()
			.position(|item| item.info().full_path() == path);

		if new_selection == self.selection {
			return false;
		}

		self.selection = new_selection;
		if let Some(selection) = self.selection {
			self.items.show_element(selection);
		}
		self.visual_selection = self.calc_visual_selection();
		true
	}

	fn calc_visual_selection(&self) -> Option<VisualSelection> {
		let rows = &self.items.visible;
		Some(VisualSelection {
			index: rows.binary_search(&self.selection?).ok()?,
			count: rows.len(),
		})
	}

	fn select_parent(&self, current_index: usize) -> Option<usize> {
		let current_indent =
			self.items.tree_items[current_index].info().indent();

		let rows = &self.items.visible;
		let end = rows.partition_point(|&i| i < current_index);
		rows[..end].iter().rev().copied().find(|&i| {
			self.items.tree_items[i].info().indent() < current_indent
		})
	}

	fn is_visible_index(&self, index: usize) -> bool {
		self.items
			.tree_items
			.get(index)
			.is_some_and(|item| item.info().is_visible())
	}
}

#[cfg(test)]
mod test {
	use crate::{FileTree, Fold, MoveSelection};
	use pretty_assertions::assert_eq;
	use std::{collections::BTreeSet, path::Path};

	fn files(paths: &[&str]) -> FileTree {
		let list: Vec<_> = paths.iter().map(Path::new).collect();
		FileTree::new(&list, &BTreeSet::new()).unwrap()
	}

	fn visible(tree: &FileTree) -> Vec<&str> {
		tree.iterate(0, usize::MAX)
			.map(|(item, _)| item.info().full_path_str())
			.collect()
	}

	#[test]
	fn move_by_counts_visible_rows_after_the_cursor() {
		let mut tree =
			files(&["./a/b/file", "./c/m", "./c/n", "./z"]);
		assert!(!tree.move_by(false, 1));
		assert!(tree.move_by(true, 1));
		assert_eq!(
			tree.selected_item().unwrap().path(),
			Path::new("a/b")
		);
		assert!(tree.fold(Fold::Close));
		assert_eq!(tree.visual_selection().unwrap().count, 6);

		assert!(tree.move_by(true, 2));
		assert_eq!(
			tree.selected_file().unwrap().full_path_str(),
			"./c/m"
		);
		assert_eq!(tree.visual_selection().unwrap().index, 3);
		assert!(tree.move_by(false, 2));
		assert_eq!(tree.selection(), Some(1));

		assert!(tree.move_by(true, 1));
		assert_eq!(tree.selected_item().unwrap().path_str(), "c");
		assert!(tree.move_by(true, 20));
		assert_eq!(tree.selected_file().unwrap().path_str(), "z");
		assert!(!tree.move_by(true, 20));
		assert!(tree.move_by(false, 20));
		assert_eq!(tree.selection(), Some(0));
	}

	#[test]
	fn fold_uses_the_parent_row_and_stops_before_siblings() {
		let mut tree =
			files(&["./a/b/c/one", "./a/d/two", "./other/file"]);
		assert!(tree.select_file(Path::new("./a/b/c/one")));
		assert!(!tree.fold(Fold::Open));
		assert!(tree.selected_file().is_some());
		assert!(tree.fold(Fold::Toggle));
		assert_eq!(
			tree.selected_item().unwrap().path(),
			Path::new("b/c")
		);
		assert!(!tree.fold(Fold::Close));
		assert!(tree.move_selection(MoveSelection::Left));
		assert!(tree.fold(Fold::Close));
		assert!(tree.fold(Fold::Open));
		assert_eq!(
			visible(&tree),
			[
				".",
				"./a",
				"./a/b/c",
				"./a/d",
				"./a/d/two",
				"./other",
				"./other/file"
			]
		);

		assert!(tree.fold(Fold::Close));
		assert!(tree.fold(Fold::CloseRecursive));
		assert!(!tree.fold(Fold::CloseRecursive));
		assert!(tree.fold(Fold::Open));
		assert_eq!(
			visible(&tree),
			[
				".",
				"./a",
				"./a/b/c",
				"./a/d",
				"./other",
				"./other/file"
			]
		);
		assert!(tree.fold(Fold::OpenRecursive));
		assert_eq!(tree.visual_selection().unwrap().count, 8);
		assert!(!tree.fold(Fold::OpenRecursive));
	}

	#[test]
	fn close_all_keeps_a_single_child_root_and_the_cursor_visible() {
		let mut tree = files(&["./dir/chain/sub/a", "./dir/chain/b"]);
		assert!(tree.select_file(Path::new("./dir/chain/sub/a")));
		assert!(tree.fold(Fold::CloseAll));
		assert_eq!(visible(&tree), [".", "./dir/chain"]);
		assert_eq!(tree.selection(), Some(1));
		let visual = tree.visual_selection().unwrap();
		assert_eq!((visual.index, visual.count), (1, 2));
		assert!(!tree.fold(Fold::CloseAll));
		assert!(tree.fold(Fold::Open));
		assert_eq!(tree.visual_selection().unwrap().count, 4);
		assert!(tree.fold(Fold::OpenAll));
		assert_eq!(tree.visual_selection().unwrap().count, 5);
		assert!(!tree.fold(Fold::OpenAll));

		assert!(tree.move_selection(MoveSelection::Top));
		assert!(tree.fold(Fold::Close));
		assert!(tree.fold(Fold::CloseAll));
		assert_eq!(visible(&tree), [".", "./dir/chain"]);
	}

	#[test]
	fn selecting_a_hidden_file_restores_only_open_siblings() {
		let mut tree = files(&["./a/b/file", "./c/d", "./z"]);
		assert!(tree.move_selection(MoveSelection::Down));
		assert!(tree.fold(Fold::Close));
		assert!(tree.move_selection(MoveSelection::Top));
		assert!(tree.fold(Fold::Close));
		assert!(tree.select_file(Path::new("./z")));
		assert_eq!(
			visible(&tree),
			[".", "./a/b", "./c", "./c/d", "./z"]
		);
		let visual = tree.visual_selection().unwrap();
		assert_eq!((visual.index, visual.count), (4, 5));
	}

	#[test]
	fn rootless_tree_folds_only_real_directories() {
		let mut tree = files(&["a/b", "c/d", "e"]);
		assert!(tree.select_file(Path::new("e")));
		assert!(!tree.fold(Fold::Toggle));
		assert!(tree.fold(Fold::CloseAll));
		assert_eq!(visible(&tree), ["a", "c", "e"]);
		assert_eq!(tree.selected_file().unwrap().path_str(), "e");
		assert!(tree.select_file(Path::new("a/b")));
		assert_eq!(visible(&tree), ["a", "a/b", "c", "e"]);
		assert!(tree.fold(Fold::OpenAll));
		let mut empty = FileTree::default();
		assert!(!empty.move_by(true, 1));
		assert!(!empty.fold(Fold::CloseAll));
	}

	#[test]
	fn test_selection() {
		let items = vec![
			Path::new("a/b"), //
		];

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		assert!(tree.move_selection(MoveSelection::Down));

		assert_eq!(tree.selection, Some(1));

		assert!(!tree.move_selection(MoveSelection::Down));

		assert_eq!(tree.selection, Some(1));
	}

	#[test]
	fn test_selection_skips_collapsed() {
		let items = vec![
			Path::new("a/b/c"), //
			Path::new("a/d"),   //
		];

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.items.fold(1, Fold::Close);
		tree.selection = Some(1);

		assert!(tree.move_selection(MoveSelection::Down));

		assert_eq!(tree.selection, Some(3));
	}

	#[test]
	fn test_selection_left_collapse() {
		let items = vec![
			Path::new("a/b/c"), //
			Path::new("a/d"),   //
		];

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.selection = Some(1);

		//collapses 1
		assert!(tree.move_selection(MoveSelection::Left));
		// index will not change
		assert_eq!(tree.selection, Some(1));

		assert!(tree.items.tree_items[1].kind().is_path_collapsed());
		assert!(!tree.items.tree_items[2].info().is_visible());
	}

	#[test]
	fn test_selection_left_parent() {
		let items = vec![
			Path::new("a/b/c"), //
			Path::new("a/d"),   //
		];

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.selection = Some(2);

		assert!(tree.move_selection(MoveSelection::Left));
		assert_eq!(tree.selection, Some(1));

		assert!(tree.move_selection(MoveSelection::Left));
		assert_eq!(tree.selection, Some(1));

		assert!(tree.move_selection(MoveSelection::Left));
		assert_eq!(tree.selection, Some(0));
	}

	#[test]
	fn test_selection_right_expand() {
		let items = vec![
			Path::new("a/b/c"), //
			Path::new("a/d"),   //
		];

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.items.fold(1, Fold::Close);
		tree.items.fold(0, Fold::Close);
		tree.selection = Some(0);

		assert!(tree.move_selection(MoveSelection::Right));
		assert_eq!(tree.selection, Some(0));
		assert!(!tree.items.tree_items[0].kind().is_path_collapsed());

		assert!(tree.move_selection(MoveSelection::Right));
		assert_eq!(tree.selection, Some(1));
		assert!(tree.items.tree_items[1].kind().is_path_collapsed());

		assert!(tree.move_selection(MoveSelection::Right));
		assert_eq!(tree.selection, Some(1));
		assert!(!tree.items.tree_items[1].kind().is_path_collapsed());
	}

	#[test]
	fn test_selection_top() {
		let items = vec![
			Path::new("a/b/c"), //
			Path::new("a/d"),   //
		];

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.selection = Some(3);

		assert!(tree.move_selection(MoveSelection::Top));
		assert_eq!(tree.selection, Some(0));
	}

	#[test]
	fn viewport_uses_visible_offsets_and_never_returns_an_extra_item()
	{
		let items = ["a/b", "a/c", "q", "r", "s"].map(Path::new);
		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();
		tree.fold(Fold::Close);
		assert_eq!(
			tree.iterate(1, 2)
				.map(|(item, _)| item.info().full_path())
				.collect::<Vec<_>>(),
			[Path::new("q"), Path::new("r")]
		);
		assert_eq!(tree.iterate(4, 1).count(), 0);
		assert_eq!(tree.iterate(0, 0).count(), 0);
		assert!(tree.select_file(Path::new("a/c")));
		let mut page = tree.iterate(2, 1);
		assert!(page.next().unwrap().1);
		assert!(page.next().is_none());
	}

	#[test]
	fn test_visible_selection() {
		let items = vec![
			Path::new("a/b/c"),  //
			Path::new("a/b/c2"), //
			Path::new("a/d"),    //
		];

		//0 a/
		//1   b/
		//2     c
		//3     c2
		//4   d

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.selection = Some(1);
		assert!(tree.move_selection(MoveSelection::Left));
		assert!(tree.move_selection(MoveSelection::Down));
		let s = tree.visual_selection().unwrap();

		assert_eq!(s.count, 3);
		assert_eq!(s.index, 2);
	}

	#[test]
	fn test_selection_page_updown() {
		let items = vec![
			Path::new("a/b/c"),  //
			Path::new("a/b/c2"), //
			Path::new("a/d"),    //
			Path::new("a/e"),    //
		];

		//0 a/
		//1   b/
		//2     c
		//3     c2
		//4   d
		//5   e

		let mut tree =
			FileTree::new(&items, &BTreeSet::new()).unwrap();

		tree.window_height.set(Some(3));

		tree.selection = Some(0);
		assert!(tree.move_selection(MoveSelection::PageDown));
		assert_eq!(tree.selection, Some(2));
		assert!(tree.move_selection(MoveSelection::PageDown));
		assert_eq!(tree.selection, Some(4));
		assert!(tree.move_selection(MoveSelection::PageUp));
		assert_eq!(tree.selection, Some(2));
		assert!(tree.move_selection(MoveSelection::PageUp));
		assert_eq!(tree.selection, Some(0));
	}
}
