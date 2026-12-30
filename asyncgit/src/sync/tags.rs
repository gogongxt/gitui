use super::{
	commits_info::{author_name, get_message},
	CommitId, RepoPath,
};
use crate::{
	error::{Error, Result},
	sync::{gix_repo, repository::repo},
};
use scopetime::scope_time;
use std::collections::BTreeMap;

///
#[derive(Clone, Hash, PartialEq, Eq, Debug)]
pub struct Tag {
	/// tag name
	pub name: String,
	/// tag annotation
	pub annotation: Option<String>,
}

impl Tag {
	///
	pub fn new(name: &str) -> Self {
		Self {
			name: name.into(),
			annotation: None,
		}
	}
}

/// all tags pointing to a single commit
pub type CommitTags = Vec<Tag>;
/// hashmap of tag target commit hash to tag names
pub type Tags = BTreeMap<CommitId, CommitTags>;

///
pub struct TagWithMetadata {
	///
	pub name: String,
	///
	pub author: String,
	///
	pub time: i64,
	///
	pub message: String,
	///
	pub commit_id: CommitId,
	///
	pub annotation: Option<String>,
}

static MAX_MESSAGE_WIDTH: usize = 100;

/// returns `Tags` type filled with all tags found in repo
pub fn get_tags(repo_path: &RepoPath) -> Result<Tags> {
	scope_time!("get_tags");

	let mut res = Tags::new();
	let mut adder = |key, value: Tag| {
		if let Some(key) = res.get_mut(&key) {
			key.push(value);
		} else {
			res.insert(key, vec![value]);
		}
	};

	let repo: gix::Repository = gix_repo(repo_path)?;
	let platform = repo.references()?;
	for mut reference in (platform.tags()?).flatten() {
		let commit = reference.peel_to_commit();
		let tag = reference.peel_to_tag();

		if let Ok(commit) = commit {
			let tag_ref = tag.as_ref().map(gix::Tag::decode);

			let name = match tag_ref {
				Ok(Ok(tag)) => tag.name.to_string(),
				_ => reference.name().shorten().to_string(),
			};
			let annotation = match tag_ref {
				Ok(Ok(tag)) => Some(tag.message.to_string()),
				_ => None,
			};

			adder(commit.into(), Tag { name, annotation });
		}
	}

	Ok(res)
}

///
pub fn get_tags_with_metadata(
	repo_path: &RepoPath,
) -> Result<Vec<TagWithMetadata>> {
	scope_time!("get_tags_with_metadata");

	let repo = repo(repo_path)?;
	let mailmap = repo.mailmap()?;
	let mut tags = Vec::new();
	for reference in repo.references_glob("refs/tags/*")?.flatten() {
		let Some(name) = reference
			.name()
			.ok()
			.and_then(|name| name.strip_prefix("refs/tags/"))
		else {
			continue;
		};
		let Some(id) =
			reference.resolve().ok().and_then(|r| r.target())
		else {
			continue;
		};
		let Ok(object) = repo.find_object(id, None) else {
			continue;
		};
		let Ok(commit) = object.peel_to_commit() else {
			continue;
		};
		let tag = object.as_tag();
		let annotation = tag
			.and_then(|t| t.message_bytes())
			.map(|msg| String::from_utf8_lossy(msg).into_owned());
		let date = tag
			.and_then(git2::Tag::tagger)
			.map(|sig| sig.when().seconds());
		tags.push(TagWithMetadata {
			name: name.to_owned(),
			annotation,
			author: author_name(&commit, &mailmap),
			// Git's creatordate uses the tagger for annotated tags.
			time: date.unwrap_or_else(|| commit.time().seconds()),
			message: get_message(&commit, Some(MAX_MESSAGE_WIDTH)),
			commit_id: commit.id().into(),
		});
	}
	tags.sort_unstable_by(|a, b| {
		b.time.cmp(&a.time).then_with(|| a.name.cmp(&b.name))
	});
	Ok(tags)
}

/// Detach only at the exact commit the user previewed, even if a
/// same-named branch exists or another process has moved the tag.
pub fn checkout_tag(
	repo_path: &RepoPath,
	name: &str,
	expected: CommitId,
) -> Result<()> {
	let repo = repo(repo_path)?;
	let target = repo
		.find_reference(&format!("refs/tags/{name}"))?
		.peel_to_commit()?;
	if target.id() != expected.get_oid() {
		return Err(Error::Generic(
			"Tag changed. Reopen Tags to refresh.".into(),
		));
	}
	if repo.state() != git2::RepositoryState::Clean
		|| !repo
			.statuses(Some(
				git2::StatusOptions::new().include_ignored(false),
			))?
			.is_empty()
	{
		return Err(Error::UncommittedChanges);
	}
	repo.checkout_tree(
		target.as_object(),
		Some(
			git2::build::CheckoutBuilder::new()
				.safe()
				.overwrite_ignored(false),
		),
	)?;
	repo.set_head_detached(target.id())?;
	Ok(())
}

