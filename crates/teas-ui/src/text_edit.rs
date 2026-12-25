//! Touch text-editing helpers bridged to `TextEditBridge` in `widgets.slint`.
//!
//! Slint's `TextInput` has `copy`, `cut`, `paste`, `select-all` and `set-selection-offsets`,
//! and on iOS `UIPasteboard` backs them, but there is no right-click or built-in iOS edit
//! menu. These helpers let the touch edit bar and long-press menu select a word at the
//! cursor and grow a selection cleanly across UTF-8 boundaries.

use slint::ComponentHandle;

use crate::{AppWindow, SelectionRange, TextEditBridge, Ui};

impl Ui {
	pub(crate) fn connect_text_edit_callbacks(&self, w: &AppWindow) {
		let bridge = w.global::<TextEditBridge>();
		bridge.on_word_bounds(|text, offset| {
			let (start, end) = word_bounds(&text, offset);
			SelectionRange { start, end }
		});
		bridge.on_expand_left(|text, anchor, cursor| {
			let (start, end) = expand_left(&text, anchor, cursor);
			SelectionRange { start, end }
		});
		bridge.on_expand_right(|text, anchor, cursor| {
			let (start, end) = expand_right(&text, anchor, cursor);
			SelectionRange { start, end }
		});
		bridge.on_is_all_selected(|text, anchor, cursor| is_all_selected(&text, anchor, cursor));
	}
}

