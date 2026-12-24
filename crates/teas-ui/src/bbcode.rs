//! TeamSpeak BBCode → message segments.
//!
//! Text segments are produced as the Markdown subset Slint's `StyledText` renders (bold,
//! italic, strikethrough, links, inline code) plus its `<u>` and `<font color>` tags. Code
//! blocks and images become their own segments.

use std::ops::Range;

/// One piece of a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
	/// Markdown for `StyledText`.
	Text(String),
	Code {
		language: String,
		code: String,
	},
	Image {
		url: String,
	},
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token<'a> {
	Text(&'a str),
	Open { tag: String, arg: Option<&'a str>, raw: &'a str },
	Close { tag: String, raw: &'a str },
}

fn tokenize(s: &str) -> Vec<Token<'_>> {
	let mut out = Vec::new();
	let mut rest = s;
	while !rest.is_empty() {
		let Some(start) = rest.find('[') else {
			out.push(Token::Text(rest));
			break;
		};
		if start > 0 {
			out.push(Token::Text(&rest[..start]));
		}
		let after = &rest[start..];
		let Some(end) = after.find(']') else {
			out.push(Token::Text(after));
			break;
		};
		let raw = &after[..=end];
		let inner = &after[1..end];
		let token = if let Some(name) = inner.strip_prefix('/') {
			if is_tag_name(name) {
				Some(Token::Close { tag: name.to_ascii_lowercase(), raw })
			} else {
				None
			}
		} else {
			let (name, arg) = match inner.split_once('=') {
				Some((n, a)) => (n, Some(a.trim_matches('"'))),
				None => (inner, None),
			};
			if is_tag_name(name) {
				Some(Token::Open { tag: name.to_ascii_lowercase(), arg, raw })
			} else {
				None
			}
		};
		match token {
			Some(t) => {
				out.push(t);
				rest = &after[end + 1..];
			}
			None => {
				out.push(Token::Text("["));
				rest = &after[1..];
			}
		}
	}
	out
}

fn is_tag_name(s: &str) -> bool {
	const TAGS: &[&str] = &[
		"b", "i", "u", "s", "color", "url", "img", "code", "size", "quote", "list", "*", "left",
		"center", "right", "hr", "table", "tr", "td", "th", "font", "noparse",
	];
	TAGS.iter().any(|t| t.eq_ignore_ascii_case(s))
}

/// Escape characters that would otherwise be read as Markdown or HTML.
pub fn escape(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	for c in text.chars() {
		match c {
			'\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '~' | '|' | '!' | '(' | ')' => {
				out.push('\\');
				out.push(c);
			}
			'&' => out.push_str("&amp;"),
			'\n' => out.push_str("\\\n"),
			_ => out.push(c),
		}
	}
	out
}

/// Markdown this module produced, read back as the text it shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
	pub text: String,
	/// Byte ranges of `text` that are links, with their targets.
	pub links: Vec<(Range<usize>, String)>,
	/// There is any formatting or link; without, `text` can be shown as it is.
	pub markup: bool,
	/// Bold or italic: the text is not as wide as `text` in the plain font.
	pub restyled: bool,
}

/// Read back the Markdown this module produces.
pub fn read_markdown(md: &str) -> Shown {
	let mut out = Shown::default();
	let mut link_start = 0;
	let mut rest = md;
	while let Some(c) = rest.chars().next() {
		rest = &rest[c.len_utf8()..];
		match c {
			'\\' => {
				if let Some(n) = rest.chars().next() {
					out.text.push(n);
					rest = &rest[n.len_utf8()..];
				}
			}
			'*' => {
				out.markup = true;
				out.restyled = true;
			}
			'~' => out.markup = true,
			'[' => {
				out.markup = true;
				link_start = out.text.len();
			}
			// `](url)` of a link.
			']' => {
				if let Some(target) = rest.strip_prefix('(') {
					let end = target.find(')').unwrap_or(target.len());
					out.links.push((link_start..out.text.len(), target[..end].to_string()));
					rest = target.get(end + 1..).unwrap_or_default();
				}
			}
			// Our only HTML is <u>, </u>, <font ...> and </font>.
			'<' => {
				out.markup = true;
				rest = rest.split_once('>').map_or("", |(_, after)| after);
			}
			'&' => {
				out.text.push('&');
				rest = rest.strip_prefix("amp;").unwrap_or(rest);
			}
			_ => out.text.push(c),
		}
	}
	out
}

