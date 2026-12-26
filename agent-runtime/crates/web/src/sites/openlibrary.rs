//! Open Library (`openlibrary.org`): work, edition and ISBN lookups from the
//! Open Library JSON API. Works and editions also fetch up to five author
//! records for their names; an ISBN falls back from the books API to the
//! search API when the books API has no entry for the key.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Fetched, Site, arr_of, fetch,
	helpers::{Md, fetch_json, field_strs, strip_prefix_icase},
	segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "openlibrary", open };

const NOTE: &str = "Fetched via Open Library API";
const MAX_SUBJECTS: usize = 20;

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("openlibrary.org") {
		return None;
	}
	let path = url.path();
	if let Some(id) = ol_id(path, "/works/", b'W') {
		return record(id, false);
	}
	if let Some(id) = ol_id(path, "/books/", b'M') {
		return record(id, true);
	}
	let digits: String = strip_prefix_icase(path, "/isbn/")?
		.chars()
		.take_while(char::is_ascii_digit)
		.collect();
	matches!(digits.len(), 10 | 13)
		.then(|| by_isbn(digits))
		.flatten()
}

fn ol_id(path: &str, prefix: &str, tail: u8) -> Option<String> {
	let rest = strip_prefix_icase(path, prefix)?;
	let b = rest.as_bytes();
	strip_prefix_icase(rest, "OL")?;
	let end = 2 + b[2..].iter().take_while(|c| c.is_ascii_digit()).count();
	(end > 2 && b.get(end).is_some_and(|c| c.eq_ignore_ascii_case(&tail)))
		.then(|| rest[..=end].to_owned())
}

fn record(id: String, is_edition: bool) -> Option<Action> {
	let dir = if is_edition { "books" } else { "works" };
	fetch_json(format!("https://openlibrary.org/{dir}/{id}.json"), move |val, _| {
		let mut keys: Vec<_> = arr_of(&val, "authors")
			.iter()
			.filter_map(|e| {
				let obj = if is_edition { e } else { e.get("author")? };
				Some(str_of(obj, "key")?.to_owned())
			})
			.collect();
		keys.truncate(5);
		author_names(keys, Vec::new(), move |names| {
			let title = str_of(&val, "title").unwrap_or_default();
			let mut md = Md::new(title);
			md.list_kv("Authors", &names);
			if is_edition {
				let isbn = strs_of(&val, "isbn_13")
					.into_iter()
					.chain(strs_of(&val, "isbn_10"))
					.next();
				md.list_kv("Publishers", &strs_of(&val, "publishers"))
					.kv("Published", str_of(&val, "publish_date"))
					.kv("Pages", u64_of(&val, "number_of_pages").filter(|p| *p > 0))
					.kv("ISBN", isbn);
			} else {
				md.kv("First Published", str_of(&val, "first_publish_date"));
			}
			if let Some(c) = arr_of(&val, "covers").first().and_then(Value::as_i64) {
				md.kv_req("Cover", format_args!("https://covers.openlibrary.org/b/id/{c}-L.jpg"));
			}
			md.kv_req("Open Library", format_args!("https://openlibrary.org/{dir}/{id}"));
			if is_edition && let Some(w) = arr_of(&val, "works").first().and_then(|e| str_of(e, "key"))
			{
				md.kv_req(
					"Work",
					format_args!("https://openlibrary.org/works/{}", w.replace("/works/", "")),
				);
			}
			let desc = match val.get("description") {
				Some(Value::String(s)) => Some(s.as_str()),
				Some(v) => v.get("value").and_then(Value::as_str),
				None => None,
			}
			.filter(|s| !s.is_empty());
			let subs = strs_of(&val, "subjects");
			md.nl();
			if let Some(d) = desc {
				md.fmt(format_args!("## Description\n\n{d}\n"));
				if !subs.is_empty() {
					md.nl();
				}
			}
			if !subs.is_empty() {
				md.fmt(format_args!(
					"## Subjects\n\n{}\n",
					subs
						.into_iter()
						.take(MAX_SUBJECTS)
						.collect::<Vec<_>>()
						.join(", ")
				));
			}
			md.done("openlibrary", title, NOTE)
		})
	})
}

fn by_isbn(isbn: String) -> Option<Action> {
	let req = Fetch::get(format!(
		"https://openlibrary.org/api/books?bibkeys=ISBN:{isbn}&format=json&jscmd=data"
	))
	.accept_json();
	fetch(req.clone(), move |reply, ctx| {
		if reply.ok() {
			return isbn_reply(reply, &isbn);
		}
		let _ = ctx;
		fetch(req, move |reply, _| isbn_reply(reply, &isbn))
	})
}

fn isbn_reply(reply: Fetched, isbn: &str) -> Option<Action> {
	let data = reply.json_value()?;
	if let Some(book) = data.get(format!("ISBN:{isbn}")) {
		let title = str_of(book, "title").unwrap_or_default();
		let mut md = Md::new(title);
		let subs: Vec<_> = field_strs(book, "subjects", "name")
			.into_iter()
			.take(MAX_SUBJECTS)
			.collect();
		md.list_kv("Authors", &field_strs(book, "authors", "name"))
			.list_kv("Publishers", &field_strs(book, "publishers", "name"))
			.kv("Published", str_of(book, "publish_date"))
			.kv("Pages", u64_of(book, "number_of_pages").filter(|p| *p > 0))
			.kv_req("ISBN", isbn)
			.kv(
				"Cover",
				book
					.get("cover")
					.and_then(|c| str_of(c, "large").or_else(|| str_of(c, "medium"))),
			)
			.kv("Open Library", str_of(book, "url"))
			.section("Subjects", (!subs.is_empty()).then(|| subs.join(", ")))
			.done("openlibrary", title, NOTE)
	} else {
		let isbn = isbn.to_owned();
		let search = format!("https://openlibrary.org/search.json?isbn={}&limit=1", segment(&isbn));
		fetch_json(search, move |data, _| {
			let doc = arr_of(&data, "docs").first()?;
			let title = str_of(doc, "title")?;
			let mut md = Md::new(title);
			md.list_kv("Authors", &strs_of(doc, "author_name"))
				.kv("First Published", u64_of(doc, "first_publish_year").filter(|y| *y > 0))
				.kv_req("ISBN", &isbn)
				.kv("Open Library", str_of(doc, "key").map(|k| format!("https://openlibrary.org{k}")))
				.done("openlibrary", title, NOTE)
		})
	}
}

