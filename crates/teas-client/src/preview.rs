//! Link previews: a page's title, description and picture, or the picture a link points to.
//!
//! Only fetched when the user turned it on (it tells the linked site the user's address).
//! Addresses on this device or the local network are never fetched, so a link in a chat
//! cannot make Teas talk to a router or a local service. Pages are read up to the end of
//! their `<head>` and at most [`MAX_PAGE`] bytes; pictures up to [`MAX_PICTURE`].

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;

const MAX_PAGE: usize = 512 * 1024;
const MAX_PICTURE: usize = 4 << 20;
const TIMEOUT: Duration = Duration::from_secs(10);

/// What a link shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkPreview {
	pub url: String,
	pub title: String,
	pub description: String,
	/// The site's name, or its host.
	pub site: String,
	/// The page's picture, or the linked picture itself.
	pub image: Option<Arc<[u8]>>,
	/// The link points straight at a picture.
	pub is_image: bool,
}

/// What a page's `<head>` says about it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Meta {
	pub title: String,
	pub description: String,
	pub site: String,
	pub image: String,
}

/// Whether an address belongs to this device or a private network.
fn is_local(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(v4) => {
			v4.is_loopback()
				|| v4.is_private()
				|| v4.is_link_local()
				|| v4.is_unspecified()
				|| v4.is_broadcast()
				|| v4.is_multicast()
				// Carrier-grade NAT, 100.64.0.0/10.
				|| (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
		}
		IpAddr::V6(v6) => {
			let first = v6.segments()[0];
			v6.is_loopback()
				|| v6.is_unspecified()
				|| v6.is_multicast()
				|| (first & 0xfe00) == 0xfc00 // unique local
				|| (first & 0xffc0) == 0xfe80 // link local
				|| v6.to_ipv4_mapped().is_some_and(|v4| is_local(IpAddr::V4(v4)))
		}
	}
}

/// Refuse anything that is not a public web address.
async fn check(url: &Url) -> Result<(), String> {
	if !matches!(url.scheme(), "http" | "https") {
		return Err("not a web address".into());
	}
	let host = url.host_str().ok_or("no host")?;
	if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
		return Err("a local address".into());
	}
	let port = url.port_or_known_default().unwrap_or(443);
	let host = host.trim_start_matches('[').trim_end_matches(']');
	let addrs: Vec<_> =
		tokio::net::lookup_host((host, port)).await.map_err(|e| e.to_string())?.collect();
	if addrs.is_empty() || addrs.iter().any(|a| is_local(a.ip())) {
		return Err("a local address".into());
	}
	Ok(())
}

fn http() -> Result<reqwest::Client, String> {
	reqwest::Client::builder()
		.timeout(TIMEOUT)
		.user_agent("Teas link preview")
		// Redirects are followed by hand, so every hop is checked.
		.redirect(reqwest::redirect::Policy::none())
		.build()
		.map_err(|e| e.to_string())
}

/// GET with checked redirects; returns the response and where it came from.
async fn get(http: &reqwest::Client, url: Url, accept: &str) -> Result<reqwest::Response, String> {
	let mut url = url;
	for _ in 0..5 {
		check(&url).await?;
		let response = http
			.get(url.clone())
			.header(reqwest::header::ACCEPT, accept)
			.send()
			.await
			.map_err(|e| e.to_string())?;
		if response.status().is_redirection() {
			let next = response
				.headers()
				.get(reqwest::header::LOCATION)
				.and_then(|l| l.to_str().ok())
				.and_then(|l| url.join(l).ok())
				.ok_or("a redirect without a target")?;
			url = next;
			continue;
		}
		return response.error_for_status().map_err(|e| e.to_string());
	}
	Err("too many redirects".into())
}

async fn read(
	mut response: reqwest::Response,
	limit: usize,
	stop_at: Option<&str>,
) -> Result<Vec<u8>, String> {
	let mut data = Vec::new();
	while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
		data.extend_from_slice(&chunk);
		if data.len() >= limit {
			if stop_at.is_some() {
				data.truncate(limit);
				break;
			}
			return Err("too large".into());
		}
		if let Some(end) = stop_at
			&& find_ci(
				&String::from_utf8_lossy(
					&data[data.len().saturating_sub(chunk.len() + end.len())..],
				),
				end,
			)
			.is_some()
		{
			break;
		}
	}
	Ok(data)
}

fn is_picture(content_type: &str) -> bool {
	["image/png", "image/jpeg", "image/gif", "image/webp"]
		.iter()
		.any(|t| content_type.starts_with(t))
}

