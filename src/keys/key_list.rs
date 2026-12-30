use super::navigation::Navigation;
use crate::queue::AppTabs;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::{fs::File, path::PathBuf};
use struct_patch::traits::Patch as PatchTrait;
use struct_patch::Patch;

#[derive(Debug, PartialOrd, Clone, Copy, Serialize, Deserialize)]
pub struct GituiKeyEvent {
	pub code: KeyCode,
	pub modifiers: KeyModifiers,
}

impl GituiKeyEvent {
	const fn character(c: char) -> Self {
		Self::new(KeyCode::Char(c), KeyModifiers::NONE)
	}

	pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
		Self { code, modifiers }
	}
}

pub fn key_match(ev: &KeyEvent, binding: GituiKeyEvent) -> bool {
	ev.code == binding.code && ev.modifiers == binding.modifiers
}

impl PartialEq for GituiKeyEvent {
	fn eq(&self, other: &Self) -> bool {
		let ev: KeyEvent = self.into();
		let other: KeyEvent = other.into();
		ev == other
	}
}

impl From<&GituiKeyEvent> for KeyEvent {
	fn from(other: &GituiKeyEvent) -> Self {
		Self::new(other.code, other.modifiers)
	}
}

const NEXT: [GituiKeyEvent; 2] = [
	GituiKeyEvent::character('n'),
	GituiKeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
];
const PREVIOUS: [GituiKeyEvent; 3] = [
	GituiKeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT),
	GituiKeyEvent::character('p'),
	GituiKeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
];

const PREVIEW_UP: [GituiKeyEvent; 2] = [
	GituiKeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
	GituiKeyEvent::new(KeyCode::PageUp, KeyModifiers::SHIFT),
];
const PREVIEW_DOWN: [GituiKeyEvent; 2] = [
	GituiKeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
	GituiKeyEvent::new(KeyCode::PageDown, KeyModifiers::SHIFT),
];

// A single binding in key_bindings.ron replaces that action's defaults.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(from = "GituiKeyEvent")]
pub struct KeyBindings(pub(super) Vec<GituiKeyEvent>);

impl From<GituiKeyEvent> for KeyBindings {
	fn from(key: GituiKeyEvent) -> Self {
		Self(vec![key])
	}
}

impl KeyBindings {
	pub fn matches(&self, key: &KeyEvent) -> bool {
		self.0
			.contains(&GituiKeyEvent::new(key.code, key.modifiers))
	}
}

// Declare each binding once so sequence prefixes can be checked against
// every single-key shortcut, including future additions.
macro_rules! define_keys {
	($($name:ident: $code:expr $(, $modifier:ident)?;)+
	 @multiple $($group:ident: $defaults:ident;)+) => {
		#[derive(Debug, Clone, Patch)]
		#[patch(attribute(derive(Deserialize, Debug)))]
		pub struct KeysList {
			$(pub $name: GituiKeyEvent,)+
			$(pub $group: KeyBindings,)+
			pub sequences: Vec<(String, Navigation)>,
		}

		impl Default for KeysList {
			fn default() -> Self {
				Self {
					$($name: GituiKeyEvent::new(
						$code,
						KeyModifiers::NONE $(| KeyModifiers::$modifier)?,
					),)+
					$($group: KeyBindings($defaults.to_vec()),)+
					sequences: Navigation::defaults(),
				}
			}
		}

		impl KeysListPatch {
			fn singles(&self) -> impl Iterator<Item = GituiKeyEvent> {
				[$(self.$name,)+].into_iter().flatten()
			}

			fn explicit(&self, key: GituiKeyEvent) -> bool {
				self.singles().any(|k| k == key)
					|| [$(self.$group.as_ref(),)+].into_iter()
						.flatten().any(|g| g.0.contains(&key))
			}
		}

		impl KeysList {
			fn binding_count(&self, key: GituiKeyEvent) -> usize {
				[$(self.$name,)+].into_iter()
					$(.chain(self.$group.0.iter().copied()))+
					.filter(|&k| k == key).count()
			}
		}
	};
}

