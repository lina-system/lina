//! dev.to (`dev.to`): tag listings, user profiles and articles from the dev.to
//! API, so an article shows its Markdown body rather than the page chrome.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, fetch, format_number,
	helpers::{Md, host_segs},
	html_to_markdown, iso_date, segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "dev.to", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["dev.to"])?;
	match segs.as_slice() {
		["t", tag, ..] => listing_req(
			format!("https://dev.to/api/articles?tag={}&per_page=20", segment(tag)),
			format!("dev.to/t/{tag}"),
			false,
		),
		[user] => listing_req(
			format!("https://dev.to/api/articles?username={}&per_page=20", segment(user)),
			format!("dev.to/{user}"),
			true,
		),
		[user, slug, ..] => {
			let user = (*user).to_owned();
			let api = format!("https://dev.to/api/articles/{}/{}", segment(&user), segment(slug));
			fetch(Fetch::get(api), move |reply, _| {
				let a = reply.json_value()?;
				let title = str_of(&a, "title")?;
				article_md(&a, title, &user).done("devto", title, "Fetched via dev.to API")
			})
		},
		_ => None,
	}
}

fn listing_req(api: String, title: String, profile: bool) -> Option<Action> {
	fetch(Fetch::get(api), move |reply, _| {
		let data = reply.json_value()?;
		let articles = data.as_array().filter(|a| !a.is_empty())?;
		let mut md = Md::new(&title);
		md.fmt(format_args!("## Recent Articles ({})\n\n", articles.len()));
		for a in articles {
			md.fmt(format_args!("### {}\n\n", str_of(a, "title").unwrap_or("(untitled)")));
			let mins = u64_of(a, "reading_time_minutes").filter(|m| *m > 0);
			let rx = u64_of(a, "positive_reactions_count")
				.or_else(|| u64_of(a, "public_reactions_count"))
				.unwrap_or(0);
			if profile {
				if let Some(m) = mins {
					md.fmt(format_args!("{m} min read"));
				}
			} else {
				let u = a.get("user");
				md.fmt(format_args!(
					"by **{}** (@{})",
					u.and_then(|u| str_of(u, "name")).unwrap_or("Unknown"),
					u.and_then(|u| str_of(u, "username")).unwrap_or("unknown"),
				));
				if let Some(m) = mins {
					md.fmt(format_args!(" · {m} min read"));
				}
			}
			if rx > 0 {
				md.fmt(format_args!(" · {} reactions", format_number(rx as f64)));
			}
			md.fmt(format_args!("\n*{}*\n", published(a)));
			let tags = tags_of(a);
			if !tags.is_empty() {
				md.fmt(format_args!("Tags: {}\n", tags.join(", ")));
			}
			if let Some(d) = str_of(a, "description") {
				md.fmt(format_args!("\n{d}\n"));
			}
			md.raw("\n---\n\n");
		}
		md.done("devto", title, "Fetched via dev.to API")
	})
}

fn tags_of(a: &Value) -> Vec<String> {
	let key = if a.get("tag_list").is_some_and(Value::is_array) {
		"tag_list"
	} else {
		"tags"
	};
	arr_of(a, key)
		.iter()
		.filter_map(Value::as_str)
		.map(|t| format!("#{t}"))
		.collect()
}

fn published(a: &Value) -> &str {
	str_of(a, "published_at")
		.or_else(|| str_of(a, "published_timestamp"))
		.and_then(iso_date)
		.unwrap_or_default()
}

