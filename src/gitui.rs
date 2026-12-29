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
		let branches = type_keys(&mut gitui, "b")?;
		assert!(branches.contains("┏Branches"));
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
		let input = "ggGghgtgTzzztzb]m[c''nNza";
		assert!(type_keys(&mut gitui, input)?.contains(input));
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
