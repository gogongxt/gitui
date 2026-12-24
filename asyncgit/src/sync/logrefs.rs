use super::{CommitId, Head, Tag, Tags};
use crate::error::Result;
use git2::Repository;
use std::collections::{BTreeMap, HashSet};

/// The walk roots and their decorations, read together off the UI thread.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LogRefs {
	/// The checked-out branch or detached HEAD, not necessarily the newest tip.
	pub head: Option<Head>,
	/// Local branch names by commit.
	pub local: BTreeMap<CommitId, Vec<String>>,
	/// Remote-tracking names by commit.
	pub remote: BTreeMap<CommitId, Vec<String>>,
	/// Other commit references such as refs/stash and refs/notes/commits.
	pub other: BTreeMap<CommitId, Vec<String>>,
	/// Lightweight and annotated tags peeled to their commits.
	pub tags: Tags,
	// Unpeeled IDs also detect edits to annotated tags on the same commit.
	targets: BTreeMap<Box<[u8]>, git2::Oid>,
	// Deepening a clone can change reachable history without moving any tip.
	shallow_modified: Option<std::time::SystemTime>,
}

impl LogRefs {
	pub(crate) fn read_changed(
		repo: &Repository,
		previous: Option<&Self>,
	) -> Result<Option<Self>> {
		let mut refs = Self {
			shallow_modified: repo
				.commondir()
				.join("shallow")
				.metadata()
				.and_then(|m| m.modified())
				.ok(),
			..Self::default()
		};
		if let Ok(head) = repo.head() {
			refs.head = head.target().map(|id| Head {
				id: id.into(),
				name: String::from_utf8_lossy(head.name_bytes())
					.into_owned(),
			});
		}
		for reference in repo.references()?.flatten() {
			let Some(name) =
				reference.name_bytes().strip_prefix(b"refs/")
			else {
				continue;
			};
			if reference.symbolic_target_bytes().is_some()
				&& name.starts_with(b"remotes/")
				&& name.ends_with(b"/HEAD")
			{
				continue;
			}
			let target = reference
				.target()
				.or_else(|| reference.resolve().ok()?.target());
			if let Some(id) = target {
				refs.targets.insert(name.into(), id);
			}
		}
		if previous.is_some_and(|old| {
			old.head == refs.head
				&& old.shallow_modified == refs.shallow_modified
				&& old.targets == refs.targets
		}) {
			return Ok(None);
		}
		for (name, &target) in &refs.targets {
			let name = String::from_utf8_lossy(name);
			let Ok(object) = repo.find_object(target, None) else {
				log::warn!(
					"Skipping missing ref target: {name} ({target})"
				);
				continue;
			};
			// Tags may also point at blobs and trees, which have no history.
			let Ok(commit) = object.peel_to_commit() else {
				continue;
			};
			let id = CommitId::from(commit.id());
			if let Some(name) = name.strip_prefix("tags/") {
				let annotation = object
					.as_tag()
					.and_then(|tag| tag.message_bytes())
					.map(|m| String::from_utf8_lossy(m).into_owned());
				refs.tags.entry(id).or_default().push(Tag {
					name: name.into(),
					annotation,
				});
				continue;
			}
			let (map, short) = if let Some(local) =
				name.strip_prefix("heads/")
			{
				(&mut refs.local, local)
			} else if let Some(remote) = name.strip_prefix("remotes/")
			{
				(&mut refs.remote, remote)
			} else {
				(&mut refs.other, name.as_ref())
			};
			map.entry(id).or_default().push(short.into());
		}
		Ok(Some(refs))
	}

	/// Multiple refs on the same commit must not seed the topo queue twice.
	pub(crate) fn tips(&self) -> Vec<CommitId> {
		let mut seen = HashSet::new();
		self.head
			.iter()
			.map(|h| h.id)
			.chain(self.local.keys().copied())
			.chain(self.remote.keys().copied())
			.chain(self.tags.keys().copied())
			.chain(self.other.keys().copied())
			.filter(|id| seen.insert(*id))
			.collect()
	}
}
