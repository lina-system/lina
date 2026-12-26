//! RFC Editor (`rfc-editor.org`, `datatracker.ietf.org`, `tools.ietf.org`):
//! RFC metadata from the RFC Editor JSON API and the plain-text document.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, arr_of, fetch,
	helpers::{Md, is_digits, strip_prefix_icase, strip_suffix_icase},
	str_of, strs_of, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "rfc", open };

const EDITOR: &str = "https://www.rfc-editor.org/rfc";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let number = number(url)?;
	fetch(Fetch::get(format!("{EDITOR}/rfc{number}.txt")), move |reply, _| {
		let text = reply.body_text()?;
		fetch(Fetch::get(format!("{EDITOR}/rfc{number}.json")).accept_json(), move |reply, _| {
			let meta = reply.json_value().filter(Value::is_object);
			document(&number, meta.as_ref(), &text).finish()
		})
	})
}

fn number(url: &Url) -> Option<String> {
	let path = url.path();
	let raw = match url.host_str()? {
		"www.rfc-editor.org" | "rfc-editor.org" => {
			let rest = path.strip_prefix("/rfc/rfc")?;
			[".html", ".txt", ".pdf"]
				.into_iter()
				.find_map(|ext| strip_suffix_icase(rest, ext))
				.unwrap_or(rest)
		},
		"datatracker.ietf.org" => {
			let rest = path
				.strip_prefix("/doc/html/")
				.or_else(|| path.strip_prefix("/doc/"))?;
			let rest = strip_prefix_icase(rest, "rfc")?;
			rest.strip_suffix('/').unwrap_or(rest)
		},
		"tools.ietf.org" => path.strip_prefix("/html/rfc")?,
		_ => return None,
	};
	is_digits(raw).then(|| raw.to_owned())
}

fn document(number: &str, meta: Option<&Value>, text: &str) -> Done {
	let mut md = Md::empty();
	let note = if let Some(meta) = meta {
		md.fmt(format_args!("# RFC {number}: {}\n\n", str_of(meta, "title").unwrap_or("(untitled)")));
		let authors: Vec<String> = arr_of(meta, "authors")
			.iter()
			.map(|a| match str_of(a, "affiliation") {
				Some(aff) => format!("{} ({aff})", str_of(a, "name").unwrap_or("")),
				None => str_of(a, "name").unwrap_or("").to_owned(),
			})
			.collect();
		md.list_kv("Authors", &authors)
			.kvs(meta, &[
				("Published", "pub_date"),
				("Status", "current_status"),
				("Stream", "stream"),
				("Area", "area"),
				("Working Group", "wg_acronym"),
			])
			.kv("Pages", u64_of(meta, "page_count").filter(|&p| p > 0));
		for (key, label) in [
			("obsoletes", "Obsoletes"),
			("obsoleted_by", "Obsoleted by"),
			("updates", "Updates"),
			("updated_by", "Updated by"),
			("keywords", "Keywords"),
		] {
			md.list_kv(label, &strs_of(meta, key));
		}
		md.kv("Errata", str_of(meta, "errata_url")).nl();
		if let Some(abs) = str_of(meta, "abstract") {
			md.fmt(format_args!("## Abstract\n\n{abs}\n\n"));
		}
		md.raw("---\n\n");
		"Metadata from RFC Editor JSON API"
	} else {
		md.fmt(format_args!("# RFC {number}\n\n"));
		"Metadata not available, showing plain text only"
	};
	md.fmt(format_args!("## Full Text\n\n```\n{}\n```\n", clean_rfc_text(text)));
	Done::new(md.finish(), "rfc")
		.url(format!("{EDITOR}/rfc{number}"))
		.note(note)
}