define_keys! {
	tab_status: KeyCode::Char('1');
	tab_log: KeyCode::Char('2');
	tab_files: KeyCode::Char('3');
	tab_stashing: KeyCode::Char('4');
	tab_stashes: KeyCode::Char('5');
	tab_reflog: KeyCode::Char('6');
	tab_toggle: KeyCode::Tab;
	tab_toggle_reverse: KeyCode::BackTab, SHIFT;
	toggle_workarea: KeyCode::Char('w');
	exit: KeyCode::Char('c'), CONTROL;
	quit: KeyCode::Char('q');
	exit_popup: KeyCode::Esc;
	open_commit: KeyCode::Char('c');
	open_commit_editor: KeyCode::Char('e'), CONTROL;
	open_help: KeyCode::Char('h');
	open_options: KeyCode::Char('o');
	move_left: KeyCode::Left;
	move_right: KeyCode::Right;
	tree_collapse_recursive: KeyCode::Left, SHIFT;
	tree_expand_recursive: KeyCode::Right, SHIFT;
	home: KeyCode::Home;
	end: KeyCode::End;
	move_up: KeyCode::Up;
	move_down: KeyCode::Down;
	popup_up: KeyCode::Up;
	popup_down: KeyCode::Down;
	page_down: KeyCode::PageDown;
	page_up: KeyCode::PageUp;
	half_page_up: KeyCode::Char('u'), CONTROL;
	half_page_down: KeyCode::Char('d'), CONTROL;
	full_page_up: KeyCode::Char('b'), CONTROL;
	full_page_down: KeyCode::Char('f'), CONTROL;
	log_jump_back: KeyCode::Char('o'), CONTROL;
	log_jump_forward: KeyCode::Char('i'), CONTROL;
	shift_up: KeyCode::Up, SHIFT;
	shift_down: KeyCode::Down, SHIFT;
	enter: KeyCode::Enter;
	blame: KeyCode::Char('B'), SHIFT;
	file_history: KeyCode::Char('H'), SHIFT;
	edit_file: KeyCode::Char('e');
	status_stage_all: KeyCode::Char('a');
	status_reset_item: KeyCode::Char('D'), SHIFT;
	diff_reset_lines: KeyCode::Char('d');
	status_ignore_file: KeyCode::Char('i');
	diff_stage_lines: KeyCode::Char('s');
	stashing_save: KeyCode::Char('s');
	stashing_toggle_untracked: KeyCode::Char('u');
	stashing_toggle_index: KeyCode::Char('i');
	stash_apply: KeyCode::Char('a');
	stash_open: KeyCode::Right;
	stash_drop: KeyCode::Char('D'), SHIFT;
	stash_pop: KeyCode::Char('p');
	cmd_bar_toggle: KeyCode::Char('.');
	log_tag_commit: KeyCode::Char('c');
	log_mark_commit: KeyCode::Char(' ');
	log_checkout_commit: KeyCode::Char('c');
	log_reset_commit: KeyCode::Char('R'), SHIFT;
	log_reword_commit: KeyCode::Char('r');
	log_find: KeyCode::Char('f');
	log_clear_search: KeyCode::Char('u'), CONTROL;
	find_commit_sha: KeyCode::Char('j'), CONTROL;
	commit_amend: KeyCode::Char('a'), CONTROL;
	toggle_signoff: KeyCode::Char('s'), CONTROL;
	toggle_verify: KeyCode::Char('f'), CONTROL;
	copy: KeyCode::Char('y');
	copy_path: KeyCode::Char('Y'), SHIFT;
	create_branch: KeyCode::Char('c');
	rename_branch: KeyCode::Char('r');
	select_branch: KeyCode::Char('b');
	delete_branch: KeyCode::Char('D'), SHIFT;
	merge_branch: KeyCode::Char('m');
	rebase_branch: KeyCode::Char('R'), SHIFT;
	reset_branch: KeyCode::Char('s');
	compare_commits: KeyCode::Char('C'), SHIFT;
	tags: KeyCode::Char('t');
	delete_tag: KeyCode::Char('D'), SHIFT;
	select_tag: KeyCode::Char('s');
	ref_actions: KeyCode::Char(' ');
	ref_next: KeyCode::Char('n'), CONTROL;
	ref_prev: KeyCode::Char('p'), CONTROL;
	push: KeyCode::Char('p');
	force_push: KeyCode::Char('P'), SHIFT;
	undo_commit: KeyCode::Char('U'), SHIFT;
	fetch: KeyCode::Char('F'), SHIFT;
	pull: KeyCode::Char('f');
	abort_merge: KeyCode::Char('A'), SHIFT;
	open_file_tree: KeyCode::Char('F'), SHIFT;
	file_find: KeyCode::Char('f');
	branch_find: KeyCode::Char('f');
	diff_line_start: KeyCode::Char('0');
	diff_line_end: KeyCode::Char('$');
	stage_unstage_item: KeyCode::Enter;
	tag_annotate: KeyCode::Char('a'), CONTROL;
	view_submodules: KeyCode::Char('S'), SHIFT;
	view_remotes: KeyCode::Char('r'), CONTROL;
	update_remote_name: KeyCode::Char('n');
	update_remote_url: KeyCode::Char('u');
	add_remote: KeyCode::Char('a');
	delete_remote: KeyCode::Char('r');
	view_submodule_parent: KeyCode::Char('p');
	update_submodule: KeyCode::Char('u');
	commit_history_next: KeyCode::Char('n'), CONTROL;
	commit: KeyCode::Char('d'), CONTROL;
	newline: KeyCode::Enter;
	goto_line: KeyCode::Char('L'), SHIFT;
	diff_mode_toggle: KeyCode::Char('p'), ALT;
	log_toggle_graph: KeyCode::Char('p'), ALT;
	log_jump_head: KeyCode::Char('h'), ALT;

	@multiple
	ref_preview_up: PREVIEW_UP;
	ref_preview_down: PREVIEW_DOWN;
	log_match_next: NEXT;
	log_match_prev: PREVIOUS;
	diff_hunk_next: NEXT;
	diff_hunk_prev: PREVIOUS;
}

