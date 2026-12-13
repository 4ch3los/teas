//! Web addresses in chat messages.
//!
//! Shared by the message history (which indexes the links of every stored message, see
//! [`crate::Database::links`]) and the front ends (link previews, clickable addresses), so
//! both agree on what counts as a link.

/// Where the first `http://` or `https://` address in `s` starts.
pub fn find_url(s: &str) -> Option<usize> {
	let a = s.find("https://");
	let b = s.find("http://");
	match (a, b) {
		(Some(a), Some(b)) => Some(a.min(b)),
		(a, b) => a.or(b),
	}
}

/// Web links in a message with TeamSpeak BBCode: `[url=…]`, `[url]…[/url]` and bare
/// `http(s)://` addresses, in order, each once, at most `max`. Pictures (`[img]`) and code
/// are left out; they are shown in their own way.
pub fn extract(body: &str, max: usize) -> Vec<String> {
	if max == 0 || find_url(body).is_none() {
		return Vec::new();
	}
	// Drop what must not count, case-insensitively.
	let mut text = body.to_string();
	for (open, close) in [("[img]", "[/img]"), ("[code", "[/code]")] {
		loop {
			let lower = text.to_ascii_lowercase();
			let Some(start) = lower.find(open) else { break };
			let end = lower[start..].find(close).map_or(text.len(), |e| start + e + close.len());
			text.replace_range(start..end, " ");
		}
	}
	let mut out: Vec<String> = Vec::new();
	let mut rest = text.as_str();
	while let Some(pos) = find_url(rest) {
		let len = rest[pos..]
			.find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '[' | ']'))
			.unwrap_or(rest.len() - pos);
		let mut url = &rest[pos..pos + len];
		// Trailing punctuation usually belongs to the sentence.
		while url.ends_with(['.', ',', ')', '!', '?', ':', ';', '\'']) {
			url = &url[..url.len() - 1];
		}
		// "https://" alone is no link.
		if url.len() > "https://".len() && !out.iter().any(|u| u == url) {
			out.push(url.to_string());
			if out.len() == max {
				break;
			}
		}
		rest = &rest[pos + len.max(1)..];
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn bbcode_and_bare_links_in_order_once() {
		let body = "see [url=https://a.example/x]this[/url], [url]https://b.example[/url] and \
			https://c.example/page. again https://a.example/x [img]https://d.example/p.png[/img] \
			[code]https://e.example[/code] https://";
		assert_eq!(
			extract(body, 5),
			["https://a.example/x", "https://b.example", "https://c.example/page"]
		);
		assert_eq!(extract(body, 1), ["https://a.example/x"]);
		assert!(extract(body, 0).is_empty());
		assert!(extract("no links here", 3).is_empty());
	}

	#[test]
	fn punctuation_case_and_schemes() {
		assert_eq!(extract("(see http://x.example/a?b=1).", 9), ["http://x.example/a?b=1"]);
		assert_eq!(extract("[IMG]https://p.example/i.png[/IMG] ok", 9), Vec::<String>::new());
		assert_eq!(extract("[CODE=rust]https://in.code[/CODE]", 9), Vec::<String>::new());
		assert_eq!(extract("[url=ts3server://x]join[/url] ftp://y", 9), Vec::<String>::new());
		assert_eq!(extract("unclosed [img]https://p.example/i.png", 9), Vec::<String>::new());
		assert_eq!(extract("emoji 😀https://e.example/ü", 9), ["https://e.example/ü"]);
		assert_eq!(find_url("a http://x https://y"), Some(2));
		assert_eq!(find_url("nothing"), None);
	}
}