///
pub fn delete_tag(
	repo_path: &RepoPath,
	tag_name: &str,
) -> Result<()> {
	scope_time!("delete_tag");

	let repo = repo(repo_path)?;
	repo.tag_delete(tag_name)?;

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::sync::tests::{repo_init, write_commit_file};
	use git2::ObjectType;

	#[test]
	fn tags_sort_by_creator_not_target() -> Result<()> {
		let (dir, repo) = repo_init()?;
		let path = dir.path().to_owned().into();
		let old = repo.head()?.peel_to_commit()?;
		let new = write_commit_file(&repo, "a", "new", "next");
		let tip = repo.head()?.peel_to_commit()?;
		let time = tip.time().seconds() + 100;
		let sig = git2::Signature::new(
			"tagger",
			"tagger@example.com",
			&git2::Time::new(time, 0),
		)?;
		repo.tag(
			"release/中文",
			old.as_object(),
			&sig,
			"notes",
			false,
		)?;
		repo.tag_lightweight("current", tip.as_object(), false)?;
		repo.tag_lightweight("other", tip.as_object(), false)?;
		repo.tag_lightweight(
			"not-a-commit",
			tip.tree()?.as_object(),
			false,
		)?;
		let tags = get_tags_with_metadata(&path)?;
		assert_eq!(tags.len(), 3);
		assert_eq!(tags[0].name, "release/中文");
		assert_eq!(tags[0].annotation.as_deref(), Some("notes"));
		assert_eq!(tags[0].time, time);
		assert_eq!(tags[0].commit_id, old.id().into());
		assert_eq!(tags[1].name, "current");
		assert_eq!(tags[1].annotation, None);
		assert_eq!(tags[1].time, tip.time().seconds());
		assert_eq!(tags[1].commit_id, new);
		assert_eq!(tags[2].name, "other");
		Ok(())
	}

	#[test]
	fn checkout_tag_detaches_at_the_previewed_commit() -> Result<()> {
		let (dir, repo) = repo_init()?;
		let path = dir.path().to_owned().into();
		let old = repo.head()?.peel_to_commit()?;
		repo.tag(
			"v1",
			old.as_object(),
			&repo.signature()?,
			"notes",
			false,
		)?;
		let new = write_commit_file(&repo, "a", "new", "next");
		repo.branch("v1", &repo.head()?.peel_to_commit()?, false)?;
		assert!(checkout_tag(&path, "v1", new).is_err());
		assert!(!repo.head_detached()?);
		assert_eq!(repo.head()?.target(), Some(new.into()));
		assert_eq!(std::fs::read(dir.path().join("a"))?, b"new");
		checkout_tag(&path, "v1", old.id().into())?;
		assert!(repo.head_detached()?);
		assert_eq!(repo.head()?.target(), Some(old.id()));
		assert!(!dir.path().join("a").exists());
		Ok(())
	}

	#[test]
	fn checkout_tag_preserves_local_changes() -> Result<()> {
		let (dir, repo) = repo_init()?;
		let path = dir.path().to_owned().into();
		let old = repo.head()?.peel_to_commit()?;
		repo.tag_lightweight("v1", old.as_object(), false)?;
		let new = write_commit_file(&repo, "a", "tracked", "next");
		let file = dir.path().join("a");
		std::fs::write(&file, "edit")?;
		for staged in [false, true] {
			if staged {
				crate::sync::stage_add_file(&path, "a".as_ref())?;
			}
			assert!(matches!(
				checkout_tag(&path, "v1", old.id().into()),
				Err(Error::UncommittedChanges)
			));
			assert!(!repo.head_detached()?);
			assert_eq!(repo.head()?.target(), Some(new.into()));
			assert_eq!(std::fs::read(&file)?, b"edit");
		}
		Ok(())
	}

	#[test]
	fn checkout_tag_does_not_replace_ignored_files() -> Result<()> {
		let (dir, repo) = repo_init()?;
		let path = dir.path().to_owned().into();
		let base = repo.head()?.peel_to_commit()?;
		let mut tree = repo.treebuilder(None)?;
		tree.insert("data", repo.blob(b"tracked")?, 0o100644)?;
		let sig = repo.signature()?;
		let id = repo.commit(
			None,
			&sig,
			&sig,
			"release",
			&repo.find_tree(tree.write()?)?,
			&[&base],
		)?;
		repo.tag_lightweight(
			"release",
			repo.find_commit(id)?.as_object(),
			false,
		)?;
		std::fs::write(repo.path().join("info/exclude"), "data\n")?;
		let file = dir.path().join("data");
		std::fs::write(&file, "private")?;
		assert!(checkout_tag(&path, "release", id.into()).is_err());
		assert!(!repo.head_detached()?);
		assert_eq!(repo.head()?.target(), Some(base.id()));
		assert_eq!(std::fs::read(file)?, b"private");
		Ok(())
	}

	#[test]
	fn test_smoke() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		assert!(get_tags(repo_path).unwrap().is_empty());
	}

	#[test]
	fn test_multitags() {
		let (_td, repo) = repo_init().unwrap();
		let root = repo.path().parent().unwrap();
		let repo_path: &RepoPath =
			&root.as_os_str().to_str().unwrap().into();

		let sig = repo.signature().unwrap();
		let head_id = repo.head().unwrap().target().unwrap();
		let target = repo
			.find_object(
				repo.head().unwrap().target().unwrap(),
				Some(ObjectType::Commit),
			)
			.unwrap();

		repo.tag("a", &target, &sig, "", false).unwrap();
		repo.tag("b", &target, &sig, "", false).unwrap();

		assert_eq!(
			get_tags(repo_path).unwrap()[&CommitId::new(head_id)]
				.iter()
				.map(|t| &t.name)
				.collect::<Vec<_>>(),
			vec!["a", "b"]
		);

		let tags = get_tags_with_metadata(repo_path).unwrap();

		assert_eq!(tags.len(), 2);
		assert_eq!(tags[0].name, "a");
		assert_eq!(tags[0].message, "initial");
		assert_eq!(tags[1].name, "b");
		assert_eq!(tags[1].message, "initial");
		assert_eq!(tags[0].commit_id, tags[1].commit_id);

		delete_tag(repo_path, "a").unwrap();

		let tags = get_tags(repo_path).unwrap();

		assert_eq!(tags.len(), 1);

		delete_tag(repo_path, "b").unwrap();

		let tags = get_tags(repo_path).unwrap();

		assert_eq!(tags.len(), 0);
	}
}
