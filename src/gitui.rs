use std::time::Instant;

use anyhow::Result;
use asyncgit::{sync::utils::repo_work_dir, AsyncGitNotification};
use crossbeam_channel::{never, tick, unbounded, Receiver};
use scopetime::scope_time;

#[cfg(test)]
use crossterm::event::{KeyCode, KeyModifiers};

use crate::{
	app::{App, QuitState},
	args::CliArgs,
	draw,
	input::{Input, InputEvent, InputState},
	keys::KeyConfig,
	select_event,
	spinner::Spinner,
	ui::style::Theme,
	watcher::RepoWatcher,
	AsyncAppNotification, AsyncNotification, QueueEvent, Updater,
	SPINNER_INTERVAL, TICK_INTERVAL,
};

pub struct Gitui {
	app: crate::app::App,
	rx_input: Receiver<InputEvent>,
	rx_git: Receiver<AsyncGitNotification>,
	rx_app: Receiver<AsyncAppNotification>,
	rx_ticker: Receiver<Instant>,
	rx_watcher: Receiver<()>,
}

impl Gitui {
	pub(crate) fn new(
		cliargs: CliArgs,
		theme: Theme,
		key_config: &KeyConfig,
		updater: Updater,
	) -> Result<Self, anyhow::Error> {
		let (tx_git, rx_git) = unbounded();
		let (tx_app, rx_app) = unbounded();

		let input = Input::new();

		let (rx_ticker, rx_watcher) = match updater {
			Updater::NotifyWatcher => {
				let repo_watcher = RepoWatcher::new(
					repo_work_dir(&cliargs.repo_path)?.as_str(),
				);

				(never(), repo_watcher.receiver())
			}
			Updater::Ticker => (tick(TICK_INTERVAL), never()),
		};

		let app = App::new(
			cliargs,
			tx_git,
			tx_app,
			input.clone(),
			theme,
			key_config.clone(),
		)?;

		Ok(Self {
			app,
			rx_input: input.receiver(),
			rx_git,
			rx_app,
			rx_ticker,
			rx_watcher,
		})
	}

	pub(crate) fn run_main_loop<B: ratatui::backend::Backend>(
		&mut self,
		terminal: &mut ratatui::Terminal<B>,
	) -> Result<QuitState, anyhow::Error>
	where
		<B as ratatui::backend::Backend>::Error:
			'static + Send + Sync,
	{
		let spinner_ticker = tick(SPINNER_INTERVAL);
		let mut spinner = Spinner::default();

		// App::new already called show() on the initial tab, starting its Git jobs.
		self.app.update_commands();
		self.draw(terminal)?;
		spinner.set_state(self.app.any_work_pending());

		loop {
			let event = select_event(
				&self.rx_input,
				&self.rx_git,
				&self.rx_app,
				&self.rx_ticker,
				&self.rx_watcher,
				&spinner_ticker,
			)?;

			{
				if matches!(event, QueueEvent::SpinnerUpdate) {
					if self.app.tick_key_sequence(Instant::now()) {
						self.draw(terminal)?;
					}
					spinner.update();
					spinner.draw(terminal)?;
					continue;
				}

				scope_time!("loop");

				match event {
					QueueEvent::InputEvent(ev) => {
						if matches!(
							ev,
							InputEvent::State(InputState::Polling)
						) {
							//Note: external ed closed, we need to re-hide cursor
							terminal.hide_cursor()?;
						}
						self.app.event(ev)?;
					}
					QueueEvent::Tick | QueueEvent::Notify => {
						self.app.update()?;
					}
					QueueEvent::AsyncEvent(ev) => {
						if !matches!(
							ev,
							AsyncNotification::Git(
								AsyncGitNotification::FinishUnchanged
							)
						) {
							self.app.update_async(ev)?;
						}
					}
					QueueEvent::SpinnerUpdate => unreachable!(),
				}

				self.draw(terminal)?;

				spinner.set_state(self.app.any_work_pending());
				spinner.draw(terminal)?;

				if self.app.is_quit() {
					break;
				}
			}
		}

		Ok(self.app.quit_state())
	}

