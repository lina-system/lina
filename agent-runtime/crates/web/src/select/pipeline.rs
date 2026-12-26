//! The reader pipeline ([`reader`]) and the Lynx-complete visible selection
//! ([`full`]).

use std::{
	collections::{HashMap, HashSet},
	ops::Range,
};

use super::{
	FLAG_A_PRE_CODE, FLAG_FRAME, FLAG_H123, FLAG_TABLE_DL_P, Mask, Selection, TextSize, Tree,
	apply_with_backup, backup_allows, drop_siblings, end, outermost, prune_with_backup, rules,
	text_at_most, text_len, walk,
};
use crate::{
	Hidden,
	dom::{Doc, Element, Node, contains_ascii_icase, contains_nospace_ascii_icase},
};

const BYLINE_WORDS: &[&str] = &["author", "byline", "vcard", "published", "timestamp", "dateline"];
const BYLINE_MAX_CHARS: usize = 200;
const COLLAPSED_MIN_CHARS: usize = 80;
const ORPHAN_LABEL_MAX_CHARS: usize = 40;
const RAIL_MIN_LABELS: usize = 4;
const RAIL_LABEL_MAX_CHARS: usize = 40;
const RAIL_MIN_CHARS: usize = 60;
const RAIL_MAX_CHARS: usize = 2000;
const THREAD_MIN_ENTRIES: usize = 3;
const TEASER_HEADING_MAX_CHARS: usize = 40;
const TEASER_MAX_CHARS: usize = 3000;
const TEASER_LABEL_MAX_CHARS: usize = 40;
const CONTENTS_MIN_LINKS: usize = 3;
const CONTENTS_LABEL_MAX_CHARS: usize = 30;
const NOSCRIPT_MIN_CHARS: usize = 400;
const EMPTY_MAX_CHARS: usize = 200;
const REGION_SHARE: (usize, usize) = (2, 3);
const PROMPT_MAX_CHARS: usize = 300;
const LABEL_MAX_CHARS: usize = 60;
const TITLE_BLOCK_EXTRA_CHARS: usize = 80;
const PROSE_SIBLING_PARAGRAPHS: usize = 2;
const DATA_ASIDE_MIN_LABELS: usize = 3;
const PROMO_MAX_CHARS: usize = 200;
const FIELD_LABEL_MAX_CHARS: usize = 30;
const PROSE_PARAGRAPH_MIN_CHARS: usize = 80;
const PAGER_LABEL_MAX_CHARS: usize = 30;
const MENU_MIN_ITEMS: usize = 3;
const MENU_LABEL_MAX_CHARS: usize = 20;
const BAR_MIN_LINKS: usize = 3;
const LEAD_MIN_CHARS: usize = 50;
const LEAD_MAX_PARAGRAPHS: usize = 3;
const HERO_MAX_BLOCKS: usize = 3;
const DATE_MAX_CHARS: usize = 40;
const FEEDBACK_MAX_CHARS: usize = 200;

const TEASER_HEADINGS: &[&str] = &[
	"related",
	"keep reading",
	"read next",
	"read more",
	"more from",
	"more articles",
	"more posts",
	"more stories",
	"you may also like",
	"you might also like",
	"similar",
	"up next",
	"see more",
	"more like this",
	"continue reading",
	"explore more",
	"popular",
	"latest news",
];
const VIEW_ALL_LINKS: &[&str] =
	&["view all", "see all", "show all", "browse all", "view more", "see more"];
const FEEDBACK_PROMPTS: &[&str] = &[
	"subscribe to",
	"was this page helpful",
	"was this article helpful",
	"was this helpful",
	"was this content helpful",
	"was this documentation helpful",
	"was this guide helpful",
	"did this page help",
	"is this page helpful",
	"did you find this helpful",
	"did you find this page helpful",
	"rate this page",
	"how helpful was this",
	"add comment",
	"add a comment",
	"leave a comment",
	"leave a reply",
	"post a comment",
];
const TAXONOMY_LABELS: &[&str] = &["posted in", "filed under"];
const PICKER_WORDS: &[&str] =
	&["version", "language", "lang", "locale", "theme", "appearance", "currency", "sort"];
const PERMALINK_GLYPHS: &[&str] = &["", "¶", "#", "§", "🔗", "⚓", "∞"];
const DISPLAY_UTILITIES: &[&str] = &[
	"block",
	"flex",
	"inline",
	"inline-block",
	"inline-flex",
	"grid",
	"inline-grid",
	"table",
	"table-cell",
	"table-row",
	"contents",
	"flow-root",
	"list-item",
];
const ARROWS: &[char] = &['←', '→', '«', '»', '‹', '›'];
const BAR_SEPARATORS: &[char] = &['|', '·', '•', '∙', '⋅', '‧', '›', '»', '/', '⁄'];
const BAR_BRACKETS: &[char] = &['(', ')', '[', ']'];
#[inline]
fn lower_stack<'b>(word: &str, buf: &'b mut [u8; 24]) -> Option<&'b [u8]> {
	if word.len() > buf.len() {
		return None;
	}
	for (dst, &b) in buf.iter_mut().zip(word.as_bytes()) {
		*dst = b.to_ascii_lowercase();
	}
	Some(&buf[..word.len()])
}

#[inline]
fn is_chrome_word(word: &str) -> bool {
	let mut buf = [0u8; 24];
	let Some(w) = lower_stack(word, &mut buf) else {
		return false;
	};
	matches!(
		w,
		b"ad"
			| b"ads"
			| b"advert"
			| b"advertisement"
			| b"banner"
			| b"breadcrumb"
			| b"breadcrumbs"
			| b"catlinks"
			| b"consent"
			| b"cookie"
			| b"cookies"
			| b"dropdown"
			| b"editsection"
			| b"feedback"
			| b"footer"
			| b"gdpr"
			| b"login"
			| b"menu"
			| b"modal"
			| b"nav"
			| b"navbar"
			| b"navigation"
			| b"newsletter"
			| b"noprint"
			| b"overlay"
			| b"pager"
			| b"paginator"
			| b"pagination"
			| b"poll"
			| b"polls"
			| b"popup"
			| b"promo"
			| b"rating"
			| b"ratings"
			| b"register"
			| b"share"
			| b"sharing"
			| b"signin"
			| b"signup"
			| b"skip"
			| b"skiplink"
			| b"skiplinks"
			| b"sponsor"
			| b"sponsored"
			| b"subscribe"
			| b"subscription"
			| b"toolbar"
			| b"tooltip"
			| b"topbar"
	)
}

#[inline]
fn prefix_first_mask(prefixes: &[&str]) -> u32 {
	let mut mask = 0u32;
	for p in prefixes {
		let b = p.as_bytes()[0].to_ascii_lowercase();
		if b.is_ascii_lowercase() {
			mask |= 1u32 << (b - b'a');
		}
	}
	mask
}

#[inline]
const fn byte_in_mask(b: u8, mask: u32) -> bool {
	b.is_ascii_lowercase() && (mask & (1u32 << (b - b'a'))) != 0
}

const INLINE: &[&str] = &[
	"span", "a", "code", "kbd", "em", "strong", "b", "i", "small", "abbr", "cite", "mark", "sub",
	"sup", "time", "var", "samp", "q", "u", "s",
];

#[inline]
const fn is_heading(name: &str) -> bool {
	matches!(name.as_bytes(), [b'h', b'1'..=b'6'])
}

#[inline]
fn is_aria_true(tag: Element<'_>, attr: &str) -> bool {
	tag.attr(attr)
		.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

#[inline]
fn has_role(tag: Element<'_>, wanted: &[&str]) -> bool {
	tag.attr("role").is_some_and(|roles| {
		roles
			.split_ascii_whitespace()
			.any(|role| wanted.iter().any(|w| role.eq_ignore_ascii_case(w)))
	})
}

/// Check the HTML visibility signals controlled by the caller's policy.
pub fn is_hidden(tag: Element<'_>, hidden: Hidden) -> bool {
	let name = tag.name();
	if matches!(name, "template" | "noscript") {
		let shadow_root =
			name == "template" && matches!(tag.attr("shadowrootmode"), Some("open" | "closed"));
		return matches!(hidden, Hidden::Drop)
			|| (!shadow_root && matches!(hidden, Hidden::Reachable));
	}
	matches!(hidden, Hidden::Drop)
		&& (tag.has_attr("hidden")
			|| is_aria_true(tag, "aria-hidden")
			|| tag.attr("style").is_some_and(|style| {
				style
					.split(';')
					.filter_map(|decl| decl.split_once(':'))
					.any(|(prop, val)| {
						let val = val.split('!').next().unwrap_or_default().trim();
						let prop = prop.trim();
						(prop.eq_ignore_ascii_case("display") && val.eq_ignore_ascii_case("none"))
							|| (prop.eq_ignore_ascii_case("visibility")
								&& val.eq_ignore_ascii_case("hidden"))
					})
			}))
}

/// Select visible page content, including navigation and other page landmarks.
pub fn full(doc: &Doc<'_>, hidden: Hidden) -> Selection {
	visible(doc, hidden, false)
}

fn visible(doc: &Doc<'_>, hidden: Hidden, reveal: bool) -> Selection {
	let mut dropped = Mask::new(doc.len());
	mark_hidden(doc, hidden, reveal, &mut dropped, 0..doc.len());
	Selection { root: 0..doc.len(), dropped, recoverable_only: false }
}

fn mark_hidden(
	doc: &Doc<'_>,
	hidden: Hidden,
	reveal: bool,
	dropped: &mut Mask,
	range: Range<usize>,
) {
	let mut index = range.start;
	let stop = range.end.min(doc.len());
	while index < stop {
		if dropped.get(index) {
			index = end(doc, index);
			continue;
		}
		if let Some(tag) = doc.tag(index) {
			let name = tag.name();
			if (is_hidden(tag, hidden) && !(reveal && is_collapsed_panel(tag)))
				|| matches!(name, "script" | "style" | "title" | "svg")
			{
				dropped.set(index, true);
				index = tag.end();
				continue;
			}
			if name == "head" {
				// Text writer displays toolbar links and refresh notices.
				let mut child = tag.children().start;
				while child < tag.end() {
					if !doc
						.tag(child)
						.is_some_and(|t| matches!(t.name(), "link" | "meta"))
					{
						dropped.set(child, true);
					}
					child = end(doc, child);
				}
			}
			if matches!(hidden, Hidden::Drop) && name == "details" && !tag.has_attr("open") {
				if reveal {
					if !holds_prose(doc, tag) {
						dropped.set(index, true);
						index = tag.end();
						continue;
					}
				} else {
					let mut child = tag.children().start;
					let mut summary = false;
					while child < tag.end() {
						if !summary && doc.tag(child).is_some_and(|t| t.name() == "summary") {
							summary = true;
						} else {
							dropped.set(child, true);
						}
						child = end(doc, child);
					}
				}
			}
		}
		index += 1;
	}
}

fn expand_collapsed(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let controlled: HashSet<&str> = (0..doc.len())
		.filter_map(|i| doc.tag(i)?.attr("aria-controls"))
		.flat_map(str::split_ascii_whitespace)
		.collect();
	let empty = Mask::empty_mask();
	let mut index = 0;
	let len = doc.len();
	while index < len {
		let Some(tag) = doc.tag(index) else {
			index += 1;
			continue;
		};
		if !dropped.get(index) {
			index += 1;
			continue;
		}
		let toggled = tag.attr("id").is_some_and(|id| controlled.contains(id))
			|| previous_element(tree, &empty, tag)
				.is_some_and(|t| t.name() == "button" || t.has_attr("aria-expanded"));
		if toggled && is_hidden(tag, Hidden::Drop) && is_collapsed_content(tree, tag) {
			dropped.set(index, false);
			mark_hidden(doc, Hidden::Drop, true, dropped, tag.children());
		}
		index = end(doc, index);
	}
}

fn is_collapsed_content(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	let chrome_role = |t: Element<'_>| {
		has_role(t, &[
			"dialog",
			"alertdialog",
			"menu",
			"menubar",
			"navigation",
			"tooltip",
			"banner",
			"contentinfo",
			"complementary",
			"search",
			"listbox",
		])
	};
	let chrome = |t: Element<'_>| {
		matches!(
			t.name(),
			"nav"
				| "header"
				| "footer"
				| "aside"
				| "dialog"
				| "form"
				| "menu"
				| "template"
				| "noscript"
		) || chrome_role(t)
	};
	if chrome(tag)
		|| is_aria_true(tag, "aria-hidden")
		|| ancestors(tree, tag.index()).any(chrome)
		|| (tag.children().start..tag.end()).any(|i| tree.doc.tag(i).is_some_and(chrome))
	{
		return false;
	}
	let (text, link) = tree.full_link_count(tag.children());
	text > 0
		&& 2 * link < text
		&& (text >= COLLAPSED_MIN_CHARS || tree.has_desc(tag.index(), FLAG_TABLE_DL_P))
}

