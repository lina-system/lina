//! arXiv (`arxiv.org/abs/<id>`): paper metadata from the arXiv Atom API in one
//! request. `/pdf/` URLs are declined so the reader converts the PDF itself;
//! a metadata-only answer would drop the paper text.

use quick_xml::{Reader, XmlVersion, events::Event};
use url::Url;

use super::{Action, Context, Fetch, Site, fetch, helpers::Md, iso_date};

pub const SITE: Site = Site { name: "arxiv", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "arxiv.org" {
		return None;
	}
	let id = url
		.path()
		.strip_prefix("/abs/")
		.filter(|s| !s.is_empty())?
		.to_owned();
	fetch(Fetch::get(format!("https://export.arxiv.org/api/query?id_list={id}")), move |reply, _| {
		let atom = parse_atom(&reply.body_text()?)?;
		let title = atom.title.as_deref().unwrap_or("arXiv Paper");
		let mut md = Md::new(title);
		md.list_kv("Authors", &atom.authors)
			.kv("Published", atom.published.as_deref())
			.list_kv("Categories", &atom.categories)
			.kv_req("arXiv", &id)
			.hr_section(
				"Abstract",
				Some(
					atom
						.summary
						.as_deref()
						.filter(|s| !s.is_empty())
						.unwrap_or("No abstract available."),
				),
			)
			.done("arxiv", title, "Fetched via arXiv API")
	})
}

#[derive(Default)]
struct Atom {
	title:      Option<String>,
	summary:    Option<String>,
	published:  Option<String>,
	authors:    Vec<String>,
	categories: Vec<String>,
}

fn parse_atom(xml: &str) -> Option<Atom> {
	let mut reader = Reader::from_str(xml);
	reader.config_mut().expand_empty_elements = true;
	let (mut level, mut entry_level) = (0usize, 0usize);
	let mut capture: Option<(u8, usize, String)> = None;
	let mut atom = Atom::default();
	loop {
		match reader.read_event().ok()? {
			Event::Start(tag) => {
				level += 1;
				let name = tag.local_name();
				match name.as_ref() {
					b"entry" if entry_level == 0 => entry_level = level,
					b"title" if entry_level > 0 && level == entry_level + 1 => {
						capture = Some((0, level, String::new()));
					},
					b"summary" if entry_level > 0 && level == entry_level + 1 => {
						capture = Some((1, level, String::new()));
					},
					b"published" if entry_level > 0 && level == entry_level + 1 => {
						capture = Some((2, level, String::new()));
					},
					b"name" if entry_level > 0 && level == entry_level + 2 => {
						capture = Some((3, level, String::new()));
					},
					b"category" if entry_level > 0 => {
						if let Some(attr) = tag.try_get_attribute("term").ok().flatten()
							&& let Ok(v) =
								attr.decoded_and_normalized_value(XmlVersion::Implicit1_0, reader.decoder())
						{
							atom.categories.push(v.into_owned());
						}
					},
					_ => {},
				}
			},
			Event::End(_) => {
				if capture.as_ref().is_some_and(|c| c.1 == level) {
					let (field, _, text) = capture.take()?;
					match field {
						0 => {
							let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
							if !t.is_empty() {
								atom.title = Some(t);
							}
						},
						1 if !text.trim().is_empty() => atom.summary = Some(text.trim().to_owned()),
						2 => atom.published = iso_date(&text).map(str::to_owned),
						3 if !text.trim().is_empty() => atom.authors.push(text.trim().to_owned()),
						_ => {},
					}
				}
				if level == entry_level {
					break;
				}
				level = level.checked_sub(1)?;
			},
			Event::Text(t) => {
				if let Some(c) = capture.as_mut() {
					c.2.push_str(&t.decode().ok()?);
				}
			},
			Event::CData(t) => {
				if let Some(c) = capture.as_mut() {
					c.2.push_str(&t.decode().ok()?);
				}
			},
			Event::GeneralRef(r) => {
				if let Some(c) = capture.as_mut() {
					if let Some(ch) = r.resolve_char_ref().ok().flatten() {
						c.2.push(ch);
					} else if let Ok(n) = r.decode() {
						if let Some(v) = quick_xml::escape::resolve_xml_entity(&n) {
							c.2.push_str(v);
						} else {
							c.2.push('&');
							c.2.push_str(&n);
							c.2.push(';');
						}
					}
				}
			},
			Event::Eof => break,
			_ => {},
		}
	}
	(atom.title.is_some()
		|| atom.summary.is_some()
		|| atom.published.is_some()
		|| !atom.authors.is_empty()
		|| !atom.categories.is_empty())
	.then_some(atom)
}

#[cfg(test)]
mod tests {
	use super::super::{Fetched, testing::run};

	fn feed() -> String {
		"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
		<feed xmlns=\"http://www.w3.org/2005/Atom\">\n\
			<entry>\n\
				<id>http://arxiv.org/abs/1706.03762v7</id>\n\
				<title>Attention Is All\n  You Need</title>\n\
				<summary>  The dominant sequence transduction models are based on complex recurrent or convolutional neural networks.  </summary>\n\
				<published>2017-06-12T17:57:34Z</published>\n\
				<author><name>Ashish Vaswani</name></author>\n\
				<author><name>Noam Shazeer</name></author>\n\
				<category term=\"cs.CL\"/>\n\
				<category term=\"cs.LG\"/>\n\
				<link title=\"pdf\" href=\"http://arxiv.org/pdf/1706.03762v7\"/>\n\
			</entry>\n\
		</feed>"
			.to_owned()
	}

	#[test]
	fn an_abstract_page_reads_the_atom_api() {
		let mut requests = Vec::new();
		let done = run("https://arxiv.org/abs/1706.03762", |request| {
			requests.push(request.url.clone());
			Fetched::text("application/atom+xml", feed())
		})
		.unwrap();
		assert_eq!(requests, ["https://export.arxiv.org/api/query?id_list=1706.03762"]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("arxiv", Some("Attention Is All You Need"))
		);
		assert_eq!(done.notes, ["Fetched via arXiv API"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Attention Is All You Need\n\n**Authors:** Ashish Vaswani, Noam \
			 Shazeer\n**Published:** 2017-06-12\n**Categories:** cs.CL, cs.LG\n**arXiv:** \
			 1706.03762\n\n---\n\n## Abstract\n\n"
		));
		assert!(md.contains(
			"The dominant sequence transduction models are based on complex recurrent or \
			 convolutional neural networks.\n"
		));
		assert!(!md.contains("http://arxiv.org/pdf"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://arxiv.org/list/cs.CL/2401", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/abs/1706.03762", |_| panic!("no fetch expected")), None);
		// PDF links go to the reader's PDF path, which converts the paper's full
		// text.
		for url in [
			"https://arxiv.org/pdf/1706.03762",
			"https://arxiv.org/pdf/1706.03762v7",
			"https://arxiv.org/pdf/1706.03762.pdf",
		] {
			assert_eq!(run(url, |_| panic!("no fetch expected")), None, "{url}");
		}
		assert_eq!(run("https://arxiv.org/abs/1706.03762", |_| Fetched::status(503)), None);
		assert_eq!(
			run("https://arxiv.org/abs/1706.03762", |_| Fetched::text(
				"application/atom+xml",
				"<feed><nope/></feed>"
			)),
			None
		);
	}

	#[test]
	fn a_feed_without_an_entry_declines() {
		let empty = "<feed xmlns=\"http://www.w3.org/2005/Atom\"></feed>";
		assert_eq!(
			run("https://arxiv.org/abs/1706.03762", |_| Fetched::text("application/atom+xml", empty)),
			None
		);
	}
}
