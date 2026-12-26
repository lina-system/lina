//! Sourcegraph public GraphQL search, repository metadata and file contents.

use serde_json::{Value, json};
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, decode_segment, fetch,
	helpers::{Md, host_is, query_param},
	str_of,
};

pub const SITE: Site = Site { name: "sourcegraph", open };

const GRAPHQL: &str = "https://sourcegraph.com/.api/graphql";
const NOTE: &str = "Fetched via Sourcegraph GraphQL API";
const MAX_RESULTS: usize = 10;

const REPO_QUERY: &str = "query Repo($name: String!) {
	repository(name: $name) {
		name
		url
		description
		defaultBranch { name }
	}
}";

const FILE_QUERY: &str = "query RepoFile($name: String!, $path: String!, $rev: String!) {
	repository(name: $name) {
		name
		url
		description
		defaultBranch { name }
		commit(rev: $rev) {
			blob(path: $path) { content }
		}
	}
}";

const SEARCH_QUERY: &str = "query Search($query: String!) {
	search(query: $query, version: V2) {
		results {
			results {
				__typename
				... on FileMatch {
					repository { name url }
					file { path url }
					lineMatches { preview lineNumber }
				}
				... on Repository { name url }
			}
			matchCount
			limitHit
		}
	}
}";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["sourcegraph.com", "www.sourcegraph.com"]) {
		return None;
	}
	if url.path().starts_with("/search") {
		let query = query_param(url, "q")?.trim().to_owned();
		if query.is_empty() {
			return None;
		}
		return fetch(graphql(SEARCH_QUERY, json!({ "query": query })), move |reply, _| {
			render_search(&data_field(&reply.json_value()?)?["search"]["results"], &query)
		});
	}
	let parts: Vec<_> = url
		.path_segments()?
		.filter(|p| !p.is_empty())
		.map(decode_segment)
		.collect::<Option<_>>()?;
	let repo_end = parts.iter().position(|p| p == "-").unwrap_or(parts.len());
	if repo_end < 3 {
		return None;
	}
	let (head, tail) = parts.split_at(repo_end - 1);
	let (repo_tail, rev) = tail[0]
		.find('@')
		.filter(|&i| i > 0)
		.map_or((&*tail[0], ""), |i| (&tail[0][..i], &tail[0][i + 1..]));
	let name = format!("{}/{repo_tail}", head.join("/"));
	let route = &parts[repo_end..];
	if route.get(1).is_some_and(|p| p == "blob") {
		let path = route[2..].join("/");
		if path.is_empty() {
			return None;
		}
		let rev = if rev.is_empty() { "HEAD" } else { rev }.to_owned();
		return fetch(
			graphql(FILE_QUERY, json!({ "name": name, "path": path, "rev": rev })),
			move |reply, _| {
				let data = reply.json_value()?;
				let repo = &data_field(&data)?["repository"];
				let content = repo["commit"]["blob"]["content"].as_str()?;
				let (title, mut md) = repo_md(repo)?;
				md.fmt(format_args!(
					"\n**Path:** {path}\n**Revision:** {rev}\n\n---\n\n## \
					 File\n\n```text\n{content}\n```\n"
				));
				md.done("sourcegraph-file", title, NOTE)
			},
		);
	}
	fetch(graphql(REPO_QUERY, json!({ "name": name })), |reply, _| {
		let data = reply.json_value()?;
		let (title, mut md) = repo_md(&data_field(&data)?["repository"])?;
		md.done("sourcegraph-repo", title, NOTE)
	})
}

fn graphql(query: &str, variables: Value) -> Fetch {
	Fetch::post_json(GRAPHQL, &json!({ "query": query, "variables": variables }))
}

fn data_field(reply: &Value) -> Option<&Value> {
	arr_of(reply, "errors")
		.is_empty()
		.then(|| reply.get("data"))
		.flatten()
}

fn repo_md(repo: &Value) -> Option<(String, Md)> {
	let title = str_of(repo, "name")?;
	let mut md = Md::new(title);
	md.desc(str_of(repo, "description"))
		.kv_req("URL", str_of(repo, "url")?)
		.kv("Default branch", str_of(&repo["defaultBranch"], "name"));
	Some((title.to_owned(), md))
}

