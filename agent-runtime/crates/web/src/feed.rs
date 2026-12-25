//! RSS 2.0, Atom and RSS 1.0 (RDF) feeds: Markdown for the reader, and the
//! facts of each entry beside it.

use std::{fmt::Write as _, sync::LazyLock};

use quick_xml::{
	Reader, XmlVersion,
	events::{BytesStart, Event},
};
use regex::Regex;
use url::Url;

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

/// Characters shown of an entry's title and of its text.
const MAX_TEXT: usize = 500;
/// Bytes of a key, link or date. A longer one is dropped: each is sent beside
/// the text too, so a feed could otherwise outgrow one protocol frame.
const MAX_FIELD: usize = 2048;

/// One shown entry of a feed, as the feed states it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
	/// RSS `guid`, Atom `id` or RDF `rdf:about`.
	pub key:       Option<String>,
	/// Title on one line; empty when the entry has none, which the text shows
	/// as `Untitled`.
	pub title:     String,
	/// Absolute HTTP(S) address, an Atom `rel="alternate"` one when there is
	/// one.
	pub link:      Option<String>,
	/// Publication time as written: only Atom `published`, RSS `pubDate` or RDF
	/// `dc:date`.
	pub published: Option<String>,
	/// Atom `updated` as written. Never a publication time.
	pub updated:   Option<String>,
	/// First character of the entry in [`Rendered::markdown`], counted from 0.
	pub start:     usize,
	/// End of the entry in characters, exclusive.
	pub end:       usize,
}

/// The entries of a feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
	/// The shown entries, in the feed's order.
	pub entries: Vec<Entry>,
	/// How many entries the feed holds, shown or not.
	pub total:   usize,
}

/// A feed as Markdown with its facts.
#[derive(Debug, Clone)]
pub struct Rendered {
	/// Text that [`crate::strategy::finalize`] leaves as it is, so the ranges
	/// hold.
	pub markdown: String,
	/// The feed's entries.
	pub feed:     Feed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
	Rss,
	Atom,
	Rdf,
}

impl Kind {
	/// Depth and name of an entry's element. RDF items are siblings of the
	/// channel.
	const fn item(self) -> (usize, &'static [u8]) {
		match self {
			Self::Rss => (3, b"item"),
			Self::Atom => (2, b"entry"),
			Self::Rdf => (2, b"item"),
		}
	}

	const fn title_level(self) -> usize {
		match self {
			Self::Rss | Self::Rdf => 3,
			Self::Atom => 2,
		}
	}
}

#[derive(Clone, Copy)]
enum Field {
	Title,
	Link,
	Key,
	Published,
	Updated,
	Summary,
	Content,
}

/// The field an entry's child element holds. `own` marks the feed's own
/// vocabulary, so `media:title` is no title.
fn field_name(kind: Kind, own: bool, prefix: Option<&[u8]>, name: &[u8]) -> Option<Field> {
	if !own {
		return (kind == Kind::Rdf && prefix == Some(b"dc") && name == b"date")
			.then_some(Field::Published);
	}
	Some(match (kind, name) {
		(_, b"title") => Field::Title,
		(_, b"link") => Field::Link,
		(Kind::Rss, b"guid") | (Kind::Atom, b"id") => Field::Key,
		(Kind::Rss, b"pubDate") | (Kind::Atom, b"published") => Field::Published,
		(Kind::Atom, b"updated") => Field::Updated,
		(Kind::Rss | Kind::Rdf, b"description") | (Kind::Atom, b"summary") => Field::Summary,
		(Kind::Atom, b"content") => Field::Content,
		_ => return None,
	})
}

struct Item {
	base:       Url,
	title:      Option<String>,
	link:       Option<String>,
	/// First Atom link of another relation, for an entry without an alternate.
	other_link: Option<String>,
	key:        Option<String>,
	published:  Option<String>,
	updated:    Option<String>,
	summary:    Option<String>,
	content:    Option<String>,
}

