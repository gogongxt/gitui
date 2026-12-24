//! Holds a real repository's history to the same invariants as the
//! tests above.
//!
//! Every bug these invariants have caught so far was reachable from a
//! generated topology once the generator knew to produce the right
//! shape — but two of them were found here first, on a repository
//! busy enough to stumble into states the generator was not reaching.
//! Ignored by default, because it needs a checkout to point at:
//!
//! ```text
//! git -C <repo> rev-list --parents --topo-order --all > "$TMPDIR/parents"
//! GITUI_GRAPH_PARENTS="$TMPDIR/parents" GITUI_GRAPH_HEAD=$(git -C <repo> rev-parse HEAD) \
//!   cargo nextest run -p asyncgit --locked --run-ignored only holds_every_invariant
//! ```
use crate::graph::harness::Scene;
use crate::sync::CommitId;
use std::collections::HashSet;

#[test]
#[ignore = "needs GITUI_GRAPH_PARENTS; see the module docs"]
fn holds_every_invariant() -> crate::error::Result<()> {
	let path = std::env::var("GITUI_GRAPH_PARENTS").expect(
		"set GITUI_GRAPH_PARENTS to a rev-list --parents output file",
	);
	let text = std::fs::read_to_string(&path)
		.expect("GITUI_GRAPH_PARENTS names a readable file");

	let history = text
		.lines()
		.map(|line| {
			let mut ids = line.split_whitespace().map(|id| {
				CommitId::from_str_unchecked(id)
					.expect("rev-list emits valid object ids")
			});
			let commit = ids.next().expect("a line names its commit");
			(commit, ids.collect())
		})
		.collect::<Vec<_>>();

	let total = history.len();
	assert!(total > 0, "the repository history is empty");
	let head = std::env::var("GITUI_GRAPH_HEAD")
		.ok()
		.as_deref()
		.map(CommitId::from_str_unchecked)
		.transpose()?;
	let scene = Scene::walk_ids(
		history,
		HashSet::new(),
		HashSet::new(),
		head,
	);
	if let Some(head) = head {
		assert!(scene.ids.contains(&head));
		let mut next = Some(head);
		for (i, row) in scene.rows.iter().enumerate() {
			let mainline = Some(scene.ids[i]) == next;
			assert_eq!(row.is_mainline, mainline, "row {i}");
			assert_eq!(
				usize::from(row.commit_lane) == 0,
				mainline,
				"row {i}"
			);
			if mainline {
				next = scene.parents[i].first().copied();
			}
		}
	}
	eprintln!("{total} commits drawn; every invariant holds");
	Ok(())
}
