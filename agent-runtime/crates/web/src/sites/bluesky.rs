//! Bluesky (`bsky.app/profile/<handle>[/post/<rkey>]`): profile stats, or a
//! post with its parent and replies, from the public AT Protocol API. A post
//! needs two requests: the handle is resolved to a DID, then the thread is
//! read.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, count_str, fetch_json, host_segs},
	segment, str_of, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "bluesky", open };

const API: &str = "https://public.api.bsky.app/xrpc";
const METHOD: &str = "bluesky-api";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let parts = host_segs(url, &["bsky.app", "www.bsky.app"])?;
	let ["profile", handle, rest @ ..] = parts.as_slice() else {
		return None;
	};
	if let ["post", rkey, ..] = rest {
		return thread(handle, rkey);
	}
	profile(handle)
}

fn actor_url(handle: &str) -> String {
	format!("{API}/app.bsky.actor.getProfile?actor={}", segment(handle))
}

fn profile(handle: &str) -> Option<Action> {
	fetch_json(actor_url(handle), move |p, _| {
		let name = str_of(&p, "displayName")
			.or_else(|| str_of(&p, "handle"))
			.unwrap_or("Bluesky");
		let mut md = Md::new(name);
		md.fmt(format_args!("**@{}**\n\n", str_of(&p, "handle").unwrap_or_default()))
			.desc(str_of(&p, "description"))
			.raw("---\n\n")
			.fmt(format_args!(
				"- **Followers:** {}\n- **Following:** {}\n- **Posts:** {}\n",
				count_str(&p, "followersCount"),
				count_str(&p, "followsCount"),
				count_str(&p, "postsCount")
			));
		if let Some(created) = str_of(&p, "createdAt") {
			md.fmt(format_args!("- **Joined:** {}\n", fmt_date(created, true)));
		}
		md.fmt(format_args!("\n**DID:** `{}`\n", str_of(&p, "did").unwrap_or_default()));
		md.done(METHOD, name, "Fetched via AT Protocol API")
	})
}

fn thread(handle: &str, rkey: &str) -> Option<Action> {
	let rkey = rkey.to_owned();
	fetch_json(actor_url(handle), move |actor, _| {
		let at_uri = format!("at://{}/app.bsky.feed.post/{rkey}", str_of(&actor, "did")?);
		let url = format!(
			"{API}/app.bsky.feed.getPostThread?uri={}&depth=6&parentHeight=3",
			segment(&at_uri)
		);
		fetch_json(url, move |data, _| {
			let t = data.get("thread")?;
			let mut md = Md::new("Bluesky Post");
			if let Some(parent) = t.get("parent").and_then(|p| p.get("post")) {
				md.raw("**Replying to:**\n");
				write_post(&mut md, parent, true);
				md.raw("\n---\n\n");
			}
			write_post(&mut md, t.get("post")?, false);
			let replies = arr_of(t, "replies");
			if !replies.is_empty() {
				md.raw("\n---\n\n## Replies\n\n");
				for r in replies.iter().filter_map(|r| r.get("post")).take(10) {
					write_post(&mut md, r, false);
					md.raw("\n---\n\n");
				}
			}
			md.done(METHOD, "Bluesky Post", format!("AT URI: {at_uri}"))
		})
	})
}

