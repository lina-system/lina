//! Lemmy (`<host>/post/<id>`, `<host>/comment/<id>`): the post and its whole
//! comment tree from the instance's `api/v3` JSON API.
//!
//! The TS handler memoized "does this origin run Lemmy?" in a per-process probe
//! cache; a handler here has no cross-read state, so a host that is not a Lemmy
//! instance is simply declined after the API call fails.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch,
	helpers::{Md, leading_int},
	i64_of, str_of, u64_of,
};

pub const SITE: Site = Site { name: "lemmy", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let (kind, rest) = url.path().strip_prefix('/')?.split_once('/')?;
	if !matches!(kind, "post" | "comment") {
		return None;
	}
	let id = u64::try_from(leading_int(rest)?).ok()?;
	let origin = url.origin().ascii_serialization();
	if kind == "comment" {
		return fetch(Fetch::get(format!("{origin}/api/v3/comment?id={id}")), move |reply, _| {
			let data = reply.json_value()?;
			let post_id =
				u64_of(data.pointer("/comment_view/comment")?, "post_id").filter(|&i| i != 0)?;
			post(origin, post_id)
		});
	}
	post(origin, id)
}

fn post(origin: String, post_id: u64) -> Option<Action> {
	fetch(Fetch::get(format!("{origin}/api/v3/post?id={post_id}")), move |reply, _| {
		let post = reply.json_value()?;
		fetch(
			Fetch::get(format!("{origin}/api/v3/comment/list?post_id={post_id}")),
			move |reply, _| {
				if !reply.ok() {
					return None;
				}
				let comments = reply.json_value().unwrap_or(Value::Null);
				render(&post, &comments)
			},
		)
	})
}

fn render(post_data: &Value, comments_data: &Value) -> Option<Action> {
	let view = post_data.get("post_view")?;
	let post = view.get("post")?;
	let title = str_of(post, "name")?;
	let counts = view.get("counts");
	let comments = arr_of(comments_data, "comments");
	let mut md = Md::new(title);
	md.fmt(format_args!(
		"**Community:** {} · **Author:** {} · **Score:** {} · **Comments:** {}\n",
		actor(view.get("community")?, true),
		actor(view.get("creator")?, false),
		counts.and_then(|c| i64_of(c, "score")).unwrap_or(0),
		counts
			.and_then(|c| u64_of(c, "comments"))
			.unwrap_or(comments.len() as u64),
	))
	.kv("Link", str_of(post, "url"))
	.nl();
	if let Some(body) = str_of(post, "body") {
		md.fmt(format_args!("---\n\n{body}\n\n"));
	}
	if !comments.is_empty() {
		let ids: Vec<_> = comments
			.iter()
			.filter_map(|v| u64_of(v.get("comment")?, "id"))
			.collect();
		let mut buf = String::new();
		write_thread(&mut buf, comments, &ids, 0, 0);
		if !buf.is_empty() {
			md.fmt(format_args!("---\n\n## Comments\n\n{buf}\n"));
		}
	}
	md.done("lemmy-api", title, "Fetched via Lemmy API")
}

fn write_thread(out: &mut String, comments: &[Value], ids: &[u64], parent: u64, depth: usize) {
	use std::fmt::Write as _;
	let indent = "  ".repeat(depth);
	for view in comments {
		let Some(c) = view.get("comment") else {
			continue;
		};
		let pid = u64_of(c, "parent_id")
			.filter(|id| ids.contains(id))
			.unwrap_or(0);
		if pid != parent {
			continue;
		}
		let author = view
			.get("creator")
			.filter(|cr| str_of(cr, "name").is_some())
			.map_or_else(|| "unknown".to_owned(), |cr| actor(cr, false));
		let score = view
			.get("counts")
			.and_then(|ct| i64_of(ct, "score"))
			.unwrap_or(0);
		let _ = writeln!(out, "{indent}- **{author}** · {score} points");
		for line in c["content"].as_str().unwrap_or_default().trim().lines() {
			let _ = writeln!(out, "{indent}  {line}");
		}
		write_thread(out, comments, ids, u64_of(c, "id").unwrap_or(u64::MAX), depth + 1);
		out.push('\n');
	}
}

