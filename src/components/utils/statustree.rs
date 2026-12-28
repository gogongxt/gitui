use super::filetree::{
	FileTreeItem, FileTreeItemKind, FileTreeItems, PathCollapsed,
};
use anyhow::Result;
use asyncgit::StatusItem;
use filetreelist::Fold;
use std::{cell::Cell, cmp, collections::BTreeSet};

//TODO: use new `filetreelist` crate

///
#[derive(Default)]
pub struct StatusTree {
	pub tree: FileTreeItems,
	pub selection: Option<usize>,

	// A compressed directory chain occupies one row. Closed subtrees
	// stay in `available_selections` for recursive fold operations.
	available_selections: Vec<usize>,
	visible_rows: Vec<usize>,

	pub window_height: Cell<Option<usize>>,
}

///
#[derive(Copy, Clone, Debug)]
pub enum MoveSelection {
	Up,
	Down,
	Left,
	Right,
	Home,
	End,
	PageDown,
	PageUp,
}

impl StatusTree {
	/// update tree with a new list, try to retain selection and collapse states
	pub fn update(&mut self, list: &[StatusItem]) -> Result<()> {
		let last_collapsed = self.all_collapsed();

		let last_selection =
			self.selected_item().map(|e| e.info.full_path);

		self.tree = FileTreeItems::new(list, &last_collapsed)?;
		self.selection = last_selection.as_ref().map_or_else(
			|| self.tree.items().first().map(|_| 0),
			|last_selection| {
				self.find_last_selection(last_selection)
					.or_else(|| self.tree.items().first().map(|_| 0))
			},
		);

		self.available_selections = self.setup_available_selections();
		self.update_visibility(None);

		//NOTE: now that visibility is set we can make sure selection is visible
		if let Some(idx) = self.selection {
			self.selection = Some(self.find_visible_idx(idx));
		}

		Ok(())
	}

	/// Return which indices can be selected, taking into account that
	/// some folders may be folded up into their parent
	///
	/// It should be impossible to select a folder which has been folded into its parent
	fn setup_available_selections(&mut self) -> Vec<usize> {
		let mut rows = Vec::new();
		let mut index = 0;
		while index < self.tree.len() {
			let first = index;
			rows.push(first);
			while index < self.tree.len().saturating_sub(2)
				&& self.tree[index].info.indent
					< self.tree[index + 1].info.indent
			{
				let FileTreeItemKind::Path(collapsed) =
					self.tree[index + 1].kind
				else {
					break;
				};
				if self.tree.multiple_items_at_path(index + 1) {
					break;
				}
				index += 1;
				// A refresh can merge a previously closed directory into
				// this row. Only the row's first directory owns its fold.
				if collapsed.0 {
					self.tree[first].kind =
						FileTreeItemKind::Path(collapsed);
					self.tree[index].kind =
						FileTreeItemKind::Path(PathCollapsed(false));
				}
			}
			index += 1;
		}
		rows
	}

	pub fn visible_rows(&self) -> &[usize] {
		&self.visible_rows
	}

	pub fn selected_row(&self) -> usize {
		let selection = self.selection.unwrap_or(0);
		self.visible_rows.partition_point(|&i| i < selection)
	}

	pub fn row_end(&self, index: usize) -> usize {
		let next = self
			.available_selections
			.partition_point(|&i| i <= index);
		self.available_selections
			.get(next)
			.copied()
			.unwrap_or(self.tree.len())
			.saturating_sub(1)
	}

	fn find_visible_idx(&self, idx: usize) -> usize {
		let end = self.visible_rows.partition_point(|&i| i <= idx);
		self.visible_rows[..end].last().copied().unwrap_or(0)
	}