impl KeysListPatch {
	fn reserved_except(
		&self,
		key: GituiKeyEvent,
		other_scopes: &[Option<GituiKeyEvent>],
	) -> bool {
		let shared =
			other_scopes.iter().filter(|&&k| k == Some(key)).count();
		self.singles().filter(|&k| k == key).count() > shared
	}

	fn configure_aliases(&mut self, keys: &mut KeysList) {
		let outside_picker: &[_] =
			&[self.half_page_up, self.half_page_down, self.commit];
		let modal: &[_] = &[
			self.popup_up,
			self.popup_down,
			self.ref_next,
			self.ref_prev,
			self.ref_actions,
			self.commit_history_next,
		];
		for (bindings, opposite, shared) in [
			(
				&mut keys.ref_preview_up,
				&self.ref_preview_down,
				outside_picker,
			),
			(
				&mut keys.ref_preview_down,
				&self.ref_preview_up,
				outside_picker,
			),
			(&mut keys.log_match_next, &self.log_match_prev, modal),
			(&mut keys.log_match_prev, &self.log_match_next, modal),
			(&mut keys.diff_hunk_next, &self.diff_hunk_prev, modal),
			(&mut keys.diff_hunk_prev, &self.diff_hunk_next, modal),
		] {
			bindings.0.retain(|key| {
				!self.reserved_except(*key, shared)
					&& !opposite
						.as_ref()
						.is_some_and(|g| g.0.contains(key))
			});
		}
		// Picker overrides must not reserve a motion in other panes.
		if let Some(up) = self.ref_preview_up.take() {
			keys.ref_preview_up = up;
		}
		if let Some(down) = self.ref_preview_down.take() {
			keys.ref_preview_down = down;
		}
	}
}

