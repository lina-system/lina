//! GitLab project pages, repository files and directories, issues, and merge
//! requests.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, f64_of, fetch, format_number,
	helpers::{Md, date_of, field_strs, flag, host_segs, leading_int},
	html_to_markdown, segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "gitlab", open };

const PROJECTS: &str = "https://gitlab.com/api/v4/projects";

enum Route {
	Blob { reference: String, path: String },
	Tree { reference: String, path: String },
	Discussion { id: i64, merge_request: bool },
}

fn open(url: &Url, context: &Context) -> Option<Action> {
	let parts = host_segs(url, &["gitlab.com"])?;
	let [ns, project, rest @ ..] = parts.as_slice() else {
		return None;
	};
	let route = match rest {
		[] => None,
		["-", kind @ ("blob" | "tree"), reference, sub @ ..] => {
			let path = sub.join("/");
			match *kind {
				"tree" => Some(Route::Tree { reference: (*reference).to_owned(), path }),
				_ if !path.is_empty() => Some(Route::Blob { reference: (*reference).to_owned(), path }),
				_ => return None,
			}
		},
		["-", kind @ ("issues" | "merge_requests"), arg] => Some(Route::Discussion {
			id:            leading_int(arg)?,
			merge_request: *kind == "merge_requests",
		}),
		_ => return None,
	};
	let endpoint = format!("{PROJECTS}/{}%2F{}", segment(ns), segment(project));
	fetch(api(endpoint, context).accept_json(), move |reply, ctx| {
		let proj = reply.json_value()?;
		match route {
			Some(r) => repository_page(r, u64_of(&proj, "id").filter(|&id| id > 0)?, ctx),
			None => repository(&proj),
		}
	})
}

fn api(url: String, context: &Context) -> Fetch {
	Fetch::get(url).bearer(context.credential("gitlab"))
}

fn repository(repo: &Value) -> Option<Action> {
	let name = str_of(repo, "name")?;
	let cnt = |k| format_number(f64_of(repo, k).unwrap_or_default());
	let mut md = Md::new(name);
	md.desc(str_of(repo, "description"))
		.fmt(format_args!(
			"**Stars:** {} · **Forks:** {} · **Issues:** {}\n**Visibility:** {} · **Default \
			 Branch:** {}\n",
			cnt("star_count"),
			cnt("forks_count"),
			cnt("open_issues_count"),
			str_of(repo, "visibility").unwrap_or_default(),
			str_of(repo, "default_branch").unwrap_or_default()
		))
		.list_kv("Topics", &strs_of(repo, "topics"))
		.fmt(format_args!(
			"**Created:** {} · **Last Activity:** {}\n\n",
			date_of(repo, "created_at").unwrap_or_default(),
			date_of(repo, "last_activity_at").unwrap_or_default()
		));
	let mut done = Done::new(md.finish(), "gitlab-repo")
		.title(name)
		.note("Fetched repository via GitLab API");
	let Some(readme) = str_of(repo, "readme_url") else {
		return done.finish();
	};
	// This URL comes from project metadata, not the fixed API origin.
	fetch(Fetch::get(readme), move |reply, _| {
		if let Some(text) = reply.body_text().filter(|t| !t.trim().is_empty()) {
			done.markdown.push_str("---\n\n## README\n\n");
			done.markdown.push_str(&text);
			done.markdown.push('\n');
		}
		done.finish()
	})
}