	///
	pub fn move_selection(&mut self, dir: MoveSelection) -> bool {
		let Some(current) = self.selection else {
			return false;
		};
		let next = match dir {
			MoveSelection::Up | MoveSelection::Down => {
				return self
					.move_by(matches!(dir, MoveSelection::Down), 1);
			}
			MoveSelection::Left => {
				if matches!(
					self.tree[current].kind,
					FileTreeItemKind::Path(PathCollapsed(false))
				) {
					return self.fold(Fold::Close);
				}
				self.find_visible_idx(
					self.tree.find_parent_index(current),
				)
			}
			MoveSelection::Right => {
				return match self.tree[current].kind {
					FileTreeItemKind::Path(PathCollapsed(true)) => {
						self.fold(Fold::Open)
					}
					FileTreeItemKind::Path(PathCollapsed(false)) => {
						self.move_by(true, 1)
					}
					FileTreeItemKind::File(_) => false,
				};
			}
			MoveSelection::Home => 0,
			MoveSelection::End => {
				self.find_visible_idx(self.tree.len() - 1)
			}
			MoveSelection::PageUp | MoveSelection::PageDown => {
				// Full-page navigation includes the current row.
				let rows = self
					.window_height
					.get()
					.unwrap_or(0)
					.saturating_sub(1);
				return self.move_by(
					matches!(dir, MoveSelection::PageDown),
					rows,
				);
			}
		};
		self.selection = Some(next);
		next != current
	}

	/// Move by a number of visible directory and file rows.
	pub fn move_by(&mut self, down: bool, rows: usize) -> bool {
		let row = self.selected_row();
		let next = if down {
			row.saturating_add(rows)
				.min(self.visible_rows.len().saturating_sub(1))
		} else {
			row.saturating_sub(rows)
		};
		if row == next {
			return false;
		}
		self.selection = self.visible_rows.get(next).copied();
		true
	}

	/// Select the next or previous visible file without wrapping.
	pub fn move_file(&mut self, down: bool) -> bool {
		let row = self.selected_row();
		let is_file = |&i: &usize| {
			matches!(self.tree[i].kind, FileTreeItemKind::File(_))
		};
		let next = if down {
			self.visible_rows
				.iter()
				.skip(row + 1)
				.copied()
				.find(is_file)
		} else {
			self.visible_rows[..row]
				.iter()
				.rev()
				.copied()
				.find(is_file)
		};
		if let Some(index) = next {
			self.selection = Some(index);
			return true;
		}
		false
	}

	///
	pub fn selected_item(&self) -> Option<FileTreeItem> {
		self.selection.map(|i| self.tree[i].clone())
	}

	///
	pub const fn is_empty(&self) -> bool {
		self.tree.items().is_empty()
	}

	fn all_collapsed(&self) -> BTreeSet<&String> {
		let mut res = BTreeSet::new();

		for i in self.tree.items() {
			if let FileTreeItemKind::Path(PathCollapsed(collapsed)) =
				i.kind
			{
				if collapsed {
					res.insert(&i.info.full_path);
				}
			}
		}

		res
	}

	fn find_last_selection(
		&self,
		last_selection: &str,
	) -> Option<usize> {
		if self.is_empty() {
			return None;
		}

		let res = self.tree.items().binary_search_by(|e| {
			e.info.full_path.as_str().cmp(last_selection)
		});
		match res {
			Ok(i) => Some(i),
			Err(i) => Some(cmp::min(i, self.tree.len() - 1)),
		}
	}

	/// Fold a directory row, or the nearest visible parent of a file.
	pub fn fold(&mut self, fold: Fold) -> bool {
		let Some(selection) = self.selection else {
			return false;
		};
		let target = if fold.is_all() {
			0
		} else if matches!(
			self.tree[selection].kind,
			FileTreeItemKind::Path(_)
		) {
			selection
		} else if self.tree[selection].info.indent > 0 {
			self.find_visible_idx(
				self.tree.find_parent_index(selection),
			)
		} else {
			return false;
		};
		self.fold_at(target, fold)
	}

	fn fold_at(&mut self, target: usize, fold: Fold) -> bool {
		let start = self
			.available_selections
			.partition_point(|&i| i < target);
		let depth = self.tree[target].info.indent;
		let mut changed = false;
		// Include closed descendants, but never the extra directories
		// compressed into a single row by the renderer.
		for &index in &self.available_selections[start..] {
			if !fold.is_all()
				&& index != target
				&& (!fold.is_recursive()
					|| self.tree[index].info.indent <= depth)
			{
				break;
			}
			if let FileTreeItemKind::Path(PathCollapsed(closed)) =
				&mut self.tree[index].kind
			{
				let next = fold.collapsed(*closed);
				changed |= *closed != next;
				*closed = next;
			}
		}
		if changed {
			self.update_visibility(
				(!fold.is_all()).then_some(target),
			);
			self.selection =
				self.selection.map(|i| self.find_visible_idx(i));
		}
		changed
	}

