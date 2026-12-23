use super::{
	commit_details::get_author_of_commit,
	commit_files::get_commit_diff, CommitId,
};
use crate::error::Result;
use bitflags::bitflags;
use fuzzy_matcher::FuzzyMatcher;
use git2::{Diff, Repository};
use std::{cell::RefCell, path::PathBuf, sync::Arc};

///
pub type SharedCommitFilterFn = Arc<
	Box<dyn Fn(&Repository, &CommitId) -> Result<bool> + Send + Sync>,
>;

// Each search owns a short-lived Rayon pool. Mailmap is !Send, and
// loading it per commit would repeatedly stat files on network mounts.
thread_local! {
 static MAILMAP: RefCell<Option<(PathBuf, Option<git2::Mailmap>)>> = const { RefCell::new(None) };
}

///
pub fn diff_contains_file(file_path: String) -> SharedCommitFilterFn {
	Arc::new(Box::new(
		move |repo: &Repository,
		      commit_id: &CommitId|
		      -> Result<bool> {
			let diff = get_commit_diff(
				repo,
				*commit_id,
				Some(file_path.clone()),
				None,
				None,
			)?;

			let contains_file = diff.deltas().len() > 0;

			Ok(contains_file)
		},
	))
}

bitflags! {
	///
	#[derive(Debug, Clone, Copy)]
	pub struct SearchFields: u32 {
		///
		const MESSAGE_SUMMARY = 1 << 0;
		///
		const MESSAGE_BODY = 1 << 1;
		///
		const FILENAMES = 1 << 2;
		///
		const AUTHORS = 1 << 3;
		///
		const COMMIT_HASHES = 1 << 4;
		//TODO:
		// ///
		// const DATES = 1 << 5;
		// ///
		// const DIFFS = 1 << 6;
	}
}

impl Default for SearchFields {
	fn default() -> Self {
		Self::MESSAGE_SUMMARY
	}
}

bitflags! {
	///
	#[derive(Debug, Clone, Copy)]
	pub struct SearchOptions: u32 {
		///
		const CASE_SENSITIVE = 1 << 0;
		///
		const FUZZY_SEARCH = 1 << 1;
	}
}

impl Default for SearchOptions {
	fn default() -> Self {
		Self::empty()
	}
}

///
#[derive(Default, Debug, Clone)]
pub struct LogFilterSearchOptions {
	///
	pub search_pattern: String,
	///
	pub fields: SearchFields,
	///
	pub options: SearchOptions,
}

///
#[derive(Default)]
pub struct LogFilterSearch {
	///
	pub matcher: fuzzy_matcher::skim::SkimMatcherV2,
	///
	pub options: LogFilterSearchOptions,
}

impl LogFilterSearch {
	///
	pub fn new(options: LogFilterSearchOptions) -> Self {
		let mut options = options;
		if !options.options.contains(SearchOptions::CASE_SENSITIVE) {
			options.search_pattern =
				options.search_pattern.to_lowercase();
		}
		Self {
			matcher: fuzzy_matcher::skim::SkimMatcherV2::default(),
			options,
		}
	}

	fn match_diff(&self, diff: &Diff<'_>) -> bool {
		diff.deltas().any(|delta| {
			if delta
				.new_file()
				.path()
				.and_then(|file| file.as_os_str().to_str())
				.is_some_and(|file| self.match_text(file))
			{
				return true;
			}

			delta
				.old_file()
				.path()
				.and_then(|file| file.as_os_str().to_str())
				.is_some_and(|file| self.match_text(file))
		})
	}

	///
	pub fn match_text(&self, text: &str) -> bool {
		if self.options.options.contains(SearchOptions::FUZZY_SEARCH)
		{
			self.matcher
				.fuzzy_match(
					text,
					self.options.search_pattern.as_str(),
				)
				.is_some()
		} else if self
			.options
			.options
			.contains(SearchOptions::CASE_SENSITIVE)
		{
			text.contains(self.options.search_pattern.as_str())
		} else {
			text.to_lowercase()
				.contains(self.options.search_pattern.as_str())
		}
	}
}

///
pub fn filter_commit_by_search(
	filter: LogFilterSearch,
) -> SharedCommitFilterFn {
	Arc::new(Box::new(
		move |repo: &Repository,
		      commit_id: &CommitId|
		      -> Result<bool> {
			let fields = filter.options.fields;
			if fields.contains(SearchFields::COMMIT_HASHES)
				&& filter.match_text(&commit_id.to_string())
			{
				return Ok(true);
			}
			if fields
				.difference(SearchFields::COMMIT_HASHES)
				.is_empty()
			{
				return Ok(false);
			}
			let commit = repo.find_commit((*commit_id).into())?;
			let matches = |msg: &str| filter.match_text(msg);
			if fields.contains(SearchFields::MESSAGE_SUMMARY)
				&& commit
					.summary()
					.ok()
					.flatten()
					.is_some_and(matches)
				|| fields.contains(SearchFields::MESSAGE_BODY)
					&& commit
						.body()
						.ok()
						.flatten()
						.is_some_and(matches)
			{
				return Ok(true);
			}
			if fields.contains(SearchFields::AUTHORS)
				&& MAILMAP.with_borrow_mut(|cache| {
					if cache
						.as_ref()
						.is_some_and(|(path, _)| path != repo.path())
					{
						*cache = None;
					}
					let (_, map) = cache.get_or_insert_with(|| {
						(repo.path().to_owned(), repo.mailmap().ok())
					});
					let author = map.as_ref().map_or_else(
						|| commit.author(),
						|map| get_author_of_commit(&commit, map),
					);
					author.name().is_ok_and(matches)
						|| author.email().is_ok_and(matches)
				}) {
				return Ok(true);
			}
			Ok(fields.contains(SearchFields::FILENAMES)
				&& get_commit_diff(
					repo, *commit_id, None, None, None,
				)
				.is_ok_and(|diff| filter.match_diff(&diff)))
		},
	))
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn hash_search_matches_abbreviated_and_full_ids() -> Result<()> {
		let (_dir, repo) = crate::sync::tests::repo_init()?;
		let id = CommitId::from(repo.head()?.peel_to_commit()?.id());
		let hash = id.to_string();
		for pattern in [&hash[..7], &hash] {
			let filter = filter_commit_by_search(
				LogFilterSearch::new(LogFilterSearchOptions {
					search_pattern: pattern.to_uppercase(),
					fields: SearchFields::COMMIT_HASHES,
					options: SearchOptions::empty(),
				}),
			);
			assert!(filter(&repo, &id)?);
		}
		Ok(())
	}
}