fn is_collapsed_panel(tag: Element<'_>) -> bool {
	let Some(hidden) = tag.attr("hidden") else {
		return false;
	};
	!is_aria_true(tag, "aria-hidden")
		&& !tag
			.attr("style")
			.is_some_and(|s| contains_nospace_ascii_icase(s, "display:none"))
		&& (hidden.eq_ignore_ascii_case("until-found")
			|| has_role(tag, &["tabpanel"])
			|| (has_role(tag, &["region"]) && tag.has_attr("aria-labelledby")))
}

fn holds_prose(doc: &Doc<'_>, details: Element<'_>) -> bool {
	let mut summary = false;
	let mut text = 0usize;
	let mut link = 0usize;
	let mut child = details.children().start;
	while child < details.end() {
		let next = end(doc, child);
		if !summary && doc.tag(child).is_some_and(|t| t.name() == "summary") {
			summary = true;
		} else {
			let (t, l) = raw_link_count(doc, child..next);
			text += t;
			link += l;
		}
		child = next;
	}
	text > 0 && 2 * link < text
}

fn raw_link_count(doc: &Doc<'_>, range: Range<usize>) -> (usize, usize) {
	let mut text = 0usize;
	let mut link = 0usize;
	let mut link_stack: Vec<usize> = Vec::new();
	let mut skip_stack: Vec<usize> = Vec::new();
	let mut i = range.start;
	let stop = range.end.min(doc.len());
	while i < stop {
		while skip_stack.last().is_some_and(|&e| e <= i) {
			skip_stack.pop();
		}
		while link_stack.last().is_some_and(|&e| e <= i) {
			link_stack.pop();
		}
		match doc.node(i) {
			Node::Text(s) if skip_stack.is_empty() => {
				let c = if s.is_ascii() {
					s.bytes().filter(|b| !b.is_ascii_whitespace()).count()
				} else {
					s.chars().filter(|ch| !ch.is_whitespace()).count()
				};
				text += c;
				if !link_stack.is_empty() {
					link += c;
				}
			},
			Node::Tag(tag) => {
				let name = tag.name();
				if matches!(name, "script" | "style" | "template") {
					skip_stack.push(tag.end());
				} else if name == "a" && tag.has_attr("href") {
					link_stack.push(tag.end());
				}
			},
			_ => {},
		}
		i += 1;
	}
	(text, link)
}

#[inline]
fn ancestors<'a>(tree: &'a Tree<'a>, index: usize) -> impl Iterator<Item = Element<'a>> + 'a {
	std::iter::successors(tree.parent(index), |&p| tree.parent(p)).filter_map(|p| tree.tag(p))
}

#[inline]
fn ancestors_inclusive<'a>(
	tree: &'a Tree<'a>,
	index: usize,
) -> impl Iterator<Item = Element<'a>> + 'a {
	std::iter::successors(Some(index), |&p| tree.parent(p)).filter_map(|p| tree.tag(p))
}

#[inline]
fn is_shown(tree: &Tree<'_>, mask: &Mask, index: usize) -> bool {
	std::iter::successors(Some(index), |&i| tree.parent(i)).all(|i| !mask.get(i))
}

/// Select the page's content: one rule pipeline, the same for every page.
pub fn reader(doc: &Doc<'_>, hidden: Hidden) -> Selection {
	let expand = hidden == Hidden::Reachable;
	let hidden = if expand { Hidden::Drop } else { hidden };
	let tree = Tree::new(doc);
	let mut selection = visible(doc, hidden, true);
	if expand {
		expand_collapsed(&tree, &mut selection.dropped);
	}
	drop_controls(&tree, &mut selection.dropped);
	let controlled = selection.dropped.clone();
	let root = selection.root.clone();
	drop_landmarks(&tree, &mut selection.dropped, &controlled);
	prune_with_backup(&tree, &mut selection.dropped, root.clone(), |tag| {
		(is_chrome(&tree, tag) || is_link_sidebar(&tree, &controlled, tag))
			&& !tree.has_desc(tag.index(), FLAG_FRAME)
	});
	prune_with_backup(&tree, &mut selection.dropped, root.clone(), |tag| {
		is_comment_section(&tree, tag)
	});
	drop_teasers(&tree, &mut selection.dropped, &controlled);
	restore_bylines(&tree, &mut selection.dropped, &controlled);
	let region = narrow_to_region(&tree, &mut selection.dropped, &controlled);
	drop_trailing_links(&tree, &mut selection.dropped, region);
	restore_footnotes(&tree, &mut selection.dropped, &controlled, region);
	let narrowed = selection.dropped.clone();
	prune_with_backup(&tree, &mut selection.dropped, root, |tag| {
		is_link_menu(&tree, &narrowed, tag)
	});
	drop_contents_lists(&tree, &mut selection.dropped);
	drop_repeated_rails(&tree, &mut selection.dropped);
	drop_orphan_labels(&tree, &mut selection.dropped);
	if let Some(heading) = restore_title(&tree, &mut selection.dropped, &controlled)
		&& !restore_lead(&tree, &mut selection.dropped, &controlled, heading)
	{
		restore_hero(&tree, &mut selection.dropped, &controlled, heading);
	}
	restore_noscript(&tree, &mut selection.dropped, &controlled);
	selection
}

fn restore_bylines(tree: &Tree<'_>, dropped: &mut Mask, controlled: &Mask) {
	let doc = tree.doc;
	let mut marked: Vec<usize> = Vec::new();
	let mut post_ends: Vec<usize> = Vec::new();
	for (index, node) in walk(doc, controlled, 0..doc.len()) {
		let Node::Tag(tag) = node else { continue };
		while post_ends.last().is_some_and(|&e| e <= index) {
			post_ends.pop();
		}
		if !post_ends.is_empty() && tag.has_attrs() && is_byline(tag) {
			marked.push(index);
		}
		if tag.name() == "article"
			|| tag.attr("class").is_some_and(|c| {
				c.split_ascii_whitespace()
					.any(|t| matches!(t, "post" | "entry" | "hentry"))
			}) {
			post_ends.push(tag.end());
		}
	}
	let mut log = Vec::new();
	for index in marked {
		if is_shown(tree, dropped, index) {
			continue;
		}
		let Some(line) = tree.parent(index) else {
			continue;
		};
		log.clear();
		tree.restore_logged(dropped, controlled, line, &mut log);
		let range = tree.range(line);
		let mut inner = range.start + 1;
		while inner < range.end {
			if let Some(tag) = doc.tag(inner)
				&& is_chrome(tree, tag)
			{
				dropped.set_logged(inner, true, &mut log);
				inner = tag.end();
			} else {
				inner += 1;
			}
		}
		let text = text_len(doc, dropped, range.start + 1..range.end);
		if !(1..=BYLINE_MAX_CHARS).contains(&text) {
			dropped.revert(&mut log);
		}
	}
}

fn is_byline(tag: Element<'_>) -> bool {
	tag.attr("rel")
		.is_some_and(|rel| rel.eq_ignore_ascii_case("author"))
		|| tag
			.attr("itemprop")
			.is_some_and(|prop| matches!(prop, "author" | "datePublished"))
		|| class_and_id(tag).any(|token| {
			token_words(token).any(|word| BYLINE_WORDS.iter().any(|b| word.eq_ignore_ascii_case(b)))
		})
}

fn restore_footnotes(
	tree: &Tree<'_>,
	dropped: &mut Mask,
	controlled: &Mask,
	region: Option<usize>,
) {
	let doc = tree.doc;
	let Some(region) = region else { return };
	let targets: HashSet<&str> = walk(doc, dropped, tree.range(region))
		.filter_map(|(_, node)| match node {
			Node::Tag(link) if link.name() == "a" => link.attr("href")?.trim().strip_prefix('#'),
			_ => None,
		})
		.collect();
	if targets.is_empty() {
		return;
	}
	let named = |s: &str| contains_ascii_icase(s, "footnote") || contains_ascii_icase(s, "endnote");
	let notes: Vec<usize> = (0..doc.len())
		.filter(|&index| {
			doc.tag(index).is_some_and(|tag| {
				tag.attr("id").is_some_and(|id| {
					targets.contains(id)
						&& (named(id)
							|| id.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("fn"))
							|| tag.attr("class").is_some_and(named))
				})
			})
		})
		.collect();
	for index in notes {
		if !is_shown(tree, dropped, index) && is_shown(tree, controlled, index) {
			tree.restore(dropped, controlled, index);
		}
	}
}

