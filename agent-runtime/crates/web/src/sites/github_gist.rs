//! GitHub Gists (`gist.github.com/<user>/<id>`): gist metadata and every file's
//! contents from one GitHub API request.

use url::Url;

use super::{Action, Context, Fetch, Site, fetch, helpers::Md, str_of};

pub const SITE: Site = Site { name: "github-gist", open };

fn open(url: &Url, ctx: &Context) -> Option<Action> {
	if url.host_str()? != "gist.github.com" {
		return None;
	}
	let id = url.path_segments()?.rfind(|p| !p.is_empty())?;
	if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
		return None;
	}
	let req = Fetch::get(format!("https://api.github.com/gists/{id}"))
		.header("Accept", "application/vnd.github.v3+json")
		.bearer(ctx.credential("github"));
	fetch(req, |reply, _| {
		let gist = reply.json_value()?;
		let files = gist.get("files")?.as_object()?;
		let owner = gist
			.get("owner")
			.and_then(|o| str_of(o, "login"))
			.unwrap_or("anonymous");
		let title = format!("Gist by {owner}");
		let mut md = Md::new(&title);
		md.desc(str_of(&gist, "description")).fmt(format_args!(
			"**Created:** {} · **Updated:** {}\n**Files:** {}\n\n",
			gist["created_at"].as_str().unwrap_or(""),
			gist["updated_at"].as_str().unwrap_or(""),
			files.len()
		));
		for f in files.values() {
			md.fmt(format_args!(
				"---\n\n## {}\n\n```{}\n{}\n```\n\n",
				f["filename"].as_str().unwrap_or(""),
				f["language"].as_str().unwrap_or("").to_ascii_lowercase(),
				f["content"].as_str().unwrap_or(""),
			));
		}
		md.done("github-gist", title, "Fetched via GitHub API")
	})
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn gist() -> Value {
		json!({
			"description": "A demo gist",
			"owner": { "login": "gaearon" },
			"created_at": "2016-11-03T19:47:57Z",
			"updated_at": "2016-11-03T19:50:00Z",
			"html_url": "https://gist.github.com/gaearon/edf814aeee85062bc9b9830aeaf27b88",
			"files": {
				"a.js": { "filename": "a.js", "language": "JavaScript", "size": 5, "content": "let a" },
				"README.md": { "filename": "README.md", "language": "Markdown", "size": 1, "content": "#" }
			}
		})
	}

	#[test]
	fn a_gist_renders_every_file_from_one_api_request() {
		let mut requests = Vec::new();
		let done =
			run("https://gist.github.com/gaearon/edf814aeee85062bc9b9830aeaf27b88", |request| {
				requests.push(request.url.clone());
				Fetched::json(&gist())
			})
			.unwrap();
		assert_eq!(requests, ["https://api.github.com/gists/edf814aeee85062bc9b9830aeaf27b88"]);
		assert_eq!((done.method, done.title.as_deref()), ("github-gist", Some("Gist by gaearon")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Gist by gaearon\n\nA demo gist\n\n**Created:** 2016-11-03T19:47:57Z · **Updated:** \
			 2016-11-03T19:50:00Z\n**Files:** 2\n\n"
		));
		assert!(md.contains("---\n\n## a.js\n\n```javascript\nlet a\n```\n\n"));
		assert!(md.contains("---\n\n## README.md\n\n```markdown\n#\n```\n\n"));
		assert_eq!(done.notes, ["Fetched via GitHub API"]);
	}

	#[test]
	fn a_short_url_without_owner_still_reads_the_gist() {
		let done = run("https://gist.github.com/edf814aeee85062bc9b9830aeaf27b88", |_| {
			Fetched::json(&json!({
				"owner": null,
				"created_at": null,
				"updated_at": null,
				"files": { "x": { "filename": "x", "content": "" } }
			}))
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("Gist by anonymous"));
		assert!(
			done
				.markdown
				.contains("**Created:**  · **Updated:** \n**Files:** 1\n")
		);
		assert!(done.markdown.ends_with("---\n\n## x\n\n```\n\n```\n\n"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://gist.github.com/", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://gist.github.com/invalid-gist-id!", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://github.com/gaearon", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://gist.github.com/edf814aeee85062bc9b9830aeaf27b88", |_| Fetched::status(404)),
			None
		);
	}
}