fn repository_page(route: Route, project: u64, context: &Context) -> Option<Action> {
	match route {
		Route::Blob { reference, path } => {
			let url =
				format!("{PROJECTS}/{project}/repository/files/{}/raw?ref={reference}", segment(&path));
			fetch(api(url, context), |reply, _| {
				let mut done =
					Done::new(reply.body_text()?, "gitlab-raw").note("Fetched raw file via GitLab API");
				done.truncated = reply.truncated;
				done.finish()
			})
		},
		Route::Tree { reference, path } => {
			let url = format!(
				"{PROJECTS}/{project}/repository/tree?ref={reference}&path={path}&per_page=100"
			);
			fetch(api(url, context).accept_json(), move |reply, _| {
				let data = reply.json_value()?;
				let dir = if path.is_empty() { "/" } else { path.as_str() };
				let title = format!("Directory: {dir}");
				let mut md = Md::new(&title);
				md.fmt(format_args!("**Ref:** {reference}\n\n"));
				for (kind, sec, icon, suf) in
					[("tree", "Directories", "📁", "/"), ("blob", "Files", "📄", "")]
				{
					let names: Vec<_> = data
						.as_array()?
						.iter()
						.filter(|e| str_of(e, "type") == Some(kind))
						.filter_map(|e| str_of(e, "name"))
						.collect();
					if !names.is_empty() {
						md.fmt(format_args!("## {sec} ({})\n\n", names.len()));
						for n in names {
							md.fmt(format_args!("- {icon} {n}{suf}\n"));
						}
						if kind == "tree" {
							md.nl();
						}
					}
				}
				md.done("gitlab-tree", title, "Fetched directory tree via GitLab API")
			})
		},
		Route::Discussion { id, merge_request } => {
			let col = if merge_request {
				"merge_requests"
			} else {
				"issues"
			};
			fetch(
				api(format!("{PROJECTS}/{project}/{col}/{id}"), context).accept_json(),
				move |reply, _| discussion(&reply.json_value()?, id, merge_request),
			)
		},
	}
}

