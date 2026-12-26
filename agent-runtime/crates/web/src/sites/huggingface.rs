//! Hugging Face Hub repository cards and user profiles.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, f64_of, fetch, format_number,
	helpers::{Md, field_strs, flag, host_segs, raw_strs},
	str_of,
};

pub const SITE: Site = Site { name: "huggingface", open };

const ORIGIN: &str = "https://huggingface.co";
const RESERVED: &[&str] =
	&["datasets", "spaces", "docs", "blog", "pricing", "enterprise", "join", "login", "settings"];

#[derive(Clone, Copy)]
enum Repo {
	Model { short: bool },
	Dataset,
	Space,
}

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["huggingface.co"])?;
	let (kind, id) = match segs.as_slice() {
		["datasets", n] => (Repo::Dataset, (*n).to_owned()),
		["datasets", o, n] => (Repo::Dataset, format!("{o}/{n}")),
		["spaces", o, n] => (Repo::Space, format!("{o}/{n}")),
		[f, ..] if RESERVED.contains(f) => return None,
		[o, n] => (Repo::Model { short: false }, format!("{o}/{n}")),
		[n] => (Repo::Model { short: true }, (*n).to_owned()),
		_ => return None,
	};
	let (api, pfx, card) = match kind {
		Repo::Model { .. } => ("models", "", "Model Card"),
		Repo::Dataset => ("datasets", "datasets/", "Dataset Card"),
		Repo::Space => ("spaces", "spaces/", "Space Info"),
	};
	fetch(Fetch::get(format!("{ORIGIN}/api/{api}/{id}")).accept_json(), move |reply, _| {
		let data = reply.json_value();
		match data.as_ref().and_then(|d| repo_summary(d, kind)) {
			Some((title, mut md)) => {
				let url = reply.url;
				fetch(Fetch::get(format!("{ORIGIN}/{pfx}{id}/raw/main/README.md")), move |readme, _| {
					let truncated = if let Some(t) = readme.body_text().filter(|t| !t.trim().is_empty())
					{
						md.fmt(format_args!("## {card}\n\n{t}"));
						readme.truncated
					} else {
						false
					};
					let mut done = with_url(Done::new(md.finish(), "huggingface").title(title), url);
					done.truncated = truncated;
					done.finish()
				})
			},
			None if matches!(kind, Repo::Model { short: true }) => user(id),
			None => None,
		}
	})
}

fn with_url(mut done: Done, url: String) -> Done {
	if !url.is_empty() {
		done.url = Some(url);
	}
	done
}

fn count(md: &mut Md, data: &Value, key: &str, label: &str) {
	md.kv(label, f64_of(data, key).map(format_number));
}

fn repo_summary(data: &Value, kind: Repo) -> Option<(String, Md)> {
	let title = str_of(
		data,
		if matches!(kind, Repo::Model { .. }) {
			"modelId"
		} else {
			"id"
		},
	)?;
	let mut md = Md::new(title);
	match kind {
		Repo::Model { .. } => md.kvs(data, &[("Task", "pipeline_tag"), ("Library", "library_name")]),
		Repo::Dataset => md.desc(str_of(data, "description")),
		Repo::Space => md
			.desc(str_of(data, "title"))
			.kvs(data, &[("Author", "author"), ("SDK", "sdk")]),
	};
	if !matches!(kind, Repo::Space) {
		count(&mut md, data, "downloads", "Downloads");
	}
	count(&mut md, data, "likes", "Likes");
	if !matches!(kind, Repo::Model { short: true }) {
		if flag(data, "private") {
			md.raw("**Visibility:** Private\n");
		}
		if !matches!(kind, Repo::Space) && (flag(data, "gated") || str_of(data, "gated").is_some()) {
			md.raw("**Access:** Gated\n");
		}
		if let Some(card) = data.get("cardData") {
			md.kv("License", str_of(card, "license"));
			if !matches!(kind, Repo::Space) {
				if let Some(l) = str_of(card, "language") {
					md.kv_req("Language", l);
				} else {
					md.list_kv("Language", &raw_strs(card, "language"));
				}
			}
			for &(k, lbl) in match kind {
				Repo::Model { .. } => &[("datasets", "Datasets"), ("metrics", "Metrics")][..],
				Repo::Dataset => &[("task_categories", "Tasks"), ("size_categories", "Size")],
				Repo::Space => &[],
			} {
				md.list_kv(lbl, &raw_strs(card, k));
			}
			if matches!(kind, Repo::Space) {
				md.kv("App File", str_of(card, "app_file"));
			}
		}
	}
	md.list_kv("Tags", &raw_strs(data, "tags")).nl();
	Some((title.to_owned(), md))
}