fn content_type(response: &reqwest::Response) -> String {
	response
		.headers()
		.get(reqwest::header::CONTENT_TYPE)
		.and_then(|v| v.to_str().ok())
		.unwrap_or_default()
		.to_ascii_lowercase()
}

/// Fetch what a link shows. See the module documentation for the limits.
pub async fn fetch(url: &str) -> Result<LinkPreview, String> {
	let parsed = Url::parse(url).map_err(|e| e.to_string())?;
	let http = http()?;
	let response = get(&http, parsed.clone(), "text/html,image/*;q=0.9").await?;
	let final_url = response.url().clone();
	let kind = content_type(&response);
	let site = final_url.host_str().unwrap_or_default().trim_start_matches("www.").to_string();
	if is_picture(&kind) {
		let data = read(response, MAX_PICTURE, None).await?;
		return Ok(LinkPreview {
			url: url.into(),
			site,
			image: Some(data.into()),
			is_image: true,
			..Default::default()
		});
	}
	if !kind.starts_with("text/html") && !kind.starts_with("application/xhtml") {
		return Err(format!("nothing to show for {kind}"));
	}
	let page = read(response, MAX_PAGE, Some("</head>")).await?;
	let meta = parse_head(&String::from_utf8_lossy(&page));
	let image = match final_url.join(&meta.image).ok().filter(|_| !meta.image.is_empty()) {
		Some(image_url) => match get(&http, image_url, "image/*").await {
			Ok(r) if is_picture(&content_type(&r)) => {
				read(r, MAX_PICTURE, None).await.ok().map(Into::into)
			}
			_ => None,
		},
		None => None,
	};
	if meta.title.is_empty() && image.is_none() {
		return Err("the page has no title".into());
	}
	Ok(LinkPreview {
		url: url.into(),
		title: meta.title,
		description: meta.description,
		site: if meta.site.is_empty() { site } else { meta.site },
		image,
		is_image: false,
	})
}

/// Case-insensitive search for ASCII `needle`.
fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
	haystack.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
}

/// The attributes of a tag's inside, like `property="og:title" content='Hi'`.
fn attributes(tag: &str) -> Vec<(String, String)> {
	let mut out = Vec::new();
	let mut rest = tag;
	loop {
		rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
		let Some(eq) = rest.find('=') else { break };
		let name = rest[..eq].trim();
		if name.contains(char::is_whitespace) {
			// A bare attribute before this one: skip it.
			rest = &rest[name.find(char::is_whitespace).unwrap_or(0) + 1..];
			continue;
		}
		let after = rest[eq + 1..].trim_start();
		let (value, next) = match after.chars().next() {
			Some(q @ ('"' | '\'')) => match after[1..].find(q) {
				Some(end) => (&after[1..1 + end], &after[2 + end..]),
				None => (&after[1..], ""),
			},
			_ => {
				let end = after.find(char::is_whitespace).unwrap_or(after.len());
				(&after[..end], &after[end..])
			}
		};
		out.push((name.to_ascii_lowercase(), decode_entities(value)));
		rest = next;
	}
	out
}

/// `&amp;`, `&quot;`, `&#39;`, `&#x2019;` and the like.
fn decode_entities(s: &str) -> String {
	let mut out = String::with_capacity(s.len());
	let mut rest = s;
	while let Some(amp) = rest.find('&') {
		out.push_str(&rest[..amp]);
		rest = &rest[amp..];
		let Some(semi) = rest[..rest.len().min(12)].find(';') else {
			out.push('&');
			rest = &rest[1..];
			continue;
		};
		let entity = &rest[1..semi];
		let decoded = match entity {
			"amp" => Some('&'),
			"lt" => Some('<'),
			"gt" => Some('>'),
			"quot" => Some('"'),
			"apos" => Some('\''),
			"nbsp" => Some(' '),
			e => e
				.strip_prefix("#x")
				.or_else(|| e.strip_prefix("#X"))
				.and_then(|h| u32::from_str_radix(h, 16).ok())
				.or_else(|| e.strip_prefix('#').and_then(|d| d.parse().ok()))
				.and_then(char::from_u32),
		};
		match decoded {
			Some(c) => {
				out.push(c);
				rest = &rest[semi + 1..];
			}
			None => {
				out.push('&');
				rest = &rest[1..];
			}
		}
	}
	out.push_str(rest);
	out
}

fn clean(s: &str, max: usize) -> String {
	let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
	if s.chars().count() > max {
		let cut: String = s.chars().take(max - 1).collect();
		format!("{}…", cut.trim_end())
	} else {
		s
	}
}