	fn draw<B: ratatui::backend::Backend>(
		&self,
		terminal: &mut ratatui::Terminal<B>,
	) -> Result<(), B::Error> {
		draw(terminal, &self.app)
	}

	#[cfg(test)]
	fn update_async(&mut self, event: crate::AsyncNotification) {
		self.app.update_async(event).unwrap();
	}

	#[cfg(test)]
	fn input_event(
		&mut self,
		code: KeyCode,
		modifiers: KeyModifiers,
	) {
		let event = crossterm::event::KeyEvent::new(code, modifiers);
		self.app
			.event(crate::input::InputEvent::Input(
				crossterm::event::Event::Key(event),
			))
			.unwrap();
	}

	#[cfg(test)]
	fn wait_for_async_git_notification(
		&self,
		expected: AsyncGitNotification,
	) {
		let deadline =
			Instant::now() + std::time::Duration::from_secs(5);
		loop {
			let actual =
				self.rx_git.recv_deadline(deadline).unwrap_or_else(
					|err| panic!("waiting for {expected:?}: {err}"),
				);
			if actual == expected {
				break;
			}
		}
	}

	#[cfg(test)]
	fn update(&mut self) {
		self.app.update().unwrap();
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use asyncgit::{sync::RepoPath, AsyncGitNotification};
	use crossterm::event::{KeyCode, KeyModifiers};
	use git2_testing::repo_init_suffix;
	use insta::assert_snapshot;
	use ratatui::{backend::TestBackend, Terminal};

	use crate::{
		args::CliArgs, gitui::Gitui, keys::KeyConfig,
		ui::style::Theme, AsyncNotification, Updater,
	};

	// Macro adapted from: https://insta.rs/docs/cmd/
	macro_rules! apply_common_filters {
		{} => {
			let mut settings = insta::Settings::clone_current();
			// Windows and MacOS
			// We don't match on the full path, but on the suffix we pass to `repo_init_suffix` below.
			settings.add_filter(r" *\[…\]\S+-insta/?", "[TEMP_FILE]");
			// Linux Temp Folder
			settings.add_filter(r" */tmp/\.tmp\S+-insta/", "[TEMP_FILE]");
			settings.add_filter(r"│[a-f0-9]{7} ", "│[AAAAA] ");
			let _bound = settings.bind_to_scope();
		}
	}

	fn test_app(repo_path: RepoPath, keys: &KeyConfig) -> Gitui {
		let cliargs = CliArgs {
			theme: PathBuf::from("theme.ron"),
			select_file: None,
			repo_path,
			notify_watcher: false,
			key_bindings_path: None,
			key_symbols_path: None,
		};
		Gitui::new(cliargs, Theme::default(), keys, Updater::Ticker)
			.expect("start GitUI")
	}

	#[test]
	fn key_sequences_follow_popup_focus() -> anyhow::Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut terminal = Terminal::new(TestBackend::new(90, 28))?;
		let mut type_keys = |gitui: &mut Gitui,
		                     keys: &str|
		 -> anyhow::Result<String> {
			for c in keys.chars() {
				let modifiers = if c.is_ascii_uppercase() {
					KeyModifiers::SHIFT
				} else {
					KeyModifiers::NONE
				};
				gitui.input_event(KeyCode::Char(c), modifiers);
			}
			gitui.draw(&mut terminal)?;
			Ok(terminal.backend().to_string())
		};

		assert!(type_keys(&mut gitui, "gT")?.contains("┌Unstaged"));
		assert!(type_keys(&mut gitui, "6")?.contains("┌Reflog "));
		assert!(type_keys(&mut gitui, "gt")?.contains("┌Reflog "));
		assert!(type_keys(&mut gitui, "1")?.contains("┌Unstaged"));
		let input = "ggGghgtgTzzztzb]m[c''nNza";
		assert!(type_keys(&mut gitui, "b")?.contains("╭ Branches"));
		assert!(type_keys(&mut gitui, input)?.contains(input));
		gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
		let branches = type_keys(&mut gitui, "b ")?;
		assert!(branches.contains(" Actions "));
		assert_eq!(type_keys(&mut gitui, "g")?, branches);
		let later = std::time::Instant::now()
			+ std::time::Duration::from_millis(500);
		assert!(gitui.app.tick_key_sequence(later));
		let hint = type_keys(&mut gitui, "")?;
		assert!(hint.contains("[gg] Top"));
		assert!(!hint.contains("[gh]"));
		assert!(!hint.contains("[gt]"));
		assert_eq!(type_keys(&mut gitui, "t")?, branches);
		type_keys(&mut gitui, "c")?;
		assert!(type_keys(&mut gitui, input)?.contains(input));
		Ok(())
	}