	fn update_visibility(&mut self, root: Option<usize>) {
		let start = root.unwrap_or(0);
		let limit = root.map(|i| self.tree[i].info.indent);
		let mut hidden_below = None;
		for i in start..self.tree.len() {
			let item = &mut self.tree[i];
			let indent = item.info.indent;
			if i != start
				&& limit.is_some_and(|depth| indent <= depth)
			{
				break;
			}
			item.info.visible =
				hidden_below.is_none_or(|depth| indent <= depth);
			if item.info.visible {
				hidden_below = matches!(
					item.kind,
					FileTreeItemKind::Path(PathCollapsed(true))
				)
				.then_some(indent);
			}
		}
		self.visible_rows.clear();
		self.visible_rows.extend(
			self.available_selections
				.iter()
				.copied()
				.filter(|&i| self.tree[i].info.visible),
		);
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use asyncgit::StatusItemType;

	fn string_vec_to_status(items: &[&str]) -> Vec<StatusItem> {
		items
			.iter()
			.map(|a| StatusItem {
				path: String::from(*a),
				status: StatusItemType::Modified,
			})
			.collect::<Vec<_>>()
	}

	fn get_visible(tree: &StatusTree) -> Vec<bool> {
		tree.tree
			.items()
			.iter()
			.map(|e| e.info.visible)
			.collect::<Vec<_>>()
	}

	fn status_tree(paths: &[&str]) -> StatusTree {
		let mut tree = StatusTree::default();
		tree.update(&string_vec_to_status(paths)).unwrap();
		tree
	}

	#[test]
	fn move_by_skips_hidden_and_combined_directories() {
		let mut tree = status_tree(&[
			"a/b/c/one",
			"a/e/f/two",
			"a/h/three",
			"z",
		]);
		assert!(!tree.move_by(false, 1));
		assert!(tree.move_by(true, 1));
		assert!(tree.fold(Fold::Close));
		assert_eq!(tree.visible_rows(), [0, 1, 4, 6, 7, 8, 9]);

		assert!(tree.move_by(true, 2));
		assert_eq!(tree.selection, Some(6));
		assert!(tree.move_by(false, 2));
		assert_eq!(tree.selection, Some(1));
		tree.window_height.set(Some(5));
		assert!(tree.move_selection(MoveSelection::PageDown));
		assert_eq!(tree.selection, Some(8));
		assert!(tree.move_selection(MoveSelection::PageUp));
		assert_eq!(tree.selection, Some(1));

		assert!(tree.move_by(true, 1));
		assert_eq!(tree.selection, Some(4));
		assert!(tree.move_by(true, 10));
		assert_eq!(tree.selection, Some(9));
		assert!(!tree.move_by(true, 10));
		assert!(tree.move_by(false, 10));
		assert_eq!(tree.selection, Some(0));
	}

	#[test]
	fn move_file_skips_directories_and_closed_subtrees_without_wrapping(
	) {
		let mut tree =
			status_tree(&["a/one", "b/c/two", "d/e/three", "z"]);
		assert!(!tree.move_file(false));
		assert!(tree.move_file(true));
		assert_eq!(tree.selection, Some(1));
		assert!(tree.move_selection(MoveSelection::Down));
		assert!(tree.fold(Fold::Close));
		assert!(tree.move_file(true));
		assert_eq!(tree.selection, Some(7));
		assert!(tree.move_file(false));
		assert_eq!(tree.selection, Some(1));
		assert!(!tree.move_file(false));
		assert!(tree.move_selection(MoveSelection::End));
		assert_eq!(tree.selection, Some(8));
		assert!(!tree.move_file(true));
		assert!(!tree.fold(Fold::Toggle));
		assert_eq!(tree.selection, Some(8));
	}

	#[test]
	fn fold_uses_compressed_rows_and_preserves_closed_children() {
		let mut tree =
			status_tree(&["a/b/c/one", "a/d/e/two", "f/g/h/three"]);
		assert!(tree.move_file(true));
		assert!(!tree.fold(Fold::Open));
		assert_eq!(tree.selection, Some(3));
		assert!(tree.fold(Fold::Toggle));
		assert_eq!(tree.selection, Some(1));
		assert!(!tree.fold(Fold::Close));
		assert!(tree.move_selection(MoveSelection::Left));
		assert!(tree.fold(Fold::Close));
		assert!(tree.fold(Fold::Open));
		assert_eq!(tree.visible_rows(), [0, 1, 4, 6, 7, 10]);

		assert!(tree.fold(Fold::Close));
		assert!(tree.fold(Fold::CloseRecursive));
		assert!(!tree.fold(Fold::CloseRecursive));
		assert_eq!(tree.visible_rows(), [0, 7, 10]);
		assert!(tree.fold(Fold::Open));
		assert_eq!(tree.visible_rows(), [0, 1, 4, 7, 10]);
		assert!(tree.fold(Fold::OpenRecursive));
		assert!(!tree.fold(Fold::OpenRecursive));
		assert_eq!(tree.visible_rows(), [0, 1, 3, 4, 6, 7, 10]);
	}

	#[test]
	fn close_all_keeps_selection_on_a_visible_ancestor() {
		let mut tree =
			status_tree(&["a/b/c/one", "a/d/e/two", "f/g/h/three"]);
		assert!(tree.move_file(true));
		assert!(tree.fold(Fold::CloseAll));
		assert!(!tree.fold(Fold::CloseAll));
		assert_eq!(tree.selection, Some(0));
		assert_eq!(tree.visible_rows(), [0, 7]);
		assert!(!tree.move_file(true));
		assert!(tree.move_selection(MoveSelection::End));
		assert_eq!(tree.selection, Some(7));
		assert!(tree.fold(Fold::Open));
		assert_eq!(tree.visible_rows(), [0, 7, 10]);
		assert!(tree.fold(Fold::OpenAll));
		assert!(!tree.fold(Fold::OpenAll));
		assert_eq!(tree.selection, Some(7));
		assert_eq!(tree.visible_rows(), [0, 1, 3, 4, 6, 7, 10]);
	}

	#[test]
	fn refresh_merges_a_closed_child_into_the_selectable_row() {
		let mut tree = status_tree(&["a/b/c/one", "a/two"]);
		assert!(tree.move_selection(MoveSelection::Down));
		assert!(tree.fold(Fold::Close));
		tree.update(&string_vec_to_status(&["a/b/c/one"])).unwrap();
		assert_eq!(tree.selection, Some(0));
		assert_eq!(tree.visible_rows(), [0]);
		assert!(tree.fold(Fold::Open));
		assert!(tree.move_file(true));
		assert_eq!(tree.selection, Some(3));

		tree.update(&[]).unwrap();
		assert!(!tree.fold(Fold::CloseAll));
		assert!(!tree.move_by(true, 10));
		assert!(!tree.move_file(false));
	}

	#[test]
	fn test_selection() {
		let items = string_vec_to_status(&[
			"a/b", //
		]);

		let mut res = StatusTree::default();
		res.update(&items).unwrap();

		assert!(res.move_selection(MoveSelection::Down));

		assert_eq!(res.selection, Some(1));

		assert!(res.move_selection(MoveSelection::Left));

		assert_eq!(res.selection, Some(0));
	}

	#[test]
	fn test_keep_selected_item() {
		let mut res = StatusTree::default();
		res.update(&string_vec_to_status(&["b"])).unwrap();

		assert_eq!(res.selection, Some(0));

		res.update(&string_vec_to_status(&["a", "b"])).unwrap();

		assert_eq!(res.selection, Some(1));
	}

	#[test]
	fn test_keep_selected_index() {
		let mut res = StatusTree::default();
		res.update(&string_vec_to_status(&["a", "b"])).unwrap();
		res.selection = Some(1);

		res.update(&string_vec_to_status(&["a", "c", "d"])).unwrap();
		assert_eq!(res.selection, Some(1));
	}

	#[test]
	fn test_keep_selected_index_if_not_collapsed() {
		let mut res = StatusTree::default();
		res.update(&string_vec_to_status(&["a/b", "c"])).unwrap();

		res.fold_at(0, Fold::Close);

		res.selection = Some(2);

		res.update(&string_vec_to_status(&["a/b"])).unwrap();
		assert_eq!(
			get_visible(&res),
			vec![
				true,  //
				false, //
			]
		);
		assert!(res.tree[res.selection.unwrap()].info.visible);
		assert_eq!(res.selection, Some(0));
	}

	#[test]
	fn test_next_when_dir_disappears() {
		let mut tree = StatusTree::default();
		tree.update(&string_vec_to_status(&["a/b", "c", "d"]))
			.unwrap();
		tree.selection = Some(1);
		assert_eq!(
			tree.selected_item().unwrap().info.full_path,
			"a/b"
		);

		tree.update(&string_vec_to_status(&["c", "d"])).unwrap();
		assert_eq!(tree.selected_item().unwrap().info.full_path, "c");
	}

	#[test]
	fn test_next_when_last_dir_disappears() {
		let mut tree = StatusTree::default();
		tree.update(&string_vec_to_status(&["a", "b", "c"]))
			.unwrap();
		tree.selection = Some(2);
		assert_eq!(tree.selected_item().unwrap().info.full_path, "c");

		tree.update(&string_vec_to_status(&["a", "b"])).unwrap();
		assert_eq!(tree.selected_item().unwrap().info.full_path, "b");
	}

	#[test]
	fn test_keep_collapsed_states() {
		let mut res = StatusTree::default();
		res.update(&string_vec_to_status(&[
			"a/b", //
			"c",
		]))
		.unwrap();

		res.fold_at(0, Fold::Close);

		assert_eq!(
			res.all_collapsed().iter().collect::<Vec<_>>(),
			vec![&&String::from("a")]
		);

		assert_eq!(
			get_visible(&res),
			vec![
				true,  //
				false, //
				true,  //
			]
		);

		res.update(&string_vec_to_status(&[
			"a/b", //
			"c",   //
			"d",
		]))
		.unwrap();

		assert_eq!(
			res.all_collapsed().iter().collect::<Vec<_>>(),
			vec![&&String::from("a")]
		);

		assert_eq!(
			get_visible(&res),
			vec![
				true,  //
				false, //
				true,  //
				true
			]
		);
	}

	#[test]
	fn test_expand() {
		let items = string_vec_to_status(&[
			"a/b/c", //
			"a/d",   //
		]);

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut res = StatusTree::default();
		res.update(&items).unwrap();

		res.fold_at(1, Fold::Close);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true,  //
				true,  //
				false, //
				true,
			]
		);