fn drop_orphan_labels(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let sum = tree.summary(dropped);
	let orphans: Vec<usize> = walk(doc, dropped, 0..doc.len())
		.filter_map(|(index, node)| {
			let Node::Tag(tag) = node else { return None };
			let nonws = sum.nonws(tag.children());
			if (!tree.has_template && nonws == 0) || nonws > ORPHAN_LABEL_MAX_CHARS {
				return None;
			}
			let len = text_at_most(doc, dropped, tag.children(), ORPHAN_LABEL_MAX_CHARS)?;
			if len == 0 {
				return None;
			}
			let heading = is_heading(tag.name()) && tag.name() != "h1";
			if !heading && last_nonws_char(doc, dropped, tag.children()) != Some(':') {
				return None;
			}
			let parent = tree.parent(index).and_then(|p| tree.tag(p))?;
			let kinds: &[&str] = if heading {
				&["button", "form", "input", "select", "textarea"]
			} else {
				&["button", "form", "input", "select", "textarea", "a"]
			};
			let mut others = 0;
			let mut child = parent.children().start;
			while child < parent.end() {
				match doc.node(child) {
					Node::Text(text) if !text.trim().is_empty() => return None,
					Node::Tag(other) if child != index => {
						let control = kinds.contains(&other.name())
							|| (other.children().start..other.end()).any(|i| {
								doc.tag(i)
									.is_some_and(|inner| kinds.contains(&inner.name()))
							});
						let has_text = if tree.has_template {
							text_len(doc, dropped, tree.range(child)) > 0
						} else {
							sum.nonws(tree.range(child)) > 0
						};
						if !control || has_text {
							return None;
						}
						others += 1;
					},
					_ => {},
				}
				child = end(doc, child);
			}
			(others > 0).then_some(index)
		})
		.collect();
	drop(sum);
	for index in orphans {
		dropped.set(index, true);
	}
}

fn drop_landmarks(tree: &Tree<'_>, dropped: &mut Mask, controlled: &Mask) {
	let doc = tree.doc;
	let all = 0..doc.len();
	let removed = outermost(doc, dropped, all.clone(), |tag| {
		is_landmark(tree, tag) && !is_data_aside(tree, controlled, tag)
	});
	if removed.is_empty() {
		return;
	}
	let allowed = backup_allows(tree, dropped, all.clone(), &removed) || {
		let (text, link) = removed.iter().fold((0, 0), |(t, l), &idx| {
			let (dt, dl) = tree.link_count_for(dropped, tree.range(idx));
			(t + dt, l + dl)
		});
		if text > 0 && 2 * link >= text {
			let saved_ver = dropped.ver();
			let mut log = Vec::with_capacity(removed.len());
			for &index in &removed {
				dropped.set_logged(index, true, &mut log);
			}
			let main_survives = walk(doc, dropped, all).any(|(_, node)| {
				matches!(node, Node::Tag(tag)
  					if (tag.name() == "main" || has_role(tag, &["main"]))
  						&& tree.link_count_for(dropped, tag.children()).0 > 0)
			});
			dropped.revert_to(&mut log, saved_ver);
			main_survives
		} else {
			false
		}
	};
	if allowed {
		for index in removed {
			dropped.set(index, true);
		}
	}
}

fn is_link_sidebar(tree: &Tree<'_>, dropped: &Mask, tag: Element<'_>) -> bool {
	!is_heading(tag.name())
		&& class_and_id(tag).any(|token| {
			!token.contains(':') && token_words(token).any(|w| w.eq_ignore_ascii_case("sidebar"))
		})
		&& {
			let (text, link) = tree.link_count_for(dropped, tag.children());
			text > 0 && 2 * link >= text
		}
}

fn drop_repeated_rails(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let sum = tree.summary(dropped);
	let mut rails: HashMap<String, Vec<usize>> = HashMap::new();
	let mut index = 0;
	let len = doc.len();
	while index < len {
		if dropped.get(index) {
			index = end(doc, index);
			continue;
		}
		let Some(tag) = doc.tag(index) else {
			index += 1;
			continue;
		};
		let name = tag.name();
		if matches!(name, "pre" | "code" | "table" | "thead" | "tbody" | "tr" | "td" | "th")
			|| has_role(tag, &["table", "grid", "treegrid"])
		{
			index = tag.end();
			continue;
		}
		index += 1;
		if matches!(name, "html" | "body") {
			continue;
		}
		// O(1) prefix-sum + descendant-flag filter skips ~99% of elements.
		let (nonws, links) = tree.link_count_with(&sum, Some(dropped), tag.children());
		if links > 0
			|| nonws < RAIL_MIN_CHARS.saturating_sub(RAIL_MIN_CHARS / 2)
			|| nonws > RAIL_MAX_CHARS
		{
			continue;
		}
		if tree.has_desc(tag.index(), FLAG_A_PRE_CODE)
			&& (tag.children().start..tag.end()).any(|i| {
				doc.tag(i)
					.is_some_and(|inner| matches!(inner.name(), "a" | "pre" | "code"))
			}) {
			continue;
		}
		let mut labels = 0;
		let short = walk(doc, dropped, tag.children()).all(|(_, node)| match node {
			Node::Tag(block) if direct_text(doc, block) => {
				labels += 1;
				text_at_most(doc, dropped, block.children(), RAIL_LABEL_MAX_CHARS).is_some()
			},
			_ => true,
		});
		if !short || labels < RAIL_MIN_LABELS {
			continue;
		}
		let Some(text) = label(doc, dropped, tag.children(), RAIL_MAX_CHARS) else {
			continue;
		};
		if text.chars().count() >= RAIL_MIN_CHARS {
			rails.entry(text).or_default().push(tag.index());
		}
	}
	drop(sum);
	let mut blocks = Vec::new();
	for copies in rails.values() {
		let outer: Vec<usize> = copies
			.iter()
			.copied()
			.filter(|&copy| {
				!copies
					.iter()
					.any(|&other| other != copy && tree.range(other).contains(&copy))
			})
			.collect();
		if outer.len() >= 2 {
			blocks.extend(outer);
		}
	}
	blocks.sort_unstable();
	apply_with_backup(tree, dropped, 0..doc.len(), &blocks);
}

fn is_comment_section(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	let thread = |t: Element<'_>| {
		rules::matches_any(rules::COMMENTS, t)
			&& (t.children().start..t.end())
				.filter(|&i| {
					tree
						.doc
						.tag(i)
						.is_some_and(|e| matches!(e.name(), "dd" | "li" | "article"))
				})
				.count()
				>= THREAD_MIN_ENTRIES
	};
	rules::matches_any(rules::COMMENTS, tag)
		&& !thread(tag)
		&& !ancestors(tree, tag.index()).any(thread)
}

fn drop_teasers(tree: &Tree<'_>, dropped: &mut Mask, controlled: &Mask) {
	let doc = tree.doc;
	let view_all_mask = prefix_first_mask(VIEW_ALL_LINKS);
	let teaser_mask = prefix_first_mask(TEASER_HEADINGS);
	// Collect view-all parents across all nodes (including dropped links),
	// matching the original `is_view_all_heading` check.
	let mut headings: Vec<Element<'_>> = Vec::new();
	let mut view_all_parents: HashSet<usize> = HashSet::new();
	for (_, node) in walk(doc, dropped, 0..doc.len()) {
		if let Node::Tag(tag) = node
			&& matches!(tag.name(), "h2" | "h3" | "h4")
			&& !tag.has_attr("id")
		{
			headings.push(tag);
		}
	}
	if headings.is_empty() {
		return;
	}
	for index in 0..doc.len() {
		if let Some(tag) = doc.tag(index)
			&& tag.name() == "a"
			&& byte_in_mask(tree.full_first_byte(index + 1), view_all_mask)
			&& starts_with_any_plain(doc, tag.children(), LABEL_MAX_CHARS, VIEW_ALL_LINKS)
		{
			for p in ancestors(tree, index) {
				if !view_all_parents.insert(p.index()) {
					break;
				}
			}
		}
	}
	let mut blocks: Vec<usize> = Vec::new();
	for heading in headings {
		let is_teaser = byte_in_mask(tree.full_first_byte(heading.index() + 1), teaser_mask)
			&& starts_with_any_plain(
				doc,
				heading.children(),
				TEASER_HEADING_MAX_CHARS,
				TEASER_HEADINGS,
			);
		let block = if is_teaser {
			let ctrl_sum = tree.summary(controlled);
			let heading_len = tree
				.link_count_with(&ctrl_sum, Some(controlled), tree.range(heading.index()))
				.0;
			let mut block = None;
			let mut current = tree.parent(heading.index());
			while let Some(parent) = current {
				let Some(tag) = tree.tag(parent) else { break };
				if matches!(tag.name(), "html" | "body" | "main" | "article") {
					break;
				}
				let (text, link) = tree.link_count_with(&ctrl_sum, Some(controlled), tag.children());
				let other = text.saturating_sub(heading_len);
				if text >= TEASER_MAX_CHARS || (other > TEASER_LABEL_MAX_CHARS && 2 * link < other) {
					break;
				}
				block = Some(parent);
				current = tree.parent(parent);
			}
			block
		} else if tree
			.parent(heading.index())
			.is_some_and(|p| view_all_parents.contains(&p))
		{
			let drop_sum = tree.summary(dropped);
			let mut block = None;
			let mut current = tree.parent(heading.index());
			while let Some(parent) = current {
				let Some(tag) = tree.tag(parent) else { break };
				if matches!(tag.name(), "html" | "body" | "main" | "article")
					|| tree
						.link_count_with(&drop_sum, Some(dropped), tag.children())
						.0
						>= TEASER_MAX_CHARS
					|| walk(doc, dropped, tag.children()).any(|(idx, n)| {
						idx != heading.index()
							&& matches!(n, Node::Tag(other) if other.name() == heading.name())
					}) {
					break;
				}
				block = Some(parent);
				current = tree.parent(parent);
			}
			block
		} else {
			continue;
		};
		if let Some(block) = block
			&& !blocks.iter().any(|&kept| tree.range(kept).contains(&block))
		{
			blocks.retain(|&kept| !tree.range(block).contains(&kept));
			blocks.push(block);
		}
	}
	apply_with_backup(tree, dropped, 0..doc.len(), &blocks);
}

fn drop_contents_lists(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let mut anchors: HashSet<&str> = HashSet::new();
	for i in 0..doc.len() {
		let Some(heading) = doc.tag(i) else { continue };
		if !is_heading(heading.name()) {
			continue;
		}
		if let Some(id) = heading.attr("id") {
			anchors.insert(id);
		}
		for k in heading.children() {
			if let Some(id) = doc.tag(k).and_then(|t| t.attr("id")) {
				anchors.insert(id);
			}
		}
		if let Some(section) = tree.parent(heading.index()).and_then(|p| tree.tag(p))
			&& matches!(section.name(), "section" | "div")
			&& let Some(id) = section.attr("id")
		{
			anchors.insert(id);
		}
	}
	let mut blocks = Vec::new();
	let mut index = 0;
	let len = doc.len();
	while index < len {
		if dropped.get(index) {
			index = end(doc, index);
			continue;
		}
		if let Some(list) = doc.tag(index)
			&& is_contents_list(tree, dropped, list, &anchors)
		{
			blocks.push(contents_block(tree, dropped, index));
			index = list.end();
		} else {
			index += 1;
		}
	}
	blocks.sort_unstable();
	blocks.dedup();
	let outer: Vec<usize> = blocks
		.iter()
		.copied()
		.filter(|&block| {
			!blocks
				.iter()
				.any(|&other| other != block && tree.range(other).contains(&block))
		})
		.collect();
	apply_with_backup(tree, dropped, 0..doc.len(), &outer);
}