	#[test]
	fn ref_pickers_open_on_every_tab() -> anyhow::Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut terminal = Terminal::new(TestBackend::new(68, 14))?;
		for tab in '1'..='6' {
			gitui.input_event(KeyCode::Char(tab), KeyModifiers::NONE);
			gitui
				.input_event(KeyCode::Char('T'), KeyModifiers::SHIFT);
			gitui.draw(&mut terminal)?;
			assert!(!terminal
				.backend()
				.to_string()
				.contains("╭ Tags"));
			for (key, title) in [('b', "╭ Branches"), ('t', "╭ Tags")]
			{
				gitui.input_event(
					KeyCode::Char(key),
					KeyModifiers::NONE,
				);
				gitui.draw(&mut terminal)?;
				let view = terminal.backend().to_string();
				assert!(view.contains(title), "tab {tab}: {view}");
				assert!(view.contains("Actions [Space]"));
				gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
			}
		}
		Ok(())
	}

	#[test]
	fn ref_pickers_float_over_the_current_tab() -> anyhow::Result<()>
	{
		let (dir, _repo) = git2_testing::repo_init();
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		for (w, h) in [(68, 14), (90, 24), (113, 31), (240, 72)] {
			let mut term = Terminal::new(TestBackend::new(w, h))?;
			gitui.draw(&mut term)?;
			let status = term.backend().buffer()[(0, 2)].clone();
			assert_eq!(status.symbol(), "┌");
			for key in ['b', 't'] {
				gitui.input_event(
					KeyCode::Char(key),
					KeyModifiers::NONE,
				);
				gitui.draw(&mut term)?;
				let buf = term.backend().buffer();
				let corner = |symbol: &str| {
					buf.area()
						.positions()
						.find(|&pos| buf[pos].symbol() == symbol)
						.expect("missing picker corner")
				};
				let start = corner("╭");
				let end = corner("╯");
				assert!(start.x >= 3 && start.y >= 2);
				assert!(start.x.abs_diff(w - end.x - 1) <= 1);
				assert!(start.y.abs_diff(h - end.y - 1) <= 1);
				assert!(
					end.x - start.x < 136 && end.y - start.y < 38
				);
				if start.y > 2 {
					assert!(term
						.backend()
						.to_string()
						.contains("┌Unstaged"));
				}
				assert_eq!(buf[(0, 2)].symbol(), status.symbol());
				assert_eq!(
					Some(buf[(0, 2)].fg),
					Theme::default().block(false).fg
				);
				assert_ne!(buf[start].fg, buf[(0, 2)].fg);
				gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
				gitui.draw(&mut term)?;
				assert_eq!(term.backend().buffer()[(0, 2)], status);
			}
		}
		Ok(())
	}

	#[test]
	fn ref_preview_pages_without_moving_the_selection(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let sig = repo.signature()?;
		let mut tip = repo.head()?.peel_to_commit()?;
		for i in 1..=16 {
			let id = repo.commit(
				Some("HEAD"),
				&sig,
				&sig,
				&format!("revision-{i:02}"),
				&tip.tree()?,
				&[&tip],
			)?;
			tip = repo.find_commit(id)?;
		}
		for name in ["topic-a", "topic-b"] {
			repo.branch(name, &tip, false)?;
			repo.tag_lightweight(name, tip.as_object(), false)?;
		}
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut term = Terminal::new(TestBackend::new(68, 14))?;
		for keys in ["btop", "ttop"] {
			filter_refs(&mut gitui, keys);
			gitui.draw(&mut term)?;
			let mut press = |code,
			                 modifiers|
			 -> anyhow::Result<String> {
				gitui.input_event(code, modifiers);
				gitui.draw(&mut term)?;
				let screen = term.backend().to_string();
				assert!(screen.contains("Preview [^u ^d]"));
				let (_, history) = screen
					.split_once("History · topic-a")
					.expect("selection and filter retained");
				let (page, _) =
					history.split_once('╰').expect("picker footer");
				Ok(page.to_owned())
			};
			let first =
				press(KeyCode::Char('u'), KeyModifiers::CONTROL)?;
			let second =
				press(KeyCode::Char('d'), KeyModifiers::CONTROL)?;
			assert!(first.contains("revision-16"));
			assert!(!second.contains("revision-16"));
			let track = |page: &str| {
				page.chars()
					.filter(|c| matches!(c, '█' | '║'))
					.collect::<String>()
			};
			assert_eq!(track(&first), "█║║║");
			assert_eq!(track(&second), "║█║║");
			assert_eq!(
				press(KeyCode::PageUp, KeyModifiers::SHIFT)?,
				first
			);
			assert_eq!(
				press(KeyCode::PageDown, KeyModifiers::SHIFT)?,
				second
			);
			assert_eq!(
				press(KeyCode::Char(' '), KeyModifiers::NONE)?,
				second
			);
			assert_eq!(
				press(KeyCode::Char('u'), KeyModifiers::CONTROL)?,
				first
			);
			assert_eq!(
				press(KeyCode::Char('d'), KeyModifiers::CONTROL)?,
				second
			);
			gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
		}
		Ok(())
	}

	#[test]
	fn log_checkout_waits_for_confirmation_before_detaching(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let first = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		let head = repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			"second",
			&first.tree()?,
			&[&first],
		)?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut term = Terminal::new(TestBackend::new(68, 14))?;
		gitui.input_event(KeyCode::Char('2'), KeyModifiers::NONE);
		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);
		gitui.update();
		gitui.input_event(KeyCode::End, KeyModifiers::NONE);
		gitui.input_event(KeyCode::Char('S'), KeyModifiers::SHIFT);
		gitui.draw(&mut term)?;
		assert!(!term
			.backend()
			.to_string()
			.contains("Check out commit?"));
		assert!(!repo.head_detached()?);
		let press = |ui: &mut Gitui, key| {
			ui.input_event(key, KeyModifiers::NONE)
		};
		press(&mut gitui, KeyCode::Char('c'));
		gitui.draw(&mut term)?;
		let view = term.backend().to_string();
		assert!(view.contains("Check out commit?"));
		assert!(view.contains(&format!(
			"{}  initial",
			&first.id().to_string()[..7]
		)));
		assert!(view.contains("detach HEAD"));
		assert_eq!(repo.head()?.target(), Some(head));
		assert!(!repo.head_detached()?);
		press(&mut gitui, KeyCode::Home);
		press(&mut gitui, KeyCode::Esc);
		assert_eq!(repo.head()?.target(), Some(head));
		assert!(!repo.head_detached()?);
		press(&mut gitui, KeyCode::Char('c'));
		press(&mut gitui, KeyCode::Enter);
		assert!(repo.head_detached()?);
		assert_eq!(repo.head()?.target(), Some(first.id()));
		Ok(())
	}

	fn filter_refs(gitui: &mut Gitui, keys: &str) {
		for c in keys.chars() {
			gitui.input_event(KeyCode::Char(c), KeyModifiers::NONE);
		}
		for _ in 0..2 {
			let event = AsyncGitNotification::RefPicker;
			gitui.wait_for_async_git_notification(event);
			gitui.update_async(AsyncNotification::Git(event));
		}
	}

	#[test]
	fn picker_checkout_cancel_keeps_the_filtered_selection(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let tip = repo.head()?.peel_to_commit()?;
		for name in ["topic-a", "topic-b"] {
			repo.branch(name, &tip, false)?;
			repo.tag_lightweight(name, tip.as_object(), false)?;
		}
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut term = Terminal::new(TestBackend::new(46, 14))?;
		for (keys, title) in
			[("btop", "Switch branch?"), ("ttop", "Check out tag?")]
		{
			let original = repo.head()?.name()?.to_owned();
			filter_refs(&mut gitui, keys);
			gitui.input_event(KeyCode::Down, KeyModifiers::NONE);
			if keys == "ttop" {
				gitui.input_event(
					KeyCode::Char(' '),
					KeyModifiers::NONE,
				);
			}
			gitui.draw(&mut term)?;
			let picker = term.backend().to_string();
			gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
			gitui.draw(&mut term)?;
			let view = term.backend().to_string();
			assert!(view.contains(title), "{view}");
			assert!(view.contains(&format!(
				"{}  topic-b",
				&tip.id().to_string()[..7]
			)));
			assert_eq!(view.contains("detach HEAD"), keys == "ttop");
			assert_eq!(repo.head()?.name()?, original);
			gitui.input_event(KeyCode::Up, KeyModifiers::NONE);
			gitui.input_event(KeyCode::Char('x'), KeyModifiers::NONE);
			gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
			gitui.draw(&mut term)?;
			assert_eq!(term.backend().to_string(), picker);
			assert_eq!(repo.head()?.name()?, original);
			gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
			gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
			gitui.draw(&mut term)?;
			assert!(!term
				.backend()
				.to_string()
				.contains("History ·"));
			if keys == "btop" {
				assert_eq!(
					repo.head()?.name()?,
					"refs/heads/topic-b"
				);
			} else {
				assert!(repo.head_detached()?);
			}
		}
		Ok(())
	}

	#[test]
	fn branch_checkout_resets_to_keep_changes_after_cancel(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let tip = repo.head()?.peel_to_commit()?;
		repo.branch("topic", &tip, false)?;
		let file = dir.path().join("local.txt");
		std::fs::write(&file, "local edits")?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		filter_refs(&mut gitui, "btop");
		let mut term = Terminal::new(TestBackend::new(68, 14))?;
		let mut press = |code| -> anyhow::Result<String> {
			gitui.input_event(code, KeyModifiers::NONE);
			gitui.draw(&mut term)?;
			Ok(term.backend().to_string())
		};
		assert!(press(KeyCode::Enter)?.contains("Keep local changes"));
		assert!(press(KeyCode::Down)?
			.contains("Discard all local changes"));
		assert!(press(KeyCode::Esc)?.contains("History · topic"));
		assert!(press(KeyCode::Enter)?.contains("Keep local changes"));
		assert!(!press(KeyCode::Enter)?.contains("History ·"));
		assert_eq!(repo.head()?.name()?, "refs/heads/topic");
		assert_eq!(std::fs::read_to_string(file)?, "local edits");
		Ok(())
	}

	#[test]
	fn checkout_rejects_a_moved_branch_before_discarding_changes(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let first = repo.head()?.peel_to_commit()?;
		repo.branch("topic", &first, false)?;
		let file = dir.path().join("tracked.txt");
		std::fs::write(&file, "original")?;
		let mut index = repo.index()?;
		index.add_path(std::path::Path::new("tracked.txt"))?;
		index.write()?;
		let tree = repo.find_tree(index.write_tree()?)?;
		let sig = repo.signature()?;
		let head = repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			"second",
			&tree,
			&[&first],
		)?;
		std::fs::write(&file, "do not discard")?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		filter_refs(&mut gitui, "btop");
		gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
		gitui.input_event(KeyCode::Down, KeyModifiers::NONE);
		repo.reference("refs/heads/topic", head, true, "move tip")?;
		gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
		let mut term = Terminal::new(TestBackend::new(90, 24))?;
		gitui.draw(&mut term)?;
		assert!(term
			.backend()
			.to_string()
			.contains("Branch changed."));
		assert_ne!(repo.head()?.name()?, "refs/heads/topic");
		assert_eq!(std::fs::read_to_string(file)?, "do not discard");
		Ok(())
	}

	#[test]
	fn create_tag_uses_log_selection_or_status_head(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let parent = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		let head = repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			"second",
			&parent.tree()?,
			&[&parent],
		)?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		gitui.input_event(KeyCode::Char('2'), KeyModifiers::NONE);
		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);
		gitui.update();
		gitui.input_event(KeyCode::End, KeyModifiers::NONE);
		for (name, target) in [("log", parent.id()), ("status", head)]
		{
			for c in format!("t c{name}").chars() {
				gitui.input_event(
					KeyCode::Char(c),
					KeyModifiers::NONE,
				);
			}
			gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
			assert_eq!(
				repo.refname_to_id(&format!("refs/tags/{name}"))?,
				target
			);
			assert_eq!(repo.head()?.target(), Some(head));
			gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
			gitui.input_event(KeyCode::Char('1'), KeyModifiers::NONE);
		}
		Ok(())
	}

	#[test]
	fn duplicate_tag_error_keeps_the_name_editable(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let head = repo.head()?.peel_to_commit()?;
		repo.tag_lightweight("v1", head.as_object(), false)?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		for c in "t cv1".chars() {
			gitui.input_event(KeyCode::Char(c), KeyModifiers::NONE);
		}
		gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
		for (w, h) in [(105, 25), (68, 14), (46, 16)] {
			let mut terminal = Terminal::new(TestBackend::new(w, h))?;
			gitui.draw(&mut terminal)?;
			assert!(terminal
				.backend()
				.to_string()
				.contains("tag error:"));
		}
		gitui.input_event(KeyCode::Esc, KeyModifiers::NONE);
		gitui.input_event(KeyCode::Char('a'), KeyModifiers::NONE);
		gitui.input_event(KeyCode::Enter, KeyModifiers::NONE);
		assert_eq!(repo.refname_to_id("refs/tags/v1a")?, head.id());
		Ok(())
	}

	#[test]
	fn log_search_remembers_confirmed_input_not_canceled_edits(
	) -> anyhow::Result<()> {
		let (dir, _repo) = git2_testing::repo_init();
		let mut keys = KeyConfig::default();
		keys.keys.log_find.code = KeyCode::Char('/');
		let mut gitui = test_app(dir.path().to_owned().into(), &keys);
		let mut terminal = Terminal::new(TestBackend::new(90, 24))?;
		let key = |c| KeyCode::Char(c);
		let mut send = |code, modifiers| -> anyhow::Result<String> {
			gitui.input_event(code, modifiers);
			gitui.draw(&mut terminal)?;
			Ok(terminal.backend().to_string())
		};
		let plain = KeyModifiers::NONE;
		let ctrl = KeyModifiers::CONTROL;
		send(key('2'), plain)?;
		assert!(send(key('/'), plain)?.contains("search text"));
		send(key('A'), KeyModifiers::SHIFT)?;
		send(key('中'), plain)?;
		send(KeyCode::Down, plain)?;
		send(key(' '), plain)?;
		send(KeyCode::Down, plain)?;
		send(key(' '), plain)?;
		send(KeyCode::Enter, plain)?;
		let reopened = send(key('/'), plain)?;
		assert!(reopened.contains("│A中"));
		assert!(reopened.contains("[X] fuzzy search"));
		assert!(reopened.contains("[X] case sensitive"));
		assert!(send(key('x'), plain)?.contains("│A中x"));
		assert!(send(key('j'), ctrl)?.contains("commit sha"));
		send(key('a'), plain)?;
		assert!(send(KeyCode::Esc, plain)?.contains("│A中x"));
		let toggled = send(key('p'), KeyModifiers::ALT)?;
		assert!(toggled.contains(" HEAD ["));
		assert!(toggled.contains("│A中x"));
		assert!(send(key('u'), ctrl)?.contains("search text"));
		assert!(send(KeyCode::Enter, plain)?.contains("search text"));
		send(KeyCode::Down, plain)?;
		send(key(' '), plain)?;
		assert!(send(KeyCode::Esc, plain)?.contains("'A中'"));
		assert!(!send(KeyCode::Esc, plain)?.contains("'A中'"));
		let restored = send(key('/'), plain)?;
		assert!(restored.contains("│A中 "));
		assert!(restored.contains("[X] fuzzy search"));
		Ok(())
	}

	#[test]
	fn log_tab_only_moves_forward_when_a_destination_exists(
	) -> anyhow::Result<()> {
		let (dir, repo) = git2_testing::repo_init();
		let parent = repo.head()?.peel_to_commit()?;
		let sig = repo.signature()?;
		repo.commit(
			Some("HEAD"),
			&sig,
			&sig,
			"second",
			&parent.tree()?,
			&[&parent],
		)?;
		let mut gitui = test_app(
			dir.path().to_owned().into(),
			&KeyConfig::default(),
		);
		let mut terminal = Terminal::new(TestBackend::new(90, 14))?;
		gitui.input_event(KeyCode::Char('2'), KeyModifiers::NONE);
		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);
		gitui.update();
		let mut send = |code, modifiers| -> anyhow::Result<String> {
			gitui.input_event(code, modifiers);
			gitui.draw(&mut terminal)?;
			Ok(terminal.backend().to_string())
		};
		assert!(send(KeyCode::Char('G'), KeyModifiers::SHIFT)?
			.contains("All refs 1/2"));
		let back = send(KeyCode::Char('o'), KeyModifiers::CONTROL)?;
		assert!(back.contains("All refs 2/2"));
		assert!(back.contains("Forward [^i/⇥]"));
		assert!(send(KeyCode::Tab, KeyModifiers::NONE)?
			.contains("All refs 1/2"));
		assert!(send(KeyCode::Char('i'), KeyModifiers::CONTROL)?
			.contains("All refs 1/2"));
		assert!(send(KeyCode::Tab, KeyModifiers::NONE)?
			.contains("┌Files at"));
		Ok(())
	}

	#[test]
	fn gitui_starts() {
		apply_common_filters!();

		let (temp_dir, _repo) = repo_init_suffix(Some("-insta"));
		let key_config = KeyConfig::default();
		let mut gitui =
			test_app(temp_dir.path().to_owned().into(), &key_config);

		let mut terminal =
			Terminal::new(TestBackend::new(90, 12)).unwrap();

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!("app_loading", terminal.backend());

		let event =
			AsyncNotification::Git(AsyncGitNotification::Status);
		gitui.update_async(event);

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!("app_loading_finished", terminal.backend());

		gitui.input_event(KeyCode::Char('2'), KeyModifiers::empty());
		gitui.input_event(
			key_config.keys.tab_log.code,
			key_config.keys.tab_log.modifiers,
		);

		gitui.wait_for_async_git_notification(
			AsyncGitNotification::Log,
		);

		gitui.update();

		gitui.draw(&mut terminal).unwrap();

		assert_snapshot!(
			"app_log_tab_showing_one_commit",
			terminal.backend()
		);
	}
}
