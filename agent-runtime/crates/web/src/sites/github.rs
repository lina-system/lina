//! GitHub repository pages, files, commits, issues, pull requests and workflow
//! runs.

mod actions;
mod commit;
mod issues;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, arr_of, fetch,
	helpers::{Md, is_digits},
	segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "github", open };

struct Repo<'a> {
	owner: &'a str,
	name:  &'a str,
}

impl Repo<'_> {
	fn endpoint(&self) -> String {
		format!("/repos/{}/{}", self.owner, self.name)
	}

	fn raw_root(&self) -> String {
		format!("https://raw.githubusercontent.com/{}/{}", self.owner, self.name)
	}
}

fn open(url: &Url, context: &Context) -> Option<Action> {
	if url.host_str()? != "github.com" {
		return None;
	}
	let mut parts = url.path_segments()?.filter(|p| !p.is_empty());
	let repo = Repo { owner: parts.next()?, name: parts.next()? };
	match parts.next() {
		None => repository(context, repo.endpoint()),
		Some("blob") => {
			let reference = parts.next()?;
			let file =
				format!("{}/{reference}/{}", repo.raw_root(), parts.collect::<Vec<_>>().join("/"));
			fetch(Fetch::get(file.clone()), move |reply, _| {
				let mut done = Done::new(reply.body_text()?, "github-raw")
					.url(file.clone())
					.note(format!("Fetched raw: {file}"));
				done.truncated = reply.truncated;
				done.finish()
			})
		},
		Some("tree") => tree(context, repo, parts.next(), parts.collect::<Vec<_>>().join("/")),
		Some("commit") => commit::read(context, repo, parts.next()?),
		Some(sec @ ("issues" | "pull")) => {
			let pull = sec == "pull";
			match number(parts.next()) {
				Some(n) => issues::read(context, repo, n, pull),
				None => issues::list(context, repo, url, pull),
			}
		},
		Some("pulls") => issues::list(context, repo, url, true),
		Some("actions") if parts.next() == Some("runs") => {
			let run = number(parts.next())?;
			if matches!(parts.next(), Some("job" | "jobs"))
				&& let Some(job) = number(parts.next())
			{
				actions::job(context, repo, run, job)
			} else {
				actions::run(context, repo, run)
			}
		},
		_ => None,
	}
}

fn number(part: Option<&str>) -> Option<u64> {
	part.filter(|p| is_digits(p))?.parse().ok()
}

fn api(context: &Context, endpoint: impl std::fmt::Display) -> Fetch {
	Fetch::get(format!("https://api.github.com{endpoint}"))
		.header("Accept", "application/vnd.github.v3+json")
		.bearer(context.credential("github"))
}

fn api_done(md: String, method: &'static str) -> Done {
	Done::new(md, method).note("Fetched via GitHub API")
}

fn login(data: &Value) -> &str {
	str_of(&data["user"], "login").unwrap_or("ghost")
}

fn repository(context: &Context, endpoint: String) -> Option<Action> {
	fetch(api(context, &endpoint), move |reply, ctx| {
		let repo = reply.json_value()?;
		let mut md = Md::new(str_of(&repo, "full_name")?);
		md.desc(str_of(&repo, "description")).fmt(format_args!(
			"Stars: {} · Forks: {} · Issues: {}\n",
			u64_of(&repo, "stargazers_count").unwrap_or(0),
			u64_of(&repo, "forks_count").unwrap_or(0),
			u64_of(&repo, "open_issues_count").unwrap_or(0)
		));
		if let Some(lang) = str_of(&repo, "language") {
			md.fmt(format_args!("Language: {lang}\n"));
		}
		if let Some(lic) = str_of(&repo["license"], "name") {
			md.fmt(format_args!("License: {lic}\n"));
		}
		md.raw("\n---\n\n");
		fetch(api(ctx, format_args!("{endpoint}/git/trees/HEAD?recursive=1")), move |reply, ctx| {
			if let Some(tree) = reply
				.json_value()
				.and_then(|d| d["tree"].as_array().cloned())
			{
				md.raw("## Files\n\n```\n");
				for item in tree.iter().take(100) {
					let pfx = if item["type"] == "tree" {
						"[dir] "
					} else {
						"      "
					};
					md.fmt(format_args!("{pfx}{}\n", str_of(item, "path").unwrap_or_default()));
				}
				if tree.len() > 100 {
					md.fmt(format_args!("[…{} files elided…]\n", tree.len() - 100));
				}
				md.raw("```\n\n");
			}
			fetch(api(ctx, format_args!("{endpoint}/readme")), move |reply, _| {
				if let Some(mut readme) = reply.json_value()
					&& readme["encoding"] == "base64"
					&& let Some(Value::String(mut content)) = readme.get_mut("content").map(Value::take)
				{
					// GitHub wraps base64 at 60 characters per line.
					content.retain(|c| !c.is_ascii_whitespace());
					if let Ok(decoded) = STANDARD.decode(content) {
						md.fmt(format_args!("## README\n\n{}", String::from_utf8_lossy(&decoded)));
					}
				}
				api_done(md.finish(), "github-repo").finish()
			})
		})
	})
}