fn is_contents_list(
	tree: &Tree<'_>,
	dropped: &Mask,
	list: Element<'_>,
	anchors: &HashSet<&str>,
) -> bool {
	if !matches!(list.name(), "ul" | "ol")
		|| tree
			.parent(list.index())
			.and_then(|p| tree.tag(p))
			.is_some_and(|p| p.name() == "li")
	{
		return false;
	}
	let mut links = 0;
	for (_, node) in walk(tree.doc, dropped, list.children()) {
		if let Node::Tag(tag) = node
			&& tag.name() == "a"
		{
			let Some(target) = tag.attr("href").and_then(|h| h.trim().strip_prefix('#')) else {
				return false;
			};
			if !anchors.contains(target) {
				return false;
			}
			links += 1;
		}
	}
	let (text, link) = tree.link_count_for(dropped, list.children());
	links >= CONTENTS_MIN_LINKS
		&& 5 * link >= 4 * text
		&& !introduced_by_sentence(tree, dropped, list)
}

fn contents_block(tree: &Tree<'_>, dropped: &Mask, list: usize) -> usize {
	let mut block = list;
	while let Some(parent) = tree.parent(block) {
		let Some(tag) = tree.tag(parent) else { break };
		if !matches!(tag.name(), "details" | "nav" | "div" | "section" | "aside") {
			break;
		}
		let total = tree.link_count_for(dropped, tag.children()).0;
		let own = tree.link_count_for(dropped, tree.range(block)).0;
		if total - own > CONTENTS_LABEL_MAX_CHARS {
			break;
		}
		block = parent;
	}
	block
}

fn introduced_by_sentence(tree: &Tree<'_>, dropped: &Mask, tag: Element<'_>) -> bool {
	previous_element(tree, dropped, tag).is_some_and(|previous| {
		previous.name() == "p"
			&& label(tree.doc, dropped, previous.children(), usize::MAX)
				.is_some_and(|text| text.ends_with(':'))
	})
}

/// O(1)-amortized lookup of the previous un-dropped sibling element via
/// `prev_sibling`. Returns `None` at document root to match the original
/// parent-scoped helper.
fn previous_element<'a>(
	tree: &'a Tree<'a>,
	dropped: &Mask,
	tag: Element<'_>,
) -> Option<Element<'a>> {
	tree.parent(tag.index())?;
	let mut cur = tree.prev_sib(tag.index());
	while let Some(idx) = cur {
		if !dropped.get(idx)
			&& let Some(el) = tree.tag(idx)
		{
			return Some(el);
		}
		cur = tree.prev_sib(idx);
	}
	None
}

fn restore_noscript(tree: &Tree<'_>, dropped: &mut Mask, controlled: &Mask) {
	let doc = tree.doc;
	if text_at_most(doc, dropped, 0..doc.len(), EMPTY_MAX_CHARS - 1).is_none() {
		return;
	}
	for index in 0..doc.len() {
		let Some(tag) = doc.tag(index) else { continue };
		if tag.name() != "noscript"
			|| tree
				.parent(index)
				.and_then(|p| tree.tag(p))
				.is_none_or(|p| p.name() != "body")
		{
			continue;
		}
		let has = |names: &[&str]| {
			(tag.children().start..tag.end())
				.any(|i| doc.tag(i).is_some_and(|t| names.contains(&t.name())))
		};
		if has(&["h1", "h2", "h3"])
			&& has(&["p"])
			&& tree.full_link_count(tag.children()).0 >= NOSCRIPT_MIN_CHARS
		{
			let mut source = controlled.clone();
			source.set(index, false);
			tree.restore(dropped, &source, index);
		}
	}
}

fn is_landmark(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	match tag.attr("role") {
		Some(roles) if !roles.trim().is_empty() => {
			has_role(tag, &["navigation", "banner", "contentinfo", "complementary"])
		},
		_ => match tag.name() {
			"nav" => true,
			"aside" => !is_callout(tree, tag),
			name @ ("header" | "footer") => {
				!ancestors(tree, tag.index()).any(|section| match section.name() {
					"article" | "aside" | "nav" | "section" => true,
					"main" => name == "header",
					_ => name == "header" && has_role(section, &["main"]),
				})
			},
			_ => false,
		},
	}
}

fn is_callout(tree: &Tree<'_>, aside: Element<'_>) -> bool {
	let doc = tree.doc;
	let Some(parent) = tree.parent(aside.index()).and_then(|p| tree.tag(p)) else {
		return false;
	};
	let mut paragraphs = 0;
	let mut child = parent.children().start;
	while child < parent.end() {
		if doc.tag(child).is_some_and(|t| t.name() == "p") {
			paragraphs += 1;
		}
		child = end(doc, child);
	}
	let (text, link) = tree.full_link_count(aside.children());
	paragraphs >= PROSE_SIBLING_PARAGRAPHS && text > 0 && 2 * link < text
}

fn is_data_aside(tree: &Tree<'_>, dropped: &Mask, tag: Element<'_>) -> bool {
	let complementary = if tag.name() == "aside" {
		tag.attr("role")
			.is_none_or(|r| r.trim().is_empty() || has_role(tag, &["complementary"]))
	} else {
		tag.has_attrs() && has_role(tag, &["complementary"])
	};
	if !complementary {
		return false;
	}
	let sum = tree.summary(dropped);
	let labels = walk(tree.doc, dropped, tag.children())
		.filter(|&(index, node)| {
			let Node::Tag(inner) = node else { return false };
			if !matches!(inner.name(), "h2" | "h3" | "h4" | "h5" | "h6" | "dt" | "th") {
				return false;
			}
			let (text, link) = tree.link_count_with(&sum, Some(dropped), inner.children());
			text > link
				&& !ancestors(tree, index)
					.take_while(|p| p.index() != tag.index())
					.any(|p| p.name() == "a" && p.has_attr("href"))
		})
		.count();
	let (text, link) = tree.link_count_with(&sum, Some(dropped), tag.children());
	labels >= DATA_ASIDE_MIN_LABELS && 2 * link < text
}

// ── Controls ─────────────────────────────────────────────────────────────

fn drop_controls(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let fb_mask = prefix_first_mask(FEEDBACK_PROMPTS);
	let tax_mask = prefix_first_mask(TAXONOMY_LABELS);
	let signin_mask = prefix_first_mask(SIGN_IN_PROMPTS);
	let mut prompts: Vec<usize> = Vec::new();
	let mut fb_found: Vec<usize> = Vec::new();
	let mut pagers: Vec<usize> = Vec::new();
	let next_byte = super::build_next_byte(doc, Some(dropped));
	{
		// Fuse sign-in, feedback-prompt, and labelled-pager discovery into one
		// pass.
		let sum = tree.summary(dropped);
		for (index, node) in walk(doc, dropped, 0..doc.len()) {
			let Node::Tag(tag) = node else { continue };
			let name = tag.name();
			if matches!(name, "a" | "button")
				&& byte_in_mask(tree.full_first_byte(index + 1), signin_mask)
				&& is_sign_in(doc, tag)
				&& !in_prose_paragraph(tree, dropped, tag)
			{
				prompts.push(index);
			}
			if name == "a"
				&& let Some(p) = labelled_pager(tree, &sum, index)
			{
				pagers.push(p);
			}
			let nonws = sum.nonws(tag.children());
			if !tag.children().is_empty()
				&& (tree.has_template || nonws > 0)
				&& nonws <= FEEDBACK_MAX_CHARS
				&& byte_in_mask(next_byte[index + 1], fb_mask)
				&& starts_with_any_walk(
					doc,
					dropped,
					tag.children(),
					FEEDBACK_MAX_CHARS,
					FEEDBACK_PROMPTS,
				) {
				fb_found.retain(|&outer| end(doc, outer) <= index);
				fb_found.push(index);
			}
		}
	}
	let ver_before = dropped.ver();
	prompts.extend(fb_found);
	for index in prompts {
		let block = prompt_block(tree, dropped, index);
		dropped.set(block, true);
	}
	let tax_next = if dropped.ver() == ver_before {
		next_byte
	} else {
		super::build_next_byte(doc, Some(dropped))
	};
	let tax_found = feedback_prompts(tree, dropped, TAXONOMY_LABELS, tax_mask, &tax_next);
	for index in tax_found {
		let line = ancestors_inclusive(tree, index)
			.find(|t| !INLINE.contains(&t.name()))
			.map(|t| t.index())
			.filter(|&line| text_at_most(doc, dropped, tree.range(line), FEEDBACK_MAX_CHARS).is_some())
			.unwrap_or(index);
		dropped.set(line, true);
	}
	for index in pagers {
		dropped.set(index, true);
	}
	if let Some(bar) = promo_bar(tree, dropped) {
		dropped.set(bar, true);
	}
	let values = if tree.has_select {
		stated_values(tree, dropped)
	} else {
		HashSet::new()
	};
	controls(tree, dropped, 0..doc.len(), false, &values);
	drop_field_labels(tree, dropped);
}

fn promo_bar(tree: &Tree<'_>, dropped: &Mask) -> Option<usize> {
	let doc = tree.doc;
	let content = (0..doc.len()).find(|&i| {
		doc.tag(i).is_some_and(|tag| {
			matches!(tag.name(), "main" | "article" | "h1") || has_role(tag, &["main"])
		})
	})?;
	walk(doc, dropped, 0..content).find_map(|(index, node)| {
		let Node::Tag(tag) = node else { return None };
		let pinned = tag.attr("class").is_some_and(|c| {
			c.split_ascii_whitespace()
				.any(|t| t == "sticky" || t == "fixed")
		}) || tag.attr("style").is_some_and(|s| {
			contains_nospace_ascii_icase(s, "position:sticky")
				|| contains_nospace_ascii_icase(s, "position:fixed")
		});
		if !pinned {
			return None;
		}
		let tlen = text_at_most(doc, dropped, tag.children(), PROMO_MAX_CHARS)?;
		if tlen == 0 {
			return None;
		}
		let mut has_link = false;
		for i in tag.children().start..tag.end() {
			if let Some(t) = doc.tag(i) {
				if matches!(t.name(), "nav" | "ul" | "ol" | "form") || is_heading(t.name()) {
					return None;
				}
				if t.name() == "a" {
					has_link = true;
				}
			}
		}
		has_link.then_some(index)
	})
}

fn drop_field_labels(tree: &Tree<'_>, dropped: &mut Mask) {
	let doc = tree.doc;
	let fields: Vec<usize> = (0..doc.len())
		.filter(|&i| {
			dropped.get(i)
				&& doc
					.tag(i)
					.is_some_and(|t| matches!(t.name(), "select" | "input" | "textarea"))
		})
		.collect();
	for field in fields {
		let mut holder = field;
		while let Some(parent) = tree.parent(holder) {
			let Some(tag) = tree.tag(parent) else { break };
			if matches!(tag.name(), "html" | "body") || text_len(doc, dropped, tag.children()) > 0 {
				break;
			}
			holder = parent;
		}
		let Some(holder_tag) = tree.tag(holder) else {
			continue;
		};
		if let Some(previous) = previous_element(tree, dropped, holder_tag)
			&& label(doc, dropped, previous.children(), FIELD_LABEL_MAX_CHARS)
				.is_some_and(|text| text.ends_with(':'))
		{
			dropped.set(previous.index(), true);
		}
	}
}