		res.fold_at(1, Fold::Open);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true, //
				true, //
				true, //
				true,
			]
		);
	}

	#[test]
	fn test_expand_bug() {
		let items = string_vec_to_status(&[
			"a/b/c",  //
			"a/b2/d", //
		]);

		//0 a/
		//1   b/
		//2     c
		//3   b2/
		//4     d

		let mut res = StatusTree::default();
		res.update(&items).unwrap();

		res.fold_at(1, Fold::Close);
		res.fold_at(0, Fold::Close);

		assert_eq!(
			get_visible(&res),
			vec![
				true,  //
				false, //
				false, //
				false, //
				false,
			]
		);

		res.fold_at(0, Fold::Open);

		assert_eq!(
			get_visible(&res),
			vec![
				true,  //
				true,  //
				false, //
				true,  //
				true,
			]
		);
	}

	#[test]
	fn test_collapse_too_much() {
		let items = string_vec_to_status(&[
			"a/b",  //
			"a2/c", //
		]);

		//0 a/
		//1   b
		//2 a2/
		//3   c

		let mut res = StatusTree::default();
		res.update(&items).unwrap();

		res.fold_at(0, Fold::Close);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true,  //
				false, //
				true,  //
				true,
			]
		);
	}

	#[test]
	fn test_expand_with_collapsed_sub_parts() {
		let items = string_vec_to_status(&[
			"a/b/c", //
			"a/d",   //
		]);

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut res = StatusTree::default();
		res.update(&items).unwrap();

		res.fold_at(1, Fold::Close);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true,  //
				true,  //
				false, //
				true,
			]
		);

		res.fold_at(0, Fold::Close);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true,  //
				false, //
				false, //
				false,
			]
		);

		res.fold_at(0, Fold::Open);

		let visible = get_visible(&res);

		assert_eq!(
			visible,
			vec![
				true,  //
				true,  //
				false, //
				true,
			]
		);
	}

	#[test]
	fn test_selection_skips_collapsed() {
		let items = string_vec_to_status(&[
			"a/b/c", //
			"a/d",   //
		]);

		//0 a/
		//1   b/
		//2     c
		//3   d

		let mut res = StatusTree::default();
		res.update(&items).unwrap();
		res.fold_at(1, Fold::Close);
		res.selection = Some(1);

		assert!(res.move_selection(MoveSelection::Down));

		assert_eq!(res.selection, Some(3));
	}

	#[test]
	fn test_folders_fold_up_if_alone_in_directory() {
		let items = string_vec_to_status(&[
			"a/b/c/d", //
			"a/e/f/g", //
			"a/h/i/j", //
		]);

		//0 a/
		//1   b/
		//2     c/
		//3       d
		//4   e/
		//5     f/
		//6       g
		//7   h/
		//8     i/
		//9       j

		//0 a/
		//1   b/c/
		//3       d
		//4   e/f/
		//6       g
		//7   h/i/
		//9       j

		let mut res = StatusTree::default();
		res.update(&items).unwrap();
		res.selection = Some(0);

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(1));

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(3));

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(4));

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(6));

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(7));

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(9));
	}

	#[test]
	fn test_folders_fold_up_if_alone_in_directory_2() {
		let items = string_vec_to_status(&["a/b/c/d/e/f/g/h"]);

		//0 a/
		//1   b/
		//2     c/
		//3       d/
		//4         e/
		//5           f/
		//6             g/
		//7               h

		//0 a/b/c/d/e/f/g/
		//7               h

		let mut res = StatusTree::default();
		res.update(&items).unwrap();
		res.selection = Some(0);

		assert!(res.move_selection(MoveSelection::Down));
		assert_eq!(res.selection, Some(7));
	}

	#[test]
	fn test_folders_fold_up_down_with_selection_left_right() {
		let items = string_vec_to_status(&[
			"a/b/c/d", //
			"a/e/f/g", //
			"a/h/i/j", //
		]);

		//0 a/
		//1   b/
		//2     c/
		//3       d
		//4   e/
		//5     f/
		//6       g
		//7   h/
		//8     i/
		//9       j

		//0 a/
		//1   b/c/
		//3       d
		//4   e/f/
		//6       g
		//7   h/i/
		//9       j

		let mut res = StatusTree::default();
		res.update(&items).unwrap();
		res.selection = Some(0);

		assert!(res.move_selection(MoveSelection::Left));
		assert_eq!(res.selection, Some(0));

		// These should do nothing
		res.move_selection(MoveSelection::Left);
		res.move_selection(MoveSelection::Left);
		assert_eq!(res.selection, Some(0));
		//
		assert!(res.move_selection(MoveSelection::Right)); // unfold 0
		assert_eq!(res.selection, Some(0));

		assert!(res.move_selection(MoveSelection::Right)); // move to 1
		assert_eq!(res.selection, Some(1));

		assert!(res.move_selection(MoveSelection::Left)); // fold 1
		assert!(res.move_selection(MoveSelection::Down)); // move to 4
		assert_eq!(res.selection, Some(4));

		assert!(res.move_selection(MoveSelection::Left)); // fold 4
		assert!(res.move_selection(MoveSelection::Down)); // move to 7
		assert_eq!(res.selection, Some(7));

		assert!(res.move_selection(MoveSelection::Right)); // move to 9
		assert_eq!(res.selection, Some(9));

		assert!(res.move_selection(MoveSelection::Left)); // move to 7
		assert_eq!(res.selection, Some(7));

		assert!(res.move_selection(MoveSelection::Left)); // folds 7
		assert_eq!(res.selection, Some(7));

		assert!(res.move_selection(MoveSelection::Left)); // jump to 0
		assert_eq!(res.selection, Some(0));
	}
}