fn write_post(md: &mut Md, post: &Value, quote: bool) {
	let author = post.get("author");
	let handle = author.and_then(|a| str_of(a, "handle")).unwrap_or_default();
	let name = author
		.and_then(|a| str_of(a, "displayName"))
		.unwrap_or(handle);
	let record = post.get("record");
	let date = record
		.and_then(|r| str_of(r, "createdAt"))
		.map_or_else(String::new, |s| fmt_date(s, false));
	let text = record.and_then(|r| str_of(r, "text")).unwrap_or_default();
	if quote {
		md.fmt(format_args!("> **{name}** (@{handle}) - {date}\n>\n"));
		write_quoted(md, text);
	} else {
		md.fmt(format_args!("**{name}** (@{handle})\n*{date}*\n\n{text}\n"));
	}
	if let Some(embed) = post.get("embed") {
		match str_of(embed, "$type") {
			Some("app.bsky.embed.external#view") => {
				if let Some(ext) = embed.get("external") {
					let uri = str_of(ext, "uri").unwrap_or_default();
					md.fmt(format_args!("\n📎 [{}]({uri})", str_of(ext, "title").unwrap_or(uri)));
					if let Some(d) = str_of(ext, "description") {
						md.fmt(format_args!("\n*{d}*"));
					}
					md.nl();
				}
			},
			Some("app.bsky.embed.images#view") => {
				if let Some(imgs) = embed.get("images").and_then(Value::as_array) {
					md.fmt(format_args!("\n🖼️ {} image(s)", imgs.len()));
					for img in imgs {
						if let Some(alt) = str_of(img, "alt") {
							md.fmt(format_args!("\n- Alt: \"{alt}\""));
						}
					}
					md.nl();
				}
			},
			Some("app.bsky.embed.record#view" | "app.bsky.embed.recordWithMedia#view") => {
				if let Some(rec) = embed.get("record")
					&& let (Some(qt), Some(a)) =
						(rec.get("value").and_then(|v| str_of(v, "text")), rec.get("author"))
				{
					let h = str_of(a, "handle").unwrap_or_default();
					md.fmt(format_args!(
						"\n**Quoted post:**\n> **{}** (@{h})\n",
						str_of(a, "displayName").unwrap_or(h)
					));
					write_quoted(md, qt);
				}
			},
			_ => {},
		}
	}
	if !quote {
		let stats: Vec<String> =
			[("likeCount", "❤️"), ("repostCount", "🔁"), ("replyCount", "💬"), ("quoteCount", "📝")]
				.into_iter()
				.filter_map(|(k, icon)| {
					Some(format!("{icon} {}", format_number(u64_of(post, k).filter(|&c| c > 0)? as f64)))
				})
				.collect();
		if !stats.is_empty() {
			md.fmt(format_args!("\n{}\n", stats.join(" • ")));
		}
	}
}

fn write_quoted(md: &mut Md, text: &str) {
	for (i, line) in text.lines().enumerate() {
		if i > 0 {
			md.nl();
		}
		md.fmt(format_args!("> {line}"));
	}
	md.nl();
}

const MONTHS: [(&str, &str); 12] = [
	("Jan", "January"),
	("Feb", "February"),
	("Mar", "March"),
	("Apr", "April"),
	("May", "May"),
	("Jun", "June"),
	("Jul", "July"),
	("Aug", "August"),
	("Sep", "September"),
	("Oct", "October"),
	("Nov", "November"),
	("Dec", "December"),
];