fn in_prose_paragraph(tree: &Tree<'_>, dropped: &Mask, link: Element<'_>) -> bool {
	let doc = tree.doc;
	let paragraph = ancestors(tree, link.index())
		.take_while(|tag| !matches!(tag.name(), "div" | "section" | "li" | "body"))
		.find(|tag| tag.name() == "p");
	paragraph.is_some_and(|paragraph| {
		let text = text_len(doc, dropped, paragraph.children());
		text >= PROSE_PARAGRAPH_MIN_CHARS && 5 * text_len(doc, dropped, link.children()) <= 2 * text
	})
}

fn feedback_prompts(
	tree: &Tree<'_>,
	dropped: &Mask,
	openings: &[&str],
	first_mask: u32,
	next_byte: &[u8],
) -> Vec<usize> {
	let doc = tree.doc;
	let sum = tree.summary(dropped);
	let mut found: Vec<usize> = Vec::new();
	for (index, node) in walk(doc, dropped, 0..doc.len()) {
		let Node::Tag(tag) = node else { continue };
		let nonws = sum.nonws(tag.children());
		if tag.children().is_empty()
			|| (!tree.has_template && nonws == 0)
			|| nonws > FEEDBACK_MAX_CHARS
		{
			continue;
		}
		if byte_in_mask(next_byte[index + 1], first_mask)
			&& starts_with_any_walk(doc, dropped, tag.children(), FEEDBACK_MAX_CHARS, openings)
		{
			found.retain(|&outer| end(doc, outer) <= index);
			found.push(index);
		}
	}
	found
}

fn labelled_pager(tree: &Tree<'_>, sum: &super::Summary, link: usize) -> Option<usize> {
	let doc = tree.doc;
	let parent = tree.parent(link)?;
	let parent_tag = tree.tag(parent)?;
	let start = parent_tag.children().start;
	if start >= link {
		return None;
	}
	if sum.raw(start..link) == 0 {
		return None;
	}
	// Quick reject unless the last non-whitespace char before `link` is `:`.
	let mut last_ch = None;
	for i in (start..link).rev() {
		if let Some(t) = doc.text(i) {
			let found = if t.is_ascii() {
				t.as_bytes()
					.iter()
					.rev()
					.find(|b| !b.is_ascii_whitespace())
					.map(|&b| b as char)
			} else {
				t.chars().rev().find(|c| !c.is_whitespace())
			};
			if found.is_some() {
				last_ch = found;
				break;
			}
		}
	}
	if last_ch != Some(':') {
		return None;
	}
	let before = plain_label(doc, start..link, PAGER_LABEL_MAX_CHARS)?;
	let label = before.strip_suffix(':')?.trim_end();
	let mut words = label.rsplit(' ');
	let last = words.next()?;
	let pager = |w: &str| {
		["previous", "prev", "next", "older", "newer"]
			.iter()
			.any(|p| w.eq_ignore_ascii_case(p))
	};
	let labelled = pager(last) || words.next().is_some_and(pager);
	labelled.then_some(if matches!(parent_tag.name(), "li" | "p") {
		parent
	} else {
		link
	})
}

fn controls(
	tree: &Tree<'_>,
	dropped: &mut Mask,
	range: Range<usize>,
	in_label: bool,
	values: &HashSet<usize>,
) {
	let doc = tree.doc;
	let in_article = range.start > 0
		&& ancestors_inclusive(tree, range.start - 1).any(|tag| tag.name() == "article");
	if !in_article {
		drop_link_runs(doc, dropped, range.clone());
	}
	let mut index = range.start;
	while index < range.end {
		if dropped.get(index) {
			index = end(doc, index);
			continue;
		}
		let Some(tag) = doc.tag(index) else {
			index += 1;
			continue;
		};
		if values.contains(&index) {
			// A labelled select states a value; the writers show its option.
		} else if is_control(tree, tag, in_label || content_button(tree, dropped, tag))
			|| (tag.has_attrs()
				&& (is_tailwind_hidden(tag) || is_off_screen(tag))
				&& !tree.has_desc(index, FLAG_FRAME))
		{
			dropped.set(index, true);
		} else {
			let next_label =
				in_label || is_heading(tag.name()) || matches!(tag.name(), "summary" | "dt");
			controls(tree, dropped, tag.children(), next_label, values);
		}
		index = end(doc, index);
	}
}

fn content_button(tree: &Tree<'_>, dropped: &Mask, tag: Element<'_>) -> bool {
	if tag.name() != "button" {
		return false;
	}
	let Some(parent) = tree.parent(tag.index()).and_then(|p| tree.tag(p)) else {
		return false;
	};
	(tag.has_attr("popovertarget") && parent.name() == "li")
		|| (parent.name() == "p"
			&& text_len(tree.doc, dropped, parent.children())
				> text_len(tree.doc, dropped, tag.children()))
}

fn stated_values(tree: &Tree<'_>, dropped: &Mask) -> HashSet<usize> {
	let doc = tree.doc;
	let targets: HashSet<&str> = walk(doc, dropped, 0..doc.len())
		.filter_map(|(_, node)| match node {
			Node::Tag(tag) if tag.name() == "label" => tag.attr("for"),
			_ => None,
		})
		.collect();
	walk(doc, dropped, 0..doc.len())
		.filter_map(|(index, node)| match node {
			Node::Tag(select) if select.name() == "select" => {
				let labelled = select.attr("id").is_some_and(|id| targets.contains(id))
					|| ancestors(tree, index).any(|tag| tag.name() == "label")
					|| previous_element(tree, dropped, select).is_some_and(|tag| {
						tag.name() == "label"
							&& !tag.has_attr("for")
							&& !(tag.children().start..tag.end()).any(|i| {
								doc.tag(i)
									.is_some_and(|f| matches!(f.name(), "select" | "input" | "textarea"))
							})
					});
				let picker = ["name", "id", "aria-label", "class"].iter().any(|key| {
					select.attr(key).is_some_and(|v| {
						token_words(v).any(|w| PICKER_WORDS.iter().any(|p| w.eq_ignore_ascii_case(p)))
					})
				});
				let chrome = ancestors(tree, index).any(|tag| {
					matches!(tag.name(), "header" | "nav" | "footer" | "aside")
						|| has_role(tag, &["navigation", "banner", "contentinfo", "search"])
				});
				(labelled && !picker && !chrome).then_some(index)
			},
			_ => None,
		})
		.collect()
}

fn is_off_screen(tag: Element<'_>) -> bool {
	tag.attr("style").is_some_and(|s| {
		contains_nospace_ascii_icase(s, "translatex(-100%)")
			|| contains_nospace_ascii_icase(s, "translatey(-100%)")
			|| contains_nospace_ascii_icase(s, "translatex(100%)")
			|| contains_nospace_ascii_icase(s, "translatey(100%)")
	})
}

fn is_control(tree: &Tree<'_>, tag: Element<'_>, label: bool) -> bool {
	let doc = tree.doc;
	let control = match tag.name() {
		"link" | "dialog" | "input" | "select" | "textarea" | "option" | "datalist" | "search"
		| "menu" => true,
		"button" => !label,
		"form" => {
			(tag.children().start..tag.end())
				.any(|i| doc.tag(i).is_some_and(|f| f.name() == "textarea"))
				&& !tree.has_desc(tag.index(), FLAG_FRAME)
		},
		"img" => tag.has_attr("usemap") || tag.has_attr("ismap"),
		"a" => {
			is_skip_link(doc, tag)
				|| is_pager(doc, tag)
				|| is_page_tool(doc, tag)
				|| (label && is_permalink(doc, tag))
		},
		_ => false,
	};
	control
		|| (tag.has_attrs()
			&& (tag.has_attr("popover")
				|| is_aria_true(tag, "aria-modal")
				|| has_role(tag, &[
					"dialog",
					"alertdialog",
					"alert",
					"menu",
					"menubar",
					"tooltip",
					"search",
					"toolbar",
				])
				|| (has_role(tag, &["tablist"]) && !is_label_tablist(doc, tag))))
}

fn is_label_tablist(doc: &Doc<'_>, list: Element<'_>) -> bool {
	let mut tabs = 0;
	let mut child = list.children().start;
	while child < list.end() {
		match doc.node(child) {
			Node::Text(text) if text.trim().is_empty() => {},
			Node::Tag(tab) if has_role(tab, &["tab"]) => {
				if matches!(tab.name(), "a" | "button" | "input")
					|| (tab.children().start..tab.end()).any(|i| {
						doc.tag(i).is_some_and(|inner| {
							matches!(inner.name(), "a" | "button" | "input" | "label" | "select")
								|| has_role(inner, &["tabpanel"])
						})
					}) {
					return false;
				}
				tabs += 1;
			},
			_ => return false,
		}
		child = end(doc, child);
	}
	tabs > 0
}

fn is_permalink(doc: &Doc<'_>, link: Element<'_>) -> bool {
	link.attr("href").is_some_and(|h| h.trim().starts_with('#'))
		&& plain_label(doc, link.children(), 4).is_some_and(|text| {
			PERMALINK_GLYPHS
				.contains(&text.trim_matches(|ch: char| ch == '\u{200b}' || ch.is_whitespace()))
		})
}

fn is_tailwind_hidden(tag: Element<'_>) -> bool {
	if matches!(tag.name(), "thead" | "tr" | "th" | "caption") {
		return false;
	}
	let Some(class) = tag.attr("class") else {
		return false;
	};
	let mut hidden = false;
	for token in class.split_ascii_whitespace() {
		if token == "hidden" {
			hidden = true;
		} else if token
			.rsplit_once(':')
			.is_some_and(|(_, u)| DISPLAY_UTILITIES.contains(&u))
		{
			return false;
		}
	}
	hidden
}

fn label(doc: &Doc<'_>, dropped: &Mask, range: Range<usize>, limit: usize) -> Option<String> {
	collapse(
		walk(doc, dropped, range).filter_map(|(_, node)| match node {
			Node::Text(text) => Some(text),
			Node::Tag(_) => None,
		}),
		limit,
	)
}

fn plain_label(doc: &Doc<'_>, range: Range<usize>, limit: usize) -> Option<String> {
	collapse(
		doc.iter_range(range).filter_map(|node| match node {
			Node::Text(text) => Some(text),
			Node::Tag(_) => None,
		}),
		limit,
	)
}

fn collapse<'a>(texts: impl Iterator<Item = &'a str>, limit: usize) -> Option<String> {
	let mut out = String::new();
	let mut chars = 0;
	for text in texts {
		for word in text.split_whitespace() {
			if !out.is_empty() {
				out.push(' ');
				chars += 1;
			}
			out.push_str(word);
			chars += if word.is_ascii() {
				word.len()
			} else {
				word.chars().count()
			};
			if chars > limit {
				return None;
			}
		}
	}
	Some(out)
}

#[inline]
fn starts_with_words(text: &str, prefix: &str) -> bool {
	text
		.get(..prefix.len())
		.is_some_and(|head| head.eq_ignore_ascii_case(prefix))
		&& !text[prefix.len()..].starts_with(|ch: char| ch.is_alphanumeric())
}