/// Readable text of the Markdown this module produces, for screen readers.
pub fn plain_from_markdown(md: &str) -> String {
	read_markdown(md).text
}

fn escape_url(url: &str) -> String {
	url.replace(' ', "%20")
		.replace('(', "%28")
		.replace(')', "%29")
		.replace('<', "%3C")
		.replace('>', "%3E")
}

/// Accept only colours we can pass safely into the `<font>` tag.
fn color_value(arg: &str) -> Option<String> {
	let a = arg.trim();
	let ok = if let Some(hex) = a.strip_prefix('#') {
		matches!(hex.len(), 3 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit())
	} else {
		!a.is_empty() && a.len() <= 20 && a.chars().all(|c| c.is_ascii_alphabetic())
	};
	ok.then(|| a.to_ascii_lowercase())
}

/// Web links in a message, for previews: `[url=…]`, `[url]…[/url]` and bare `http(s)://`
/// addresses, in order, each once, at most `max`. The same rules index links in the stored
/// history, so they live in the store.
pub use teas_store::links::extract as links;
use teas_store::links::find_url;

/// Turn bare `http(s)://` URLs in plain text into links, escaping everything else.
fn linkify(text: &str, out: &mut String) {
	let mut rest = text;
	while let Some(pos) = find_url(rest) {
		out.push_str(&escape(&rest[..pos]));
		let url_len = rest[pos..]
			.find(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>')
			.unwrap_or(rest.len() - pos);
		let mut url = &rest[pos..pos + url_len];
		// Trailing punctuation usually belongs to the sentence.
		while url.ends_with(['.', ',', ')', '!', '?', ':', ';']) {
			url = &url[..url.len() - 1];
		}
		out.push_str(&format!("[{}]({})", escape(url), escape_url(url)));
		rest = &rest[pos + url.len()..];
	}
	out.push_str(&escape(rest));
}

struct Converter {
	parts: Vec<Part>,
	text: String,
	/// Open formatting tags and the closing markup they need.
	stack: Vec<(String, String)>,
	in_url: Option<String>,
}

impl Converter {
	fn flush_text(&mut self) {
		// Close formatting before leaving the text segment, reopen after.
		let reopen: Vec<_> = self.stack.clone();
		for (_, close) in reopen.iter().rev() {
			self.text.push_str(close);
		}
		let t = std::mem::take(&mut self.text);
		if !t.trim().is_empty() && t.trim() != "\\" {
			self.parts.push(Part::Text(t.trim_end_matches("\\\n").to_string()));
		}
		self.text = String::new();
		for (tag, _) in &reopen {
			self.text.push_str(&open_markup(tag, None).unwrap_or_default().0);
		}
	}
}

fn open_markup(tag: &str, arg: Option<&str>) -> Option<(String, String)> {
	Some(match tag {
		"b" => ("**".into(), "**".into()),
		"i" => ("*".into(), "*".into()),
		"s" => ("~~".into(), "~~".into()),
		"u" => ("<u>".into(), "</u>".into()),
		"color" => {
			let c = color_value(arg?)?;
			(format!("<font color=\"{c}\">"), "</font>".into())
		}
		_ => return None,
	})
}

/// Convert a TeamSpeak message into segments.
/// BBCode as plain text, for notifications and screen readers.
pub fn plain(input: &str) -> String {
	parse(input)
		.into_iter()
		.map(|p| match p {
			Part::Text(md) => plain_from_markdown(&md),
			Part::Code { code, .. } => code,
			Part::Image { url } => url,
		})
		.collect::<Vec<_>>()
		.join("\n")
}

pub fn parse(input: &str) -> Vec<Part> {
	let tokens = tokenize(input);
	let mut c =
		Converter { parts: Vec::new(), text: String::new(), stack: Vec::new(), in_url: None };
	let mut i = 0;
	while i < tokens.len() {
		match &tokens[i] {
			Token::Text(t) => {
				if c.in_url.is_some() {
					c.text.push_str(&escape(t));
				} else {
					linkify(t, &mut c.text);
				}
			}
			Token::Open { tag, arg, raw } => match tag.as_str() {
				// Raw-content tags: everything up to the matching close is taken literally.
				"code" | "img" | "noparse" => {
					let mut j = i + 1;
					let mut content = String::new();
					while j < tokens.len() {
						match &tokens[j] {
							Token::Close { tag: t, .. } if t == tag => break,
							Token::Text(s) => content.push_str(s),
							Token::Open { raw, .. } | Token::Close { raw, .. } => {
								content.push_str(raw)
							}
						}
						j += 1;
					}
					if j == tokens.len() {
						// Unclosed: show the tag as text.
						c.text.push_str(&escape(raw));
					} else {
						match tag.as_str() {
							"code" => {
								c.flush_text();
								let (language, code) = split_language(&content, *arg);
								c.parts.push(Part::Code { language, code });
							}
							"img" => {
								c.flush_text();
								c.parts.push(Part::Image { url: content.trim().to_string() });
							}
							_ => c.text.push_str(&escape(&content)),
						}
						i = j;
					}
				}
				"url" => {
					let target = arg.map(str::to_string).or_else(|| match tokens.get(i + 1) {
						Some(Token::Text(t)) => Some(t.to_string()),
						_ => None,
					});
					match target {
						Some(t) if t.starts_with("http://") || t.starts_with("https://") => {
							c.text.push('[');
							c.in_url = Some(t);
						}
						// Other schemes (ts3server://, javascript:, ...) are shown as text only.
						_ => c.in_url = Some(String::new()),
					}
				}
				"list" => {}
				"*" => {
					if !c.text.is_empty() && !c.text.ends_with("\\\n") {
						c.text.push_str("\\\n");
					}
					c.text.push_str("• ");
				}
				"hr" => c.text.push_str("\\\n———\\\n"),
				_ => {
					if let Some((open, close)) = open_markup(tag, *arg) {
						c.text.push_str(&open);
						c.stack.push((tag.clone(), close));
					}
					// size, quote, alignment, tables, font: no styling, keep the text.
				}
			},
			Token::Close { tag, raw } => match tag.as_str() {
				"url" => match c.in_url.take() {
					Some(t) if !t.is_empty() => c.text.push_str(&format!("]({})", escape_url(&t))),
					Some(_) => {}
					None => c.text.push_str(&escape(raw)),
				},
				_ => {
					if let Some(pos) = c.stack.iter().rposition(|(t, _)| t == tag) {
						// Close everything opened after it too, so markup stays balanced.
						while c.stack.len() > pos {
							let (_, close) = c.stack.pop().unwrap();
							c.text.push_str(&close);
						}
					}
				}
			},
		}
		i += 1;
	}
	if let Some(t) = c.in_url.take()
		&& !t.is_empty()
	{
		c.text.push_str(&format!("]({})", escape_url(&t)));
	}
	while let Some((_, close)) = c.stack.pop() {
		c.text.push_str(&close);
	}
	let t = std::mem::take(&mut c.text);
	if !t.trim().is_empty() {
		c.parts.push(Part::Text(t));
	}
	c.parts
}

/// `[code=rust]` or a first line naming the language (as with Markdown fences).
fn split_language(content: &str, arg: Option<&str>) -> (String, String) {
	let content = content.trim_matches('\n');
	if let Some(lang) = arg {
		return (lang.trim().to_ascii_lowercase(), content.to_string());
	}
	(String::new(), content.to_string())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn text(s: &str) -> Vec<Part> {
		vec![Part::Text(s.into())]
	}

	#[test]
	fn links_for_previews() {
		let body =
			"[url=https://a.example/x]a[/url] https://b.example [img]https://c.example[/img]";
		assert_eq!(super::links(body, 5), ["https://a.example/x", "https://b.example"]);
	}

	#[test]
	fn plain_text_is_escaped() {
		assert_eq!(parse("a *b* <c> #d"), text("a \\*b\\* \\<c\\> \\#d"));
	}

	#[test]
	fn formatting() {
		assert_eq!(
			parse("[b]bold[/b] [i]it[/i] [u]u[/u] [s]x[/s]"),
			text("**bold** *it* <u>u</u> ~~x~~")
		);
		assert_eq!(parse("[color=#ff0000]red[/color]"), text("<font color=\"#ff0000\">red</font>"));
		assert_eq!(parse("[COLOR=Blue]b[/COLOR]"), text("<font color=\"blue\">b</font>"));
	}

	#[test]
	fn hostile_colour_is_dropped() {
		assert_eq!(parse("[color=\"><script>]x[/color]"), text("x"));
	}

	#[test]
	fn unbalanced_tags_are_closed() {
		assert_eq!(parse("[b]open"), text("**open**"));
		assert_eq!(parse("[b][i]x[/b]y"), text("***x***y"));
		assert_eq!(parse("stray[/b]"), text("stray"));
	}

	#[test]
	fn links() {
		assert_eq!(
			parse("[url=https://example.com]site[/url]"),
			text("[site](https://example.com)")
		);
		assert_eq!(
			parse("[url]https://example.com/a_b[/url]"),
			text("[https://example.com/a\\_b](https://example.com/a_b)")
		);
		assert_eq!(
			parse("see https://example.com/x."),
			text("see [https://example.com/x](https://example.com/x).")
		);
		// Non-http schemes become plain text.
		assert_eq!(parse("[url=javascript:alert(1)]x[/url]"), text("x"));
	}

	#[test]
	fn code_and_images_split_segments() {
		let parts = parse("before [code=rust]fn main() { [b]x[/b] }[/code] after");
		assert_eq!(
			parts,
			vec![
				Part::Text("before ".into()),
				Part::Code { language: "rust".into(), code: "fn main() { [b]x[/b] }".into() },
				Part::Text(" after".into()),
			]
		);
		let parts = parse("[img]https://x/y.png[/img]");
		assert_eq!(parts, vec![Part::Image { url: "https://x/y.png".into() }]);
	}

	#[test]
	fn formatting_survives_code_split() {
		let parts = parse("[b]a[code]x[/code]b[/b]");
		assert_eq!(parts[0], Part::Text("**a**".into()));
		assert_eq!(parts[2], Part::Text("**b**".into()));
	}

	#[test]
	fn unknown_brackets_stay() {
		assert_eq!(parse("[AFK] [x]"), text("\\[AFK\\] \\[x\\]"));
		assert_eq!(parse("[code]never closed"), text("\\[code\\]never closed"));
	}

	#[test]
	fn lists_and_newlines() {
		assert_eq!(parse("a\nb"), text("a\\\nb"));
		assert_eq!(parse("[list][*]one[*]two[/list]"), text("• one\\\n• two"));
		assert_eq!(parse("todo:[list][*]a[/list]"), text("todo:\\\n• a"));
	}

	#[test]
	fn plain_text_for_screen_readers() {
		let md =
			match &parse("[b]Hi[/b] [url=https://x.y]there[/url] a*b & [color=red]c[/color]")[0] {
				Part::Text(t) => t.clone(),
				_ => unreachable!(),
			};
		assert_eq!(plain_from_markdown(&md), "Hi there a*b & c");
	}

	#[test]
	fn links_are_found_in_the_shown_text() {
		let read = |s: &str| match &parse(s)[0] {
			Part::Text(md) => read_markdown(md),
			_ => unreachable!(),
		};
		let s = read("ü [url=https://x.y/a_(b)?c=1&d=2]the*re[/url], https://a.b.");
		assert_eq!(s.text, "ü the*re, https://a.b.");
		let links: Vec<_> =
			s.links.iter().map(|(r, url)| (&s.text[r.clone()], url.as_str())).collect();
		assert_eq!(
			links,
			[("the*re", "https://x.y/a_%28b%29?c=1&d=2"), ("https://a.b", "https://a.b")]
		);
		assert!(s.markup && !s.restyled);
		assert!(read("[b]x[/b]").restyled);
		let plain = read("- a *b* &amp; [c]\n1. d");
		assert_eq!(plain.text, "- a *b* &amp; [c]\n1. d");
		assert!(!plain.markup && !plain.restyled);
	}

	#[test]
	fn all_output_is_valid_styled_text() {
		for input in [
			"plain",
			"[b]a[/b] [i]b[/i] [u]c[/u] [s]d[/s] [color=red]e[/color]",
			"https://example.com/(x) and [url=https://a.b]link[/url]",
			"emoji 😀🎧 and `ticks` and <html>",
			"[list][*]x[*]y[/list]\nline two\n\nthree",
			"weird [[[ ]]] \\ chars & more",
		] {
			for part in parse(input) {
				if let Part::Text(md) = part {
					slint::StyledText::from_markdown(&md)
						.unwrap_or_else(|e| panic!("{input:?} -> {md:?}: {e}"));
				}
			}
		}
	}
}
