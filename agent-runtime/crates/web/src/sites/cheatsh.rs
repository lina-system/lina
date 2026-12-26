//! cheat.sh / cht.sh (`cheat.sh/<topic>` and its `cht.sh` alias): the
//! plain-text cheatsheet for a topic, wrapped in a fenced code block.

use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch,
	helpers::{Md, decode_lossy, host_is},
	segment,
};

pub const SITE: Site = Site { name: "cheat.sh", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["cheat.sh", "cht.sh"]) {
		return None;
	}
	let topic = url.path().strip_prefix('/').filter(|t| !t.is_empty())?;
	let display = decode_lossy(topic);
	let req =
		Fetch::get(format!("https://cheat.sh/{}?T", segment(topic))).header("Accept", "text/plain");
	fetch(req, move |reply, _| {
		let content = reply.body_text()?.trim().to_owned();
		if content.is_empty() {
			return None;
		}
		let lang = if has_code(&content) || display.contains('/') {
			display
				.split('/')
				.next()
				.filter(|p| !p.is_empty())
				.unwrap_or("bash")
		} else {
			""
		};
		let title = format!("cheat.sh/{display}");
		let mut md = Md::new(&title);
		md.fmt(format_args!("```{lang}\n{content}\n```\n")).done(
			"cheat.sh",
			title,
			"Fetched via cheat.sh",
		)
	})
}

fn has_code(content: &str) -> bool {
	const KW: [&str; 9] = ["if", "for", "while", "def", "func", "fn", "let", "const", "var"];
	content.lines().any(|l| {
		l.starts_with(['$', '#'])
			|| l.contains("()")
			|| l.contains("=>")
			|| KW.iter().any(|k| {
				l.trim_start()
					.strip_prefix(k)
					.is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
			})
	})
}

#[cfg(test)]
mod tests {
	use super::super::{Fetched, testing::run};

	#[test]
	fn a_topic_renders_the_cheatsheet_in_a_code_block() {
		let mut requests = Vec::new();
		let done = run("https://cheat.sh/curl", |request| {
			requests.push(request.url.clone());
			let accept = request
				.headers
				.iter()
				.find(|(name, _)| name.as_str() == "Accept");
			assert_eq!(accept.map(|(_, value)| value.as_str()), Some("text/plain"));
			Fetched::text("text/plain", "\n$ curl -s https://x.test\n  Fetch a URL.\n")
		})
		.unwrap();
		assert_eq!(requests, ["https://cheat.sh/curl?T"]);
		assert_eq!(done.method, "cheat.sh");
		assert_eq!(
			done.markdown,
			"# cheat.sh/curl\n\n```curl\n$ curl -s https://x.test\n  Fetch a URL.\n```\n"
		);
	}

	#[test]
	fn a_nested_topic_fences_with_its_language() {
		let done = run("https://cht.sh/go/slice", |request| {
			assert_eq!(request.url, "https://cheat.sh/go%2Fslice?T");
			Fetched::text("text/plain", "make([]T, 0, n) // an empty slice")
		})
		.unwrap();
		assert_eq!(
			done.markdown,
			"# cheat.sh/go/slice\n\n```go\nmake([]T, 0, n) // an empty slice\n```\n"
		);
	}

	#[test]
	fn other_hosts_empty_topics_and_failures_fall_through() {
		assert_eq!(run("https://example.com/curl", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://cheat.sh/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://cheat.sh/curl", |_| Fetched::status(500)), None);
		assert_eq!(run("https://cheat.sh/curl", |_| Fetched::text("text/plain", "  \n")), None);
	}
}