impl KeysList {
	fn configure(&mut self, mut patch: KeysListPatch) {
		// The old Vim example used g/G. An explicit sequence list,
		// even an empty one, opts out of this in-memory migration.
		if patch.sequences.is_none()
			&& patch.home == Some(GituiKeyEvent::character('g'))
			&& patch.end == Some(GituiKeyEvent::character('G'))
		{
			patch.home = None;
			patch.end = None;
		}
		// Older Vim keymaps used the page fields for both Ctrl+u/d
		// and Ctrl+b/f, before half and full pages had separate keys.
		if (patch.page_up == Some(self.half_page_up)
			&& patch.page_down == Some(self.half_page_down)
			&& patch.half_page_up.is_none()
			&& patch.half_page_down.is_none())
			|| (patch.page_up == Some(self.full_page_up)
				&& patch.page_down == Some(self.full_page_down)
				&& patch.full_page_up.is_none()
				&& patch.full_page_down.is_none())
		{
			patch.page_up = None;
			patch.page_down = None;
		}
		// Editor-only shortcuts must not reserve motions or sequence prefixes.
		let clear_search = patch.log_clear_search.take();
		patch.configure_aliases(self);
		let unbound =
			GituiKeyEvent::new(KeyCode::Null, KeyModifiers::NONE);
		for (binding, custom) in [
			(&mut self.half_page_up, patch.half_page_up),
			(&mut self.half_page_down, patch.half_page_down),
			(&mut self.full_page_up, patch.full_page_up),
			(&mut self.full_page_down, patch.full_page_down),
			(&mut self.log_jump_back, patch.log_jump_back),
			(&mut self.log_jump_forward, patch.log_jump_forward),
		] {
			if custom.is_none() && patch.explicit(*binding) {
				*binding = unbound;
			}
		}
		self.apply(patch);
		let sequences = std::mem::take(&mut self.sequences);
		for (keys, action) in sequences {
			let Some(first) = keys.chars().next() else {
				continue;
			};
			if keys.chars().any(char::is_control)
				|| self.binding_count(GituiKeyEvent::character(first))
					> 0
			{
				continue;
			}
			// Replaying a shared key could invoke an unrelated command.
			// Graph and diff toggles deliberately share Alt+p in disjoint views.
			if action.binding(self).is_some_and(|target| {
				let shared = action == Navigation::LogToggleGraph
					&& target == self.diff_mode_toggle;
				self.binding_count(target) > 1 + usize::from(shared)
			}) {
				log::warn!(
					"Ambiguous key for {action:?}, ignoring {keys}"
				);
				continue;
			}
			if self.sequences.iter().any(|(other, _)| {
				other.starts_with(&keys) || keys.starts_with(other)
			}) {
				log::warn!("Ignoring ambiguous key sequence: {keys}");
				continue;
			}
			self.sequences.push((keys, action));
		}
		if let Some(clear) = clear_search {
			self.log_clear_search = clear;
		}
	}

	pub const fn tab_bindings(
		&self,
	) -> [(AppTabs, GituiKeyEvent); 6] {
		[
			(AppTabs::Status, self.tab_status),
			(AppTabs::Log, self.tab_log),
			(AppTabs::Files, self.tab_files),
			(AppTabs::Stashing, self.tab_stashing),
			(AppTabs::Stashlist, self.tab_stashes),
			(AppTabs::Reflog, self.tab_reflog),
		]
	}

	pub fn direct_tab(&self, key: &KeyEvent) -> Option<AppTabs> {
		self.tab_bindings().into_iter().find_map(|(tab, binding)| {
			key_match(key, binding).then_some(tab)
		})
	}

	pub fn tab_aliases_forward(&self) -> bool {
		let tab =
			GituiKeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
		let ctrl_i = GituiKeyEvent::new(
			KeyCode::Char('i'),
			KeyModifiers::CONTROL,
		);
		self.tab_toggle == tab && self.log_jump_forward == ctrl_i
	}

	pub fn preview_page(&self, key: &KeyEvent) -> Option<Navigation> {
		if self.ref_preview_up.matches(key) {
			Some(Navigation::PageUp)
		} else if self.ref_preview_down.matches(key) {
			Some(Navigation::PageDown)
		} else {
			None
		}
	}

	pub const fn motions(&self) -> [(GituiKeyEvent, Navigation); 6] {
		[
			(self.half_page_up, Navigation::HalfPageUp),
			(self.half_page_down, Navigation::HalfPageDown),
			(self.full_page_up, Navigation::PageUp),
			(self.full_page_down, Navigation::PageDown),
			(self.log_jump_back, Navigation::JumpBack),
			(self.log_jump_forward, Navigation::JumpForward),
		]
	}

