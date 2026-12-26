//! Parse the mirror's post and comment cards from the shared HTML arena.

use std::{borrow::Cow, ops::Range};

use super::{
	super::{
		helpers::{dom_has_class, leading_int},
		iso_date,
	},
	Comment, Comments, Done, Entry, Post, Target, ThreadLink, absolute, listing, thread,
};
use crate::{
	Hidden,
	dom::{self, Doc, Element, Node},
	select::{self, Selection},
	write::markdown,
};

pub(super) fn page(html: &str, target: &Target) -> Option<Done> {
	let doc = dom::parse(html).ok()?;
	let mut html = Redlib { doc: &doc, selection: None };
	let root = 0..doc.len();
	if let Some(focus) = elements(&doc, root.clone())
		.find(|t| dom_has_class(*t, "post") && dom_has_class(*t, "highlighted"))
	{
		let mut p = post(&doc, focus);
		let body = by_class(&doc, focus, "post_body").and_then(|b| by_class(&doc, b, "md"));
		p.body = html.markdown(body);
		let comments = elements(&doc, root)
			.filter(|t| dom_has_class(*t, "thread"))
			.flat_map(|t| children(&doc, t))
			.filter(|t| dom_has_class(*t, "comment"))
			.map(|c| html.comment(c, true).0)
			.collect();
		return Some(thread(p, Comments { visible: comments, hidden: 0 }, target));
	}
	listing(
		target,
		elements(&doc, root).filter_map(|tag| {
			if dom_has_class(tag, "post") {
				return Some(Entry::Post(post(&doc, tag)));
			}
			if dom_has_class(tag, "user-comment") {
				let (mut c, link) = html.comment(tag, false);
				if c.author.is_empty() {
					c.author = target.user.as_deref().unwrap_or("[unknown]").into();
				}
				return Some(Entry::Comment(c, link));
			}
			None
		}),
	)
}

fn post<'a>(doc: &'a Doc<'a>, card: Element<'a>) -> Post<'a> {
	let heading = by_class(doc, card, "post_title");
	let flair = heading.and_then(|t| by_class(doc, t, "post_flair"));
	let title_link = heading.and_then(|t| {
		elements(doc, t.children()).find(|c| {
			c.name() == "a" && flair.is_none_or(|f| !(f.index()..f.end()).contains(&c.index()))
		})
	});
	let header = by_class(doc, card, "post_header");
	let link = elements(doc, card.children()).find(|t| t.attr("id") == Some("post_url"));
	Post {
		title: heading
			.map_or_else(String::new, |t| text(doc, t, flair))
			.into(),
		author: prefixed_text(doc, by_class(doc, card, "post_author"), "u/").into(),
		subreddit: prefixed_text(doc, by_class(doc, card, "post_subreddit"), "r/").into(),
		permalink: absolute(title_link.and_then(|t| t.attr("href")).unwrap_or_default()),
		score: by_class(doc, card, "post_score")
			.and_then(|t| t.attr("title"))
			.and_then(leading_int),
		comments: by_class(doc, card, "post_comments")
			.and_then(|t| t.attr("title"))
			.and_then(leading_int),
		date: date(header.and_then(|t| by_class(doc, t, "created"))),
		link: link.and_then(|t| t.attr("href")).unwrap_or_default(),
		flair: flair
			.map_or_else(String::new, |t| text(doc, t, None))
			.into(),
		..Post::default()
	}
}

struct Redlib<'a> {
	doc:       &'a Doc<'a>,
	selection: Option<Selection>,
}