fn render_search(data: &Value, query: &str) -> Option<Action> {
	if !data.is_object() {
		return None;
	}
	let mut md = Md::new("Sourcegraph Search");
	md.kv_req("Query", format_args!("`{query}`"))
		.kv("Matches", data["matchCount"].as_number())
		.kv(
			"Limit hit",
			data["limitHit"]
				.as_bool()
				.map(|b| if b { "yes" } else { "no" }),
		)
		.nl();
	let results = arr_of(data, "results");
	if results.is_empty() {
		md.raw("_No results._\n");
	} else {
		md.raw("## Results\n\n");
		for r in results.iter().take(MAX_RESULTS) {
			match r["__typename"].as_str() {
				Some("FileMatch") => {
					let (repo, file) = (&r["repository"], &r["file"]);
					md.fmt(format_args!(
						"### {}/{}\n\n",
						repo["name"].as_str().unwrap_or("unknown"),
						file["path"].as_str().unwrap_or("unknown")
					))
					.kv("Repository", str_of(repo, "url"))
					.kv("File", str_of(file, "url"));
					let lines = arr_of(r, "lineMatches");
					if !lines.is_empty() {
						md.raw("\n```text\n");
						for l in lines.iter().take(5) {
							md.fmt(format_args!("L{}: ", l["lineNumber"].as_i64().unwrap_or(0)));
							let preview: Vec<_> = l["preview"]
								.as_str()
								.unwrap_or_default()
								.trim()
								.lines()
								.collect();
							md.fmt(format_args!("{}\n", preview.join(" ")));
						}
						md.raw("```\n\n");
					}
				},
				Some("Repository") => {
					md.fmt(format_args!("### {}\n\n", r["name"].as_str().unwrap_or("unknown")))
						.kv("Repository", str_of(r, "url"))
						.nl();
				},
				_ => {},
			}
		}
		if results.len() > MAX_RESULTS {
			md.fmt(format_args!("[…{} results elided…]\n", results.len() - MAX_RESULTS));
		}
	}
	md.done("sourcegraph-search", "Sourcegraph Search", NOTE)
}

#[cfg(test)]
mod tests {
	use super::{
		super::{Fetched, testing::run},
		*,
	};

	fn variables(request: &Fetch) -> Value {
		assert_eq!(request.method, "POST");
		assert_eq!(request.url, GRAPHQL);
		let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
		body["variables"].clone()
	}

	#[test]
	fn repo_routes_and_blobs_send_their_distinct_graphql_variables() {
		for (suffix, method, expected) in [
			("@old/-/tree/src", "sourcegraph-repo", json!({"name": "github.com/acme/tools"})),
			(
				"/-/blob/lib.rs",
				"sourcegraph-file",
				json!({"name": "github.com/acme/tools", "path": "lib.rs", "rev": "HEAD"}),
			),
			(
				"@feature%2Fone/-/blob/src/a+b%20c.rs",
				"sourcegraph-file",
				json!({"name": "github.com/acme/tools", "path": "src/a+b c.rs", "rev": "feature/one"}),
			),
		] {
			let done = run(&format!("https://www.sourcegraph.com/github.com/acme/tools{suffix}"), |request| {
				assert_eq!(variables(request), expected);
				Fetched::json(&json!({"data": {"repository": {
					"name": "github.com/acme/tools", "url": "/github.com/acme/tools", "defaultBranch": {"name": "main"},
					"commit": {"blob": {"content": "  indented\n"}}
				}}}))
			}).unwrap();
			assert_eq!(done.method, method);
			assert!(done.markdown.contains("**Default branch:** main"));
			if method == "sourcegraph-file" {
				assert!(done.markdown.contains("```text\n  indented\n\n```"));
				assert!(done.markdown.contains(expected["rev"].as_str().unwrap()));
			} else {
				assert!(!done.markdown.contains("## File"));
			}
		}
	}

	#[test]
	fn search_renders_matches_and_flattens_line_previews() {
		let done =
			run("https://sourcegraph.com/search/stream?q=+repo%3Atools+find%2Bme+", |request| {
				assert_eq!(variables(request), json!({"query": "repo:tools find+me"}));
				Fetched::json(
					&json!({"data": {"search": {"results": {"matchCount": 12, "limitHit": true, "results": [
						{"__typename": "FileMatch", "repository": {"name": "acme/tools", "url": "/acme/tools"},
							"file": {"path": "lib.rs", "url": "/acme/tools/-/blob/lib.rs"},
							"lineMatches": [{"lineNumber": 2, "preview": "  find\nme  "}]},
						{"__typename": "Repository", "name": "acme/more", "url": "/acme/more"}
					]}}}}),
				)
			})
			.unwrap();
		assert_eq!(done.method, "sourcegraph-search");
		assert!(
			done
				.markdown
				.contains("**Matches:** 12\n**Limit hit:** yes")
		);
		assert!(done.markdown.contains("### acme/tools/lib.rs\n\n"));
		assert!(
			done.markdown.contains("L2: find me\n```") && done.markdown.contains("### acme/more\n\n")
		);
	}

	#[test]
	fn malformed_routes_and_graphql_errors_decline() {
		assert_eq!(
			run("https://sourcegraph.com/github.com/acme/tools/-/blob", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(run("https://sourcegraph.com/search?q=+", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://sourcegraph.com/github.com/acme/tools", |_| Fetched::status(503)),
			None
		);
		assert_eq!(
			run("https://sourcegraph.com/github.com/acme/tools", |_| {
				Fetched::json(&json!({"errors": [{"message": "unavailable"}], "data": {
					"repository": {"name": "github.com/acme/tools", "url": "/github.com/acme/tools"}
				}}))
			}),
			None
		);
	}
}
