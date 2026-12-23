use crate::{
	error::Result,
	sync::{diff::DiffLinePosition, repository::repo, RepoPath},
};
use easy_cast::Conv;

use scopetime::scope_time;
use std::{collections::HashSet, fs, path::Path};

///
pub fn stage_lines_untracked(
	repo_path: &RepoPath,
	file_path: &str,
	lines: &[DiffLinePosition],
) -> Result<()> {
	scope_time!("stage_lines_untracked");

	if lines.is_empty() {
		return Ok(());
	}

	let repo = repo(repo_path)?;
	let work_dir = repo.workdir().ok_or_else(|| {
		crate::error::Error::Generic(String::from("no workdir"))
	})?;

	let path = Path::new(file_path);
	let absolute = work_dir.join(path);
	let metadata = fs::symlink_metadata(&absolute)?;
	let mut index = repo.index()?;
	index.read(true)?;
	if !metadata.is_file() || index.get_path(path, 0).is_some() {
		return Err(crate::error::Error::Generic(String::from(
			"expected an untracked regular file",
		)));
	}
	let selected: HashSet<_> =
		lines.iter().filter_map(|p| p.new_lineno).collect();
	let bytes = fs::read(absolute)?;
	let mut selected_content = Vec::new();
	for (i, line) in
		bytes.split_inclusive(|&b| b == b'\n').enumerate()
	{
		if selected.contains(&u32::try_conv(i + 1)?) {
			selected_content.extend_from_slice(line);
		}
	}
	if selected_content.is_empty() {
		return Ok(());
	}
	#[cfg(unix)]
	let mode = {
		use std::os::unix::fs::PermissionsExt;
		if metadata.permissions().mode() & 0o100 != 0 {
			0o100_755
		} else {
			0o100_644
		}
	};
	#[cfg(not(unix))]
	let mode = 0o100_644;
	let blob_id = repo.blob(&selected_content)?;

	let idx = git2::IndexEntry {
		ctime: git2::IndexTime::new(0, 0),
		mtime: git2::IndexTime::new(0, 0),
		dev: 0,
		ino: 0,
		mode,
		uid: 0,
		gid: 0,
		file_size: u32::try_conv(selected_content.len())?,
		id: blob_id,
		flags: 0,
		flags_extended: 0,
		path: file_path.as_bytes().to_vec(),
	};

	index.add(&idx)?;
	index.write()?;

	Ok(())
}

#[cfg(test)]
mod test {
	use super::*;
	use crate::sync::{
		diff::get_diff,
		tests::{get_statuses, repo_init},
		utils::repo_write_file,
	};

	#[test]
	fn test_stage_lines_untracked() {
		let (path, _repo) = repo_init().unwrap();
		let path: &RepoPath = &path.path().to_str().unwrap().into();

		repo_write_file(&_repo, "new.txt", "line1\nline2\nline3\n")
			.unwrap();

		assert_eq!(get_statuses(path), (1, 0));

		// Stage only line2
		stage_lines_untracked(
			path,
			"new.txt",
			&[DiffLinePosition {
				old_lineno: None,
				new_lineno: Some(2),
			}],
		)
		.unwrap();

		// Now the file should be partially staged
		let diff = get_diff(path, "new.txt", true, None).unwrap();

		// The staged diff should show line2 as an addition
		// diff.lines counts hunk header + content lines
		assert_eq!(diff.lines, 2);
	}

	#[test]
	fn test_stage_all_lines_untracked() {
		let (path, _repo) = repo_init().unwrap();
		let path: &RepoPath = &path.path().to_str().unwrap().into();

		repo_write_file(&_repo, "new.txt", "line1\nline2\nline3\n")
			.unwrap();

		// Stage all lines
		stage_lines_untracked(
			path,
			"new.txt",
			&[
				DiffLinePosition {
					old_lineno: None,
					new_lineno: Some(1),
				},
				DiffLinePosition {
					old_lineno: None,
					new_lineno: Some(2),
				},
				DiffLinePosition {
					old_lineno: None,
					new_lineno: Some(3),
				},
			],
		)
		.unwrap();

		// The staged diff should show all 3 lines as additions
		// (header + 3 content lines)
		let staged_diff =
			get_diff(path, "new.txt", true, None).unwrap();
		assert_eq!(staged_diff.lines, 4);

		// And no remaining unstaged changes
		let unstaged_diff =
			get_diff(path, "new.txt", false, None).unwrap();
		assert_eq!(unstaged_diff.lines, 0);
	}

	#[test]
	fn preserve_missing_final_newline_and_existing_index(
	) -> Result<()> {
		let (td, repo) = repo_init()?;
		let path = RepoPath::Path(td.path().to_owned());
		repo_write_file(&repo, "new.txt", "first\nlast")?;
		let selected = [DiffLinePosition {
			old_lineno: None,
			new_lineno: Some(2),
		}];
		stage_lines_untracked(&path, "new.txt", &selected)?;
		let mut index = repo.index()?;
		index.read(true)?;
		let entry = index
			.get_path(Path::new("new.txt"), 0)
			.expect("staged file");
		assert_eq!(repo.find_blob(entry.id)?.content(), b"last");
		assert!(stage_lines_untracked(&path, "new.txt", &selected)
			.is_err());
		Ok(())
	}
}
