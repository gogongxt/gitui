use crate::error::Result;
use git2::{Oid, Reference, Repository};
use rayon::prelude::*;
use std::{collections::BTreeMap, fs, path::Path};

type Targets = BTreeMap<Box<[u8]>, Oid>;
const PARALLEL_THRESHOLD: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
	Log,
	Remotes,
}

impl Scope {
	const fn prefix(self) -> &'static str {
		match self {
			Self::Log => "refs/",
			Self::Remotes => "refs/remotes/",
		}
	}

	pub(super) fn read(self, repo: &Repository) -> Result<Targets> {
		if let Some(targets) = self.parallel(repo) {
			return Ok(targets);
		}
		self.serial(repo)
	}

	fn serial(self, repo: &Repository) -> Result<Targets> {
		let iter = match self {
			Self::Log => repo.references()?,
			Self::Remotes => {
				repo.references_glob("refs/remotes/*")?
			}
		};
		Ok(iter.flatten().filter_map(|r| self.resolve(&r)).collect())
	}

	fn resolve(self, r: &Reference<'_>) -> Option<(Box<[u8]>, Oid)> {
		let name =
			r.name_bytes().strip_prefix(self.prefix().as_bytes())?;
		if self == Self::Log
			&& r.symbolic_target_bytes().is_some()
			&& name.starts_with(b"remotes/")
			&& name.ends_with(b"/HEAD")
		{
			return None;
		}
		let target =
			r.target().or_else(|| r.resolve().ok()?.target())?;
		Some((name.into(), target))
	}

	// libgit2's iterator opens every loose ref serially, even in
	// names-only mode. Use independent handles for large file stores;
	// defer worktree overlays and unusual layouts to the native iterator.
	fn parallel(self, repo: &Repository) -> Option<Targets> {
		if repo.is_worktree() || repo.namespace().ok()?.is_some() {
			return None;
		}
		let dir = repo.path();
		let names = loose_names(dir, self.prefix())?;
		if names.len() < PARALLEL_THRESHOLD {
			return None;
		}
		let store = gix::open(dir).ok()?.refs;
		let mut targets = Targets::new();
		if let Some(packed) = store.open_packed_buffer().ok()? {
			for item in packed.iter().ok()? {
				let r = item.ok()?;
				let full: &[u8] = r.name.as_bstr().as_ref();
				if let Some(name) =
					full.strip_prefix(self.prefix().as_bytes())
				{
					targets.insert(
						name.into(),
						Oid::from_bytes(r.target().as_bytes())
							.ok()?,
					);
				}
			}
		}
		// Even an ignored symbolic alias shadows a packed ref.
		if !targets.is_empty() {
			for name in &names {
				targets.remove(
					name.strip_prefix(self.prefix())?.as_bytes(),
				);
			}
		}
		let workers = rayon::current_num_threads().min(8);
		let batches: Option<Vec<_>> = names
			.par_chunks(names.len().div_ceil(workers))
			.map(|chunk| {
				let reader = Repository::open(dir).ok()?;
				let mut batch = Vec::with_capacity(chunk.len());
				for name in chunk {
					let r = reader.find_reference(name).ok()?;
					if let Some(target) = self.resolve(&r) {
						batch.push(target);
					}
				}
				Some(batch)
			})
			.collect();
		targets.extend(batches?.into_iter().flatten());
		Some(targets)
	}
}

#[allow(
	clippy::filetype_is_file,
	reason = "Only regular loose ref files are eligible for parallel reads"
)]
fn loose_names(dir: &Path, prefix: &str) -> Option<Vec<String>> {
	let mut pending = vec![prefix.to_owned()];
	let mut names = Vec::new();
	while let Some(base) = pending.pop() {
		for entry in fs::read_dir(dir.join(&base)).ok()? {
			let entry = entry.ok()?;
			let component = entry.file_name().into_string().ok()?;
			let name = format!("{base}{component}");
			let kind = entry.file_type().ok()?;
			if kind.is_dir() {
				pending.push(format!("{name}/"));
			} else if kind.is_file() {
				if !name.as_bytes().ends_with(b".lock") {
					names.push(name);
				}
			} else {
				return None;
			}
		}
	}
	Some(names)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::tests::{repo_init, write_commit_file};

	#[test]
	fn parallel_matches_native_for_packed_loose_and_symbolic_refs(
	) -> Result<()> {
		let (_dir, repo) = repo_init()?;
		let old = repo.head()?.peel_to_commit()?.id();
		let new = write_commit_file(&repo, "file", "v2", "new");
		fs::write(repo.path().join("packed-refs"), format!(
			"{old} refs/remotes/origin/HEAD\n{old} refs/remotes/origin/feature/0\n{old} refs/remotes/origin/packed\n{old} refs/tags/v1\n"
		))?;
		let dir = repo.path().join("refs/remotes/origin/feature");
		fs::create_dir_all(&dir)?;
		for i in 0..PARALLEL_THRESHOLD {
			fs::write(dir.join(i.to_string()), format!("{new}\n"))?;
		}
		fs::write(dir.join("pending.lock"), "in progress")?;
		repo.reference_symbolic(
			"refs/remotes/origin/HEAD",
			"refs/remotes/origin/feature/0",
			true,
			"alias",
		)?;
		for scope in [Scope::Log, Scope::Remotes] {
			let serial = scope.serial(&repo)?;
			assert_eq!(scope.parallel(&repo).as_ref(), Some(&serial));
		}
		let remotes = Scope::Remotes.read(&repo)?;
		assert_eq!(
			remotes[b"origin/feature/0".as_slice()],
			new.into()
		);
		assert_eq!(remotes[b"origin/packed".as_slice()], old);
		assert_eq!(remotes[b"origin/HEAD".as_slice()], new.into());
		assert!(!Scope::Log
			.read(&repo)?
			.contains_key(b"remotes/origin/HEAD".as_slice()));
		Ok(())
	}
}
