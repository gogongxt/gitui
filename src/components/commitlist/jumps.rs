use crate::keys::Navigation;
use asyncgit::sync::CommitId;
use indexmap::IndexSet;
use std::collections::VecDeque;

// Row numbers change on refresh, scope switches and sliding-window loads.
#[derive(Clone, Copy)]
pub(super) struct Position {
	pub id: CommitId,
	pub screen_row: usize,
}

#[derive(Default)]
pub(super) struct Jumps {
	back: VecDeque<Position>,
	forward: VecDeque<Position>,
	last: Option<Position>,
}

impl Jumps {
	fn push(stack: &mut VecDeque<Position>, here: Position) {
		const LIMIT: usize = 100;
		if stack.back().is_some_and(|p| p.id == here.id) {
			stack.pop_back();
		} else if stack.len() == LIMIT {
			stack.pop_front();
		}
		stack.push_back(here);
	}

	pub fn record(&mut self, here: Position) {
		self.last = Some(here);
		Self::push(&mut self.back, here);
		self.forward.clear();
	}

	pub fn can_go_forward(
		&self,
		current: CommitId,
		commits: &IndexSet<CommitId>,
	) -> bool {
		self.forward
			.iter()
			.rev()
			.any(|p| p.id != current && commits.contains(&p.id))
	}

	pub fn step(
		&mut self,
		action: Navigation,
		here: Position,
		commits: &IndexSet<CommitId>,
	) -> Option<(usize, usize)> {
		let locate = |p: Position| {
			if p.id == here.id {
				return None;
			}
			commits.get_index_of(&p.id).map(|idx| (idx, p.screen_row))
		};
		let (from, to) = match action {
			Navigation::JumpBack => {
				(&mut self.back, &mut self.forward)
			}
			Navigation::JumpForward => {
				(&mut self.forward, &mut self.back)
			}
			Navigation::LastJump => {
				let result = locate(self.last?)?;
				self.record(here);
				return Some(result);
			}
			_ => return None,
		};
		while let Some(p) = from.pop_back() {
			if let Some(target) = locate(p) {
				Self::push(to, here);
				self.last = Some(here);
				return Some(target);
			}
		}
		None
	}
}
