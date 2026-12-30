use super::{
	key_list::{key_match, KeysList},
	KeyScope, Navigation,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::{Duration, Instant};

const HINT_DELAY: Duration = Duration::from_millis(200);
const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
pub enum ResolvedKey {
	Key(KeyEvent),
	Navigate(Navigation),
}

impl ResolvedKey {
	fn action(action: Navigation, keys: &KeysList) -> Self {
		action.binding(keys).map_or(Self::Navigate(action), |key| {
			Self::Key((&key).into())
		})
	}
}

struct Pending {
	prefix: String,
	scope: KeyScope,
	last_key: Instant,
	hint: Option<String>,
}

impl Pending {
	fn expired(&self, now: Instant) -> bool {
		now.duration_since(self.last_key) >= TIMEOUT
	}

	fn matches<'a>(
		&'a self,
		keys: &'a KeysList,
	) -> impl Iterator<Item = &'a (String, Navigation)> {
		keys.sequences.iter().filter(|(seq, action)| {
			seq.starts_with(&self.prefix)
				&& action.available(self.scope)
		})
	}

	fn show_hint(&mut self, keys: &KeysList) {
		self.hint = Some(crate::strings::sequence_hint(
			&self.prefix,
			self.matches(keys),
		));
	}
}

#[derive(Default)]
pub struct KeySequence {
	pending: Option<Pending>,
}

impl KeySequence {
	pub const fn is_pending(&self) -> bool {
		self.pending.is_some()
	}

	pub fn hint(&self) -> Option<&str> {
		self.pending.as_ref()?.hint.as_deref()
	}

	/// Request a redraw only when the hint appears or disappears.
	pub fn tick(&mut self, keys: &KeysList, now: Instant) -> bool {
		let Some(pending) = &mut self.pending else {
			return false;
		};
		if pending.expired(now) {
			let visible = pending.hint.is_some();
			self.cancel();
			return visible;
		}
		if pending.hint.is_none()
			&& now.duration_since(pending.last_key) >= HINT_DELAY
		{
			pending.show_hint(keys);
			return true;
		}
		false
	}

	pub fn cancel(&mut self) {
		self.pending = None;
	}

	pub fn retain_scope(&mut self, scope: KeyScope) {
		if self.pending.as_ref().is_some_and(|p| p.scope != scope) {
			self.cancel();
		}
	}

	/// Only complete sequences reach the normal single-key dispatch.
	/// Never replay a mistyped suffix as a standalone Git command.
	pub fn resolve(
		&mut self,
		key: KeyEvent,
		scope: KeyScope,
		keys: &KeysList,
		now: Instant,
	) -> Option<ResolvedKey> {
		if scope == KeyScope::Blocked || key_match(&key, keys.exit) {
			self.cancel();
			return Some(ResolvedKey::Key(key));
		}
		self.retain_scope(scope);
		let pending = self.pending.take().filter(|p| !p.expired(now));
		if pending.is_some()
			&& (key.code == KeyCode::Esc
				|| key_match(&key, keys.exit_popup))
		{
			return None;
		}
		let character = character(key);
		if pending.is_none() || character.is_none() {
			// Preview shortcuts take priority over list motions only
			// while the picker owns input.
			if scope == KeyScope::RefPicker
				&& keys.preview_page(&key).is_some()
			{
				return Some(ResolvedKey::Key(key));
			}
			if let Some((_, action)) = keys
				.motions()
				.into_iter()
				.find(|(binding, action)| {
					binding.code != KeyCode::Null
						&& action.available(scope)
						&& key_match(&key, *binding)
				}) {
				return Some(ResolvedKey::Navigate(action));
			}
		}
		let Some(c) = character else {
			return Some(ResolvedKey::Key(key));
		};
		let mut pending = if let Some(p) = pending {
			Pending { last_key: now, ..p }
		} else if keys.sequences.iter().any(|(seq, action)| {
			seq.starts_with(c) && action.available(scope)
		}) {
			Pending {
				prefix: String::new(),
				scope,
				last_key: now,
				hint: None,
			}
		} else {
			return Some(ResolvedKey::Key(key));
		};
		pending.prefix.push(c);
		let (seq, action) = pending.matches(keys).next()?;
		if *seq == pending.prefix {
			return Some(ResolvedKey::action(*action, keys));
		}
		if pending.hint.is_some() {
			pending.show_hint(keys);
		}
		self.pending = Some(pending);
		None
	}
}

