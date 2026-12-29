use jiff::{tz::TimeZone, Timestamp, Zoned};
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[cfg(feature = "ghemoji")]
pub mod emoji;
pub mod filetree;
pub mod logitems;
pub mod scroll_horizontal;
pub mod scroll_vertical;
pub mod statustree;

/// macro to simplify running code that might return Err.
/// It will show a popup in that case
#[macro_export]
macro_rules! try_or_popup {
	($self:ident, $msg:expr, $e:expr) => {
		if let Err(err) = $e {
			::log::error!("{} {}", $msg, err);
			$self.queue.push(
				$crate::queue::InternalEvent::ShowErrorMsg(format!(
					"{}\n{}",
					$msg, err
				)),
			);
		}
	};
}

// System zone discovery can access the filesystem. Cache the zone,
// not its current offset: older commits may be on the other side of DST.
pub(super) static LOCAL_ZONE: LazyLock<TimeZone> =
	LazyLock::new(TimeZone::system);

pub fn local_now() -> Zoned {
	Timestamp::now().to_zoned(LOCAL_ZONE.clone())
}

fn local_time(secs: i64) -> Zoned {
	Timestamp::from_second(secs)
		.unwrap_or_else(|err| {
			log::error!("invalid Git timestamp {secs}: {err}");
			Timestamp::UNIX_EPOCH
		})
		.to_zoned(LOCAL_ZONE.clone())
}

pub fn time_to_string(secs: i64, short: bool) -> String {
	local_time(secs)
		.strftime(if short { "%F" } else { "%F %T" })
		.to_string()
}

#[inline]
pub fn string_width_align(s: &str, width: usize) -> String {
	let mut text = String::with_capacity(width);
	let mut remaining = width;
	let len = s.width();
	if len <= width {
		text.push_str(s);
		remaining -= len;
	} else {
		let dots = width.min(2);
		remaining -= dots;
		for grapheme in s.graphemes(true) {
			let cells = grapheme.width();
			if cells > remaining {
				break;
			}
			text.push_str(grapheme);
			remaining -= cells;
		}
		text.extend(std::iter::repeat_n('.', dots));
	}
	text.extend(std::iter::repeat_n(' ', remaining));
	text
}