	pub fn init(file: PathBuf) -> Self {
		let mut keys_list = Self::default();
		if let Ok(f) = File::open(file) {
			match ron::de::from_reader::<_, KeysListPatch>(f) {
				Ok(patch) => keys_list.configure(patch),
				Err(e) => {
					log::error!("KeysList parse error: {e}");
				}
			}
		}
		keys_list
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use pretty_assertions::assert_eq;
	use std::io::Write;
	use tempfile::NamedTempFile;

	#[test]
	fn test_apply_vim_style_example() {
		let mut keys_list = KeysList::default();
		let f = File::open("vim_style_key_config.ron")
			.expect("vim style config should exist");
		let patch = ron::de::from_reader(f)
			.expect("vim style config format incorrect");
		keys_list.configure(patch);
		assert_eq!(keys_list.sequences, Navigation::defaults());
		assert_eq!(keys_list.log_match_next.0, NEXT);
		assert_eq!(keys_list.log_match_prev.0, PREVIOUS);
		assert_eq!(keys_list.diff_hunk_next.0, NEXT);
		assert_eq!(keys_list.diff_hunk_prev.0, PREVIOUS);
		assert_eq!(
			keys_list.log_toggle_graph,
			keys_list.diff_mode_toggle
		);
	}

	fn keymap(ron: &str) -> anyhow::Result<KeysList> {
		let mut file = NamedTempFile::new()?;
		file.write_all(ron.as_bytes())?;
		Ok(KeysList::init(file.path().to_path_buf()))
	}

	#[test]
	fn search_clear_only_binds_in_the_editor() -> anyhow::Result<()> {
		let keys = keymap(
			r#"(log_clear_search: Some((code: Char('d'), modifiers: "CONTROL")),)"#,
		)?;
		assert_eq!(
			keys.log_clear_search,
			KeysList::default().half_page_down
		);
		assert_eq!(keys.log_clear_search, keys.half_page_down);
		assert_eq!(keys.ref_preview_down.0, PREVIEW_DOWN);
		let keys = keymap(
			r#"(log_clear_search: Some((code: Char('g'), modifiers: "")),)"#,
		)?;
		assert_eq!(keys.sequences, Navigation::defaults());
		Ok(())
	}

	#[test]
	fn legacy_vim_pair_supports_sequences_unless_opted_out(
	) -> anyhow::Result<()> {
		let bindings = r#"
			home: Some((code: Char('g'), modifiers: "")),
			end: Some((code: Char('G'), modifiers: "SHIFT")),
			move_left: Some((code: Char('h'), modifiers: "")),
		"#;
		let keys = keymap(&format!("({bindings})"))?;
		assert_eq!(keys.home.code, KeyCode::Home);
		assert_eq!(keys.end.code, KeyCode::End);
		assert_eq!(keys.move_left.code, KeyCode::Char('h'));
		assert_eq!(keys.sequences, Navigation::defaults());
		let keys =
			keymap(&format!("({bindings} sequences: Some([]))"))?;
		assert_eq!(keys.home.code, KeyCode::Char('g'));
		assert_eq!(keys.end.code, KeyCode::Char('G'));
		assert!(keys.sequences.is_empty());
		Ok(())
	}

	#[test]
	fn log_matches_can_share_popup_keys_or_be_remapped_separately(
	) -> anyhow::Result<()> {
		let popups = r#"
			popup_down: Some((code: Char('n'), modifiers: "CONTROL")),
			popup_up: Some((code: Char('p'), modifiers: "CONTROL")),
			ref_next: Some((code: Char('n'), modifiers: "CONTROL")),
			ref_prev: Some((code: Char('p'), modifiers: "CONTROL")),
		"#;
		let keys = keymap(&format!("({popups})"))?;
		assert_eq!(keys.log_match_next.0, NEXT);
		assert_eq!(keys.log_match_prev.0, PREVIOUS);
		assert_eq!(keys.diff_hunk_next.0, NEXT);
		assert_eq!(keys.diff_hunk_prev.0, PREVIOUS);

		let custom = keymap(&format!(
			r#"({popups}
			log_match_next: Some((code: Char('n'), modifiers: "")),
			log_match_prev: Some((code: Char('N'), modifiers: "SHIFT")),
		)"#
		))?;
		assert_eq!(custom.log_match_next.0, [NEXT[0]]);
		assert_eq!(custom.log_match_prev.0, [PREVIOUS[0]]);
		assert_eq!(custom.diff_hunk_next.0, NEXT);
		assert_eq!(custom.diff_hunk_prev.0, PREVIOUS);
		assert_eq!(custom.popup_down, keys.popup_down);
		assert_eq!(custom.popup_up, keys.popup_up);
		Ok(())
	}

