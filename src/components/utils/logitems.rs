use asyncgit::{
	graph::GraphRow,
	sync::{CommitId, CommitInfo},
};
use jiff::Zoned;
use std::slice::Iter;

#[cfg(feature = "ghemoji")]
use super::emoji::emojifi_string;

static SLICE_OFFSET_RELOAD_THRESHOLD: usize = 100;

type BoxStr = Box<str>;

pub struct LogEntry {
	//TODO: cache string representation
	pub time: Zoned,
	//TODO: use tinyvec here
	pub author: BoxStr,
	pub msg: BoxStr,
	//TODO: use tinyvec here
	pub hash_short: BoxStr,
	pub id: CommitId,
	pub graph: Option<GraphRow>,
}

impl From<CommitInfo> for LogEntry {
	fn from(c: CommitInfo) -> Self {
		let hash_short = c.id.get_short_string().into();

		let time = super::local_time(c.time);

		let author = c.author;
		let msg = c.message;

		// Replace markdown emojis with Unicode equivalent
		#[cfg(feature = "ghemoji")]
		let msg = emojifi_string(msg);

		Self {
			author: author.into(),
			msg: msg.into(),
			time,
			hash_short,
			id: c.id,
			graph: None,
		}
	}
}

impl LogEntry {
	pub fn time_to_string(&self, now: &Zoned) -> String {
		let minutes = now.duration_since(&self.time).as_mins();
		if minutes < 1 {
			"<1m ago   ".into()
		} else if minutes < 30 {
			format!("{minutes:02}m ago   ")
		} else if self.time.date() == now.date() {
			self.time.strftime("%T  ").to_string()
		} else {
			self.time.strftime("%F").to_string()
		}
	}
}

/// A batch of parsed log entries with an index offset.
#[derive(Default)]
pub struct ItemBatch {
	index_offset: Option<usize>,
	items: Vec<LogEntry>,
	pub graph_ready: bool,
}

impl ItemBatch {
	fn last_idx(&self) -> usize {
		self.index_offset() + self.items.len()
	}

	///
	pub fn index_offset(&self) -> usize {
		self.index_offset.unwrap_or_default()
	}

	/// shortcut to get an `Iter` of our internal items
	pub fn iter(&self) -> Iter<'_, LogEntry> {
		self.items.iter()
	}

	/// clear current list of items
	pub fn clear(&mut self) {
		self.items.clear();
		self.index_offset = None;
		self.graph_ready = false;
	}

	/// insert new batch of items
	pub fn set_items(
		&mut self,
		start_index: usize,
		commits: Vec<CommitInfo>,
	) {
		self.clear();

		if !commits.is_empty() {
			self.items
				.extend(commits.into_iter().map(LogEntry::from));
			self.index_offset = Some(start_index);
		}
	}

	/// Only a contiguous window of the same history can share entries.
	/// Keep the old batch intact until the missing commits have loaded.
	pub fn load_window(
		&mut self,
		start: usize,
		mut ids: Vec<CommitId>,
		load: impl FnOnce(
			&[CommitId],
		) -> asyncgit::Result<Vec<CommitInfo>>,
	) -> asyncgit::Result<()> {
		let offset = self.index_offset();
		let overlap = start.max(offset)
			..(start + ids.len()).min(self.last_idx());
		if overlap.is_empty() {
			self.set_items(start, load(&ids)?);
			return Ok(());
		}

		let old = overlap.start - offset..overlap.end - offset;
		let prefix = overlap.start - start;
		let shared = prefix..prefix + overlap.len();
		if !self.items[old.clone()]
			.iter()
			.map(|e| &e.id)
			.eq(&ids[shared.clone()])
		{
			self.set_items(start, load(&ids)?);
			return Ok(());
		}
		ids.drain(shared);
		let fetched = if ids.is_empty() {
			Vec::new()
		} else {
			load(&ids)?
		};
		let mut fresh = fetched.into_iter().map(LogEntry::from);
		let mut items = Vec::with_capacity(overlap.len() + ids.len());
		items.extend(fresh.by_ref().take(prefix));
		items.extend(self.items.drain(old));
		items.extend(fresh);
		self.items = items;
		self.index_offset = Some(start);
		self.graph_ready = false;
		Ok(())
	}

	///
	pub fn set_graph_rows(&mut self, rows: Vec<GraphRow>) {
		for (entry, row) in self.items.iter_mut().zip(rows) {
			entry.graph = Some(row);
		}
		self.graph_ready = true;
	}

	/// returns `true` if we should fetch updated list of items
	pub fn needs_data(&self, idx: usize, idx_max: usize) -> bool {
		let want_min =
			idx.saturating_sub(SLICE_OFFSET_RELOAD_THRESHOLD);
		let want_max = idx
			.saturating_add(SLICE_OFFSET_RELOAD_THRESHOLD)
			.min(idx_max);

		let needs_data_top = want_min < self.index_offset();
		let needs_data_bottom = want_max >= self.last_idx();
		needs_data_bottom || needs_data_top
	}
}

