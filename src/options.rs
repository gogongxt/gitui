use crate::{args::get_app_config_path, components::DiffMode};
use anyhow::Result;
use asyncgit::sync::{
	diff::DiffOptions, repo_dir, RepoPathRef,
	ShowUntrackedFilesConfig,
};
use ron::{
	de::from_bytes,
	ser::{to_string_pretty, PrettyConfig},
};
use serde::{Deserialize, Serialize};
use std::{
	cell::RefCell,
	fs::File,
	io::{Read, Write},
	path::PathBuf,
	rc::Rc,
};

/// Global config options loaded from ~/.config/gitui/config.ron
#[derive(Default, Clone, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
struct GlobalOptions {
	pub status_left_ratio: Option<u16>,
	pub log_left_ratio: Option<u16>,
	pub detail_left_ratio: Option<u16>,
	/// Max recursion depth of the directory tree shown in the Files
	/// preview when a folder is focused (`eza --tree --level=N`).
	/// Defaults to 2; clamped to `[1, 10]`.
	pub preview_tree_depth: Option<u16>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct OptionsData {
	pub tab: usize,
	pub diff: DiffOptions,
	pub status_show_untracked: Option<ShowUntrackedFilesConfig>,
	pub commit_msgs: Vec<String>,
	#[serde(default)]
	pub diff_mode: DiffMode,
}

const COMMIT_MSG_HISTORY_LENGTH: usize = 20;

#[derive(Clone)]
pub struct Options {
	repo: RepoPathRef,
	data: OptionsData,
	global: GlobalOptions,
}

#[cfg(test)]
impl Options {
	pub fn test_env() -> Self {
		use asyncgit::sync::RepoPath;
		Self {
			repo: RefCell::new(RepoPath::Path(Default::default())),
			data: Default::default(),
			global: GlobalOptions::default(),
		}
	}
}

pub type SharedOptions = Rc<RefCell<Options>>;

impl Options {
	pub fn new(repo: RepoPathRef) -> SharedOptions {
		Rc::new(RefCell::new(Self {
			data: Self::read(&repo).unwrap_or_default(),
			global: if cfg!(test) {
				GlobalOptions::default()
			} else {
				Self::read_global().unwrap_or_default()
			},
			repo,
		}))
	}

	pub fn set_current_tab(&mut self, tab: usize) {
		self.data.tab = tab;
		self.save();
	}

	pub const fn current_tab(&self) -> usize {
		self.data.tab
	}

	pub const fn diff_options(&self) -> DiffOptions {
		self.data.diff
	}

	pub const fn status_show_untracked(
		&self,
	) -> Option<ShowUntrackedFilesConfig> {
		self.data.status_show_untracked
	}

	pub fn set_status_show_untracked(
		&mut self,
		value: Option<ShowUntrackedFilesConfig>,
	) {
		self.data.status_show_untracked = value;
		self.save();
	}

	pub fn diff_context_change(&mut self, increase: bool) {
		self.data.diff.context = if increase {
			self.data.diff.context.saturating_add(1)
		} else {
			self.data.diff.context.saturating_sub(1)
		};

		self.save();
	}

	pub fn diff_hunk_lines_change(&mut self, increase: bool) {
		self.data.diff.interhunk_lines = if increase {
			self.data.diff.interhunk_lines.saturating_add(1)
		} else {
			self.data.diff.interhunk_lines.saturating_sub(1)
		};

		self.save();
	}

	pub fn diff_toggle_whitespace(&mut self) {
		self.data.diff.ignore_whitespace =
			!self.data.diff.ignore_whitespace;

		self.save();
	}

	pub const fn diff_mode(&self) -> DiffMode {
		self.data.diff_mode
	}
	pub fn status_left_ratio(&self) -> u16 {
		self.global
			.status_left_ratio
			.map_or(50, |r| r.clamp(10, 90))
	}
	pub fn log_left_ratio(&self) -> u16 {
		self.global.log_left_ratio.map_or(60, |r| r.clamp(10, 90))
	}
	pub fn detail_left_ratio(&self) -> u16 {
		self.global
			.detail_left_ratio
			.map_or(50, |r| r.clamp(10, 90))
	}

	/// Recursion depth for the directory tree shown in the Files preview
	/// when a folder is focused. Defaults to 2; clamped to `[1, 10]` so a
	/// misconfigured value can't flood the preview pane. The clamp also
	/// guarantees the `u16` fits in a `u8` without truncation.
	pub fn preview_tree_depth(&self) -> u8 {
		let depth = self
			.global
			.preview_tree_depth
			.map_or(2u16, |d| d.clamp(1, 10));
		u8::try_from(depth).unwrap_or(2)
	}

	pub fn set_diff_mode(&mut self, mode: DiffMode) {
		self.data.diff_mode = mode;
		self.save();
	}

	pub fn add_commit_msg(&mut self, msg: &str) {
		self.data.commit_msgs.push(msg.to_owned());
		while self.data.commit_msgs.len() > COMMIT_MSG_HISTORY_LENGTH
		{
			self.data.commit_msgs.remove(0);
		}
		self.save();
	}

	pub const fn has_commit_msg_history(&self) -> bool {
		!self.data.commit_msgs.is_empty()
	}

	pub fn commit_msg(&self, idx: usize) -> Option<String> {
		if self.data.commit_msgs.is_empty() {
			None
		} else {
			let entries = self.data.commit_msgs.len();
			let mut index = idx;

			while index >= entries {
				index -= entries;
			}

			index = entries.saturating_sub(1) - index;

			Some(self.data.commit_msgs[index].clone())
		}
	}

	fn save(&self) {
		if let Err(e) = self.save_failable() {
			log::error!("options save error: {e}");
		}
	}

	fn read(repo: &RepoPathRef) -> Result<OptionsData> {
		let dir = Self::options_file(repo)?;

		let mut f = File::open(dir)?;
		let mut buffer = Vec::new();
		f.read_to_end(&mut buffer)?;
		Ok(from_bytes(&buffer)?)
	}

	fn read_global() -> Result<GlobalOptions> {
		let path = get_app_config_path()?.join("config.ron");
		Ok(from_bytes(&std::fs::read(path)?)?)
	}

	fn save_failable(&self) -> Result<()> {
		let dir = Self::options_file(&self.repo)?;

		let mut file = File::create(dir)?;
		let data =
			to_string_pretty(&self.data, PrettyConfig::default())?;
		file.write_all(data.as_bytes())?;

		Ok(())
	}

	fn options_file(repo: &RepoPathRef) -> Result<PathBuf> {
		let dir = repo_dir(&repo.borrow())?;
		let dir = dir.join("gitui");
		Ok(dir)
	}
}