const fn character(key: KeyEvent) -> Option<char> {
	match (key.code, key.modifiers) {
		(KeyCode::Char(c), KeyModifiers::NONE) => Some(c),
		(KeyCode::Char(c), KeyModifiers::SHIFT) => {
			Some(c.to_ascii_uppercase())
		}
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::keys::GituiKeyEvent;

	fn char_key(c: char) -> KeyEvent {
		KeyCode::Char(c).into()
	}

	#[test]
	fn quick_sequences_execute_without_showing_hints() {
		let keys = KeysList::default();
		let mut seq = KeySequence::default();
		let now = Instant::now();
		let scope = KeyScope::Log;
		for (c, binding) in
			[('g', keys.home), ('h', keys.log_jump_head)]
		{
			assert_eq!(
				seq.resolve(char_key('g'), scope, &keys, now),
				None
			);
			assert!(seq.is_pending());
			assert!(seq.hint().is_none());
			let next = now + HINT_DELAY - Duration::from_millis(1);
			assert!(!seq.tick(&keys, next));
			assert_eq!(
				seq.resolve(char_key(c), scope, &keys, next),
				Some(ResolvedKey::Key((&binding).into()))
			);
			assert!(!seq.is_pending());
			assert!(!seq.tick(&keys, now + HINT_DELAY));
			assert!(seq.hint().is_none());
		}
		for key in [
			char_key('G'),
			KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
			KeyEvent::new(KeyCode::Char('g'), KeyModifiers::SHIFT),
		] {
			assert_eq!(
				seq.resolve(key, scope, &keys, now),
				Some(ResolvedKey::Key((&keys.end).into()))
			);
		}
	}

	#[test]
	fn only_showing_and_hiding_a_hint_need_timer_redraws() {
		let keys = KeysList::default();
		let mut seq = KeySequence::default();
		let now = Instant::now();
		seq.resolve(char_key('g'), KeyScope::Log, &keys, now);
		assert!(!seq.tick(&keys, now + HINT_DELAY / 2));
		assert!(seq.hint().is_none());
		assert!(seq.tick(&keys, now + HINT_DELAY));
		let hint = seq.hint().expect("Log completions");
		assert!(hint.contains("[gg] Top"));
		assert!(hint.contains("[gh] HEAD"));
		assert!(!seq.tick(&keys, now + TIMEOUT / 2));
		assert!(seq.tick(&keys, now + TIMEOUT));
		assert!(!seq.is_pending());
		assert!(!seq.tick(&keys, now + TIMEOUT));

		seq.resolve(char_key('g'), KeyScope::Log, &keys, now);
		assert!(!seq.tick(&keys, now + TIMEOUT));
		assert!(!seq.is_pending());
	}

	#[test]
	fn longer_prefixes_keep_visible_hints_and_renew_the_timeout() {
		let mut keys = KeysList::default();
		keys.sequences
			.push(("gpg".into(), Navigation::LogToggleGraph));
		let mut seq = KeySequence::default();
		let now = Instant::now();
		let scope = KeyScope::Log;
		seq.resolve(char_key('g'), scope, &keys, now);
		assert!(seq.tick(&keys, now + HINT_DELAY));
		let next = now + TIMEOUT / 2;
		assert_eq!(
			seq.resolve(char_key('p'), scope, &keys, next),
			None
		);
		let hint = seq.hint().expect("refined completions");
		assert!(hint.starts_with("gp…  [gpg]"));
		assert!(!hint.contains("[gg]"));
		assert!(!seq.tick(&keys, now + TIMEOUT));
		assert!(seq.tick(&keys, next + TIMEOUT));
		assert!(!seq.is_pending());
	}

	#[test]
	fn cancel_timeout_and_mistyped_suffix_do_not_execute_a_command() {
		let mut keys = KeysList::default();
		keys.exit_popup = GituiKeyEvent::new(
			KeyCode::Char('q'),
			KeyModifiers::CONTROL,
		);
		let mut seq = KeySequence::default();
		let now = Instant::now();
		let scope = KeyScope::Log;
		for key in [
			KeyCode::Esc.into(),
			(&keys.exit_popup).into(),
			char_key('D'),
		] {
			assert_eq!(
				seq.resolve(char_key('g'), scope, &keys, now),
				None
			);
			assert_eq!(seq.resolve(key, scope, &keys, now), None);
			assert!(!seq.is_pending());
			assert!(!seq.tick(&keys, now + HINT_DELAY));
		}
		assert_eq!(
			seq.resolve(char_key('g'), scope, &keys, now),
			None
		);
		let h = char_key('h');
		assert_eq!(
			seq.resolve(h, scope, &keys, now + TIMEOUT),
			Some(ResolvedKey::Key(h))
		);
		assert!(!seq.is_pending());
	}

	#[test]
	fn input_and_modifier_shortcuts_pass_through_unchanged() {
		let keys = KeysList::default();
		let mut seq = KeySequence::default();
		let now = Instant::now();
		for key in [
			KeyCode::Down.into(),
			(&keys.log_jump_head).into(),
			(&keys.exit).into(),
			KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
		] {
			assert_eq!(
				seq.resolve(char_key('g'), KeyScope::Log, &keys, now),
				None
			);
			assert_eq!(
				seq.resolve(key, KeyScope::Log, &keys, now),
				Some(ResolvedKey::Key(key))
			);
			assert!(!seq.is_pending());
		}
		assert_eq!(
			seq.resolve(char_key('g'), KeyScope::Log, &keys, now),
			None
		);
		for key in
			"hggGghgtgTzzztzb]c[f]M''nN".chars().map(char_key).chain(
				keys.motions().map(|(binding, _)| (&binding).into()),
			) {
			assert_eq!(
				seq.resolve(key, KeyScope::Blocked, &keys, now),
				Some(ResolvedKey::Key(key))
			);
		}
		assert!(!seq.is_pending());
	}

	#[test]
	fn scope_changes_and_hard_exit_clear_pending_input() {
		let mut keys = KeysList::default();
		keys.exit = GituiKeyEvent::new(
			KeyCode::Char('x'),
			KeyModifiers::NONE,
		);
		let mut seq = KeySequence::default();
		let now = Instant::now();
		let scope = KeyScope::Log;
		assert_eq!(
			seq.resolve(char_key('g'), scope, &keys, now),
			None
		);
		seq.retain_scope(scope);
		assert!(seq.is_pending());
		assert!(seq.hint().is_none());
		seq.retain_scope(KeyScope::List);
		assert!(!seq.is_pending());
		assert!(!seq.tick(&keys, now + HINT_DELAY));

		assert_eq!(
			seq.resolve(char_key('g'), scope, &keys, now),
			None
		);
		let exit = (&keys.exit).into();
		assert_eq!(
			seq.resolve(exit, scope, &keys, now),
			Some(ResolvedKey::Key(exit))
		);
		assert!(!seq.is_pending());
	}

	#[test]
	fn sequences_only_offer_actions_for_the_focused_pane() {
		let keys = KeysList::default();
		let now = Instant::now();
		let mut seq = KeySequence::default();
		for (scope, first, suffix, expected, excluded) in [
			(KeyScope::Log, ']', 'M', Navigation::NextMerge, "‹]c›"),
			(
				KeyScope::Diff,
				'[',
				'f',
				Navigation::PreviousFile,
				"‹[t›",
			),
			(
				KeyScope::SingleFileDiff,
				']',
				'c',
				Navigation::NextHunk,
				"‹]f›",
			),
			(
				KeyScope::Tree,
				'z',
				'C',
				Navigation::FoldCloseRecursive,
				"[gh]",
			),
			(
				KeyScope::List,
				'z',
				'z',
				Navigation::ViewCenter,
				"[za]",
			),
		] {
			assert_eq!(
				seq.resolve(char_key(first), scope, &keys, now),
				None
			);
			assert!(seq.hint().is_none());
			let later = now + HINT_DELAY;
			assert!(seq.tick(&keys, later));
			let hint = seq.hint().expect("completion");
			assert!(!hint.contains(excluded));
			assert!(hint.contains(&format!("{first}{suffix}")));
			assert_eq!(
				seq.resolve(char_key(suffix), scope, &keys, later),
				Some(ResolvedKey::Navigate(expected))
			);
			assert!(!seq.is_pending());
		}
		assert_eq!(
			seq.resolve(
				char_key('z'),
				KeyScope::Document,
				&keys,
				now
			),
			Some(ResolvedKey::Key(char_key('z')))
		);
		assert_eq!(
			seq.resolve(char_key(']'), KeyScope::Log, &keys, now),
			None
		);
		assert_eq!(
			seq.resolve(char_key('c'), KeyScope::Log, &keys, now),
			None
		);
		assert!(!seq.is_pending());
	}

	#[test]
	fn narrow_hints_keep_complete_actions_together() {
		let mut seq = KeySequence::default();
		let keys = KeysList::default();
		let now = Instant::now();
		seq.resolve(char_key('z'), KeyScope::Tree, &keys, now);
		assert!(seq.tick(&keys, now + HINT_DELAY));
		let hint = seq.hint().expect("tree hints");
		let lines = crate::strings::hint_lines(hint, 68);
		assert!(lines.iter().all(|l| l.width() <= 68));
		assert!(lines
			.iter()
			.any(|l| l.to_string().contains("[zM] Close all")));
		assert_eq!(
			lines
				.iter()
				.map(ToString::to_string)
				.collect::<Vec<_>>()
				.join("  "),
			hint
		);
	}

	#[test]
	fn g_only_offers_top_outside_log() {
		let keys = KeysList::default();
		let mut seq = KeySequence::default();
		let now = Instant::now();
		for scope in [KeyScope::List, KeyScope::Tree] {
			assert_eq!(
				seq.resolve(char_key('g'), scope, &keys, now),
				None
			);
			let later = now + HINT_DELAY;
			assert!(seq.tick(&keys, later));
			assert_eq!(
				seq.hint(),
				Some("g…  [gg] Top  [Esc] Cancel")
			);
			assert_eq!(
				seq.resolve(char_key('h'), scope, &keys, later),
				None
			);
			assert!(!seq.is_pending());
		}
	}
}