impl<'a> IntoIterator for &'a ItemBatch {
	type IntoIter = std::slice::Iter<
		'a,
		crate::components::utils::logitems::LogEntry,
	>;
	type Item = &'a crate::components::utils::logitems::LogEntry;
	fn into_iter(self) -> Self::IntoIter {
		self.iter()
	}
}

#[cfg(test)]
mod window_tests {
	use super::*;

	#[test]
	fn relative_time_uses_elapsed_minutes_and_local_dates(
	) -> anyhow::Result<()> {
		let entry = LogEntry {
			time: "2026-12-29T23:15:04+08:00[+08:00]".parse()?,
			author: "".into(),
			msg: "".into(),
			hash_short: "".into(),
			id: CommitId::default(),
			graph: None,
		};
		for (secs, expected) in [
			(-60, "<1m ago   "),
			(59, "<1m ago   "),
			(60, "01m ago   "),
			(1799, "29m ago   "),
			(1800, "23:15:04  "),
			(2700, "2026-12-29"),
		] {
			let now = entry
				.time
				.checked_add(jiff::SignedDuration::from_secs(secs))?;
			assert_eq!(entry.time_to_string(&now), expected);
		}
		Ok(())
	}

	#[test]
	fn sliding_window_only_loads_missing_ids_and_keeps_order(
	) -> asyncgit::Result<()> {
		let ids = (0..12)
			.map(|n| {
				CommitId::from_str_unchecked(&format!("{n:040x}"))
			})
			.collect::<asyncgit::Result<Vec<_>>>()?;
		let mut batch = ItemBatch::default();
		for (range, expected) in [
			(2..6, vec![2, 3, 4, 5]),
			(4..8, vec![6, 7]),
			(3..7, vec![3]),
			(2..9, vec![2, 7, 8]),
			(4..6, vec![]),
			(9..12, vec![9, 10, 11]),
		] {
			let mut requested = Vec::new();
			batch.load_window(
				range.start,
				ids[range.clone()].to_vec(),
				|missing| {
					assert!(!missing.is_empty());
					requested.extend_from_slice(missing);
					Ok(missing
						.iter()
						.map(|&id| CommitInfo {
							id,
							time: 0,
							author: String::new(),
							message: id.to_string(),
							parents: Vec::new().into(),
						})
						.collect())
				},
			)?;
			assert_eq!(
				requested,
				expected.iter().map(|&i| ids[i]).collect::<Vec<_>>()
			);
			assert_eq!(batch.index_offset(), range.start);
			assert!(batch
				.iter()
				.map(|e| e.id)
				.eq(ids[range].iter().copied()));
			assert!(!batch.graph_ready);
			batch.set_graph_rows(vec![
				GraphRow::default();
				batch.iter().len()
			]);
		}
		let failed =
			batch.load_window(8, ids[8..11].to_vec(), |_| {
				Err(asyncgit::Error::Generic("read failed".into()))
			});
		assert!(failed.is_err());
		assert_eq!(batch.index_offset(), 9);
		assert!(batch.graph_ready);
		assert!(batch
			.iter()
			.map(|e| e.id)
			.eq(ids[9..].iter().copied()));
		Ok(())
	}
}

#[cfg(test)]
#[cfg(feature = "ghemoji")]
mod tests {
	use super::*;

	fn test_conversion(s: &str) -> String {
		emojifi_string(s.into())
	}

	#[test]
	fn test_emojifi_string_conversion_cases() {
		assert_eq!(
			&test_conversion("It's :hammer: time!"),
			"It's 🔨 time!"
		);
		assert_eq!(
			&test_conversion(":red_circle::orange_circle::yellow_circle::green_circle::large_blue_circle::purple_circle:"),
			"🔴🟠🟡🟢🔵🟣"
		);
		assert_eq!(
			&test_conversion("It's raining :cat:s and :dog:s"),
			"It's raining 🐱s and 🐶s"
		);
		assert_eq!(&test_conversion(":crab: rules!"), "🦀 rules!");
	}

	#[test]
	fn test_emojifi_string_no_conversion_cases() {
		assert_eq!(&test_conversion("123"), "123");
		assert_eq!(
			&test_conversion("This :should_not_convert:"),
			"This :should_not_convert:"
		);
		assert_eq!(&test_conversion(":gopher:"), ":gopher:");
	}
}
