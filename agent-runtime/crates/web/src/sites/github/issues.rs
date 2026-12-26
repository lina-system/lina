//! Issues, pull requests, and the web lists' search filters.

use std::fmt::Write as _;

use url::{Url, form_urlencoded};

use super::{
	super::helpers::{query_param, strip_prefix_icase},
	Action, Context, Repo, Value, api, api_done, arr_of, fetch, login, str_of, u64_of,
};

pub(super) fn read(context: &Context, repo: Repo<'_>, number: u64, pull: bool) -> Option<Action> {
	let endpoint = repo.endpoint();
	let (section, method) = if pull {
		("pulls", "github-pr")
	} else {
		("issues", "github-issue")
	};
	fetch(api(context, format_args!("{endpoint}/{section}/{number}")), move |reply, ctx| {
		let issue = reply.json_value()?;
		let number = u64_of(&issue, "number")?;
		let state = if pull && issue["merged"] == true {
			"merged"
		} else {
			str_of(&issue, "state")?
		};
		let mut md = format!(
			"# {}\n\n**#{number}** · {state} · opened by @{}\nCreated: {} · Updated: {}\n",
			str_of(&issue, "title")?,
			login(&issue),
			str_of(&issue, "created_at").unwrap_or_default(),
			str_of(&issue, "updated_at").unwrap_or_default()
		);
		write_labels(&mut md, &issue, "Labels: ", "\n");
		let body = issue["body"]
			.as_str()
			.filter(|s| !s.is_empty())
			.unwrap_or("*No description provided.*");
		let _ = write!(md, "\n---\n\n{body}\n\n---\n\n");
		let expected = u64_of(&issue, "comments").unwrap_or(0);
		if expected == 0 {
			return api_done(md, method).finish();
		}
		let heading_at = md.len();
		Comments { md, heading_at, endpoint, number, method, expected, rendered: 0, page: 1 }
			.read(ctx)
	})
}

struct Comments {
	md:         String,
	heading_at: usize,
	endpoint:   String,
	number:     u64,
	method:     &'static str,
	expected:   u64,
	rendered:   u64,
	page:       u64,
}

impl Comments {
	fn read(mut self, context: &Context) -> Option<Action> {
		let req = api(
			context,
			format_args!(
				"{}/issues/{}/comments?per_page=100&page={}",
				self.endpoint, self.number, self.page
			),
		);
		fetch(req, move |reply, ctx| {
			let data = reply.json_value();
			let list = data
				.as_ref()
				.and_then(Value::as_array)
				.map_or(&[][..], Vec::as_slice);
			for c in list {
				let _ = write!(
					self.md,
					"### @{} · {}\n\n{}\n\n---\n\n",
					login(c),
					str_of(c, "created_at").unwrap_or_default(),
					c["body"].as_str().unwrap_or_default()
				);
			}
			self.rendered += list.len() as u64;
			if list.len() >= 100 && self.rendered < self.expected {
				self.page += 1;
				return self.read(ctx);
			}
			if self.rendered != 0 {
				let heading = if self.rendered < self.expected {
					format!("## Comments ({} of {})\n\n", self.rendered, self.expected)
				} else {
					format!("## Comments ({})\n\n", self.rendered)
				};
				self.md.insert_str(self.heading_at, &heading);
			}
			api_done(self.md, self.method).finish()
		})
	}
}

fn write_labels(md: &mut String, data: &Value, prefix: &str, suffix: &str) {
	let labels: Vec<_> = arr_of(data, "labels")
		.iter()
		.filter_map(|l| str_of(l, "name"))
		.collect();
	if !labels.is_empty() {
		let _ = write!(md, "{prefix}{}{suffix}", labels.join(", "));
	}
}

pub(super) fn list(context: &Context, repo: Repo<'_>, url: &Url, pull: bool) -> Option<Action> {
	let raw = query_param(url, "q");
	let raw = raw
		.as_deref()
		.map(str::trim)
		.filter(|q| !q.is_empty())
		.unwrap_or("is:open");
	let page = query_param(url, "page")
		.and_then(|p| {
			let s = p.trim_start();
			let s = s.strip_prefix('+').unwrap_or(s);
			s[..s.bytes().take_while(u8::is_ascii_digit).count()]
				.parse::<u64>()
				.ok()
				.filter(|&n| n > 0)
		})
		.unwrap_or(1);
	let (query, sort) = search(&repo, raw, pull);
	let mut params = form_urlencoded::Serializer::new(String::new());
	params
		.append_pair("q", &query)
		.append_pair("per_page", "30")
		.append_pair("page", &page.to_string());
	if let Some((field, order)) = sort {
		params
			.append_pair("sort", &field.to_ascii_lowercase())
			.append_pair("order", order);
	}
	let name = if pull { "Pull requests" } else { "Issues" };
	let mut md = format!("# {}/{} - {name}: {query}\n\n", repo.owner, repo.name);
	fetch(api(context, format_args!("/search/issues?{}", params.finish())), move |reply, _| {
		let data = reply.json_value()?;
		if let Some(total) = data["total_count"].as_u64() {
			let _ = write!(md, "{total} result{}; page {page}\n\n", if total == 1 { "" } else { "s" });
		}
		for item in data["items"].as_array()? {
			let _ = write!(
				md,
				"- **#{}** ({}) {}",
				u64_of(item, "number")?,
				str_of(item, "state")?,
				str_of(item, "title")?
			);
			write_labels(&mut md, item, " [", "]");
			let _ = write!(
				md,
				"\n  by @{} · {} comments · {}\n\n",
				login(item),
				u64_of(item, "comments").unwrap_or(0),
				str_of(item, "created_at").unwrap_or_default()
			);
		}
		api_done(md, "github-issues").finish()
	})
}

fn search<'a>(
	repo: &Repo<'_>,
	raw: &'a str,
	pull: bool,
) -> (String, Option<(&'a str, &'static str)>) {
	let (mut sort, mut filtered, mut offset, mut consumed) = (None, String::new(), 0, 0);
	for part in raw.split_inclusive(char::is_whitespace) {
		let word = part.trim_end();
		if let Some(q) = sort_qualifier(word) {
			sort = Some(q);
			filtered.push_str(&raw[consumed..offset]);
			consumed = offset + word.len();
		}
		offset += part.len();
	}
	let filter = if sort.is_some() {
		filtered.push_str(&raw[consumed..]);
		filtered.trim()
	} else {
		raw
	};
	let (mut has_repo, mut has_kind) = (false, false);
	for word in filter.split_whitespace() {
		has_repo |= strip_prefix_icase(word, "repo:").is_some();
		has_kind |= strip_prefix_icase(word, "is:").is_some_and(|k| {
			["issue", "pr", "pull-request"]
				.iter()
				.any(|q| k.eq_ignore_ascii_case(q))
		});
	}
	let mut query = String::new();
	if !has_repo {
		let _ = write!(query, "repo:{}/{} ", repo.owner, repo.name);
	}
	if !has_kind {
		query.push_str(if pull { "is:pr" } else { "is:issue" });
		if !filter.is_empty() {
			query.push(' ');
		}
	}
	query.push_str(filter);
	(query, sort)
}

fn sort_qualifier(word: &str) -> Option<(&str, &'static str)> {
	let (field, order) = strip_prefix_icase(word, "sort:")?.rsplit_once('-')?;
	if field.is_empty()
		|| !field
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-'))
	{
		return None;
	}
	let order = if order.eq_ignore_ascii_case("asc") {
		"asc"
	} else if order.eq_ignore_ascii_case("desc") {
		"desc"
	} else {
		return None;
	};
	Some((field, order))
}
