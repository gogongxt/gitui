use super::{CommitId, SharedCommitFilterFn};
use crate::error::Result;
use git2::{Commit, Oid, Repository};
use gix::{
	objs::{self, WriteTo},
	traverse::commit::{topo, Topo},
};
use smallvec::SmallVec;
use std::{
	cmp::Ordering,
	collections::{BinaryHeap, HashSet},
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
	visited: HashSet<Oid>,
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
		if self.visited.insert(c.id()) {
			self.commits.push(TimeOrderedCommit(c));
		}
	}
}

// The topo iterator reads raw commits. Present shallow boundaries as roots
// without changing the stored objects, even when a parent exists via another ref.
struct WalkObjects<'a> {
	repo: &'a gix::Repository,
	shallow: Option<gix::shallow::Commits>,
}

impl objs::Find for WalkObjects<'_> {
	fn try_find<'a>(
		&self,
		id: &gix::oid,
		buffer: &'a mut Vec<u8>,
	) -> std::result::Result<Option<objs::Data<'a>>, objs::find::Error>
	{
		if !self.shallow.as_ref().is_some_and(|ids| {
			ids.binary_search(&id.to_owned()).is_ok()
		}) {
			return self.repo.try_find(id, buffer);
		}
		let Some(object) = self.repo.try_find_object(id)? else {
			return Ok(None);
		};
		let object_hash = self.repo.object_hash();
		let mut commit =
			objs::CommitRef::from_bytes(&object.data, object_hash)?;
		commit.parents.clear();
		buffer.clear();
		commit.write_to(buffer)?;
		Ok(Some(objs::Data {
			kind: object.kind,
			object_hash,
			data: buffer,
		}))
	}
}

/// Traverses all supplied tips in topological order, carrying parent IDs for the graph.
pub struct LogWalkerWithoutFilter<'a> {
	walk: Topo<WalkObjects<'a>, fn(&gix::oid) -> bool>,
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
		Self::from_tips(repo, limit, vec![head.into()])
	}

	pub(crate) fn from_tips(
		repo: &'a mut gix::Repository,
		limit: usize,
		tips: Vec<CommitId>,
	) -> Result<Self> {
		repo.object_cache_size_if_unset(2_usize.pow(14));
		let shallow = repo
			.shallow_commits()
			.map_err(|e| crate::Error::Generic(e.to_string()))?;
		let graph = if shallow.is_none() {
			repo.commit_graph_if_enabled().ok().flatten()
		} else {
			None
		};
		let walk = topo::Builder::new(WalkObjects { repo, shallow })
			.with_tips(tips)
			.sorting(topo::Sorting::TopoOrder)
			.with_commit_graph(graph)
			.build()
			.map_err(|e| crate::Error::Generic(e.to_string()))?;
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
		let mut count = 0_usize;

		for item in self.walk.by_ref().take(self.limit) {
			let info = item
				.map_err(|e| crate::Error::Generic(e.to_string()))?;
			out.push((
				info.id.into(),
				info.parent_ids.into_iter().map(Into::into).collect(),
			));
			count += 1;
		}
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
		let mut walker = LogWalkerWithoutFilter::from_tips(
			&mut repo,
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