fn fmt_date(text: &str, long: bool) -> String {
	let num = |a, b| text.get(a..b)?.parse::<i64>().ok();
	let (Some(y), Some(m), Some(d)) =
		(num(0, 4), num(5, 7).filter(|m| (1..=12).contains(m)), num(8, 10))
	else {
		return String::new();
	};
	let (short, full) = MONTHS[(m - 1) as usize];
	if long {
		return if num(11, 13).is_some() && num(14, 16).is_some() {
			format!("{full} {d}, {y}")
		} else {
			String::new()
		};
	}
	let (Some(h), Some(min)) = (num(11, 13), num(14, 16)) else {
		return String::new();
	};
	let (h12, ap) = (if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" });
	format!("{short} {d}, {y}, {h12:02}:{min:02} {ap}")
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn profile() -> serde_json::Value {
		json!({
			"did": "did:plc:z72i7hdynmk6r22z27h6tvur", "handle": "bsky.app", "displayName": "Bluesky",
			"description": "The social network for the open web.", "followersCount": 1_234_567,
			"followsCount": 42, "postsCount": 3456, "createdAt": "2023-03-01T20:30:00.000Z"
		})
	}

	fn thread() -> serde_json::Value {
		json!({ "thread": {
			"$type": "app.bsky.feed.defs#threadViewPost",
			"post": {
				"uri": "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.post/3k", "cid": "bafy",
				"author": { "did": "did:plc:z72i7hdynmk6r22z27h6tvur", "handle": "bsky.app", "displayName": "Bluesky" },
				"record": { "text": "Hello world\nSecond line", "createdAt": "2026-11-25T15:04:05.000Z" },
				"likeCount": 1500, "repostCount": 12, "replyCount": 0, "quoteCount": 3,
				"embed": {
					"$type": "app.bsky.embed.external#view",
					"external": { "uri": "https://bsky.social", "title": "Bluesky", "description": "The app" }
				}
			},
			"parent": { "post": {
				"author": { "handle": "alice.test", "displayName": "Alice" },
				"record": { "text": "Original post", "createdAt": "2026-11-25T14:00:00.000Z" }
			} },
			"replies": [
				{ "post": { "author": { "handle": "bob.test" }, "record": { "text": "Nice", "createdAt": "2026-11-25T15:10:00.000Z" } } },
				{ "$type": "app.bsky.feed.defs#notFoundPost" }
			]
		} })
	}

	#[test]
	fn a_profile_reads_one_get_profile_request() {
		let mut requests = Vec::new();
		let done = run("https://bsky.app/profile/bsky.app", |request| {
			requests.push(request.url.clone());
			Fetched::json(&profile())
		})
		.unwrap();
		assert_eq!(requests, [
			"https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile?actor=bsky.app"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("bluesky-api", Some("Bluesky")));
		assert_eq!(done.notes, ["Fetched via AT Protocol API"]);
		assert!(done.markdown.starts_with(
			"# Bluesky\n\n**@bsky.app**\n\nThe social network for the open web.\n\n---\n\n- \
			 **Followers:** 1.2M\n- **Following:** 42\n- **Posts:** 3.5K\n- **Joined:** March 1, \
			 2023\n\n**DID:** `did:plc:z72i7hdynmk6r22z27h6tvur`\n"
		));
	}

	#[test]
	fn a_post_resolves_the_handle_then_reads_the_thread() {
		let mut requests = Vec::new();
		let done = run("https://bsky.app/profile/bsky.app/post/3k", |request| {
			requests.push(request.url.clone());
			if request.url.contains("getProfile") {
				Fetched::json(&profile())
			} else {
				Fetched::json(&thread())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile?actor=bsky.app",
			"https://public.api.bsky.app/xrpc/app.bsky.feed.getPostThread?uri=at%3A%2F%2Fdid%3Aplc%3Az72i7hdynmk6r22z27h6tvur%2Fapp.bsky.feed.post%2F3k&depth=6&parentHeight=3"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("bluesky-api", Some("Bluesky Post")));
		assert_eq!(done.notes, [
			"AT URI: at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.post/3k"
		]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Bluesky Post\n\n**Replying to:**\n> **Alice** (@alice.test) - Nov 25, 2026, 02:00 \
			 PM\n>\n> Original post\n\n---\n\n"
		));
		assert!(md.contains("**Bluesky** (@bsky.app)\n*Nov 25, 2026, 03:04 PM*\n\nHello world\nSecond line\n\n📎 [Bluesky](https://bsky.social)\n*The app*\n\n❤️ 1.5K • 🔁 12 • 📝 3\n"));
		assert!(
			md.contains("## Replies\n\n**bob.test** (@bob.test)\n*Nov 25, 2026, 03:10 PM*\n\nNice\n")
		);
		assert!(!md.contains("notFoundPost"));
		assert!(!md.contains("💬"));
	}

	#[test]
	fn a_quoted_post_renders_inside_a_post() {
		let quoted = json!({ "thread": { "post": {
			"author": { "handle": "bsky.app" }, "record": { "text": "Look", "createdAt": "2026-11-25T15:04:05Z" },
			"embed": { "$type": "app.bsky.embed.recordWithMedia#view", "record": {
				"author": { "handle": "carol.test", "displayName": "Carol" },
				"value": { "text": "Quoted\nbody" } } }
		} } });
		let done = run("https://bsky.app/profile/bsky.app/post/3k", |request| {
			if request.url.contains("getProfile") {
				Fetched::json(&profile())
			} else {
				Fetched::json(&quoted)
			}
		})
		.unwrap();
		assert!(done.markdown.contains(
			"**bsky.app** (@bsky.app)\n*Nov 25, 2026, 03:04 PM*\n\nLook\n\n**Quoted post:**\n> \
			 **Carol** (@carol.test)\n> Quoted\n> body\n"
		));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://bsky.app/about", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://example.test/profile/bsky.app", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://bsky.app/profile/bsky.app", |_| Fetched::status(500)), None);
		assert_eq!(
			run("https://bsky.app/profile/bsky.app/post/3k", |request| {
				if request.url.contains("getProfile") {
					Fetched::json(&profile())
				} else {
					Fetched::status(404)
				}
			}),
			None
		);
	}
}