impl<'a> Redlib<'a> {
	fn markdown(&mut self, el: Option<Element<'a>>) -> Cow<'a, str> {
		let Some(el) = el else {
			return Cow::Borrowed("");
		};
		let sel = self
			.selection
			.get_or_insert_with(|| select::full(self.doc, Hidden::Drop));
		sel.root = el.children();
		markdown::write(self.doc, sel, None, true).into()
	}

	fn comment(&mut self, card: Element<'a>, with_replies: bool) -> (Comment<'a>, ThreadLink<'a>) {
		let doc = self.doc;
		let details = child(doc, Some(card), "comment_right");
		let summary = child(doc, details, "comment_data");
		let author = summary.and_then(|t| by_class(doc, t, "comment_author"));
		let left = child(doc, Some(card), "comment_left");
		// The DOM closes the wrapper <p> before the user page's <div class="md">.
		let body = child(doc, details, "comment_body")
			.and_then(|t| by_class(doc, t, "md"))
			.or_else(|| child(doc, details, "md"));
		let body = self.markdown(body);
		let replies = if with_replies {
			child(doc, details, "replies")
				.into_iter()
				.flat_map(|t| children(doc, t))
				.filter(|t| dom_has_class(*t, "comment"))
				.map(|t| self.comment(t, true).0)
				.collect()
		} else {
			Vec::new()
		};
		let comment = Comment {
			author: prefixed_text(doc, author, "u/").into(),
			body,
			score: left
				.and_then(|t| by_class(doc, t, "comment_score"))
				.and_then(|t| t.attr("title"))
				.and_then(leading_int),
			date: date(summary.and_then(|t| by_class(doc, t, "created"))),
			is_op: author.is_some_and(|t| dom_has_class(t, "op")),
			replies: Comments { visible: replies, hidden: 0 },
		};
		let link = summary
			.filter(|_| !with_replies)
			.and_then(|s| {
				let l = by_class(doc, s, "comment_link")?;
				Some(ThreadLink {
					title:     text(doc, l, None).into(),
					subreddit: prefixed_text(doc, by_class(doc, s, "comment_subreddit"), "r/").into(),
					permalink: absolute(l.attr("href").unwrap_or_default()),
				})
			})
			.unwrap_or_default();
		(comment, link)
	}
}

fn elements<'a>(doc: &'a Doc<'a>, range: Range<usize>) -> impl Iterator<Item = Element<'a>> {
	doc.iter_range(range).filter_map(|n| match n {
		Node::Tag(t) => Some(t),
		Node::Text(_) => None,
	})
}

fn by_class<'a>(doc: &'a Doc<'a>, parent: Element<'a>, name: &str) -> Option<Element<'a>> {
	elements(doc, parent.children()).find(|t| dom_has_class(*t, name))
}

fn children<'a>(
	doc: &'a Doc<'a>,
	parent: Element<'a>,
) -> impl Iterator<Item = Element<'a>> + use<'a> {
	let (mut i, end) = (parent.children().start, parent.end());
	std::iter::from_fn(move || {
		while i < end {
			match doc.node(i) {
				Node::Tag(tag) => {
					i = tag.end();
					return Some(tag);
				},
				Node::Text(_) => i += 1,
			}
		}
		None
	})
}

fn child<'a>(doc: &'a Doc<'a>, parent: Option<Element<'a>>, name: &str) -> Option<Element<'a>> {
	children(doc, parent?).find(|t| dom_has_class(*t, name))
}

fn text(doc: &Doc<'_>, tag: Element<'_>, omit: Option<Element<'_>>) -> String {
	let (mut out, mut i, mut space) = (String::new(), tag.children().start, false);
	while i < tag.end() {
		if let Some(o) = omit.filter(|o| i == o.index()) {
			i = o.end();
			continue;
		}
		if let Some(chunk) = doc.text(i) {
			for ch in chunk.chars() {
				if ch.is_whitespace() {
					space = !out.is_empty();
				} else {
					if space {
						out.push(' ');
						space = false;
					}
					out.push(ch);
				}
			}
		}
		i += 1;
	}
	out
}

fn prefixed_text(doc: &Doc<'_>, tag: Option<Element<'_>>, prefix: &str) -> String {
	let s = tag.map_or_else(String::new, |t| text(doc, t, None));
	s.strip_prefix(prefix)
		.map_or_else(|| s.clone(), str::to_owned)
}

fn date(tag: Option<Element<'_>>) -> String {
	const MONTHS: [&str; 12] =
		["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
	tag.and_then(|t| t.attr("title"))
		.and_then(|raw| {
			if let Some(iso) = iso_date(raw) {
				return Some(iso.to_owned());
			}
			// Redlib emits UTC timestamps such as `Mar 19 2026, 10:16:44 UTC`.
			let mut parts = raw.split_once(',')?.0.split_ascii_whitespace();
			let m = parts.next()?;
			let mon = MONTHS.iter().position(|&x| x == m)? + 1;
			let day = parts
				.next()?
				.parse::<u8>()
				.ok()
				.filter(|d| (1..=31).contains(d))?;
			let year = parts.next()?.parse::<u16>().ok()?;
			Some(format!("{year:04}-{mon:02}-{day:02}"))
		})
		.unwrap_or_default()
}
