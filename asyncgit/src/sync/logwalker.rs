mod cache;

use self::cache::Cache;
use super::{CommitId, SharedCommitFilterFn};
use crate::error::Result;
use git2::{Commit, Repository};
use gix::traverse::commit::{topo, Topo};
use smallvec::SmallVec;
use std::{
	cmp::Ordering,
	collections::{BinaryHeap, HashMap, HashSet},
};

/// One walked commit plus its parents, as decoded by the walk
/// itself, so consumers never need to touch the object database a
/// second time.
pub type WalkEntry = (CommitId, SmallVec<[CommitId; 4]>);

struct TimeOrderedCommit<'a>(Commit<'a>);

impl Eq for TimeOrderedCommit<'_> {}

impl PartialEq for TimeOrderedCommit<'_> {
	fn eq(&self, other: &Self) -> bool {
		self.0.time().eq(&other.0.time())
	}
}

impl PartialOrd for TimeOrderedCommit<'_> {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}

impl Ord for TimeOrderedCommit<'_> {
	fn cmp(&self, other: &Self) -> Ordering {
		self.0.time().cmp(&other.0.time())
	}
}

///
pub struct LogWalker<'a> {
	commits: BinaryHeap<TimeOrderedCommit<'a>>,
	visited: HashSet<CommitId>,
	limit: usize,
	repo: &'a Repository,
	filter: Option<SharedCommitFilterFn>,
}

impl<'a> LogWalker<'a> {
	///
	pub fn new(repo: &'a Repository, limit: usize) -> Result<Self> {
		let c = repo.head()?.peel_to_commit()?;

		let mut commits = BinaryHeap::with_capacity(10);
		commits.push(TimeOrderedCommit(c));

		Ok(Self {
			commits,
			limit,
			visited: HashSet::with_capacity(1000),
			repo,
			filter: None,
		})
	}

	///
	pub fn visited(&self) -> usize {
		self.visited.len()
	}

	///
	#[must_use]
	pub fn filter(
		self,
		filter: Option<SharedCommitFilterFn>,
	) -> Self {
		Self { filter, ..self }
	}

	/// Reads up to `limit` commits and their parents, newest first.
	/// Parents come straight from the already-parsed commit, at no
	/// extra object-database cost.
	pub fn read(
		&mut self,
		out: &mut Vec<WalkEntry>,
	) -> Result<usize> {
		let mut count = 0_usize;

		while let Some(c) = self.commits.pop() {
			let parents: SmallVec<[CommitId; 4]> =
				c.0.parent_ids().map(Into::into).collect();

			for p in c.0.parents() {
				self.visit(p);
			}

			let id: CommitId = c.0.id().into();
			let commit_should_be_included =
				if let Some(ref filter) = self.filter {
					filter(self.repo, &id)?
				} else {
					true
				};

			if commit_should_be_included {
				out.push((id, parents));
			}

			count += 1;
			if count == self.limit {
				break;
			}
		}

		Ok(count)
	}

	//
	fn visit(&mut self, c: Commit<'a>) {
		if self.visited.insert(c.id().into()) {
			self.commits.push(TimeOrderedCommit(c));
		}
	}
}

#[derive(Default)]
struct Node {
	id: CommitId,
	children: usize,
	parents: SmallVec<[usize; 2]>,
}

// Without generation numbers, topo order requires counting every
// child before emitting the first row. Keep only the edges so the
// ordering pass never has to reopen a commit on disk.
struct Unindexed {
	nodes: Vec<Node>,
	ready: Vec<usize>,
}

