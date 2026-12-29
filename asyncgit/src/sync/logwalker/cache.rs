use super::{CommitId, Node};
use git2::{ObjectFormat, Oid, Repository};
use smallvec::SmallVec;
use std::{
	collections::HashMap,
	fs::{self, File},
	io::{self, Read, Write},
	path::PathBuf,
};
use tempfile::NamedTempFile;

const MIN_COMMITS: usize = 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024;

type Parents = SmallVec<[CommitId; 1]>;
type Links = HashMap<CommitId, Parents, foldhash::fast::RandomState>;

// Only parent links are immutable. Ref targets, tip order, reachability,
// decorations and mailmapped display text must come from the live repo.
pub(super) struct Cache {
	path: PathBuf,
	width: usize,
}

impl Cache {
	pub(super) fn open(repo: &Repository) -> Option<Self> {
		let grafts = repo.commondir().join("info/grafts");
		if std::env::var("GITUI_LOG_CACHE").as_deref() == Ok("0")
			|| repo.is_shallow()
			|| grafts.try_exists().ok()?
		{
			return None;
		}
		let format = repo.object_format();
		let key = crate::hash(&(repo.commondir(), format.str()));
		let path = dirs::cache_dir()?
			.join("gitui/log")
			.join(format!("{key:016x}.v1"));
		let width = match format {
			ObjectFormat::Sha1 => 20,
			ObjectFormat::Sha256 => 32,
			_ => return None,
		};
		Some(Self { path, width })
	}

	pub(super) fn load(&self) -> Option<Links> {
		let mut file = File::open(&self.path).ok()?;
		let len =
			usize::try_from(file.metadata().ok()?.len()).ok()?;
		if len > MAX_BYTES {
			return None;
		}
		let mut buf = vec![0; len];
		file.read_exact(&mut buf).ok()?;
		self.decode(&buf)
	}

	// v1: checksum, then (raw ID, little-endian u16 count, parent IDs).
	fn decode(&self, bytes: &[u8]) -> Option<Links> {
		let (checksum, mut data) = bytes.split_first_chunk::<8>()?;
		if u64::from_le_bytes(*checksum) != crate::hash(data) {
			return None;
		}
		let mut links = Links::with_capacity_and_hasher(
			data.len() / (2 * self.width + 2),
			foldhash::fast::RandomState::default(),
		);
		while !data.is_empty() {
			let (raw, rest) = data.split_at_checked(self.width)?;
			let id = Oid::from_bytes(raw).ok()?.into();
			let (count, rest) = rest.split_first_chunk::<2>()?;
			let count = usize::from(u16::from_le_bytes(*count));
			let (raw, rest) =
				rest.split_at_checked(count * self.width)?;
			let parents = raw
				.chunks_exact(self.width)
				.map(|p| Oid::from_bytes(p).ok().map(CommitId::from))
				.collect::<Option<Parents>>()?;
			if links.insert(id, parents).is_some() {
				return None;
			}
			data = rest;
		}
		Some(links)
	}