fn tree(
	context: &Context,
	repo: Repo<'_>,
	reference: Option<&str>,
	path: String,
) -> Option<Action> {
	let (endpoint, raw_root, reference) =
		(repo.endpoint(), repo.raw_root(), reference.map(str::to_owned));
	fetch(api(context, &endpoint), move |reply, ctx| {
		let repo = reply.json_value()?;
		let name = str_of(&repo, "full_name")?.to_owned();
		let reference = reference.or_else(|| str_of(&repo, "default_branch").map(str::to_owned))?;
		Tree { endpoint, raw_root, name, reference, path, offset: 0 }.contents(ctx)
	})
}

struct Tree {
	endpoint:  String,
	raw_root:  String,
	name:      String,
	reference: String,
	path:      String,
	offset:    usize,
}

impl Tree {
	fn contents(mut self, context: &Context) -> Option<Action> {
		let path = &self.path[self.offset..];
		let req = api(
			context,
			format_args!("{}/contents/{path}?ref={}", self.endpoint, segment(&self.reference)),
		);
		fetch(req, move |reply, ctx| {
			let path = &self.path[self.offset..];
			if reply.status == 404 && !path.is_empty() {
				// Branch slashes are indistinguishable from directory separators in
				// web URLs.
				let end = path.find('/').unwrap_or(path.len());
				self.reference.push('/');
				self.reference.push_str(&path[..end]);
				self.offset += (end + 1).min(path.len());
				return self.contents(ctx);
			}
			let mut contents = reply.json_value()?;
			if contents.is_object() {
				return fetch(
					Fetch::get(format!("{}/{}/{path}", self.raw_root, self.reference)),
					|reply, _| {
						let mut done = api_done(reply.body_text()?, "github-tree");
						done.truncated = reply.truncated;
						done.finish()
					},
				);
			}
			let items = contents.as_array_mut()?;
			items.sort_unstable_by(|a, b| {
				(b["type"] == "dir")
					.cmp(&(a["type"] == "dir"))
					.then_with(|| {
						let (an, bn) =
							(str_of(a, "name").unwrap_or_default(), str_of(b, "name").unwrap_or_default());
						an.chars()
							.flat_map(char::to_lowercase)
							.cmp(bn.chars().flat_map(char::to_lowercase))
							.then_with(|| bn.cmp(an))
					})
			});
			let mut md = Md::new(format_args!(
				"{}/{}",
				self.name,
				if path.is_empty() { "(root)" } else { path }
			));
			md.fmt(format_args!("**Branch:** {}\n\n## Contents\n\n```\n", self.reference));
			let mut readme = None;
			for item in items {
				let name = str_of(item, "name")?;
				let is_dir = item["type"] == "dir";
				md.fmt(format_args!("{}{name}", if is_dir { "[dir] " } else { "      " }));
				if !is_dir && item["type"] == "file" {
					if let Some(sz) = u64_of(item, "size").filter(|&s| s > 0) {
						md.fmt(format_args!(" ({sz} bytes)"));
					}
					if readme.is_none() && name.eq_ignore_ascii_case("readme.md") {
						readme = Some(name);
					}
				}
				md.nl();
			}
			md.raw("```\n\n");
			let Some(readme) = readme else {
				return api_done(md.finish(), "github-tree").finish();
			};
			let sep = if path.is_empty() { "" } else { "/" };
			fetch(
				Fetch::get(format!("{}/{}/{path}{sep}{readme}", self.raw_root, self.reference)),
				move |reply, _| {
					let text = reply.body_text();
					if let Some(t) = text.as_deref() {
						md.fmt(format_args!("---\n\n## README\n\n{t}"));
					}
					let mut done = api_done(md.finish(), "github-tree");
					done.truncated = text.is_some() && reply.truncated;
					done.finish()
				},
			)
		})
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_tree_resolves_branch_slashes_but_declines_if_no_ref_can_list_it() {
		let url = "https://github.com/o/r/tree/feature/docs/guide";
		let done = run(url, |request| match request.url.as_str() {
			"https://api.github.com/repos/o/r" => {
				Fetched::json(&json!({"full_name": "o/r", "default_branch": "main"}))
			},
			"https://api.github.com/repos/o/r/contents/docs/guide?ref=feature" => Fetched::status(404),
			"https://api.github.com/repos/o/r/contents/guide?ref=feature%2Fdocs" => {
				Fetched::json(&json!([
					{"type": "file", "name": "README.md", "size": 20},
					{"type": "dir", "name": "samples", "size": 0},
				]))
			},
			"https://raw.githubusercontent.com/o/r/feature/docs/guide/README.md" => {
				assert!(
					request
						.headers
						.iter()
						.all(|(name, _)| name != "Authorization")
				);
				Fetched::text("text/plain", "# Guide\n\nThe directory README.")
			},
			url => panic!("unexpected request: {url}"),
		})
		.unwrap();
		assert_eq!(done.method, "github-tree");
		assert!(
			done
				.markdown
				.starts_with("# o/r/guide\n\n**Branch:** feature/docs")
		);
		assert!(
			done
				.markdown
				.contains("[dir] samples\n      README.md (20 bytes)")
		);
		assert!(done.markdown.contains("## README\n\n# Guide"));
		assert_eq!(
			run(url, |request| {
				if request.url.ends_with("/repos/o/r") {
					Fetched::json(&json!({"full_name": "o/r"}))
				} else {
					Fetched::status(404)
				}
			}),
			None,
		);
	}

	#[test]
	fn a_merged_pull_keeps_paginated_issue_comments_when_the_last_page_fails() {
		let mut pages = 0;
		let done = run("https://github.com/o/r/pull/7", |request| match request.url.as_str() {
			"https://api.github.com/repos/o/r/pulls/7" => {
				assert!(
					request
						.headers
						.iter()
						.any(|(name, value)| name == "Authorization" && value == "Bearer token")
				);
				Fetched::json(&json!({
					"title": "Improve docs", "number": 7, "state": "closed", "merged": true,
					"user": null, "body": "Fix links", "comments": 101,
					"labels": [{"name": "documentation"}], "created_at": "2025-01-01", "updated_at": "2025-01-02"
				}))
			},
			"https://api.github.com/repos/o/r/issues/7/comments?per_page=100&page=1" => {
				pages += 1;
				Fetched::json(&json!(vec![
					json!({"user": null, "created_at": "2025-01-02", "body": "Looks good"});
					100
				]))
			},
			"https://api.github.com/repos/o/r/issues/7/comments?per_page=100&page=2" => {
				pages += 1;
				Fetched::status(503)
			},
			url => panic!("unexpected request: {url}"),
		})
		.unwrap();
		assert_eq!(pages, 2);
		assert_eq!(done.method, "github-pr");
		assert!(done.markdown.contains("**#7** · merged · opened by @ghost"));
		assert!(done.markdown.contains("Labels: documentation"));
		assert!(
			done
				.markdown
				.contains("## Comments (100 of 101)\n\n### @ghost · 2025-01-02\n\nLooks good")
		);
	}

	#[test]
	fn a_workflow_job_uses_its_run_and_embeds_cleaned_logs_and_elapsed_steps() {
		let done = run("https://github.com/o/r/actions/runs/46/jobs/5", |request| match request.url.as_str() {
			"https://api.github.com/repos/o/r/actions/jobs/5" => Fetched::json(&json!({
				"id": 5, "run_id": 47, "name": "build | test", "status": "completed", "conclusion": "failure",
				"started_at": "2025-01-02T09:01:04Z", "completed_at": "2025-01-02T09:03:05Z",
				"steps": [{
					"number": 1, "name": "Run | lint", "status": "completed", "conclusion": "failure",
					"started_at": "2025-01-02T09:01:08Z", "completed_at": "2025-01-02T09:02:09Z"
				}]
			})),
			"https://api.github.com/repos/o/r/actions/runs/47" => Fetched::json(&json!({
				"run_number": 3, "run_attempt": 2, "name": "CI", "status": "completed", "conclusion": "failure",
				"created_at": "2025-01-02T09:00:00Z", "updated_at": "2025-01-02T09:03:05Z"
			})),
			"https://api.github.com/repos/o/r/actions/jobs/5/logs" => {
				let mut reply = Fetched::text("text/plain", "\u{feff}2025-01-02T09:02:09.146Z lint failed\nuntimed\n");
				reply.truncated = true;
				reply
			},
			url => panic!("unexpected request: {url}"),
		})
		.unwrap();
		assert_eq!(done.method, "github-actions-job");
		assert!(
			done
				.markdown
				.contains("**Run:** #3 (attempt 2) · completed (failure)")
		);
		assert!(
			done
				.markdown
				.contains("**Job:** build \\| test · completed (failure) · 02:01")
		);
		assert!(
			done
				.markdown
				.contains("| 1 | Run \\| lint | completed | failure | 01:01 |")
		);
		assert!(done.markdown.ends_with("## Logs\n\nlint failed\nuntimed\n"));
		assert!(done.truncated);
	}
}