fn actor(val: &Value, community: bool) -> String {
	let name = str_of(val, "name").unwrap_or("undefined");
	let host =
		str_of(val, "actor_id").and_then(|a| Url::parse(a).ok()?.host_str().map(str::to_owned));
	match (community, host) {
		(true, Some(h)) => format!("!{name}@{h}"),
		(true, None) => format!("!{name}"),
		(false, Some(h)) => format!("@{name}@{h}"),
		(false, None) => name.to_owned(),
	}
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn post_data() -> Value {
		json!({ "post_view": {
			"post": { "id": 123, "name": "Hello Lemmy", "body": "Post body", "url": "https://example.test/x" },
			"creator": { "name": "alice", "actor_id": "https://lemmy.ml/u/alice" },
			"community": { "name": "rust", "actor_id": "https://lemmy.ml/c/rust" },
			"counts": { "score": 42, "comments": 2 }
		} })
	}

	fn comments() -> Value {
		json!({ "comments": [
			{
				"comment": { "id": 1, "content": "Top level", "path": "0.1", "parent_id": null, "post_id": 123 },
				"creator": { "name": "alice", "actor_id": "https://lemmy.ml/u/alice" }, "counts": { "score": 5 }
			},
			{
				"comment": { "id": 2, "content": "  A reply  ", "parent_id": 1 },
				"creator": { "name": "bob", "actor_id": "https://other.test/u/bob" }, "counts": { "score": -1 }
			},
			{
				"comment": { "id": 3, "content": "orphan", "parent_id": 99 },
				"creator": null, "counts": {}
			}
		] })
	}

	#[test]
	fn a_post_renders_with_its_threaded_comments() {
		let mut requests = Vec::new();
		let done = run("https://lemmy.ml/post/123", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/comment/list") {
				Fetched::json(&comments())
			} else {
				Fetched::json(&post_data())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://lemmy.ml/api/v3/post?id=123",
			"https://lemmy.ml/api/v3/comment/list?post_id=123"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("lemmy-api", Some("Hello Lemmy")));
		let md = &done.markdown;
		assert!(md.starts_with("# Hello Lemmy\n\n"));
		assert!(md.contains(
			"**Community:** !rust@lemmy.ml · **Author:** @alice@lemmy.ml · **Score:** 42 · \
			 **Comments:** 2\n"
		));
		assert!(md.contains("**Link:** https://example.test/x\n\n---\n\nPost body\n\n"));
		assert!(md.contains("## Comments\n\n- **@alice@lemmy.ml** · 5 points\n  Top level\n"));
		assert!(md.contains("  - **@bob@other.test** · -1 points\n    A reply\n"));
		assert!(md.contains("- **unknown** · 0 points\n  orphan\n"));
	}

	#[test]
	fn a_comment_url_resolves_the_post_and_a_broken_list_is_tolerated() {
		let mut requests = Vec::new();
		let done = run("https://lemmy.ml/comment/7", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/comment?id=") {
				Fetched::json(&json!({ "comment_view": { "comment": { "id": 7, "post_id": 55 } } }))
			} else if request.url.contains("/comment/list") {
				Fetched::text("text/html", "<html>not the API</html>")
			} else {
				Fetched::json(&post_data())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://lemmy.ml/api/v3/comment?id=7",
			"https://lemmy.ml/api/v3/post?id=55",
			"https://lemmy.ml/api/v3/comment/list?post_id=55"
		]);
		assert!(done.markdown.contains("# Hello Lemmy"));
		assert!(!done.markdown.contains("## Comments"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://lemmy.ml/community/rust", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://lemmy.ml/post/123", |_| Fetched::status(404)), None);
	}
}
