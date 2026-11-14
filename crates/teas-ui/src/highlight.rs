//! Syntax highlighting for code blocks, rendered as `StyledText` markup.

use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;

struct Assets {
	syntaxes: SyntaxSet,
	light: Theme,
	dark: Theme,
}

fn assets() -> &'static Assets {
	static ASSETS: OnceLock<Assets> = OnceLock::new();
	ASSETS.get_or_init(|| {
		let mut themes = ThemeSet::load_defaults();
		Assets {
			syntaxes: SyntaxSet::load_defaults_newlines(),
			light: themes.themes.remove("InspiredGitHub").expect("bundled theme"),
			dark: themes.themes.remove("base16-ocean.dark").expect("bundled theme"),
		}
	})
}

/// Escape one line of code so whitespace and symbols survive Markdown parsing.
fn escape_code(s: &str) -> String {
	let mut out = String::with_capacity(s.len() + 8);
	for c in s.chars() {
		match c {
			// Non-breaking spaces keep indentation; Markdown would collapse plain spaces.
			' ' => out.push('\u{a0}'),
			'\t' => out.push_str("\u{a0}\u{a0}\u{a0}\u{a0}"),
			'\n' | '\r' => {}
			'\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '~' | '|' | '!' | '(' | ')'
			| '-' | '+' | '.' | '{' | '}' => {
				out.push('\\');
				out.push(c);
			}
			'&' => out.push_str("&amp;"),
			_ => out.push(c),
		}
	}
	out
}

/// Highlight `code` as `language` (a name or file extension; empty means plain text).
pub fn highlight(code: &str, language: &str, dark: bool) -> String {
	let a = assets();
	let syntax = (!language.is_empty())
		.then(|| {
			a.syntaxes
				.find_syntax_by_token(language)
				.or_else(|| a.syntaxes.find_syntax_by_extension(language))
		})
		.flatten();
	let mut out = String::with_capacity(code.len() * 2);
	let lines: Vec<&str> = code.lines().collect();
	let Some(syntax) = syntax else {
		for (i, line) in lines.iter().enumerate() {
			out.push_str(&escape_code(line));
			if i + 1 < lines.len() {
				out.push_str("\u{a0}\\\n");
			}
		}
		return out;
	};
	let mut h = HighlightLines::new(syntax, if dark { &a.dark } else { &a.light });
	for (i, line) in lines.iter().enumerate() {
		let with_nl = format!("{line}\n");
		match h.highlight_line(&with_nl, &a.syntaxes) {
			Ok(ranges) => {
				for (style, text) in ranges {
					let t = escape_code(text);
					if t.is_empty() {
						continue;
					}
					let c = style.foreground;
					out.push_str(&format!(
						"<font color=\"#{:02x}{:02x}{:02x}\">{t}</font>",
						c.r, c.g, c.b
					));
				}
			}
			Err(_) => out.push_str(&escape_code(line)),
		}
		if i + 1 < lines.len() {
			out.push_str("\u{a0}\\\n");
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn highlighted_output_parses() {
		let code =
			"fn main() {\n\tlet x = vec![1, 2]; // *not* markdown\n\n    println!(\"{x:?}\");\n}";
		for (lang, dark) in [("rust", false), ("rs", true), ("", false), ("nonexistent", true)] {
			let md = highlight(code, lang, dark);
			slint::StyledText::from_markdown(&md).unwrap_or_else(|e| panic!("{lang}: {e}\n{md}"));
		}
		assert!(highlight("let x = 1;", "rust", false).contains("<font color="));
	}
}