fn article_md(a: &Value, title: &str, user: &str) -> Md {
	let u = a.get("user");
	let rx = u64_of(a, "positive_reactions_count")
		.or_else(|| u64_of(a, "public_reactions_count"))
		.unwrap_or(0);
	let mut md = Md::new(title);
	md.kv_req(
		"Author",
		format_args!(
			"{} (@{})",
			u.and_then(|u| str_of(u, "name")).unwrap_or("Unknown"),
			u.and_then(|u| str_of(u, "username")).unwrap_or(user)
		),
	)
	.kv_req("Published", published(a))
	.kv(
		"Reading time",
		u64_of(a, "reading_time_minutes")
			.filter(|m| *m > 0)
			.map(|m| format!("{m} min")),
	)
	.kv("Reactions", (rx > 0).then(|| format_number(rx as f64)))
	.kv(
		"Comments",
		u64_of(a, "comments_count")
			.filter(|c| *c > 0)
			.map(|c| format_number(c as f64)),
	)
	.list_kv("Tags", &tags_of(a))
	.raw("\n---\n\n");
	let body = a["body_markdown"]
		.as_str()
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
		.or_else(|| {
			a["body_html"]
				.as_str()
				.filter(|s| !s.is_empty())
				.map(|h| html_to_markdown(h, None))
		});
	if let Some(b) = body {
		md.raw(&b);
	}
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_tag_page_lists_the_newest_articles() {
		let articles = json!([
			{
				"title": "Rust in 2026", "description": "A look ahead.",
				"tag_list": ["rust", "webdev"], "reading_time_minutes": 5,
				"positive_reactions_count": 1234, "published_at": "2026-01-02T03:04:05Z",
				"user": { "name": "Ana", "username": "ana" }
			},
			{ "title": "Old post", "tags": ["rust"], "published_timestamp": "2025-02-03T00:00:00Z" }
		]);
		let mut requests = Vec::new();
		let done = run("https://dev.to/t/rust/top/week", |request| {
			requests.push(request.url.clone());
			Fetched::json(&articles)
		})
		.unwrap();
		assert_eq!(requests, ["https://dev.to/api/articles?tag=rust&per_page=20"]);
		assert_eq!((done.method, done.title.as_deref()), ("devto", Some("dev.to/t/rust")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# dev.to/t/rust\n\n## Recent Articles (2)\n\n### Rust in 2026\n\nby **Ana** (@ana) · 5 \
			 min read · 1.2K reactions\n*2026-01-02*\nTags: #rust, #webdev\n\nA look ahead.\n\n---\n"
		));
		assert!(
			md.contains("### Old post\n\nby **Unknown** (@unknown)\n*2025-02-03*\nTags: #rust\n")
		);
	}

	#[test]
	fn a_user_profile_drops_the_author_line() {
		let done = run("https://dev.to/ben", |_| {
			Fetched::json(&json!([{ "title": "Hello", "reading_time_minutes": 3, "positive_reactions_count": 0, "published_at": "2024-05-06T00:00:00Z", "tag_list": [] }]))
		})
		.unwrap();
		assert!(done.markdown.starts_with(
			"# dev.to/ben\n\n## Recent Articles (1)\n\n### Hello\n\n3 min read\n*2024-05-06*\n"
		));
		assert!(!done.markdown.contains("by **"));
	}

	#[test]
	fn an_article_prefers_its_markdown_body() {
		let article = json!({
			"title": "Async Rust", "tag_list": ["rust"], "reading_time_minutes": 7,
			"public_reactions_count": 42, "comments_count": 3, "published_at": "2024-06-07T00:00:00Z",
			"user": { "name": "Ben", "username": "ben" },
			"body_markdown": "# Body\n\nText.", "body_html": "<p>ignored</p>"
		});
		let mut requests = Vec::new();
		let done = run("https://dev.to/ben/async-rust-1abc", |request| {
			requests.push(request.url.clone());
			Fetched::json(&article)
		})
		.unwrap();
		assert_eq!(requests, ["https://dev.to/api/articles/ben/async-rust-1abc"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Async Rust\n\n**Author:** Ben (@ben)\n**Published:** 2024-06-07\n**Reading time:** 7 \
			 min\n**Reactions:** 42\n**Comments:** 3\n**Tags:** #rust\n\n---\n\n# Body\n\nText."
		));
		assert!(!md.contains("ignored"));
	}

	#[test]
	fn other_hosts_and_api_failures_fall_through() {
		assert_eq!(run("https://example.test/ben", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://dev.to/t/rust", |_| Fetched::json(&json!([]))), None);
		assert_eq!(run("https://dev.to/ben/post", |_| Fetched::status(404)), None);
	}
}