fn author_names(
	keys: Vec<String>,
	mut names: Vec<String>,
	done: impl FnOnce(Vec<String>) -> Option<Action> + Send + 'static,
) -> Option<Action> {
	let Some((key, rest)) = keys.split_first() else {
		return done(names);
	};
	let path = if key.starts_with("/authors/") {
		key.clone()
	} else {
		format!("/authors/{key}")
	};
	let rest = rest.to_vec();
	fetch(
		Fetch::get(format!("https://openlibrary.org{path}.json")).accept_json(),
		move |reply, _| {
			if let Some(n) = reply.json_value().as_ref().and_then(|v| str_of(v, "name")) {
				names.push(n.to_owned());
			}
			author_names(rest, names, done)
		},
	)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_work_page_reads_the_api_and_its_authors() {
		let mut requests = Vec::new();
		let done = run("https://www.openlibrary.org/works/OL45804W", |request| {
			requests.push(request.url.clone());
			assert!(request.headers.iter().any(|(name, value)| name == "Accept" && value == "application/json"));
			if request.url.starts_with("https://openlibrary.org/works/") {
				Fetched::json(&json!({
					"title": "The Lord of the Rings",
					"authors": [{ "author": { "key": "/authors/OL1A" } }, { "author": { "key": "/authors/OL2A" } }],
					"first_publish_date": "1954",
					"covers": [-1],
					"description": { "value": "An epic." },
					"subjects": ["Fantasy", "Adventure"]
				}))
			} else {
				let name = if request.url.ends_with("/authors/OL1A.json") { "J. R. R. Tolkien" } else { "Christopher Tolkien" };
				Fetched::json(&json!({ "name": name }))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://openlibrary.org/works/OL45804W.json",
			"https://openlibrary.org/authors/OL1A.json",
			"https://openlibrary.org/authors/OL2A.json"
		]);
		assert_eq!(done.method, "openlibrary");
		assert_eq!(done.title.as_deref(), Some("The Lord of the Rings"));
		assert_eq!(done.notes, ["Fetched via Open Library API"]);
		assert!(done.markdown.starts_with(
			"# The Lord of the Rings\n\n**Authors:** J. R. R. Tolkien, Christopher Tolkien\n**First Published:** 1954\n\
			 **Cover:** https://covers.openlibrary.org/b/id/-1-L.jpg\n\
			 **Open Library:** https://openlibrary.org/works/OL45804W\n\n## Description\n\nAn epic.\n\n## Subjects\n\nFantasy, Adventure\n"
		));
	}

	#[test]
	fn an_edition_page_links_back_to_its_work() {
		let done = run("https://openlibrary.org/books/OL7353617M", |request| {
			if request.url.starts_with("https://openlibrary.org/books/") {
				Fetched::json(&json!({
					"title": "Fantastic Mr Fox",
					"publishers": ["Puffin"],
					"publish_date": "2007",
					"number_of_pages": 96,
					"isbn_13": ["9780140328721"],
					"isbn_10": ["0140328726"],
					"works": [{ "key": "/works/OL45804W" }]
				}))
			} else {
				panic!("no author fetch expected: {}", request.url)
			}
		})
		.unwrap();
		assert!(done.markdown.starts_with(
			"# Fantastic Mr Fox\n\n**Publishers:** Puffin\n**Published:** 2007\n**Pages:** 96\n**ISBN:** 9780140328721\n\
			 **Open Library:** https://openlibrary.org/books/OL7353617M\n\
			 **Work:** https://openlibrary.org/works/OL45804W\n\n"
		));
	}

	#[test]
	fn an_isbn_falls_back_to_search_when_the_books_api_misses() {
		let mut requests = Vec::new();
		let done = run("https://openlibrary.org/isbn/9780140328721", |request| {
			requests.push(request.url.clone());
			if request.url.starts_with("https://openlibrary.org/api/books") {
				Fetched::json(&json!({}))
			} else {
				Fetched::json(&json!({
					"docs": [{ "title": "Fantastic Mr Fox", "author_name": ["Roald Dahl"], "first_publish_year": 1970, "key": "/works/OL1W" }]
				}))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://openlibrary.org/api/books?bibkeys=ISBN:9780140328721&format=json&jscmd=data",
			"https://openlibrary.org/search.json?isbn=9780140328721&limit=1"
		]);
		assert_eq!(
			done.markdown,
			"# Fantastic Mr Fox\n\n**Authors:** Roald Dahl\n**First Published:** 1970\n**ISBN:** 9780140328721\n\
			 **Open Library:** https://openlibrary.org/works/OL1W\n"
		);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://openlibrary.org/subjects/fantasy", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://openlibrary.org/works/OL45804W", |_| Fetched::status(500)), None);
		assert_eq!(run("https://openlibrary.org/isbn/12345", |_| panic!("no fetch expected")), None);
	}
}