fn user(id: String) -> Option<Action> {
	fetch(Fetch::get(format!("{ORIGIN}/api/users/{id}")).accept_json(), move |reply, _| {
		let data = reply.json_value().filter(Value::is_object)?;
		let title = str_of(&data, "user").unwrap_or(&id);
		let mut md = Md::new(title);
		md.kv("Name", str_of(&data, "fullname"));
		for (k, lbl) in
			[("numModels", "Models"), ("numDatasets", "Datasets"), ("numSpaces", "Spaces")]
		{
			count(&mut md, &data, k, lbl);
		}
		md.list_kv("Organizations", &field_strs(&data, "orgs", "name"));
		with_url(Done::new(md.finish(), "huggingface").title(title), reply.url).finish()
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn each_repo_kind_reads_its_own_api_and_card() {
		for (path, api, data, metadata, heading) in [
			(
				"lab/model",
				"models/lab/model",
				json!({"modelId": "lab/model", "gated": "manual", "cardData": {"metrics": ["recall"]}}),
				"**Access:** Gated\n**Metrics:** recall",
				"Model Card",
			),
			(
				"datasets/sample",
				"datasets/sample",
				json!({"id": "sample", "description": "A sample dataset.", "cardData": {"language": ["en", "fr"], "task_categories": ["text-classification"]}}),
				"**Language:** en, fr\n**Tasks:** text-classification",
				"Dataset Card",
			),
			(
				"spaces/lab/demo",
				"spaces/lab/demo",
				json!({"id": "lab/demo", "sdk": "gradio", "cardData": {"app_file": "app.py"}}),
				"**SDK:** gradio\n**App File:** app.py",
				"Space Info",
			),
		] {
			let endpoint = format!("https://huggingface.co/api/{api}");
			let readme = format!("https://huggingface.co/{path}/raw/main/README.md");
			let done = run(&format!("https://huggingface.co/{path}"), |request| {
				if request.url == endpoint {
					Fetched::json(&data)
				} else {
					assert_eq!(request.url, readme);
					Fetched::text("text/plain", "Usage instructions.")
				}
			})
			.unwrap();
			assert_eq!(done.method, "huggingface");
			assert_eq!(done.url.as_deref(), Some(endpoint.as_str()));
			assert!(done.markdown.contains(metadata));
			assert!(
				done
					.markdown
					.contains(&format!("## {heading}\n\nUsage instructions."))
			);
		}
	}

	#[test]
	fn a_single_segment_tries_a_model_before_a_user() {
		for model_exists in [true, false] {
			let mut requests = Vec::new();
			let done = run("https://huggingface.co/alice", |request| {
				requests.push(request.url.clone());
				if request.url.ends_with("/api/models/alice") {
					if model_exists {
						Fetched::json(
							&json!({"modelId": "alice", "pipeline_tag": "translation", "likes": 1200}),
						)
					} else {
						Fetched::status(404)
					}
				} else if request.url.ends_with("/api/users/alice") {
					Fetched::json(&json!({"fullname": "Alice Doe", "orgs": [{"name": "lab"}]}))
				} else {
					Fetched::status(404)
				}
			})
			.unwrap();
			let (second, body) = if model_exists {
				("/alice/raw/main/README.md", "**Task:** translation\n**Likes:** 1.2K")
			} else {
				("/api/users/alice", "**Name:** Alice Doe\n**Organizations:** lab")
			};
			assert_eq!(requests, [
				"https://huggingface.co/api/models/alice".to_owned(),
				format!("https://huggingface.co{second}")
			]);
			assert!(done.markdown.starts_with("# alice\n\n"));
			assert!(done.markdown.contains(body));
		}
	}

	#[test]
	fn files_reserved_paths_and_failed_lookups_fall_through() {
		for path in
			["docs/transformers", "lab/model/blob/main/config.json", "datasets/lab/sample/discussions"]
		{
			assert_eq!(
				run(&format!("https://huggingface.co/{path}"), |_| panic!("no fetch expected")),
				None
			);
		}
		assert_eq!(run("https://huggingface.co/missing", |_| Fetched::status(404)), None);
	}
}