fn last_nonws_char(doc: &Doc<'_>, dropped: &Mask, range: Range<usize>) -> Option<char> {
	let mut i = range.end.min(doc.len());
	while i > range.start {
		i -= 1;
		if dropped.get(i) {
			continue;
		}
		if let Some(text) = doc.text(i) {
			let found = if text.is_ascii() {
				text
					.as_bytes()
					.iter()
					.rev()
					.find(|b| !b.is_ascii_whitespace())
					.map(|&b| b as char)
			} else {
				text.chars().rev().find(|c| !c.is_whitespace())
			};
			if found.is_some() {
				return found;
			}
		}
	}
	None
}

/// Zero-alloc streaming prefix check identical to
/// `label(range, limit).is_some_and(|t| prefixes.iter().any(|p|
/// starts_with_words(&t, p)))`.
fn starts_with_any_iter<'a>(
	mut texts: impl Iterator<Item = &'a str>,
	limit: usize,
	prefixes: &[&str],
) -> bool {
	let mut active = if prefixes.len() >= 64 {
		u64::MAX
	} else {
		(1u64 << prefixes.len()) - 1
	};
	let mut pos = 0usize;
	let mut pending_space = false;
	let mut matched = false;
	for text in texts.by_ref() {
		for ch in text.chars() {
			if ch.is_whitespace() {
				pending_space = pos > 0;
				continue;
			}
			let need_space = pending_space;
			pending_space = false;
			if need_space {
				pos += 1;
				if pos > limit {
					return false;
				}
				if !matched {
					let mut bits = active;
					while bits != 0 {
						let i = bits.trailing_zeros() as usize;
						let p = prefixes[i];
						if pos - 1 == p.len() {
							matched = true;
							break;
						}
						if p.as_bytes().get(pos - 1) != Some(&b' ') {
							active &= !(1u64 << i);
						}
						bits &= bits - 1;
					}
					if !matched && active == 0 {
						return false;
					}
				}
			}
			pos += 1;
			if pos > limit {
				return false;
			}
			if !matched {
				let low = ch.to_ascii_lowercase();
				let mut bits = active;
				while bits != 0 {
					let i = bits.trailing_zeros() as usize;
					let p = prefixes[i];
					if pos - 1 == p.len() {
						if !ch.is_alphanumeric() {
							matched = true;
							break;
						}
						active &= !(1u64 << i);
					} else if p.as_bytes().get(pos - 1).map(|&b| b as char) != Some(low) {
						active &= !(1u64 << i);
					}
					bits &= bits - 1;
				}
				if !matched && active == 0 {
					return false;
				}
			}
		}
	}
	if matched {
		return true;
	}
	let mut bits = active;
	while bits != 0 {
		let i = bits.trailing_zeros() as usize;
		if prefixes[i].len() == pos {
			return true;
		}
		bits &= bits - 1;
	}
	false
}

#[inline]
fn starts_with_any_walk(
	doc: &Doc<'_>,
	dropped: &Mask,
	range: Range<usize>,
	limit: usize,
	prefixes: &[&str],
) -> bool {
	starts_with_any_iter(
		walk(doc, dropped, range).filter_map(|(_, n)| match n {
			Node::Text(t) => Some(t),
			Node::Tag(_) => None,
		}),
		limit,
		prefixes,
	)
}

#[inline]
fn starts_with_any_plain(
	doc: &Doc<'_>,
	range: Range<usize>,
	limit: usize,
	prefixes: &[&str],
) -> bool {
	starts_with_any_iter(
		doc.iter_range(range).filter_map(|n| match n {
			Node::Text(t) => Some(t),
			Node::Tag(_) => None,
		}),
		limit,
		prefixes,
	)
}

fn compute_text_lens(doc: &Doc<'_>, dropped: &Mask) -> (Vec<u32>, usize) {
	let n = doc.len();
	let mut lens = vec![0u32; n];
	let mut stack: Vec<(usize, usize, TextSize)> = Vec::with_capacity(32);
	let mut root = TextSize::default();
	let mut i = 0;
	while i < n {
		while stack.last().is_some_and(|&(_, e, _)| e <= i) {
			let (p, _, acc) = stack.pop().unwrap();
			lens[p] = acc.chars as u32;
			match stack.last_mut() {
				Some(top) => top.2 = top.2.join(acc),
				None => root = root.join(acc),
			}
		}
		if dropped.get(i) {
			i = end(doc, i);
			continue;
		}
		if let Some(s) = doc.text(i) {
			let ts = TextSize::new(s);
			match stack.last_mut() {
				Some(top) => top.2 = top.2.join(ts),
				None => root = root.join(ts),
			}
		} else {
			let e = doc.end(i);
			if e > i + 1 {
				stack.push((i, e, TextSize::default()));
			}
		}
		i += 1;
	}
	while let Some((p, _, acc)) = stack.pop() {
		lens[p] = acc.chars as u32;
		match stack.last_mut() {
			Some(top) => top.2 = top.2.join(acc),
			None => root = root.join(acc),
		}
	}
	(lens, root.chars)
}

fn is_skip_link(doc: &Doc<'_>, tag: Element<'_>) -> bool {
	tag.attr("href").is_some_and(|h| h.trim().starts_with('#'))
		&& starts_with_any_plain(doc, tag.children(), LABEL_MAX_CHARS, &["skip", "jump to"])
}

fn is_pager(doc: &Doc<'_>, tag: Element<'_>) -> bool {
	if tag.attr("rel").is_some_and(|rel| {
		rel.split_ascii_whitespace().any(|r| {
			["next", "prev", "previous"]
				.iter()
				.any(|w| r.eq_ignore_ascii_case(w))
		})
	}) {
		return true;
	}
	let mut first = None;
	let mut last = None;
	for node in doc.iter_range(tag.children()) {
		if let Node::Text(text) = node {
			let t = text.trim();
			if !t.is_empty() {
				first.get_or_insert(t);
				last = Some(t);
			}
		}
	}
	let (Some(first), Some(last)) = (first, last) else {
		return false;
	};
	[first, last].into_iter().any(|text| {
		if (text.starts_with(ARROWS) || text.ends_with(ARROWS))
			&& doc
				.iter_range(tag.children())
				.filter(|node| card_block(doc, node))
				.nth(1)
				.is_none()
		{
			return true;
		}
		let word = text.trim_matches(|ch: char| ARROWS.contains(&ch) || ch.is_whitespace());
		[
			"previous",
			"prev",
			"next",
			"older",
			"newer",
			"previous page",
			"next page",
			"previous article",
			"next article",
			"previous post",
			"next post",
			"older posts",
			"newer posts",
		]
		.iter()
		.any(|pager| word.eq_ignore_ascii_case(pager))
			|| ["previous:", "prev:", "next:"]
				.iter()
				.any(|prefix| starts_with_words(word, prefix))
	})
}

fn is_page_tool(doc: &Doc<'_>, tag: Element<'_>) -> bool {
	const EXACT: &[&str] =
		&["edit", "edit source", "view source", "edit page", "view page source", "report"];
	const PREFIX: &[&str] = &[
		"edit this page",
		"edit this article",
		"edit on github",
		"update on github",
		"improve this page",
		"view this page on github",
		"suggest an edit",
		"suggest edits",
		"report a problem",
		"report an issue",
		"report a bug",
		"report abuse",
		"report malware",
		"report this",
		"report repository",
		"report content",
		"report spam",
	];
	if !starts_with_any_plain(doc, tag.children(), 40, &[
		"edit", "view", "update", "improve", "suggest", "report",
	]) {
		return false;
	}
	let Some(text) = plain_label(doc, tag.children(), 40) else {
		return false;
	};
	EXACT.iter().any(|t| text.eq_ignore_ascii_case(t))
		|| PREFIX.iter().any(|t| starts_with_words(&text, t))
}

const SIGN_IN_PROMPTS: &[&str] = &[
	"sign in",
	"sign up",
	"sign on",
	"signin",
	"signup",
	"log in",
	"login",
	"log on",
	"register",
	"create account",
	"create an account",
	"create a free account",
	"create your account",
	"join for free",
	"join now",
];

fn is_sign_in(doc: &Doc<'_>, tag: Element<'_>) -> bool {
	starts_with_any_plain(doc, tag.children(), 40, SIGN_IN_PROMPTS)
}

fn prompt_block(tree: &Tree<'_>, dropped: &Mask, control: usize) -> usize {
	let doc = tree.doc;
	let mut block = control;
	while let Some(parent) = tree.parent(block) {
		let Some(tag) = tree.tag(parent) else { break };
		if matches!(tag.name(), "html" | "body" | "main" | "article")
			|| is_landmark(tree, tag)
			|| has_role(tag, &["main"])
			|| text_at_most(doc, dropped, tag.children(), PROMPT_MAX_CHARS).is_none()
			|| walk(doc, dropped, tag.children()).any(|(index, node)| {
				matches!(node, Node::Tag(p)
					if p.name() == "p"
						&& !tree.range(index).contains(&control)
						&& text_at_most(doc, dropped, p.children(), PROSE_PARAGRAPH_MIN_CHARS - 1).is_none())
			})
			|| tree.has_desc(parent, FLAG_H123)
		{
			break;
		}
		block = parent;
	}
	block
}

fn drop_link_runs(doc: &Doc<'_>, dropped: &mut Mask, range: Range<usize>) {
	// Skip containers with fewer than BAR_MIN_LINKS direct child links.
	let mut links = 0usize;
	let mut scan = range.start;
	while scan < range.end {
		if !dropped.get(scan)
			&& let Some(tag) = doc.tag(scan)
			&& tag.name() == "a"
			&& tag.has_attr("href")
		{
			links += 1;
			if links >= BAR_MIN_LINKS {
				break;
			}
		}
		scan = end(doc, scan);
	}
	if links < BAR_MIN_LINKS {
		return;
	}
	struct Run {
		start:     usize,
		end:       usize,
		links:     usize,
		bar:       bool,
		gap:       bool,
		bracketed: bool,
	}
	let finish = |dropped: &mut Mask, run: &mut Option<Run>| {
		if let Some(run) = run.take()
			&& run.links >= BAR_MIN_LINKS
			&& (run.bar || run.bracketed)
		{
			let mut index = run.start;
			while index < run.end {
				dropped.set(index, true);
				index = end(doc, index);
			}
		}
	};

	let mut run: Option<Run> = None;
	let mut lead = None;
	let mut index = range.start;
	while index < range.end {
		let next = end(doc, index);
		if dropped.get(index) {
			finish(dropped, &mut run);
			lead = None;
			index = next;
			continue;
		}
		match doc.node(index) {
			Node::Tag(tag)
				if tag.name() == "a"
					&& tag.has_attr("href")
					&& text_at_most(doc, dropped, tag.children(), LABEL_MAX_CHARS).is_some() =>
			{
				let bracketed = label(doc, dropped, tag.children(), LABEL_MAX_CHARS)
					.is_some_and(|text| text.len() > 2 && text.starts_with('[') && text.ends_with(']'));
				if let Some(current) = run.as_mut().filter(|run| run.gap) {
					current.links += 1;
					current.end = next;
					current.gap = false;
					current.bracketed &= bracketed;
				} else {
					finish(dropped, &mut run);
					run = Some(Run {
						start: lead.unwrap_or(index),
						end: next,
						links: 1,
						bar: false,
						gap: false,
						bracketed,
					});
				}
				lead = None;
			},
			Node::Text(text)
				if text.chars().all(|ch| {
					ch.is_whitespace() || BAR_SEPARATORS.contains(&ch) || BAR_BRACKETS.contains(&ch)
				}) =>
			{
				let separator =
					text.contains(BAR_SEPARATORS) || (text.contains(']') && text.contains('['));
				let joins = separator || text.contains(BAR_BRACKETS);
				match &mut run {
					Some(run) => {
						run.gap |= joins || run.bracketed;
						run.bar |= separator;
					},
					None => lead = joins.then_some(index),
				}
			},
			_ => {
				finish(dropped, &mut run);
				lead = None;
			},
		}
		index = next;
	}
	finish(dropped, &mut run);
}