/// Read the title, description, site name and picture from a page's `<head>`. Open Graph
/// first, then Twitter cards, then `<title>` and the plain description.
pub(crate) fn parse_head(html: &str) -> Meta {
	let lower = html.to_ascii_lowercase();
	let head_end = lower.find("</head>").unwrap_or(lower.len());
	let mut found: Vec<(String, String)> = Vec::new();
	let mut pos = 0;
	while let Some(start) = lower[pos..head_end].find("<meta") {
		let start = pos + start + 5;
		let Some(end) = lower[start..].find('>') else { break };
		let attrs = attributes(&html[start..start + end]);
		let key = attrs
			.iter()
			.find(|(k, _)| k == "property" || k == "name")
			.map(|(_, v)| v.to_ascii_lowercase());
		let content = attrs.iter().find(|(k, _)| k == "content").map(|(_, v)| v.clone());
		if let (Some(key), Some(content)) = (key, content) {
			found.push((key, content));
		}
		pos = start + end;
	}
	let get = |keys: &[&str]| -> String {
		keys.iter()
			.find_map(|k| found.iter().find(|(key, v)| key == k && !v.trim().is_empty()))
			.map(|(_, v)| v.trim().to_string())
			.unwrap_or_default()
	};
	let mut title = get(&["og:title", "twitter:title"]);
	if title.is_empty()
		&& let Some(t) = lower[..head_end].find("<title")
		&& let Some(open) = lower[t..].find('>')
		&& let Some(close) = lower[t + open..].find("</title")
	{
		title = decode_entities(&html[t + open + 1..t + open + close]);
	}
	Meta {
		title: clean(&title, 140),
		description: clean(&get(&["og:description", "twitter:description", "description"]), 300),
		site: clean(&get(&["og:site_name"]), 60),
		image: get(&[
			"og:image:secure_url",
			"og:image",
			"og:image:url",
			"twitter:image",
			"twitter:image:src",
		]),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn reads_open_graph_first() {
		let html = r#"<html><head>
			<title>Plain &amp; simple</title>
			<meta name="description" content="Plain description">
			<meta property="og:title" content="Teas &#8211; a client" />
			<meta content='Voice &quot;chat&quot;' property='og:description'>
			<meta property=og:site_name content=Teas>
			<meta property="og:image" content="/img/card.png">
			</head><body><meta property="og:title" content="not this"></body></html>"#;
		assert_eq!(
			parse_head(html),
			Meta {
				title: "Teas – a client".into(),
				description: "Voice \"chat\"".into(),
				site: "Teas".into(),
				image: "/img/card.png".into(),
			}
		);
	}

	#[test]
	fn falls_back_to_title_and_description() {
		let html = "<HEAD><TITLE>\n  Hello   world\n</TITLE><meta name=Description content=\"About it\"></HEAD>";
		let m = parse_head(html);
		assert_eq!((m.title.as_str(), m.description.as_str()), ("Hello world", "About it"));
		assert_eq!(parse_head("<p>no head</p>"), Meta::default());
	}

	#[test]
	fn long_text_is_cut() {
		let long = "word ".repeat(100);
		let html = format!("<head><meta property=og:title content=\"{long}\"></head>");
		let title = parse_head(&html).title;
		assert!(title.chars().count() <= 140 && title.ends_with('…'));
	}

	#[test]
	fn entities() {
		assert_eq!(
			decode_entities("a &amp; b &lt;c&gt; &#x263A; &bogus; &"),
			"a & b <c> ☺ &bogus; &"
		);
	}

	#[test]
	fn local_addresses_are_refused() {
		for ip in [
			"127.0.0.1",
			"10.1.2.3",
			"192.168.1.1",
			"172.16.0.1",
			"169.254.1.1",
			"100.64.0.1",
			"0.0.0.0",
			"::1",
			"fd00::1",
			"fe80::1",
			"::ffff:192.168.0.1",
		] {
			assert!(is_local(ip.parse().unwrap()), "{ip}");
		}
		for ip in ["1.1.1.1", "93.184.216.34", "2606:4700::1111"] {
			assert!(!is_local(ip.parse().unwrap()), "{ip}");
		}
	}

	#[tokio::test]
	async fn local_hosts_are_not_fetched() {
		for url in [
			"http://localhost/",
			"http://127.0.0.1:8080/",
			"http://[::1]/",
			"http://printer.local/",
			"ftp://example.com/",
		] {
			assert!(check(&Url::parse(url).unwrap()).await.is_err(), "{url}");
		}
	}
}