fn clamp_char_boundary(text: &str, offset: i32) -> usize {
	let mut pos = offset.max(0) as usize;
	if pos >= text.len() {
		return text.len();
	}
	while pos > 0 && !text.is_char_boundary(pos) {
		pos -= 1;
	}
	pos
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum CharClass {
	Word,
	Space,
	Punct,
}

fn classify(c: char) -> CharClass {
	if c.is_alphanumeric() || c == '_' {
		CharClass::Word
	} else if c.is_whitespace() {
		CharClass::Space
	} else {
		CharClass::Punct
	}
}

/// Byte range `(start, end)` of the word at or adjacent to `offset`.
pub(crate) fn word_bounds(text: &str, offset: i32) -> (i32, i32) {
	if text.is_empty() {
		return (0, 0);
	}
	let pos = clamp_char_boundary(text, offset);
	let before = text[..pos].chars().next_back();
	let after = text[pos..].chars().next();

	// Prefer a word character on either side of the cursor; otherwise fall back to
	// punctuation, and only select whitespace if the whole string is whitespace.
	let (pivot, target_class) = match (before.map(classify), after.map(classify)) {
		(_, Some(CharClass::Word)) => (pos, CharClass::Word),
		(Some(CharClass::Word), _) => (pos - before.unwrap().len_utf8(), CharClass::Word),
		(_, Some(CharClass::Punct)) => (pos, CharClass::Punct),
		(Some(CharClass::Punct), _) => (pos - before.unwrap().len_utf8(), CharClass::Punct),
		_ => {
			// Cursor sits in whitespace: jump to the next non-space token, or the previous one.
			if let Some((rel, ch)) = text[pos..].char_indices().find(|&(_, c)| !c.is_whitespace()) {
				(pos + rel, classify(ch))
			} else if let Some((idx, ch)) =
				text[..pos].char_indices().rfind(|&(_, c)| !c.is_whitespace())
			{
				(idx, classify(ch))
			} else {
				return (0, text.len() as i32);
			}
		}
	};

	let mut start = pivot;
	for (idx, ch) in text[..pivot].char_indices().rev() {
		if classify(ch) == target_class {
			start = idx;
		} else {
			break;
		}
	}

	let mut end = pivot;
	for (rel, ch) in text[pivot..].char_indices() {
		if classify(ch) == target_class {
			end = pivot + rel + ch.len_utf8();
		} else {
			break;
		}
	}

	(start as i32, end as i32)
}

/// Grow the current selection one word/token to the left.
pub(crate) fn expand_left(text: &str, anchor: i32, cursor: i32) -> (i32, i32) {
	let start = clamp_char_boundary(text, anchor.min(cursor));
	let end = clamp_char_boundary(text, anchor.max(cursor));
	if start == 0 {
		return (0, end as i32);
	}
	let mut idx = start;
	// Skip whitespace immediately to the left first.
	for (i, ch) in text[..idx].char_indices().rev() {
		if ch.is_whitespace() {
			idx = i;
		} else {
			break;
		}
	}
	if idx == 0 {
		return (0, end as i32);
	}
	let target = classify(text[..idx].chars().next_back().unwrap());
	let mut new_start = idx;
	for (i, ch) in text[..idx].char_indices().rev() {
		if classify(ch) == target {
			new_start = i;
		} else {
			break;
		}
	}
	(new_start as i32, end as i32)
}

/// Grow the current selection one word/token to the right.
pub(crate) fn expand_right(text: &str, anchor: i32, cursor: i32) -> (i32, i32) {
	let start = clamp_char_boundary(text, anchor.min(cursor));
	let end = clamp_char_boundary(text, anchor.max(cursor));
	if end >= text.len() {
		return (start as i32, text.len() as i32);
	}
	let mut idx = end;
	// Skip whitespace immediately to the right first.
	for (rel, ch) in text[idx..].char_indices() {
		if ch.is_whitespace() {
			idx = end + rel + ch.len_utf8();
		} else {
			break;
		}
	}
	if idx >= text.len() {
		return (start as i32, text.len() as i32);
	}
	let target = classify(text[idx..].chars().next().unwrap());
	let mut new_end = idx;
	for (rel, ch) in text[idx..].char_indices() {
		if classify(ch) == target {
			new_end = idx + rel + ch.len_utf8();
		} else {
			break;
		}
	}
	(start as i32, new_end as i32)
}

/// Whether the entire non-empty text is currently selected.
pub(crate) fn is_all_selected(text: &str, anchor: i32, cursor: i32) -> bool {
	if text.is_empty() {
		return false;
	}
	let start = clamp_char_boundary(text, anchor.min(cursor));
	let end = clamp_char_boundary(text, anchor.max(cursor));
	start == 0 && end == text.len()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn word_bounds_handles_ascii_utf8_and_edges() {
		let s = "hello world";
		assert_eq!(word_bounds(s, 0), (0, 5));
		assert_eq!(word_bounds(s, 2), (0, 5));
		assert_eq!(word_bounds(s, 5), (0, 5));
		assert_eq!(word_bounds(s, 6), (6, 11));
		assert_eq!(word_bounds(s, 11), (6, 11));

		let spaces = "a   b";
		assert_eq!(word_bounds(spaces, 2), (4, 5));
		assert_eq!(word_bounds("   ", 1), (0, 3));
		assert_eq!(word_bounds("", 0), (0, 0));

		// Multi-byte UTF-8: "café" is 5 bytes ('é' is 2 bytes).
		let utf8 = "café latte";
		assert_eq!(word_bounds(utf8, 3), (0, 5));
		assert_eq!(word_bounds(utf8, 4), (0, 5)); // mid-char clamped safely
		assert_eq!(word_bounds(utf8, 6), (6, 11));
	}

	#[test]
	fn expand_left_and_right_grow_by_word() {
		let s = "one two three";
		assert_eq!(expand_left(s, 4, 7), (0, 7));
		assert_eq!(expand_left(s, 0, 7), (0, 7));
		assert_eq!(expand_right(s, 4, 7), (4, 13));
		assert_eq!(expand_right(s, 4, 13), (4, 13));
		// Backwards selection (anchor > cursor) normalizes cleanly.
		assert_eq!(expand_right(s, 7, 4), (4, 13));
		assert!(is_all_selected(s, 0, 13));
		assert!(is_all_selected(s, 13, 0));
		assert!(!is_all_selected(s, 4, 7));
		assert!(!is_all_selected("", 0, 0));
	}
}