fn clean_rfc_text(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	let (mut skip, mut run, mut first) = (0, 0, true);
	for line in text.split('\n') {
		if skip > 0 {
			skip -= 1;
			continue;
		}
		if line.contains('\u{c}') {
			skip = 3;
			continue;
		}
		if line
			.trim()
			.strip_prefix("[Page ")
			.and_then(|s| s.strip_suffix(']'))
			.is_some_and(is_digits)
		{
			continue;
		}
		if !first {
			run += 1;
			if run <= 3 {
				out.push('\n');
			}
		}
		first = false;
		for ch in line.chars() {
			run = 0;
			out.push(ch);
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn an_rfc_reads_metadata_and_plain_text() {
		let text =
			"Intro line\n\n\x0cRFC 2616  HTTP/1.1  June 1999\n\nBody line\n\n\n\n\n[Page 2]\nTail\n";
		let mut requests = Vec::new();
		let done = run("https://www.rfc-editor.org/rfc/rfc2616.html", |request| {
			requests.push(request.url.clone());
			if std::path::Path::new(&request.url)
				.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
			{
				Fetched::json(&json!({
					"title": "Hypertext Transfer Protocol -- HTTP/1.1",
					"authors": [{ "name": "R. Fielding", "affiliation": "UC Irvine" }, { "name": "J. Gettys" }],
					"pub_date": "June 1999", "current_status": "Draft Standard", "stream": "IETF",
					"area": "Applications", "wg_acronym": "httpwg", "page_count": 176,
					"obsoletes": ["2068"], "updated_by": ["7230"], "keywords": ["HTTP"],
					"abstract": "The Hypertext Transfer Protocol."
				}))
			} else {
				Fetched::text("text/plain", text)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://www.rfc-editor.org/rfc/rfc2616.txt",
			"https://www.rfc-editor.org/rfc/rfc2616.json"
		]);
		assert_eq!(done.method, "rfc");
		assert_eq!(done.url.as_deref(), Some("https://www.rfc-editor.org/rfc/rfc2616"));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# RFC 2616: Hypertext Transfer Protocol -- HTTP/1.1\n\n**Authors:** R. Fielding (UC \
			 Irvine), J. Gettys\n**Published:** June 1999\n**Status:** Draft Standard\n**Stream:** \
			 IETF\n**Area:** Applications\n**Working Group:** httpwg\n**Pages:** 176\n**Obsoletes:** \
			 2068\n**Updated by:** 7230\n**Keywords:** HTTP\n\n## Abstract\n\nThe Hypertext Transfer \
			 Protocol.\n\n---\n\n## Full Text\n\n```\n"
		));
		assert!(md.contains("```\nIntro line\n\n\nTail\n"));
		assert!(!md.contains('\u{c}') && !md.contains("[Page 2]"));
		assert!(!md.contains("\n\n\n\n"));
		assert_eq!(done.notes, ["Metadata from RFC Editor JSON API"]);
	}

	#[test]
	fn all_supported_url_shapes_match() {
		for url in [
			"https://rfc-editor.org/rfc/rfc1",
			"https://datatracker.ietf.org/doc/rfc1/",
			"https://datatracker.ietf.org/doc/html/rfc1",
			"https://tools.ietf.org/html/rfc1",
		] {
			let done = run(url, |request| {
				assert!(
					request
						.url
						.starts_with("https://www.rfc-editor.org/rfc/rfc1")
				);
				if std::path::Path::new(&request.url)
					.extension()
					.is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
				{
					Fetched::status(404)
				} else {
					Fetched::text("text/plain", "RFC 1\n\nbody\n")
				}
			})
			.unwrap();
			assert_eq!(done.markdown, "# RFC 1\n\n## Full Text\n\n```\nRFC 1\n\nbody\n\n```\n");
			assert_eq!(done.notes, ["Metadata not available, showing plain text only"]);
		}
	}

	#[test]
	fn other_pages_and_missing_text_fall_through() {
		assert_eq!(
			run("https://www.rfc-editor.org/rfc/rfc2616.pdf.gz", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://datatracker.ietf.org/doc/draft-ietf-quic", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://www.rfc-editor.org/rfc/rfc2616", |_| Fetched::status(500)), None);
	}
}