	#[test]
	fn explicit_hunk_keys_override_aliases_without_changing_log(
	) -> anyhow::Result<()> {
		let keys = keymap(
			r#"(
			diff_hunk_next: Some((code: Char('p'), modifiers: "")),
			open_help: Some((code: Char('N'), modifiers: "SHIFT")),
		)"#,
		)?;
		assert_eq!(
			keys.diff_hunk_next.0,
			[GituiKeyEvent::character('p')]
		);
		assert_eq!(keys.diff_hunk_prev.0, [PREVIOUS[2]]);
		assert_eq!(keys.log_match_next.0, NEXT);
		assert_eq!(keys.log_match_prev.0, PREVIOUS[1..]);
		Ok(())
	}

	#[test]
	fn legacy_paging_pairs_keep_physical_page_keys(
	) -> anyhow::Result<()> {
		for (up, down) in [('u', 'd'), ('b', 'f')] {
			let keys = keymap(&format!(
				r#"(
				page_up: Some((code: Char('{up}'), modifiers: "CONTROL")),
				page_down: Some((code: Char('{down}'), modifiers: "CONTROL")),
			)"#
			))?;
			assert_eq!(keys.page_up.code, KeyCode::PageUp);
			assert_eq!(keys.page_down.code, KeyCode::PageDown);
			assert_eq!(keys.motions(), KeysList::default().motions());
		}
		Ok(())
	}

	#[test]
	fn preview_aliases_respect_picker_remaps_only_in_the_picker(
	) -> anyhow::Result<()> {
		let keys = keymap(
			r#"(
			ref_next: Some((code: Char('d'), modifiers: "CONTROL")),
			half_page_up: Some((code: Char('u'), modifiers: "CONTROL")),
		)"#,
		)?;
		assert_eq!(keys.ref_preview_down.0, [PREVIEW_DOWN[1]]);
		assert_eq!(keys.ref_preview_up.0, PREVIEW_UP);
		let keys = keymap(
			r#"(
			ref_preview_down: Some((code: Char('u'), modifiers: "CONTROL")),
		)"#,
		)?;
		assert_eq!(keys.ref_preview_up.0, [PREVIEW_UP[1]]);
		assert_eq!(keys.ref_preview_down.0, [PREVIEW_UP[0]]);
		assert_eq!(keys.motions(), KeysList::default().motions());
		Ok(())
	}

	#[test]
	fn explicit_bindings_override_motion_defaults(
	) -> anyhow::Result<()> {
		use crate::keys::{KeyScope, KeySequence, ResolvedKey};
		let keys = keymap(
			r#"(
			open_help: Some((code: Char('d'), modifiers: "CONTROL")),
			log_find: Some((code: Char('n'), modifiers: "")),
			log_jump_forward: Some((code: Char('h'), modifiers: "")),
			full_page_up: Some((code: F(8), modifiers: "")),
		)"#,
		)?;
		let mut seq = KeySequence::default();
		let mut send = |key| {
			seq.resolve(
				key,
				KeyScope::Log,
				&keys,
				std::time::Instant::now(),
			)
		};
		let help = (&keys.open_help).into();
		assert_eq!(send(help), Some(ResolvedKey::Key(help)));
		assert!(!keys
			.log_match_next
			.matches(&(&keys.log_find).into()));
		assert_eq!(keys.log_match_next.0, [NEXT[1]]);
		assert!(!keys.tab_aliases_forward());
		assert_eq!(
			send(KeyCode::F(8).into()),
			Some(ResolvedKey::Navigate(Navigation::PageUp))
		);
		assert_eq!(
			send(KeyCode::Char('h').into()),
			Some(ResolvedKey::Navigate(Navigation::JumpForward))
		);
		assert_eq!(send(KeyCode::Char('g').into()), None);
		assert_eq!(
			send(KeyCode::Char('h').into()),
			Some(ResolvedKey::Key((&keys.log_jump_head).into()))
		);
		Ok(())
	}

	#[test]
	fn single_key_bindings_take_priority_over_sequences(
	) -> anyhow::Result<()> {
		let keys = keymap(
			r#"(
			log_toggle_graph: Some((code: Char('g'), modifiers: "")),
			open_help: Some((code: Char('G'), modifiers: "SHIFT")),
		)"#,
		)?;
		assert!(!keys
			.sequences
			.iter()
			.any(|(s, _)| s.starts_with(['g', 'G'])));
		assert_eq!(keys.log_toggle_graph.code, KeyCode::Char('g'));
		assert_eq!(keys.open_help.code, KeyCode::Char('G'));
		Ok(())
	}

	#[test]
	fn aliases_skip_ambiguous_keys_but_allow_log_graph_toggle(
	) -> anyhow::Result<()> {
		let keys = keymap(
			r#"(
			home: Some((code: Char('q'), modifiers: "")),
			sequences: Some([("gg", Home), ("gpg", LogToggleGraph),
				("g\n", End)]),
		)"#,
		)?;
		assert_eq!(keys.home, keys.quit);
		assert_eq!(keys.log_toggle_graph, keys.diff_mode_toggle);
		assert_eq!(
			keys.sequences,
			vec![("gpg".into(), Navigation::LogToggleGraph)]
		);
		Ok(())
	}

	#[test]
	fn custom_sequences_follow_remapped_keys_and_reset_the_deadline(
	) -> anyhow::Result<()> {
		use crate::keys::{KeyScope, KeySequence, ResolvedKey};
		use std::time::{Duration, Instant};
		let keys = keymap(
			r#"(
			log_jump_head: Some((code: Char('x'), modifiers: "ALT")),
			sequences: Some([("zxh", LogJumpHead), ("zxg", Home),
				("zx", End), ("zxh", PageDown), ("", PageUp)]),
		)"#,
		)?;
		assert_eq!(keys.sequences.len(), 2);
		let mut seq = KeySequence::default();
		let now = Instant::now();
		let mut send = |c, ms| {
			seq.resolve(
				KeyCode::Char(c).into(),
				KeyScope::Log,
				&keys,
				now + Duration::from_millis(ms),
			)
		};
		assert_eq!(
			send('g', 0),
			Some(ResolvedKey::Key(KeyCode::Char('g').into()))
		);
		assert_eq!(send('z', 0), None);
		assert_eq!(send('x', 700), None);
		assert_eq!(
			send('h', 1400),
			Some(ResolvedKey::Key(KeyEvent::new(
				KeyCode::Char('x'),
				KeyModifiers::ALT
			)))
		);
		Ok(())
	}

	#[test]
	fn legacy_vim_home_inherits_alt_p_graph_toggle() {
		let mut file = NamedTempFile::new().expect("create keymap");
		writeln!(
			file,
			r#"(home: Some((code: Char('g'), modifiers: "")))"#
		)
		.expect("write keymap");
		let keys = KeysList::init(file.path().to_path_buf());
		assert_eq!(
			keys.log_toggle_graph,
			GituiKeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT)
		);
	}

	#[test]
	fn test_smoke() {
		let mut file = NamedTempFile::new().unwrap();

		writeln!(
			file,
			r#"
(
	move_down: Some(( code: Char('j'), modifiers: "CONTROL")),
	move_up: Some((code: Char('h'), modifiers: ""))
)
"#
		)
		.unwrap();

		let keys = KeysList::init(file.path().to_path_buf());

		assert_eq!(keys.move_right, KeysList::default().move_right);
		assert_eq!(
			keys.move_down,
			GituiKeyEvent::new(
				KeyCode::Char('j'),
				KeyModifiers::CONTROL
			)
		);
		assert_eq!(
			keys.move_up,
			GituiKeyEvent::new(
				KeyCode::Char('h'),
				KeyModifiers::NONE
			)
		);
	}
}