impl Unindexed {
	fn new(
		repo: &Repository,
		tips: Vec<CommitId>,
		cache: Option<&Cache>,
	) -> Result<Self> {
		let mut cached =
			cache.and_then(Cache::load).unwrap_or_default();
		let mut dirty = false;
		let mut nodes = Vec::with_capacity(cached.len());
		let mut indices = HashMap::with_capacity_and_hasher(
			cached.len(),
			foldhash::fast::RandomState::default(),
		);
		let mut index = |id, nodes: &mut Vec<Node>| {
			*indices.entry(id).or_insert_with(|| {
				nodes.push(Node {
					id,
					..Node::default()
				});
				nodes.len() - 1
			})
		};
		for tip in tips {
			index(tip, &mut nodes);
		}
		let tip_count = nodes.len();
		let mut times = Vec::with_capacity(tip_count);
		let mut i = 0;
		while i < nodes.len() {
			let id = nodes[i].id;
			let known = cached.remove(&id);
			dirty |= known.is_none();
			let parents = if let Some(parents) =
				known.filter(|_| i >= tip_count)
			{
				parents
			} else {
				let commit = repo.find_commit(id.into())?;
				if i < tip_count {
					times.push(commit.time().seconds());
				}
				commit.parent_ids().map(CommitId::from).collect()
			};
			for parent in parents {
				let p = index(parent, &mut nodes);
				nodes[p].children += 1;
				nodes[i].parents.push(p);
			}
			i += 1;
		}
		dirty |= !cached.is_empty();
		drop(cached);
		drop(indices);
		if let Some(cache) = cache.filter(|_| dirty) {
			if let Err(err) = cache.save(&nodes) {
				log::debug!("Cannot save Log parent cache: {err}");
			}
		}
		// Match gix TopoOrder: only the initial tips are time-sorted.
		// Newly eligible parents go on the stack in commit order.
		let mut ready: Vec<_> = (0..tip_count)
			.filter(|&tip| nodes[tip].children == 0)
			.collect();
		ready.sort_by_key(|&tip| times[tip]);
		Ok(Self { nodes, ready })
	}
}

impl Iterator for Unindexed {
	type Item = WalkEntry;

	fn next(&mut self) -> Option<Self::Item> {
		let i = self.ready.pop()?;
		let mut parents = SmallVec::new();
		for p in std::mem::take(&mut self.nodes[i].parents) {
			let parent = &mut self.nodes[p];
			parents.push(parent.id);
			parent.children -= 1;
			if parent.children == 0 {
				self.ready.push(p);
			}
		}
		Some((self.nodes[i].id, parents))
	}
}

type Indexed<'a> = Topo<&'a gix::Repository, fn(&gix::oid) -> bool>;

enum Walk<'a> {
	Indexed(Box<Indexed<'a>>),
	Unindexed(Unindexed),
}

/// Traverses all supplied tips in topological order, carrying parent IDs for the graph.
pub struct LogWalkerWithoutFilter<'a> {
	walk: Walk<'a>,
	limit: usize,
	visited: usize,
}

impl<'a> LogWalkerWithoutFilter<'a> {
	///
	pub fn new(
		repo: &'a mut gix::Repository,
		limit: usize,
	) -> Result<Self> {
		let head = repo.head()?.peel_to_commit()?.id;
		Self::from_tips(
			repo,
			&Repository::open(repo.git_dir())?,
			limit,
			vec![head.into()],
		)
	}

	pub(crate) fn from_tips(
		repo: &'a mut gix::Repository,
		objects: &Repository,
		limit: usize,
		tips: Vec<CommitId>,
	) -> Result<Self> {
		let shallow = repo.is_shallow();
		let graph = if shallow {
			None
		} else {
			repo.commit_graph_if_enabled().ok().flatten()
		};
		let walk = if let Some(graph) = graph {
			repo.object_cache_size_if_unset(2 * 1024 * 1024);
			let walk = topo::Builder::new(&*repo)
				.with_tips(tips)
				.sorting(topo::Sorting::TopoOrder)
				.with_commit_graph(Some(graph))
				.build()
				.map_err(|e| crate::Error::Generic(e.to_string()))?;
			Walk::Indexed(Box::new(walk))
		} else {
			let cache =
				if shallow { None } else { Cache::open(objects) };
			Walk::Unindexed(Unindexed::new(
				objects,
				tips,
				cache.as_ref(),
			)?)
		};
		Ok(Self {
			walk,
			limit,
			visited: 0,
		})
	}

	///
	pub const fn visited(&self) -> usize {
		self.visited
	}

