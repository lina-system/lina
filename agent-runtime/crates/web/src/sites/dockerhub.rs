//! Docker Hub (`hub.docker.com/_/<image>` and `/r/<namespace>/<repo>`):
//! repository stats and recent tags from the Docker Hub API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, fetch_json, flag, path_segs},
	iso_date, str_of, u64_of,
};

pub const SITE: Site = Site { name: "dockerhub", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("hub.docker.com") {
		return None;
	}
	let segs = path_segs(url)?;
	let (ns, repo) = match segs.as_slice() {
		["_", r, ..] => ("library".to_owned(), (*r).to_owned()),
		["r", n, r, ..] => ((*n).to_owned(), (*r).to_owned()),
		_ => return None,
	};
	let repo_url = format!("https://hub.docker.com/v2/repositories/{ns}/{repo}/");
	fetch_json(repo_url, move |data, _| {
		let name = str_of(&data, "name").unwrap_or(&repo);
		let full = if ns == "library" {
			name.to_owned()
		} else {
			format!("{ns}/{name}")
		};
		let tags_url =
			format!("https://hub.docker.com/v2/repositories/{ns}/{repo}/tags/?page_size=10");
		super::fetch(super::Fetch::get(tags_url).accept_json(), move |reply, _| {
			let tags = reply
				.json_value()
				.and_then(|d| d.get("results").and_then(Value::as_array).cloned())
				.unwrap_or_default();
			markdown(&full, &data, &tags).done("dockerhub", full, "Fetched via Docker Hub API")
		})
	})
}

fn markdown(full: &str, repo: &Value, tags: &[Value]) -> Md {
	let mut md = Md::new(full);
	md.desc(str_of(repo, "description"));
	let mut stats = Vec::new();
	for (k, label) in [("pull_count", "Pulls"), ("star_count", "Stars")] {
		if let Some(n) = u64_of(repo, k) {
			stats.push(format!("**{label}:** {}", format_number(n as f64)));
		}
	}
	if flag(repo, "is_official") {
		stats.push("**Official Image**".to_owned());
	}
	if flag(repo, "is_automated") {
		stats.push("**Automated Build**".to_owned());
	}
	if !stats.is_empty() {
		md.fmt(format_args!("{}\n", stats.join(" · ")));
	}
	md.kv("Last Updated", str_of(repo, "last_updated").map(|u| iso_date(u).unwrap_or_default()))
		.fmt(format_args!("\n## Quick Start\n\n```bash\ndocker pull {full}\n```\n\n"));
	if !tags.is_empty() {
		md.raw(
			"## Recent Tags\n\n| Tag | Size | Architectures | Updated \
			 |\n|-----|------|---------------|--------|\n",
		);
		for tag in tags {
			let size = u64_of(tag, "full_size")
				.filter(|s| *s > 0)
				.map_or_else(|| "-".to_owned(), fmt_bytes);
			let archs: Vec<_> = arr_of(tag, "images")
				.iter()
				.filter_map(|i| str_of(i, "architecture"))
				.collect();
			let archs = if archs.is_empty() {
				"-".to_owned()
			} else {
				archs.join(", ")
			};
			let upd = str_of(tag, "last_updated").map_or("-", |u| iso_date(u).unwrap_or_default());
			md.fmt(format_args!(
				"| `{}` | {size} | {archs} | {upd} |\n",
				str_of(tag, "name").unwrap_or_default()
			));
		}
		md.nl();
	}
	md
}

fn fmt_bytes(bytes: u64) -> String {
	const KB: f64 = 1024.0;
	let v = bytes as f64;
	if v < KB {
		format!("{bytes}B")
	} else if v < KB * KB {
		format!("{:.1}KB", v / KB)
	} else if v < KB * KB * KB {
		format!("{:.1}MB", v / (KB * KB))
	} else {
		format!("{:.1}GB", v / (KB * KB * KB))
	}
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn repo() -> Value {
		json!({
			"name": "nginx", "namespace": "library", "description": "Official build of Nginx.",
			"star_count": 19_000, "pull_count": 1_234_567_890, "last_updated": "2024-01-02T03:04:05.000000Z",
			"is_official": true, "is_automated": false
		})
	}

	fn tags() -> Value {
		json!({ "results": [
			{
				"name": "1.25", "last_updated": "2024-01-02T03:04:05.000000Z", "full_size": 1_536,
				"images": [{ "architecture": "amd64", "size": 1_536 }, { "architecture": "arm64" }]
			},
			{ "name": "latest", "full_size": 0, "images": [] }
		] })
	}

	#[test]
	fn an_official_image_reads_the_repository_and_its_tags() {
		let mut requests = Vec::new();
		let done = run("https://hub.docker.com/_/nginx", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/tags/") {
				Fetched::json(&tags())
			} else {
				Fetched::json(&repo())
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://hub.docker.com/v2/repositories/library/nginx/",
			"https://hub.docker.com/v2/repositories/library/nginx/tags/?page_size=10"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("dockerhub", Some("nginx")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# nginx\n\nOfficial build of Nginx.\n\n**Pulls:** 1.2B · **Stars:** 19K · **Official \
			 Image**\n**Last Updated:** 2024-01-02\n\n## Quick Start\n\n```bash\ndocker pull \
			 nginx\n```\n\n## Recent Tags\n\n"
		));
		assert!(
			md.contains("| `1.25` | 1.5KB | amd64, arm64 | 2024-01-02 |\n| `latest` | - | - | - |\n")
		);
	}

	#[test]
	fn a_namespaced_image_keeps_the_namespace_in_the_pull_command() {
		let done = run("https://hub.docker.com/r/grafana/grafana", |request| {
			if request.url.contains("/tags/") {
				Fetched::status(404)
			} else {
				Fetched::json(&json!({ "name": "grafana", "pull_count": 10, "star_count": 2 }))
			}
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("grafana/grafana"));
		assert!(done.markdown.starts_with(
			"# grafana/grafana\n\n**Pulls:** 10 · **Stars:** 2\n\n## Quick Start\n\n```bash\ndocker \
			 pull grafana/grafana\n```\n"
		));
		assert!(!done.markdown.contains("## Recent Tags"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://hub.docker.com/search", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/_/nginx", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://hub.docker.com/_/nginx", |_| Fetched::status(500)), None);
	}
}