	pub(super) fn save(&self, nodes: &[Node]) -> io::Result<()> {
		if nodes.len() < MIN_COMMITS
			|| nodes.len() > MAX_BYTES / (self.width + 2)
		{
			return Ok(());
		}
		let mut bytes = Vec::with_capacity(
			(nodes.len() * (2 * self.width + 2)).min(MAX_BYTES),
		);
		for node in nodes {
			let Ok(count) = u16::try_from(node.parents.len()) else {
				return Ok(());
			};
			let record = 2 + self.width * (node.parents.len() + 1);
			if bytes.len() + record > MAX_BYTES - size_of::<u64>() {
				return Ok(());
			}
			bytes.extend_from_slice(node.id.get_oid().as_bytes());
			bytes.extend_from_slice(&count.to_le_bytes());
			for &p in &node.parents {
				bytes.extend_from_slice(
					nodes[p].id.get_oid().as_bytes(),
				);
			}
		}
		let Some(dir) = self.path.parent() else {
			return Ok(());
		};
		fs::create_dir_all(dir)?;
		let mut tmp = NamedTempFile::new_in(dir)?;
		tmp.write_all(&crate::hash(&bytes[..]).to_le_bytes())?;
		tmp.write_all(&bytes)?;
		tmp.persist(&self.path)?;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{
		sync::{logwalker::Unindexed, tests::repo_init},
		Result,
	};
	use smallvec::smallvec;

	fn read_links(cache: &Cache) -> io::Result<Links> {
		cache.load().ok_or_else(|| {
			io::Error::other("missing or invalid parent cache")
		})
	}

	#[test]
	fn both_id_widths_preserve_parent_order_and_reject_damage(
	) -> Result<()> {
		let dir = tempfile::tempdir()?;
		for width in [20, 32] {
			let cache = Cache {
				path: dir.path().join("links"),
				width,
			};
			let mut nodes = Vec::new();
			for i in 0..MIN_COMMITS {
				let mut bytes = vec![0; width];
				bytes[..8].copy_from_slice(
					&u64::try_from(i)?.to_le_bytes(),
				);
				nodes.push(Node {
					id: Oid::from_bytes(&bytes)?.into(),
					..Node::default()
				});
			}
			nodes[0].parents = smallvec![3, 1, 2];
			cache.save(&nodes)?;
			let links = read_links(&cache)?;
			assert_eq!(
				links[&nodes[0].id].as_slice(),
				&[nodes[3].id, nodes[1].id, nodes[2].id]
			);
			assert!(links[&nodes[1].id].is_empty());
			let mut bytes = fs::read(&cache.path)?;
			bytes[10] ^= 1;
			assert!(cache.decode(&bytes).is_none());
			bytes.pop();
			let checksum = crate::hash(&bytes[8..]);
			bytes[..8].copy_from_slice(&checksum.to_le_bytes());
			assert!(cache.decode(&bytes).is_none());
		}
		Ok(())
	}

	#[test]
	fn skip_small_histories_and_oversized_cache_files() -> Result<()>
	{
		let dir = tempfile::tempdir()?;
		let cache = Cache {
			path: dir.path().join("links"),
			width: 20,
		};
		cache.save(&[Node::default()])?;
		assert!(!cache.path.exists());
		File::create(&cache.path)?.set_len(MAX_BYTES as u64 + 1)?;
		assert!(cache.load().is_none());
		Ok(())
	}

	#[test]
	fn grafted_and_shallow_parents_are_not_cacheable() -> Result<()> {
		let (_dir, repo) = repo_init()?;
		let head = repo.head()?.peel_to_commit()?.id();
		let grafts = repo.commondir().join("info/grafts");
		fs::write(&grafts, format!("{head}\n"))?;
		assert!(Cache::open(&repo).is_none());
		fs::remove_file(grafts)?;
		fs::write(repo.path().join("shallow"), format!("{head}\n"))?;
		let shallow = Repository::open(repo.path())?;
		assert!(Cache::open(&shallow).is_none());
		Ok(())
	}

	#[test]
	fn warm_walk_follows_only_live_tips_and_recovers_from_bad_cache(
	) -> Result<()> {
		let (dir, repo) = repo_init()?;
		let root = repo.head()?.peel_to_commit()?;
		let tree = root.tree()?;
		let sig = repo.signature()?;
		let commit = |name, parents: &[&git2::Commit<'_>]| {
			let id =
				repo.commit(None, &sig, &sig, name, &tree, parents)?;
			repo.find_commit(id)
		};
		let mut tip = root.clone();
		for _ in 1..MIN_COMMITS {
			tip = commit("main", &[&tip])?;
		}
		let side = commit("side", &[&root])?;
		let merge = commit("merge", &[&tip, &side])?;
		let removed = commit("deleted", &[&root])?;
		let cache = Cache {
			path: dir.path().join("links"),
			width: 20,
		};
		let walk = |tips: &[&git2::Commit<'_>],
		            cache: Option<&Cache>| {
			let ids =
				tips.iter().map(|tip| tip.id().into()).collect();
			Unindexed::new(&repo, ids, cache)
				.map(Iterator::collect::<Vec<_>>)
		};
		let original = [&tip, &removed];
		let first = walk(&original, Some(&cache))?;
		assert_eq!(walk(&original, Some(&cache))?, first);
		assert_eq!(read_links(&cache)?.len(), MIN_COMMITS + 1);
		let updated = [&merge];
		let expected = walk(&updated, None)?;
		assert_eq!(walk(&updated, Some(&cache))?, expected);
		let links = read_links(&cache)?;
		assert!(!links.contains_key(&removed.id().into()));
		assert_eq!(
			links[&merge.id().into()].as_slice(),
			&[tip.id().into(), side.id().into()]
		);
		fs::write(&cache.path, b"incomplete")?;
		assert_eq!(walk(&updated, Some(&cache))?, expected);
		assert_eq!(cache.load(), Some(links));
		let blocked = Cache {
			path: cache.path.join("child"),
			width: 20,
		};
		assert_eq!(walk(&updated, Some(&blocked))?, expected);
		Ok(())
	}
}