	/// Reads up to `limit` commits and their parents in topological order.
	pub fn read(
		&mut self,
		out: &mut Vec<WalkEntry>,
	) -> Result<usize> {
		let before = out.len();
		match &mut self.walk {
			Walk::Unindexed(walk) => {
				out.extend(walk.take(self.limit));
			}
			Walk::Indexed(walk) => {
				for item in walk.take(self.limit) {
					let info = item.map_err(|e| {
						crate::Error::Generic(e.to_string())
					})?;
					out.push((
						info.id.into(),
						info.parent_ids
							.into_iter()
							.map(Into::into)
							.collect(),
					));
				}
			}
		}
		let count = out.len() - before;
		self.visited += count;

		Ok(count)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::error::Result;
	use crate::sync::commit_filter::{SearchFields, SearchOptions};
	use crate::sync::repository::gix_repo;
	use crate::sync::tests::write_commit_file;
	use crate::sync::{
		commit, get_commits_info, stage_add_file,
		tests::repo_init_empty,
	};
	use crate::sync::{
		diff_contains_file, filter_commit_by_search, LogFilterSearch,
		LogFilterSearchOptions, RepoPath,
	};
	use pretty_assertions::assert_eq;
	use std::{fs::File, io::Write, path::Path};

	#[test]
	fn test_limit() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		commit(repo_path, "commit1").unwrap();
		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let oid2 = commit(repo_path, "commit2").unwrap();

		let mut entries = Vec::new();
		let mut walk = LogWalker::new(&repo, 1)?;
		walk.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 1);
		assert_eq!(entries[0].0, oid2);

