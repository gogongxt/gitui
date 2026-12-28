use crate::{filetreeitems::FileTreeItems, item::FileTreeItem};

pub struct TreeItemsIterator<'a> {
	items: &'a [FileTreeItem],
	rows: std::slice::Iter<'a, usize>,
}

impl<'a> TreeItemsIterator<'a> {
	pub fn new(
		tree: &'a FileTreeItems,
		start: usize,
		max_amount: usize,
	) -> Self {
		let start = start.min(tree.visible.len());
		let end =
			start.saturating_add(max_amount).min(tree.visible.len());
		Self {
			items: &tree.tree_items,
			rows: tree.visible[start..end].iter(),
		}
	}
}

impl<'a> Iterator for TreeItemsIterator<'a> {
	type Item = (usize, &'a FileTreeItem);

	fn next(&mut self) -> Option<Self::Item> {
		let &index = self.rows.next()?;
		Some((index, &self.items[index]))
	}
}
