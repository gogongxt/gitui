use crate::{
	popups::{
		AppOption, BlameFileOpen, CheckoutTarget, FileRevOpen,
		FileTreeOpen, InspectCommitOpen,
	},
	tabs::StashingOptions,
};
use asyncgit::sync::{
	diff::DiffLinePosition, CommitId, LogFilterSearchOptions,
};
use bitflags::bitflags;
use std::{
	cell::RefCell, collections::VecDeque, path::PathBuf, rc::Rc,
};

bitflags! {
	/// flags defining what part of the app need to update
	pub struct NeedsUpdate: u32 {
		/// [`crate::App::update`]
		const ALL = 0b001;
		/// diff may have changed (e. g. [`crate::popups::InspectCommitPopup::update_diff`])
		const DIFF = 0b010;
		/// commands might need updating ([`crate::App::update_commands`])
		const COMMANDS = 0b100;
		/// branches have changed
		const BRANCHES = 0b1000;
		/// Tag creation finished above the picker.
		const TAGS = 0b1_0000;
		/// Remotes have changed
		const REMOTES = 0b1001;
	}
}

/// data of item that is supposed to be reset
pub struct ResetItem {
	/// path to the item (folder/file)
	pub path: String,
}

///
pub enum Action {
	Reset(ResetItem),
	ResetHunk(String, u64),
	ResetLines(String, Vec<DiffLinePosition>),
	StashDrop(Vec<CommitId>),
	StashPop(CommitId),
	StashApply(CommitId),
	DeleteLocalBranch(String),
	DeleteRemoteBranch { remote: String, name: String },
	DeleteTag(String),
	DeleteRemoteTag(String, String),
	DeleteRemote(String),
	ForcePush(String, bool),
	PullMerge { incoming: usize, rebase: bool },
	AbortMerge,
	AbortRebase,
	AbortRevert,
	UndoCommit,
	PushTags,
}

#[derive(Debug)]
pub enum StackablePopupOpen {
	///
	BlameFile(BlameFileOpen),
	///
	FileRevlog(FileRevOpen),
	///
	FileTree(FileTreeOpen),
	///
	InspectCommit(InspectCommitOpen),
	///
	CompareCommits(InspectCommitOpen),
}

pub enum AppTabs {
	Status,
	Log,
	Files,
	Stashing,
	Stashlist,
	Reflog,
}

///
pub enum InternalEvent {
	///
	ConfirmAction(Action),
	///
	ConfirmedAction(Action),
	///
	ShowErrorMsg(String),
	///
	ShowInfoMsg(String),
	/// Like `ShowInfoMsg` but with a green label line shown above the
	/// body. Used for copy-success popups so the "Copied Text:" label
	/// stands out from the copied content.
	ShowInfoLabeledMsg(String, String),
	///
	Update(NeedsUpdate),
	ToggleCommandBar,
	///
	StatusLastFileMoved,
	/// open commit msg input
	OpenCommit,
	///
	PopupStashing(StashingOptions),
	///
	TabSwitchStatus,
	///
	TabSwitch(AppTabs),
	///
	SelectCommitInRevlog(CommitId),
	///
	TagCommit(CommitId),
	///
	ShowRefInLog(CommitId),
	///
	CreateBranch,
	///
	RenameRemote(String),
	///
	UpdateRemoteUrl(String, String),
	///
	RenameBranch(String, String),
	///
	SelectBranch,
	ConfirmCheckout(CheckoutTarget),
	CheckedOut,
	BranchCreated,
	///
	OpenExternalEditor(Option<String>, Option<u32>),
	///
	Pull(String),
	///
	OptionSwitched(AppOption),
	///
	OpenFuzzyFinder(Vec<String>),
	///
	OpenLogSearchPopup(LogFilterSearchOptions),
	ToggleLogScope,
	///
	FuzzyFinderChanged(String),
	///
	FetchRemotes,
	///
	OpenPopup(StackablePopupOpen),
	///
	PopupStackPop,
	///
	PopupStackPush(StackablePopupOpen),
	///
	ViewSubmodules,
	///
	ViewRemotes,
	///
	CreateRemote,
	///
	OpenRepo {
		path: PathBuf,
	},
	///
	OpenResetPopup(CommitId),
	///
	RewordCommit(CommitId),
	///
	CommitSearch(LogFilterSearchOptions),
	///
	OpenGotoLinePopup(usize),
	///
	GotoLine(usize),
}

/// single threaded simple queue for components to communicate with each other
#[derive(Clone, Default)]
pub struct Queue {
	data: Rc<RefCell<VecDeque<InternalEvent>>>,
}

impl Queue {
	pub fn new() -> Self {
		Self {
			data: Rc::new(RefCell::new(VecDeque::new())),
		}
	}

	pub fn push(&self, ev: InternalEvent) {
		self.data.borrow_mut().push_back(ev);
	}

	pub fn pop(&self) -> Option<InternalEvent> {
		self.data.borrow_mut().pop_front()
	}

	pub fn clear(&self) {
		self.data.borrow_mut().clear();
	}
}