		Ok(())
	}

	#[test]
	fn test_logwalker() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		commit(repo_path, "commit1").unwrap();
		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let oid2 = commit(repo_path, "commit2").unwrap();

		let mut entries = Vec::new();
		let mut walk = LogWalker::new(&repo, 100)?;
		walk.read(&mut entries).unwrap();

		let ids: Vec<CommitId> =
			entries.iter().map(|(id, _)| *id).collect();
		let info = get_commits_info(repo_path, &ids, 50).unwrap();
		dbg!(&info);

		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].0, oid2);

		let mut entries = Vec::new();
		walk.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 0);

		Ok(())
	}

	#[test]
	fn unindexed_matches_topo_order_across_merge_batches(
	) -> Result<()> {
		let (dir, objects) = crate::sync::tests::repo_init()?;
		let root = objects.head()?.peel_to_commit()?;
		let tree = root.tree()?;
		let commit = |name, time, parents: &[&Commit<'_>]| {
			let sig = git2::Signature::new(
				"name",
				"email",
				&git2::Time::new(time, 0),
			)?;
			let oid = objects
				.commit(None, &sig, &sig, name, &tree, parents)?;
			objects.find_commit(oid)
		};
		let left = commit("left", 40, &[&root])?;
		let right = commit("right", 50, &[&root])?;
		let side = commit("side", 60, &[&root])?;
		let merge = commit("merge", 30, &[&left, &right, &side])?;
		let topic = commit("unmerged", 20, &[&right])?;
		let tips: Vec<CommitId> = [&topic, &root, &merge, &left]
			.into_iter()
			.map(|c| c.id().into())
			.collect();
		let mut repo = gix_repo(&RepoPath::Path(dir.path().into()))?;
		let expected: Vec<WalkEntry> = topo::Builder::new(&repo)
			.with_tips(tips.iter().copied())
			.sorting(topo::Sorting::TopoOrder)
			.build()
			.expect("reference walk")
			.map(|item| {
				let info = item.expect("commit");
				(
					info.id.into(),
					info.parent_ids
						.into_iter()
						.map(Into::into)
						.collect(),
				)
			})
			.collect();
		let mut walker = LogWalkerWithoutFilter::from_tips(
			&mut repo, &objects, 2, tips,
		)?;
		let mut actual = Vec::new();
		while walker.read(&mut actual)? != 0 {}
		assert_eq!(walker.visited(), 6);
		assert_eq!(actual, expected);
		Ok(())
	}

	#[test]
	fn shallow_boundary_is_a_root_even_with_a_reachable_parent(
	) -> Result<()> {
		let (dir, repo) = repo_init_empty()?;
		let root = write_commit_file(&repo, "a", "1", "root");
		let boundary = write_commit_file(&repo, "a", "2", "shallow");
		let tip = write_commit_file(&repo, "a", "3", "tip");
		std::fs::write(
			repo.path().join("shallow"),
			format!("{boundary}\n"),
		)?;
		let mut repo = gix_repo(&RepoPath::Path(dir.path().into()))?;
		let objects = Repository::open(repo.git_dir())?;
		let mut walker = LogWalkerWithoutFilter::from_tips(
			&mut repo,
			&objects,
			1,
			vec![tip, root],
		)?;
		let mut entries = Vec::new();
		while walker.read(&mut entries)? != 0 {}
		assert_eq!(entries.len(), 3);
		let parents = |id| {
			entries
				.iter()
				.find(|(oid, _)| *oid == id)
				.expect("walked")
				.1
				.as_slice()
		};
		assert_eq!(parents(tip), &[boundary]);
		assert!(parents(boundary).is_empty());
		assert!(parents(root).is_empty());
		Ok(())
	}

	#[test]
	fn test_logwalker_without_filter() -> Result<()> {
		let file_path = Path::new("foo");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		commit(repo_path, "commit1").unwrap();
		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(repo_path, file_path).unwrap();
		let oid2 = commit(repo_path, "commit2").unwrap();

		let mut repo: gix::Repository = gix_repo(repo_path)?;
		let mut walk = LogWalkerWithoutFilter::new(&mut repo, 100)?;
		let mut entries = Vec::new();
		assert!(matches!(walk.read(&mut entries), Ok(2)));

		let ids: Vec<CommitId> =
			entries.iter().map(|(id, _)| *id).collect();
		let info = get_commits_info(repo_path, &ids, 50).unwrap();
		dbg!(&info);

		assert_eq!(entries.len(), 2);
		assert_eq!(entries[0].0, oid2);

		let mut entries = Vec::new();
		assert!(matches!(walk.read(&mut entries), Ok(0)));

		assert_eq!(entries.len(), 0);

		Ok(())
	}

	#[test]
	fn test_logwalker_with_filter() -> Result<()> {
		let file_path = Path::new("foo");
		let second_file_path = Path::new("baz");
		let (_td, repo) = repo_init_empty().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: RepoPath =
			root.as_os_str().to_str().unwrap().into();

		File::create(root.join(file_path))?.write_all(b"a")?;
		stage_add_file(&repo_path, file_path).unwrap();

		let _first_commit_id = commit(&repo_path, "commit1").unwrap();

		File::create(root.join(second_file_path))?.write_all(b"a")?;
		stage_add_file(&repo_path, second_file_path).unwrap();

		let second_commit_id = commit(&repo_path, "commit2").unwrap();

		File::create(root.join(file_path))?.write_all(b"b")?;
		stage_add_file(&repo_path, file_path).unwrap();

		let _third_commit_id = commit(&repo_path, "commit3").unwrap();

		let diff_contains_baz = diff_contains_file("baz".into());

		let mut entries = Vec::new();
		let mut walker = LogWalker::new(&repo, 100)?
			.filter(Some(diff_contains_baz));
		walker.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 1);
		assert_eq!(entries[0].0, second_commit_id);

		let mut entries = Vec::new();
		walker.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 0);

		let diff_contains_bar = diff_contains_file("bar".into());

		let mut entries = Vec::new();
		let mut walker = LogWalker::new(&repo, 100)?
			.filter(Some(diff_contains_bar));
		walker.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 0);

		Ok(())
	}

	#[test]
	fn test_logwalker_with_filter_search() {
		let (_td, repo) = repo_init_empty().unwrap();

		write_commit_file(&repo, "foo", "a", "commit1");
		let second_commit_id = write_commit_file(
			&repo,
			"baz",
			"a",
			"my commit msg (#2)",
		);
		write_commit_file(&repo, "foo", "b", "commit3");

		let log_filter = filter_commit_by_search(
			LogFilterSearch::new(LogFilterSearchOptions {
				fields: SearchFields::MESSAGE_SUMMARY,
				options: SearchOptions::FUZZY_SEARCH,
				search_pattern: String::from("my msg"),
			}),
		);

		let mut entries = Vec::new();
		let mut walker = LogWalker::new(&repo, 100)
			.unwrap()
			.filter(Some(log_filter));
		walker.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 1);
		assert_eq!(entries[0].0, second_commit_id);

		let log_filter = filter_commit_by_search(
			LogFilterSearch::new(LogFilterSearchOptions {
				fields: SearchFields::FILENAMES,
				options: SearchOptions::FUZZY_SEARCH,
				search_pattern: String::from("fo"),
			}),
		);

		let mut entries = Vec::new();
		let mut walker = LogWalker::new(&repo, 100)
			.unwrap()
			.filter(Some(log_filter));
		walker.read(&mut entries).unwrap();

		assert_eq!(entries.len(), 2);
	}
}