// ── Regions and chrome ───────────────────────────────────────────────────

fn token_words(token: &str) -> impl Iterator<Item = &str> {
	let bytes = token.as_bytes();
	let word = |byte: u8| byte.is_ascii_alphanumeric() || byte >= 0x80;
	let mut at = 0;
	std::iter::from_fn(move || {
		while at < bytes.len() && !word(bytes[at]) {
			at += 1;
		}
		if at == bytes.len() {
			return None;
		}
		let start = at;
		at += 1;
		while at < bytes.len() && word(bytes[at]) {
			let (prev, cur) = (bytes[at - 1], bytes[at]);
			if (prev.is_ascii_alphabetic() && cur.is_ascii_digit())
				|| (prev.is_ascii_digit() && cur.is_ascii_alphabetic())
				|| (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
				|| (prev.is_ascii_uppercase()
					&& cur.is_ascii_uppercase()
					&& bytes.get(at + 1).is_some_and(u8::is_ascii_lowercase))
			{
				break;
			}
			at += 1;
		}
		Some(&token[start..at])
	})
}

fn class_and_id(tag: Element<'_>) -> impl Iterator<Item = &str> {
	let id = (!is_heading(tag.name())).then(|| tag.attr("id")).flatten();
	tag.attr("class")
		.into_iter()
		.chain(id)
		.flat_map(str::split_ascii_whitespace)
}

fn is_region(tag: Element<'_>) -> bool {
	let name = tag.name();
	if matches!(name, "main" | "article") {
		return true;
	}
	if !tag.has_attrs() {
		return false;
	}
	let mut class = None;
	let mut id = None;
	let mut role = None;
	let mut itemprop = None;
	for (k, v) in tag.attrs() {
		match k {
			"class" => class = Some(v),
			"id" => id = Some(v),
			"role" => role = Some(v),
			"itemprop" => itemprop = Some(v),
			_ => {},
		}
	}
	if role.is_some_and(|r| {
		r.split_ascii_whitespace()
			.any(|w| w.eq_ignore_ascii_case("main"))
	}) {
		return true;
	}
	if !matches!(name, "div" | "section") {
		return false;
	}
	class
		.into_iter()
		.chain(id)
		.flat_map(str::split_ascii_whitespace)
		.any(|t| token_words(t).any(|w| w.eq_ignore_ascii_case("main")))
		|| class.is_some_and(|c| {
			c.split_ascii_whitespace()
				.any(|t| t == "post" || t == "entry")
		})
		|| rules::matches_any_attrs(rules::MARKED_BODY, name, class, id, itemprop)
}

fn narrow_to_region(tree: &Tree<'_>, dropped: &mut Mask, controlled: &Mask) -> Option<usize> {
	let doc = tree.doc;
	let all = 0..doc.len();
	let (text_lens, total) = compute_text_lens(doc, dropped);
	let title = document_title(doc);
	let heading = named_heading(tree, dropped, title.as_deref()).or_else(|| {
		walk(doc, dropped, 0..doc.len()).find_map(|(index, node)| match node {
			Node::Tag(tag) if tag.name() == "h1" => {
				let (text, link) = tree.link_count_for(dropped, tag.children());
				(text > link).then_some(index)
			},
			_ => None,
		})
	});
	let holds = |region: usize| heading.is_some_and(|h| tree.range(region).contains(&h));
	let mut region: Option<usize> = None;
	let mut index = 0;
	let len = doc.len();
	while index < len {
		if dropped.get(index) {
			index = end(doc, index);
			continue;
		}
		// Any descendant has at most `text_lens[index]` chars, so skip the entire
		// subtree early.
		let rlen = text_lens[index] as usize;
		if rlen == 0 || rlen * REGION_SHARE.1 < total * REGION_SHARE.0 {
			index = end(doc, index);
			continue;
		}
		if let Some(tag) = doc.tag(index)
			&& is_region(tag)
			&& (region.is_none_or(|outer| !holds(outer)) || holds(index))
		{
			region = Some(index);
		}
		index += 1;
	}
	let found = region?;
	let mut child = found;
	while let Some(parent) = tree.parent(child) {
		let Some(tag) = tree.tag(parent) else { break };
		let mut sibling = tag.children().start;
		while sibling < tag.end() {
			if sibling != child
				&& !doc
					.tag(sibling)
					.is_some_and(|aside| is_data_aside(tree, controlled, aside))
			{
				dropped.set(sibling, true);
			}
			sibling = end(doc, sibling);
		}
		child = parent;
	}
	drop_siblings(doc, dropped, all, child);
	Some(found)
}

fn is_card(doc: &Doc<'_>, dropped: &Mask, link: Element<'_>) -> bool {
	walk(doc, dropped, link.children())
		.filter(|(_, node)| card_block(doc, node))
		.nth(1)
		.is_some()
}

fn card_block(doc: &Doc<'_>, node: &Node<'_>) -> bool {
	matches!(*node, Node::Tag(block)
		if (matches!(block.name(), "div" | "p" | "section") || is_heading(block.name()))
			&& direct_text(doc, block))
}

fn direct_text(doc: &Doc<'_>, tag: Element<'_>) -> bool {
	let mut child = tag.children().start;
	while child < tag.end() {
		if doc.text(child).is_some_and(|text| !text.trim().is_empty()) {
			return true;
		}
		child = end(doc, child);
	}
	false
}

fn drop_trailing_links(tree: &Tree<'_>, dropped: &mut Mask, region: Option<usize>) {
	let doc = tree.doc;
	let range = region.map_or(0..doc.len(), |r| tree.range(r));
	let Some(last) = walk(doc, dropped, range.clone())
		.filter_map(|(index, node)| match node {
			Node::Tag(tag)
				if matches!(tag.name(), "p" | "pre" | "blockquote")
					&& if tree.has_template {
						text_len(doc, dropped, tag.children()) > 0
					} else {
						tree.nonws_for(dropped, tag.children()) > 0
					} =>
			{
				Some(index)
			},
			_ => None,
		})
		.last()
	else {
		return;
	};
	let mut trailing = Vec::new();
	let mut child = last;
	while child != range.start {
		let Some(parent) = tree.parent(child) else {
			break;
		};
		let Some(tag) = tree.tag(parent) else { break };
		let mut sibling = end(doc, child);
		while sibling < tag.end() {
			if !dropped.get(sibling) && doc.tag(sibling).is_some() {
				trailing.push(sibling);
			}
			sibling = end(doc, sibling);
		}
		child = parent;
	}
	let mut removed = Vec::new();
	for block in trailing {
		let r = tree.range(block);
		if walk(doc, dropped, r.clone())
			.any(|(_, node)| matches!(node, Node::Tag(tag) if is_heading(tag.name())))
		{
			break;
		}
		if walk(doc, dropped, r.clone()).any(
			|(_, node)| matches!(node, Node::Tag(tag) if tag.name() == "a" && is_card(doc, dropped, tag)),
		) {
			continue;
		}
		let (text, link) = tree.link_count_for(dropped, r);
		if text > 0 && 2 * link >= text {
			removed.push(block);
		}
	}
	apply_with_backup(tree, dropped, 0..doc.len(), &removed);
}

fn is_link_menu(tree: &Tree<'_>, dropped: &Mask, list: Element<'_>) -> bool {
	let doc = tree.doc;
	if !matches!(list.name(), "ul" | "ol") {
		return false;
	}
	let mut items = 0;
	let mut index = list.children().start;
	while index < list.end() {
		let next = end(doc, index);
		if !dropped.get(index) {
			match doc.node(index) {
				Node::Text(text) if text.trim().is_empty() => {},
				Node::Tag(item) if item.name() == "li" && is_link_item(tree, dropped, item) => {
					items += 1;
				},
				_ => return false,
			}
		}
		index = next;
	}
	items >= MENU_MIN_ITEMS
		&& !previous_element(tree, dropped, list).is_some_and(|prev| is_heading(prev.name()))
		&& !introduced_by_sentence(tree, dropped, list)
}

fn is_link_item(tree: &Tree<'_>, dropped: &Mask, item: Element<'_>) -> bool {
	let doc = tree.doc;
	let mut link = None;
	let mut index = item.children().start;
	while index < item.end() {
		if !dropped.get(index) {
			match doc.node(index) {
				Node::Text(text) if text.trim().is_empty() => {},
				Node::Tag(tag) if tag.name() == "a" && link.is_none() => link = Some(tag),
				_ => return false,
			}
		}
		index = end(doc, index);
	}
	link.is_some_and(|link| {
		tree.link_count_for(dropped, link.children()).0 <= MENU_LABEL_MAX_CHARS
			&& text_at_most(doc, dropped, link.children(), MENU_LABEL_MAX_CHARS)
				.is_some_and(|n| n >= 1)
	})
}

fn is_chrome(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	if !tag.has_attrs() {
		return false;
	}
	let mut class = None;
	let mut id = None;
	for (k, v) in tag.attrs() {
		match k {
			"class" => class = Some(v),
			"id" => id = Some(v),
			_ => {},
		}
	}
	let heading = is_heading(tag.name());
	let id_tok = (!heading).then_some(id).flatten();
	if class.is_none() && id_tok.is_none() {
		return false;
	}
	let skip_chrome = heading
		|| class.is_some_and(|c| {
			contains_ascii_icase(c, "admonition") || contains_ascii_icase(c, "callout")
		});
	let mut chrome = false;
	let mut hidden_done = false;
	for token in class
		.into_iter()
		.chain(id_tok)
		.flat_map(str::split_ascii_whitespace)
	{
		if token.contains(':') {
			continue;
		}
		let check_chrome =
			!skip_chrome && !chrome && !token.starts_with("border-") && token != "text-nav";
		let mut version = false;
		let mut badge = false;
		let mut print = false;
		let mut hides = false;
		let mut before = "";
		let mut previous = "";
		for word in token_words(token) {
			if check_chrome {
				if is_chrome_word(word) {
					chrome = true;
				}
				version |= word.eq_ignore_ascii_case("version");
				badge |= word.eq_ignore_ascii_case("badge");
			}
			if !hidden_done {
				print |= word.eq_ignore_ascii_case("print");
				hides |= ["none", "hidden", "hide", "no"]
					.iter()
					.any(|h| word.eq_ignore_ascii_case(h));
				let pair =
					|a: &str, b: &str| previous.eq_ignore_ascii_case(a) && word.eq_ignore_ascii_case(b);
				if pair("visually", "hidden")
					|| pair("screen", "reader")
					|| (pair("sr", "only") && !before.eq_ignore_ascii_case("not"))
				{
					if !shown_responsively(tag) && !spells_out_glyph(tree, tag) {
						return true;
					}
					hidden_done = true;
				}
			}
			before = previous;
			previous = word;
		}
		if check_chrome && version && badge {
			chrome = true;
		}
		if !hidden_done {
			let starts = |p: &str| {
				token
					.get(..p.len())
					.is_some_and(|h| h.eq_ignore_ascii_case(p))
			};
			let hides_part = ["label", "title", "caption", "legend", "icon", "heading"]
				.iter()
				.any(|part| before.eq_ignore_ascii_case(part));
			if (print && hides)
				|| (token.len() > "-hidden".len()
					&& token
						.get(token.len() - "-hidden".len()..)
						.is_some_and(|tail| tail.eq_ignore_ascii_case("-hidden"))
					&& !starts("overflow")
					&& !hides_part)
			{
				return true;
			}
		}
	}
	chrome && !inline_in_prose(tree, tag)
}

fn inline_in_prose(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	INLINE.contains(&tag.name())
		&& tag.name() != "a"
		&& !(tag.children().start..tag.end())
			.any(|i| tree.doc.tag(i).is_some_and(|inner| inner.name() == "a"))
		&& ancestors(tree, tag.index())
			.find(|a| !INLINE.contains(&a.name()))
			.is_some_and(|b| matches!(b.name(), "p" | "li" | "td" | "dd"))
}

fn shown_responsively(tag: Element<'_>) -> bool {
	tag.attr("class").is_some_and(|c| {
		c.split_ascii_whitespace()
			.any(|t| t.ends_with(":not-sr-only"))
	})
}

fn spells_out_glyph(tree: &Tree<'_>, tag: Element<'_>) -> bool {
	let doc = tree.doc;
	let Some(parent) = tree.parent(tag.index()).and_then(|p| tree.tag(p)) else {
		return false;
	};
	let mut sibling = parent.children().start;
	while sibling < parent.end() {
		if let Some(glyph) = doc.tag(sibling)
			&& sibling != tag.index()
			&& is_aria_true(glyph, "aria-hidden")
			&& tree.full_link_count(glyph.children()).0 > 0
		{
			return true;
		}
		sibling = end(doc, sibling);
	}
	false
}

// ── Title ────────────────────────────────────────────────────────────────

fn document_title(doc: &Doc<'_>) -> Option<String> {
	for i in 0..doc.len() {
		if let Some(tag) = doc.tag(i)
			&& tag.name() == "title"
		{
			return plain_label(doc, tag.children(), usize::MAX).filter(|t| !t.is_empty());
		}
	}
	None
}

fn named_heading(tree: &Tree<'_>, dropped: &Mask, title: Option<&str>) -> Option<usize> {
	let title = title?;
	let limit = title.chars().count();
	let mut named: Option<(usize, usize)> = None;
	for (index, node) in walk(tree.doc, dropped, 0..tree.doc.len()) {
		if let Node::Tag(tag) = node
			&& tag.name() == "h1"
			&& let Some(text) = label(tree.doc, dropped, tag.children(), limit)
			&& !text.is_empty()
			&& title.contains(text.as_str())
			&& named.is_none_or(|(_, len)| text.len() > len)
		{
			named = Some((index, text.len()));
		}
	}
	named.map(|(index, _)| index)
}

fn restore_title(tree: &Tree<'_>, dropped: &mut Mask, source: &Mask) -> Option<usize> {
	let doc = tree.doc;
	let all = 0..doc.len();
	if walk(doc, dropped, all.clone()).any(|(_, node)| {
		matches!(node, Node::Tag(tag)
		if tag.name() == "h1" && if tree.has_template {
			text_len(doc, dropped, tag.children()) > 0
		} else {
			tree.nonws_for(dropped, tag.children()) > 0
		})
	}) {
		return None;
	}
	let title = document_title(doc);
	let first = || {
		walk(doc, source, all.clone()).find_map(|(index, node)| match node {
			Node::Tag(tag) if tag.name() == "h1" => {
				let (text, link) = tree.link_count_for(source, tag.children());
				(text > link).then_some(index)
			},
			_ => None,
		})
	};
	let target = match named_heading(tree, source, title.as_deref()).or_else(first) {
		Some(heading) => title_block(tree, source, heading),
		None => titled_element(tree, source, title.as_deref()?)?,
	};
	tree.restore(dropped, source, target);
	Some(target)
}

fn restore_lead(tree: &Tree<'_>, dropped: &mut Mask, source: &Mask, heading: usize) -> bool {
	let doc = tree.doc;
	let after = end(doc, heading);
	let Some(first) = walk(doc, dropped, after..doc.len()).find_map(|(index, node)| {
		matches!(node, Node::Text(text) if !text.trim().is_empty()).then_some(index)
	}) else {
		return false;
	};
	let Some(frame) = ancestors(tree, heading)
		.find(|tag| matches!(tag.name(), "article" | "main") || has_role(*tag, &["main"]))
	else {
		return false;
	};
	if first >= end(doc, frame.index()) {
		return false;
	}
	let shown = |index: usize| {
		ancestors_inclusive(tree, index).all(|tag| {
			!matches!(tag.name(), "figure" | "figcaption")
				&& !is_landmark(tree, tag)
				&& !is_chrome(tree, tag)
		})
	};
	let lead: Vec<usize> = walk(doc, source, after..first)
		.filter_map(|(index, node)| match node {
			Node::Tag(tag) if tag.name() == "p" && shown(index) => {
				let (text, link) = tree.link_count_for(source, tag.children());
				(text >= LEAD_MIN_CHARS && 2 * link < text).then_some(index)
			},
			_ => None,
		})
		.take(LEAD_MAX_PARAGRAPHS)
		.collect();
	for &index in &lead {
		tree.restore(dropped, source, index);
	}
	!lead.is_empty()
}

fn restore_hero(tree: &Tree<'_>, dropped: &mut Mask, source: &Mask, heading: usize) {
	let doc = tree.doc;
	let Some(parent) = tree.parent(heading).and_then(|p| tree.tag(p)) else {
		return;
	};
	let mut restored = 0;
	let mut sibling = end(doc, heading);
	while sibling < parent.end() && restored < HERO_MAX_BLOCKS {
		let next = end(doc, sibling);
		if !source.get(sibling)
			&& let Some(block) = doc.tag(sibling)
		{
			let prose = block.name() == "p"
				|| (block.children().start..block.end())
					.any(|i| doc.tag(i).is_some_and(|t| t.name() == "p"));
			let (text, link) = tree.link_count_for(source, block.children());
			let keep = if prose {
				text >= LEAD_MIN_CHARS && 2 * link < text
			} else {
				label(doc, source, block.children(), DATE_MAX_CHARS).is_some_and(|t| is_date(&t))
			};
			if keep {
				tree.restore(dropped, source, sibling);
				restored += 1;
			}
		}
		sibling = next;
	}
}

fn is_date(text: &str) -> bool {
	const MONTHS: &[&str] =
		&["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
	let mut year = false;
	let mut month = false;
	for word in text
		.split(|ch: char| !ch.is_alphanumeric())
		.filter(|w| !w.is_empty())
	{
		if word.len() == 4
			&& word.bytes().all(|b| b.is_ascii_digit())
			&& matches!(&word.as_bytes()[..2], b"19" | b"20")
		{
			year = true;
		}
		if word.len() >= 3
			&& let Some(head) = word.get(..3)
			&& MONTHS.iter().any(|m| head.eq_ignore_ascii_case(m))
		{
			month = true;
		}
		if year && month {
			return true;
		}
	}
	text.split_whitespace().any(|token| {
		let mut parts = token.split('-');
		let (Some(a), Some(b), Some(c), None) =
			(parts.next(), parts.next(), parts.next(), parts.next())
		else {
			return false;
		};
		a.len() == 4
			&& !b.is_empty()
			&& !c.is_empty()
			&& [a, b, c]
				.into_iter()
				.all(|p| p.bytes().all(|b| b.is_ascii_digit()))
	})
}

fn title_block(tree: &Tree<'_>, source: &Mask, heading: usize) -> usize {
	let doc = tree.doc;
	let Some(parent) = tree.parent(heading) else {
		return heading;
	};
	let Some(block) = tree.tag(parent) else {
		return heading;
	};
	let heading_len = text_len(doc, source, tree.range(heading));
	let simple = matches!(block.name(), "div" | "hgroup" | "header" | "section")
		&& text_at_most(doc, source, block.children(), heading_len + TITLE_BLOCK_EXTRA_CHARS)
			.is_some()
		&& !walk(doc, source, block.children()).any(|(_, node)| {
			matches!(node, Node::Tag(tag) if match tag.name() {
				"a" | "button" => tree.link_count_for(source, tag.children()).0 > 0,
				"img" => tag.attr("alt").is_some_and(|alt| !alt.trim().is_empty()),
				name => matches!(name, "input" | "nav" | "ul" | "ol"),
			})
		});
	if simple { parent } else { heading }
}

fn titled_element(tree: &Tree<'_>, source: &Mask, title: &str) -> Option<usize> {
	let mut parts: Vec<&str> = [" | ", " - ", " – ", " — ", " · ", " :: ", " » "]
		.iter()
		.flat_map(|sep| title.split(sep))
		.map(str::trim)
		.filter(|part| *part != title && part.chars().count() >= 10)
		.collect();
	parts.sort_by_key(|part| std::cmp::Reverse(part.len()));
	parts.dedup();
	std::iter::once(title)
		.chain(parts)
		.find_map(|text| element_with_text(tree, source, text))
}

fn element_with_text(tree: &Tree<'_>, source: &Mask, text: &str) -> Option<usize> {
	let doc = tree.doc;
	let limit = text.chars().count();
	let mut found: Option<(usize, usize)> = None;
	let mut index = 0;
	let len = doc.len();
	while index < len {
		if found.is_some_and(|(_, bound)| index >= bound) {
			break;
		}
		if source.get(index) {
			index = end(doc, index);
			continue;
		}
		let Some(tag) = doc.tag(index) else {
			index += 1;
			continue;
		};
		if matches!(tag.name(), "head" | "title" | "script" | "style" | "svg" | "a") {
			index = tag.end();
			continue;
		}
		if !matches!(tag.name(), "html" | "body")
			&& tree.link_count_for(source, tag.children()).0 <= limit
			&& label(doc, source, tag.children(), limit).is_some_and(|l| l == text)
		{
			let bound = found.map_or_else(|| tag.end(), |(_, bound)| bound);
			found = Some((index, bound));
		}
		index += 1;
	}
	found.map(|(index, _)| index)
}