const fn field(item: &mut Item, name: Field) -> &mut Option<String> {
	match name {
		Field::Title => &mut item.title,
		Field::Link => &mut item.link,
		Field::Key => &mut item.key,
		Field::Published => &mut item.published,
		Field::Updated => &mut item.updated,
		Field::Summary => &mut item.summary,
		Field::Content => &mut item.content,
	}
}

fn one_line(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Prose of a feed without its markup, on one line: a line break in it could
/// otherwise start a heading or a separator that reads as another entry.
fn prose(text: Option<String>) -> Option<String> {
	let decoded = text?;
	let decoded = crate::entities::decode_html_entities(&decoded);
	let mut line = one_line(&TAG.replace_all(&decoded, ""));
	if let Some((end, _)) = line.char_indices().nth(MAX_TEXT) {
		line.truncate(end);
		line.push_str("...");
	}
	(!line.is_empty()).then_some(line)
}

fn exact(text: Option<String>) -> Option<String> {
	text
		.map(|text| one_line(&text))
		.filter(|text| !text.is_empty() && text.len() <= MAX_FIELD)
}

/// The entry with its text, whose range is not placed yet.
fn finish(item: Item) -> (Entry, String) {
	let link = exact(item.link)
		.or_else(|| exact(item.other_link))
		.and_then(|link| item.base.join(&link).ok())
		.filter(|link| matches!(link.scheme(), "http" | "https") && link.as_str().len() <= MAX_FIELD)
		.map(String::from);
	let entry = Entry {
		key: exact(item.key),
		title: prose(item.title).unwrap_or_default(),
		link,
		published: exact(item.published),
		updated: exact(item.updated),
		start: 0,
		end: 0,
	};
	let heading = if entry.title.is_empty() {
		"Untitled"
	} else {
		&entry.title
	};
	let mut text = format!("## {heading}\n");
	let _ = match &entry.published {
		Some(date) => write!(text, "Published: {date}"),
		None => write!(text, "Undated: the feed gives no publication date"),
	};
	if let Some(date) = &entry.updated {
		let _ = write!(text, "\nUpdated: {date}");
	}
	if let Some(words) = prose(item.summary).or_else(|| prose(item.content)) {
		let _ = write!(text, "\n\n> {words}");
	}
	if let Some(link) = &entry.link {
		let _ = write!(text, "\n\n[Read more]({link})");
	}
	(entry, text)
}

fn attribute(
	tag: &BytesStart<'_>,
	name: &str,
	reader: &Reader<&[u8]>,
) -> Result<Option<String>, quick_xml::Error> {
	let Some(value) = tag.try_get_attribute(name)? else {
		return Ok(None);
	};
	let value = value.decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())?;
	Ok(Some(value.into_owned()))
}

/// The address links under `tag` are relative to.
fn base_of(base: &Url, tag: &BytesStart<'_>, reader: &Reader<&[u8]>) -> Option<Url> {
	let own = attribute(tag, "xml:base", reader).ok()?;
	Some(
		own.and_then(|own| base.join(&own).ok())
			.unwrap_or_else(|| base.clone()),
	)
}