fn discussion(item: &Value, id: i64, mr: bool) -> Option<Action> {
	let topic = str_of(item, "title")?;
	let (title, method, note) = if mr {
		(format!("MR !{id}: {topic}"), "gitlab-mr", "Fetched merge request via GitLab API")
	} else {
		(format!("Issue #{id}: {topic}"), "gitlab-issue", "Fetched issue via GitLab API")
	};
	let mut md = Md::new(&title);
	if mr && flag(item, "draft") {
		md.raw("**[DRAFT]** ");
	}
	let author = item.get("author")?;
	md.fmt(format_args!(
		"**State:** {} · **Author:** {} (@{})\n",
		str_of(item, "state")?.to_uppercase(),
		str_of(author, "name")?,
		str_of(author, "username")?
	));
	if mr {
		md.fmt(format_args!(
			"**Branch:** {} → {}\n",
			str_of(item, "source_branch")?,
			str_of(item, "target_branch")?
		));
	}
	md.fmt(format_args!(
		"**Created:** {} · **Updated:** {}\n",
		date_of(item, "created_at").unwrap_or_default(),
		date_of(item, "updated_at").unwrap_or_default()
	));
	if mr {
		md.fmt(format_args!("**Merge Status:** {} · ", str_of(item, "merge_status")?));
	}
	md.fmt(format_args!(
		"**Upvotes:** {} · **Downvotes:** {} · **Comments:** {}\n",
		u64_of(item, "upvotes").unwrap_or_default(),
		u64_of(item, "downvotes").unwrap_or_default(),
		u64_of(item, "user_notes_count").unwrap_or_default()
	))
	.list_kv("Labels", &strs_of(item, "labels"))
	.list_kv("Assignees", &field_strs(item, "assignees", "name"))
	.raw("\n---\n\n## Description\n\n")
	.raw(
		&str_of(item, "description")
			.map_or_else(|| "*No description*".to_owned(), |d| html_to_markdown(d, None)),
	);
	md.done(method, title, note)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	const PROJECT: &str = "https://gitlab.com/group/project";
	const PROJECT_API: &str = "https://gitlab.com/api/v4/projects/group%2Fproject";
	const REPO_API: &str = "https://gitlab.com/api/v4/projects/42/repository";

	#[test]
	fn repository_routes_read_metadata_tree_or_raw_file() {
		let repo = run(PROJECT, |request| {
			if request.url == PROJECT_API {
				Fetched::json(&json!({
					"name": "Project", "description": "A widget", "star_count": 1_500, "forks_count": 7,
					"open_issues_count": 3, "visibility": "public", "default_branch": "main", "topics": ["widgets"],
					"created_at": "2026-10-01T10:00:00Z", "last_activity_at": "2026-10-02T10:00:00Z",
					"readme_url": "https://gitlab.com/group/project/-/raw/main/README.md"
				}))
			} else {
				assert_eq!(request.url, format!("{PROJECT}/-/raw/main/README.md"));
				Fetched::text("text/plain", "Setup instructions")
			}
		})
		.unwrap();
		assert_eq!(repo.method, "gitlab-repo");
		assert!(
			repo
				.markdown
				.contains("**Stars:** 1.5K · **Forks:** 7 · **Issues:** 3")
		);
		assert!(repo.markdown.contains("## README\n\nSetup instructions"));

		for (path, heading) in [("", "/"), ("/src/lib", "src/lib")] {
			let tree = run(&format!("{PROJECT}/-/tree/main{path}"), |request| {
				if request.url == PROJECT_API {
					return Fetched::json(&json!({ "id": 42 }));
				}
				assert_eq!(
					request.url,
					format!(
						"{REPO_API}/tree?ref=main&path={}&per_page=100",
						path.trim_start_matches('/')
					)
				);
				Fetched::json(
					&json!([{ "type": "blob", "name": "lib.rs" }, { "type": "tree", "name": "widgets" }]),
				)
			})
			.unwrap();
			assert_eq!(tree.method, "gitlab-tree");
			assert_eq!(
				tree.markdown,
				format!(
					"# Directory: {heading}\n\n**Ref:** main\n\n## Directories (1)\n\n- 📁 \
					 widgets/\n\n## Files (1)\n\n- 📄 lib.rs\n"
				)
			);
		}

		let file = run(&format!("{PROJECT}/-/blob/main/src/lib.rs"), |request| {
			if request.url == PROJECT_API {
				return Fetched::json(&json!({ "id": 42 }));
			}
			assert_eq!(request.url, format!("{REPO_API}/files/src%2Flib.rs/raw?ref=main"));
			Fetched { truncated: true, ..Fetched::text("text/plain", "pub mod widgets;") }
		})
		.unwrap();
		assert_eq!(
			(file.method, file.markdown.as_str(), file.truncated),
			("gitlab-raw", "pub mod widgets;", true)
		);
	}

	#[test]
	fn discussion_routes_render_state_and_html_descriptions() {
		for (kind, method, heading) in
			[("issues", "gitlab-issue", "Issue #1"), ("merge_requests", "gitlab-mr", "MR !1")]
		{
			let done = run(&format!("{PROJECT}/-/{kind}/1"), |request| {
				if request.url == PROJECT_API {
					return Fetched::json(&json!({ "id": 42 }));
				}
				assert_eq!(request.url, format!("https://gitlab.com/api/v4/projects/42/{kind}/1"));
				Fetched::json(&json!({
					"title": "Add frobnication", "description": "<p>This <strong>frobnicates</strong> the widget.</p>",
					"state": "opened", "author": { "name": "Ada", "username": "ada" }, "labels": ["widgets"],
					"created_at": "2026-10-01T10:00:00Z", "updated_at": "2026-10-02T10:00:00Z",
					"upvotes": 1, "downvotes": 0, "user_notes_count": 2, "assignees": [{ "name": "Ada" }],
					"draft": true, "source_branch": "feat/frob", "target_branch": "main", "merge_status": "can_be_merged"
				}))
			})
			.unwrap();
			assert_eq!(done.method, method);
			assert!(
				done
					.markdown
					.starts_with(&format!("# {heading}: Add frobnication\n\n"))
			);
			assert!(
				done
					.markdown
					.contains("**State:** OPENED · **Author:** Ada (@ada)")
			);
			assert!(
				done
					.markdown
					.contains("**Labels:** widgets\n**Assignees:** Ada")
			);
			assert!(
				done
					.markdown
					.contains("## Description\n\nThis **frobnicates** the widget.")
			);
			if kind == "merge_requests" {
				assert!(done.markdown.contains("**[DRAFT]** **State:** OPENED"));
				assert!(done.markdown.contains("**Branch:** feat/frob → main"));
				assert!(
					done
						.markdown
						.contains("**Merge Status:** can_be_merged · **Upvotes:** 1")
				);
			} else {
				assert!(!done.markdown.contains("**Branch:**"));
			}
		}
	}

	#[test]
	fn unsupported_urls_and_api_failures_fall_through() {
		for path in ["/-/blob/main", "/-/issues/not-an-id", "/-/issues/1/edit", "/-/wikis/home"] {
			assert_eq!(run(&format!("{PROJECT}{path}"), |_| panic!("no fetch expected")), None);
		}
		assert_eq!(run(PROJECT, |_| Fetched::status(503)), None);
		assert_eq!(
			run(&format!("{PROJECT}/-/issues/1"), |request| {
				if request.url == PROJECT_API {
					Fetched::json(&json!({ "id": 42 }))
				} else {
					Fetched::status(404)
				}
			}),
			None
		);
	}
}
