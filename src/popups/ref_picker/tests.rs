use super::*;
use crate::queue::Action;
use crossbeam_channel::{unbounded, Receiver};
use std::{
	path::Path,
	time::{Duration, Instant},
};

fn picker(
	path: &Path,
) -> (RefPicker, Receiver<AsyncGitNotification>) {
	let mut env = Environment::test_env();
	env.repo.replace(path.to_owned().into());
	let (sender, receiver) = unbounded();
	env.sender_git = sender;
	(RefPicker::new(&env), receiver)
}

fn finish(
	picker: &mut RefPicker,
	rx: &Receiver<AsyncGitNotification>,
) -> Result<()> {
	let deadline = Instant::now() + Duration::from_secs(5);
	while picker.any_work_pending() {
		picker.update_git(rx.recv_deadline(deadline)?);
	}
	Ok(())
}

fn key(code: KeyCode) -> Event {
	Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

#[test]
fn late_remote_list_cannot_replace_the_local_tab() -> Result<()> {
	let (dir, repo) = git2_testing::repo_init();
	let tip = repo.head()?.peel_to_commit()?;
	repo.branch("aaa", &tip, false)?;
	repo.reference(
		"refs/remotes/origin/topic",
		tip.id(),
		false,
		"test",
	)?;
	let (mut popup, rx) = picker(dir.path());
	popup.open_branches()?;
	finish(&mut popup, &rx)?;
	assert!(popup.selected().is_some_and(Item::current));
	assert_eq!(popup.refs.items[1].name(), "aaa");
	popup.event(&key(KeyCode::Tab))?;
	assert!(popup.selected().is_none());
	let late = rx.recv_timeout(Duration::from_secs(5))?;
	popup.event(&key(KeyCode::Tab))?;
	popup.update_git(late);
	finish(&mut popup, &rx)?;
	assert!(popup.selected().is_some_and(Item::current));
	popup.event(&key(KeyCode::Char('o')))?;
	popup.event(&key(KeyCode::Tab))?;
	finish(&mut popup, &rx)?;
	assert_eq!(popup.input.get_text(), "o");
	assert_eq!(
		popup.selected().map(Item::name),
		Some("origin/topic")
	);
	Ok(())
}

#[test]
fn filtered_actions_and_preview_use_the_same_tag() -> Result<()> {
	let (dir, repo) = git2_testing::repo_init();
	let old = repo.head()?.peel_to_commit()?;
	let sig = repo.signature()?;
	let tip = repo.commit(
		Some("HEAD"),
		&sig,
		&sig,
		"latest",
		&old.tree()?,
		&[&old],
	)?;
	repo.tag_lightweight(
		"a",
		repo.find_commit(tip)?.as_object(),
		false,
	)?;
	repo.tag_lightweight("v3.2/中文", old.as_object(), false)?;
	let (mut popup, rx) = picker(dir.path());
	popup.open_tags(TagTarget::Head)?;
	popup.update_git(rx.recv_timeout(Duration::from_secs(5))?);
	assert_eq!(popup.selected().map(Item::name), Some("a"));
	popup.event(&Event::Paste("v3.2/文\nignored".into()))?;
	popup.event(&key(KeyCode::Left))?;
	popup.event(&key(KeyCode::Char('中')))?;
	finish(&mut popup, &rx)?;
	assert_eq!(popup.input.get_text(), "v3.2/中文");
	assert_eq!(popup.selected().map(Item::name), Some("v3.2/中文"));
	assert_eq!(popup.preview.len(), 1);
	assert_eq!(popup.preview[0].id, old.id().into());
	assert!(popup.queue.pop().is_none());
	popup.event(&key(KeyCode::Char(' ')))?;
	popup.event(&Event::Key(KeyEvent::new(
		KeyCode::Char('D'),
		KeyModifiers::SHIFT,
	)))?;
	assert!(
		matches!(popup.queue.pop(), Some(InternalEvent::ConfirmAction(Action::DeleteTag(name))) if name == "v3.2/中文")
	);
	popup.event(&key(KeyCode::Char('s')))?;
	assert!(
		matches!(popup.queue.pop(), Some(InternalEvent::ShowRefInLog(id)) if id == old.id().into())
	);
	assert!(!popup.is_visible());
	assert_eq!(repo.head()?.target(), Some(tip));
	Ok(())
}

#[test]
fn unready_log_never_falls_back_to_tagging_head() -> Result<()> {
	let (dir, _repo) = git2_testing::repo_init();
	let (mut popup, rx) = picker(dir.path());
	popup.open_tags(TagTarget::Log(None))?;
	finish(&mut popup, &rx)?;
	assert!(popup.refs.head.is_some());
	assert!(popup.tag_target().is_none());
	popup.event(&key(KeyCode::Char(' ')))?;
	popup.event(&key(KeyCode::Char('c')))?;
	assert!(matches!(
		popup.queue.pop(),
		Some(InternalEvent::ShowErrorMsg(_))
	));
	Ok(())
}

#[test]
fn empty_lists_never_checkout_or_delete() -> Result<()> {
	let (dir, _) = git2_testing::repo_init_empty();
	let (mut popup, rx) = picker(dir.path());
	for source in [Source::Tags, Source::Local, Source::Remote] {
		popup.open(source, TagTarget::Head)?;
		finish(&mut popup, &rx)?;
		assert!(popup.refs.items.is_empty());
		for code in [
			KeyCode::End,
			KeyCode::Down,
			KeyCode::PageDown,
			KeyCode::Enter,
			KeyCode::Char(' '),
			KeyCode::Enter,
		] {
			popup.event(&key(code))?;
		}
		popup.event(&Event::Key(KeyEvent::new(
			KeyCode::Char('D'),
			KeyModifiers::SHIFT,
		)))?;
		assert!(popup.is_visible());
		assert!(popup.selected().is_none());
		assert!(popup.queue.pop().is_none());
	}
	Ok(())
}