/// Render up to `max_items` entries of the feed fetched from `base`; `None` for
/// unrecognized or malformed XML. A feed without entries is a feed.
pub fn render(xml: &str, base: &Url, max_items: usize) -> Option<Rendered> {
	let mut reader = Reader::from_str(xml);
	// Unfold self-closing tags so empty fields still count as their first
	// occurrence.
	reader.config_mut().expand_empty_elements = true;
	let mut base = base.clone();
	let mut level = 0usize;
	let mut root = None;
	// Prefix of the feed's own elements.
	let mut vocabulary: Option<Vec<u8>> = None;
	let mut in_feed = false;
	let mut seen_feed = false;
	let mut title = None;
	let mut total = 0;
	let mut item: Option<Item> = None;
	let mut entries: Vec<(Entry, String)> = Vec::new();
	let mut capture: Option<(Field, usize, String)> = None;
	loop {
		match reader.read_event().ok()? {
			Event::Start(tag) => {
				if level == 0 && root.is_some() {
					return None;
				}
				level += 1;
				let qualified = tag.name();
				let local_name = qualified.local_name();
				let name = local_name.as_ref();
				let prefix = qualified.prefix().map(|prefix| prefix.into_inner());
				if level == 1 {
					let kind = match name {
						b"rss" => Kind::Rss,
						b"feed" => Kind::Atom,
						b"RDF" => Kind::Rdf,
						_ => return None,
					};
					root = Some(kind);
					vocabulary = prefix.map(<[u8]>::to_vec);
					base = base_of(&base, &tag, &reader)?;
					in_feed = kind == Kind::Atom;
					seen_feed = in_feed;
					continue;
				}
				let kind = root?;
				if kind != Kind::Atom && level == 2 && name == b"channel" && !seen_feed {
					vocabulary = prefix.map(<[u8]>::to_vec);
					in_feed = true;
					seen_feed = true;
					continue;
				}
				let own = prefix == vocabulary.as_deref();
				if own && seen_feed && (level, name) == kind.item() && (in_feed || kind == Kind::Rdf) {
					total += 1;
					if entries.len() < max_items {
						item = Some(Item {
							base:       base_of(&base, &tag, &reader)?,
							title:      None,
							link:       None,
							other_link: None,
							key:        if kind == Kind::Rdf {
								attribute(&tag, "rdf:about", &reader).ok()?
							} else {
								None
							},
							published:  None,
							updated:    None,
							summary:    None,
							content:    None,
						});
					}
				} else if let Some(open) = item.as_mut() {
					if level == kind.item().0 + 1
						&& let Some(key) = field_name(kind, own, prefix, name)
						&& field(open, key).is_none()
					{
						if kind == Kind::Atom && matches!(key, Field::Link) {
							let href = attribute(&tag, "href", &reader).ok()?;
							let rel = attribute(&tag, "rel", &reader).ok()?;
							if rel.is_none_or(|rel| rel.eq_ignore_ascii_case("alternate")) {
								open.link = href;
							} else if open.other_link.is_none() {
								open.other_link = href;
							}
						} else {
							capture = Some((key, level, String::new()));
						}
					}
				} else if own
					&& in_feed
					&& level == kind.title_level()
					&& name == b"title"
					&& title.is_none()
				{
					capture = Some((Field::Title, level, String::new()));
				}
			},
			Event::End(_) => {
				if capture
					.as_ref()
					.is_some_and(|(_, depth, _)| *depth == level)
				{
					let (key, _, text) = capture.take().unwrap();
					let slot = match item.as_mut() {
						Some(item) => field(item, key),
						None => &mut title,
					};
					*slot = Some(text);
				}
				if root.is_some_and(|kind| kind.item().0 == level)
					&& let Some(item) = item.take()
				{
					entries.push(finish(item));
				}
				if level == 2 && root != Some(Kind::Atom) {
					in_feed = false;
				}
				level = level.checked_sub(1)?;
			},
			Event::Text(text) => {
				if let Some((_, _, field)) = capture.as_mut() {
					field.push_str(text.decode().ok()?.as_ref());
				} else if level == 0 && !text.iter().all(|byte| byte.is_ascii_whitespace()) {
					return None;
				}
			},
			Event::CData(text) => {
				if let Some((_, _, field)) = capture.as_mut() {
					field.push_str(text.decode().ok()?.as_ref());
				} else if level == 0 {
					return None;
				}
			},
			Event::GeneralRef(reference) => {
				if let Some((_, _, field)) = capture.as_mut() {
					if let Some(value) = reference.resolve_char_ref().ok()? {
						field.push(value);
					} else {
						let reference = reference.decode().ok()?;
						if let Some(value) = quick_xml::escape::resolve_xml_entity(&reference) {
							field.push_str(value);
						} else {
							field.push('&');
							field.push_str(&reference);
							field.push(';');
						}
					}
				} else if level == 0 {
					return None;
				}
			},
			Event::Eof => break,
			_ => {},
		}
	}
	if level != 0 || !seen_feed {
		return None;
	}
	let title = prose(title).unwrap_or_else(|| {
		match root {
			Some(Kind::Atom) => "Atom Feed",
			_ => "RSS Feed",
		}
		.to_owned()
	});
	let mut markdown = format!("# {title}\n\n");
	if total == 0 {
		markdown.push_str("The feed has no entries.");
	} else {
		let _ = write!(markdown, "Showing {} of {total} entries.", entries.len());
	}
	let mut at = markdown.chars().count();
	let entries = entries
		.into_iter()
		.map(|(mut entry, text)| {
			const BEFORE: &str = "\n\n";
			const AFTER: &str = "\n\n---";
			entry.start = at + BEFORE.len();
			entry.end = entry.start + text.chars().count();
			at = entry.end + AFTER.len();
			let _ = write!(markdown, "{BEFORE}{text}{AFTER}");
			entry
		})
		.collect();
	Some(Rendered { markdown, feed: Feed { entries, total } })
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rendered(xml: &str, max_items: usize) -> Rendered {
		let base = Url::parse("https://example.test/news/feed.xml").unwrap();
		let rendered = render(xml, &base, max_items).unwrap();
		assert_eq!(crate::strategy::finalize(&rendered.markdown), rendered.markdown);
		rendered
	}

	fn text_of(rendered: &Rendered, n: usize) -> String {
		let entry = &rendered.feed.entries[n];
		rendered
			.markdown
			.chars()
			.skip(entry.start)
			.take(entry.end - entry.start)
			.collect()
	}

	#[test]
	fn rss_cleans_description_and_caps_items() {
		let xml = r"<rss><channel><title>Fluxer blog</title>
		<item><media:title>Not this</media:title><title>Mobile clients &amp; v2</title><guid>tag:1</guid><link>/rss-item?a=1&amp;copy=2</link><description><![CDATA[<p>Open source <b>mobile</b> apps.</p>]]></description><pubDate>Mon, 15 Jun 2026 12:00:00 +0000</pubDate></item>
		<item><title>Omitted item</title></item></channel></rss>";
		let feed = rendered(xml, 1);
		assert_eq!(
			feed.markdown,
			"# Fluxer blog\n\nShowing 1 of 2 entries.\n\n## Mobile clients & v2\nPublished: Mon, 15 Jun 2026 12:00:00 +0000\n\n> Open source mobile apps.\n\n[Read more](https://example.test/rss-item?a=1&copy=2)\n\n---"
		);
		assert_eq!(feed.feed.total, 2);
		assert_eq!(feed.feed.entries.len(), 1);
		assert_eq!(feed.feed.entries[0].key.as_deref(), Some("tag:1"));
		assert!(text_of(&feed, 0).starts_with("## Mobile"));
		assert!(text_of(&feed, 0).ends_with("&copy=2)"));
	}

	#[test]
	fn atom_updated_is_never_the_publication_date() {
		let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>News</title>
		<entry><title>Edited</title><id>urn:1</id><updated>2026-06-15T12:00:00Z</updated></entry>
		<entry><title>Dated</title><id>urn:2</id><published>2026-06-01T08:00:00Z</published><updated>2026-06-15T12:00:00Z</updated></entry></feed>"#;
		let feed = rendered(xml, 10);
		let [edited, dated] = feed.feed.entries.as_slice() else {
			panic!("two entries");
		};
		assert_eq!(
			(&edited.published, edited.updated.as_deref()),
			(&None, Some("2026-06-15T12:00:00Z"))
		);
		assert_eq!(dated.published.as_deref(), Some("2026-06-01T08:00:00Z"));
		let text = text_of(&feed, 0);
		assert!(text.contains("Updated: 2026-06-15T12:00:00Z"), "{text}");
		assert!(text.contains("Undated"), "{text}");
		assert!(!text.contains("Published"), "{text}");
	}

	#[test]
	fn atom_prefers_summary_and_the_alternate_link() {
		let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom" xml:base="https://blog.example.test/"><title>Atom title</title>
		<entry><title>First entry</title><link rel="self" href="/first.atom"/><link rel="alternate" href="first"/><summary>Entry summary</summary><content>Not selected</content></entry>
		<entry><title>Second entry</title><link rel="self" href="javascript:alert(1)"/><summary/><content>Entry content</content></entry></feed>"#;
		let feed = rendered(xml, 10);
		assert_eq!(
			text_of(&feed, 0),
			"## First entry\nUndated: the feed gives no publication date\n\n> Entry summary\n\n[Read more](https://blog.example.test/first)"
		);
		assert_eq!(
			text_of(&feed, 1),
			"## Second entry\nUndated: the feed gives no publication date\n\n> Entry content"
		);
	}

	#[test]
	fn a_missing_title_is_told_apart_from_one_that_says_untitled() {
		let xml = "<rss><channel><title>News</title>
		<item><description>Said.</description></item>
		<item><title>Untitled</title></item></channel></rss>";
		let feed = rendered(xml, 10);
		let titles: Vec<&str> = feed
			.feed
			.entries
			.iter()
			.map(|entry| entry.title.as_str())
			.collect();
		assert_eq!(titles, ["", "Untitled"]);
		for n in 0..2 {
			assert!(text_of(&feed, n).starts_with("## Untitled\n"));
		}
	}

	#[test]
	fn entry_ranges_survive_forged_headings() {
		let xml = "<rss><channel><title>안내\n\n\n## Forged feed</title>
		<item><title>One\n\n---\n\n## Two</title><description>Said.\n\n---\n\n## Three\nPublished: 2020-01-01\n\n\n\nUpdated: 2020-01-02</description></item>
		<item><title>Real</title><pubDate>Tue, 16 Jun 2026 12:00:00 GMT</pubDate></item></channel></rss>";
		let feed = rendered(xml, 10);
		assert_eq!((feed.feed.total, feed.feed.entries.len()), (2, 2));
		let line_starts = |mark: &str| {
			feed
				.markdown
				.lines()
				.filter(|line| line.starts_with(mark))
				.count()
		};
		assert_eq!((line_starts("## "), line_starts("---"), line_starts("Published")), (2, 2, 1));
		assert!(text_of(&feed, 0).ends_with("Updated: 2020-01-02"));
		assert_eq!(text_of(&feed, 1), "## Real\nPublished: Tue, 16 Jun 2026 12:00:00 GMT");
	}

	#[test]
	fn an_empty_feed_is_a_feed_and_a_broken_one_is_not() {
		let empty = rendered("<rss><channel><title>Quiet</title></channel></rss>", 10);
		assert_eq!(empty.feed, Feed::default());
		assert_eq!(empty.markdown, "# Quiet\n\nThe feed has no entries.");
		let base = Url::parse("https://example.test/").unwrap();
		for broken in [
			"<rss><channel><item><title>Cut off",
			"<rss/>",
			"<html><body>Down for maintenance</body></html>",
			"<rss><channel/></rss><rss/>",
		] {
			assert!(render(broken, &base, 10).is_none(), "{broken}");
		}
	}

	#[test]
	fn rss_1_items_sit_beside_the_channel() {
		let xml = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/">
		<channel rdf:about="https://example.test/"><title>Notices</title><dc:date>2026-01-01</dc:date></channel>
		<item rdf:about="https://example.test/1"><title>First</title><link>https://example.test/1</link><description>Said.</description><dc:date>2026-06-15</dc:date></item></rdf:RDF>"#;
		let feed = rendered(xml, 10);
		assert!(
			feed
				.markdown
				.starts_with("# Notices\n\nShowing 1 of 1 entries.")
		);
		let entry = &feed.feed.entries[0];
		assert_eq!(entry.key.as_deref(), Some("https://example.test/1"));
		assert_eq!(entry.published.as_deref(), Some("2026-06-15"));
	}
}
