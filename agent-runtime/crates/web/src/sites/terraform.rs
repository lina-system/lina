//! Terraform Registry modules, provider overviews and individual provider docs.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, arr_of, f64_of, format_number,
	helpers::{Md, fetch_json, flag},
	iso_date, segment, str_of,
};

pub const SITE: Site = Site { name: "terraform", open };

const REGISTRY: &str = "https://registry.terraform.io";
const NOTE: &str = "Fetched via Terraform Registry API";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("registry.terraform.io") {
		return None;
	}
	let mut parts = url.path().strip_prefix('/')?.split_terminator('/');
	let (kind, ns, name) = (parts.next()?, nonempty(parts.next()?)?, nonempty(parts.next()?)?);
	match kind {
		"modules" => {
			let prov = nonempty(parts.next()?)?;
			fetch_json(format!("{REGISTRY}/v1/modules/{ns}/{name}/{prov}"), |m, _| render_module(&m))
		},
		"providers" => {
			let ver = match parts.next() {
				None | Some("latest") => None,
				Some(v) => Some(nonempty(v)?),
			};
			let doc = match (parts.next(), parts.next(), parts.next(), parts.next()) {
				(None, ..) | (Some("docs"), None, ..) => None,
				(Some("docs"), Some(cat), Some(slug), None) => {
					Some((nonempty(cat)?.to_owned(), nonempty(slug)?.to_owned()))
				},
				_ => return None,
			};
			let api = match ver {
				Some(v) => format!("{REGISTRY}/v1/providers/{ns}/{name}/{v}"),
				None => format!("{REGISTRY}/v1/providers/{ns}/{name}"),
			};
			let docs_base =
				format!("{REGISTRY}/providers/{ns}/{name}/{}/docs", ver.unwrap_or("latest"));
			fetch_json(api, move |p, _| match doc {
				Some((cat, slug)) => provider_doc(&p, &cat, &slug),
				None => render_provider(&p, &docs_base),
			})
		},
		_ => None,
	}
}

fn nonempty(text: &str) -> Option<&str> {
	(!text.is_empty()).then_some(text)
}

fn meta(md: &mut Md, rec: &Value) {
	md.kv_req("Downloads", format_number(f64_of(rec, "downloads").unwrap_or_default()))
		.kv("Published", str_of(rec, "published_at").and_then(iso_date))
		.kv("Source", str_of(rec, "source"))
		.nl();
}

fn elide(md: &mut Md, count: usize, limit: usize, kind: &str) {
	if count > limit {
		md.fmt(format_args!("\n[…{} {kind} elided…]\n", count - limit));
	}
}

fn excerpt(text: &str, max: usize, table: bool) -> String {
	let (mut out, mut rem) = (String::new(), max);
	for ch in text.chars() {
		if rem == 0 {
			break;
		}
		if table && ch == '|' {
			out.push('\\');
			rem -= 1;
		}
		if rem < ch.len_utf16() {
			break;
		}
		out.push(if ch == '\n' { ' ' } else { ch });
		rem -= ch.len_utf16();
	}
	out
}

fn render_module(m: &Value) -> Option<Action> {
	let (ns, name, prov, ver) =
		(str_of(m, "namespace")?, str_of(m, "name")?, str_of(m, "provider")?, str_of(m, "version")?);
	let title = format!("{ns}/{name}/{prov}");
	let mut md = Md::new(&title);
	md.desc(str_of(m, "description")).kv_req(
		"Version",
		format_args!(
			"{ver}{}",
			if flag(m, "verified") {
				" ✓ Verified"
			} else {
				""
			}
		),
	);
	meta(&mut md, m);
	md.fmt(format_args!(
		"## Usage\n\n```hcl\nmodule \"{name}\" {{\n  source  = \"{title}\"\n  version = \
		 \"{ver}\"\n}}\n```\n"
	));
	let root = &m["root"];
	let inputs = arr_of(root, "inputs");
	if !inputs.is_empty() {
		md.fmt(format_args!(
			"\n## Inputs ({})\n\n| Name | Type | Required | Description \
			 |\n|------|------|----------|-------------|\n",
			inputs.len()
		));
		for inp in inputs.iter().take(30) {
			let req = inp["required"]
				.as_bool()
				.unwrap_or_else(|| inp.get("default").is_none());
			md.fmt(format_args!(
				"| {} | `{}` | {} | {} |\n",
				str_of(inp, "name")?,
				inp["type"].as_str().unwrap_or("any"),
				if req { "Yes" } else { "No" },
				excerpt(inp["description"].as_str().unwrap_or_default(), 80, true)
			));
		}
		elide(&mut md, inputs.len(), 30, "inputs");
	}
	let outputs = arr_of(root, "outputs");
	if !outputs.is_empty() {
		md.fmt(format_args!("\n## Outputs ({})\n\n", outputs.len()));
		for o in outputs.iter().take(20) {
			let tail = str_of(o, "description")
				.map_or_else(String::new, |d| format!(": {}", excerpt(d, 100, false)));
			md.fmt(format_args!("- **{}**{tail}\n", str_of(o, "name")?));
		}
		elide(&mut md, outputs.len(), 20, "outputs");
	}
	let deps = arr_of(root, "dependencies");
	if !deps.is_empty() {
		md.fmt(format_args!("\n## Dependencies ({})\n\n", deps.len()));
		for d in deps.iter().take(15) {
			let ver = str_of(d, "version").map_or_else(String::new, |v| format!(" ({v})"));
			md.fmt(format_args!("- **{}**: {}{ver}\n", str_of(d, "name")?, str_of(d, "source")?));
		}
		elide(&mut md, deps.len(), 15, "dependencies");
	}
	let res = arr_of(root, "resources");
	if !res.is_empty() {
		md.fmt(format_args!("\n## Resources ({})\n\n", res.len()));
		for r in res.iter().take(20) {
			md.fmt(format_args!("- `{}` ({})\n", str_of(r, "type")?, str_of(r, "name")?));
		}
		elide(&mut md, res.len(), 20, "resources");
	}
	let subs = arr_of(m, "submodules");
	if !subs.is_empty() {
		md.fmt(format_args!("\n## Submodules ({})\n\n", subs.len()));
		for s in subs.iter().take(10) {
			md.fmt(format_args!("- **{}**: `{}`\n", str_of(s, "name")?, str_of(s, "path")?));
		}
		elide(&mut md, subs.len(), 10, "submodules");
	}
	md.done("terraform", title, NOTE)
}

fn render_provider(p: &Value, docs_base: &str) -> Option<Action> {
	let (ns, name, ver) = (str_of(p, "namespace")?, str_of(p, "name")?, str_of(p, "version")?);
	let title = format!("{ns}/{name}");
	let mut md = Md::new(&title);
	md.desc(str_of(p, "description"))
		.kv_req("Version", ver)
		.kv("Tier", str_of(p, "tier"));
	meta(&mut md, p);
	md.fmt(format_args!(
		"## Usage\n\n```hcl\nterraform {{\n  required_providers {{\n    {name} = {{\n      source  \
		 = \"{title}\"\n      version = \"~> {ver}\"\n    }}\n  }}\n}}\n\nprovider \"{name}\" {{\n  \
		 # Configuration options\n}}\n```\n"
	));
	let docs = arr_of(p, "docs");
	if !docs.is_empty() {
		let mut cats: Vec<(&str, usize, Vec<&Value>)> = Vec::new();
		for doc in docs {
			let cat = str_of(doc, "category").unwrap_or("other");
			if let Some(entry) = cats.iter_mut().find(|(n, ..)| *n == cat) {
				entry.1 += 1;
				if entry.2.len() < 15 {
					entry.2.push(doc);
				}
			} else {
				cats.push((cat, 1, vec![doc]));
			}
		}
		md.h2("Documentation");
		for (cat, count, prev) in cats {
			let mut chars = cat.chars();
			md.fmt(format_args!(
				"### {}{} ({count})\n\n",
				chars.next()?.to_uppercase(),
				chars.as_str()
			));
			for doc in prev {
				md.fmt(format_args!(
					"- [{}]({docs_base}/{}/{})\n",
					str_of(doc, "title")?,
					doc["category"].as_str().unwrap_or_default(),
					str_of(doc, "slug")?,
				));
			}
			elide(&mut md, count, 15, "documents");
			md.nl();
		}
	}
	md.done("terraform", title, NOTE)
}

fn provider_doc(p: &Value, cat: &str, slug: &str) -> Option<Action> {
	let doc = arr_of(p, "docs")
		.iter()
		.find(|d| d["category"].as_str() == Some(cat) && d["slug"].as_str() == Some(slug))?;
	let id = match &doc["id"] {
		Value::String(id) => segment(nonempty(id)?),
		Value::Number(id) => id.to_string(),
		_ => return None,
	};
	let note = format!(
		"Fetched {}/{} {} docs via Terraform Registry API",
		str_of(p, "namespace")?,
		str_of(p, "name")?,
		str_of(p, "version")?,
	);
	fetch_json(format!("{REGISTRY}/v2/provider-docs/{id}"), move |data, _| {
		let content = nonempty(data.pointer("/data/attributes/content")?.as_str()?)?;
		Done::new(content.to_owned(), "terraform")
			.note(note)
			.finish()
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn module_subpaths_render_usage_and_escape_the_inputs_table() {
		let done =
			run("https://registry.terraform.io/modules/acme/net/aws/3.0/submodules/foo", |request| {
				assert_eq!(request.url, "https://registry.terraform.io/v1/modules/acme/net/aws");
				Fetched::json(&json!({
					"namespace": "acme", "name": "net", "provider": "aws", "version": "3.0",
					"downloads": 1250, "verified": true, "root": {
						"inputs": [{"name": "region", "type": "string", "description": "one|two\nwords"},
							{"name": "name", "default": null}],
						"outputs": [{"name": "id", "description": "Network\nID"}],
						"dependencies": [{"name": "sub", "source": "acme/sub/aws", "version": "1.0"}],
						"resources": [{"name": "vpc", "type": "aws_vpc"}]
					}, "submodules": [{"name": "foo", "path": "modules/foo"}]
				}))
			})
			.unwrap();
		assert_eq!(done.method, "terraform");
		assert!(
			done
				.markdown
				.contains("source  = \"acme/net/aws\"\n  version = \"3.0\"")
		);
		assert!(
			done
				.markdown
				.contains("| region | `string` | Yes | one\\|two words |\n| name | `any` | No |  |")
		);
		assert!(
			done.markdown.contains("- **id**: Network ID")
				&& done.markdown.contains("- `aws_vpc` (vpc)")
		);
		assert!(
			done.markdown.contains("- **sub**: acme/sub/aws (1.0)")
				&& done.markdown.contains("- **foo**: `modules/foo`")
		);
	}

	#[test]
	fn provider_overview_links_docs_at_the_requested_version() {
		for (path, version) in [("", None), ("/latest/docs/", None), ("/4.0/docs", Some("4.0"))] {
			let done =
				run(&format!("https://registry.terraform.io/providers/acme/net{path}"), |request| {
					let suffix = if version.is_some() { "/4.0" } else { "" };
					assert_eq!(
						request.url,
						format!("https://registry.terraform.io/v1/providers/acme/net{suffix}")
					);
					Fetched::json(&json!({
						"namespace": "acme", "name": "net", "version": "4.0", "docs": [
							{"category": "resources", "title": "Network", "slug": "network"},
							{"category": "guides", "title": "Example", "slug": "example"}
						]
					}))
				})
				.unwrap();
			assert!(done.markdown.contains("required_providers"));
			assert!(done.markdown.contains(&format!(
				"### Resources (1)\n\n- [Network](https://registry.terraform.io/providers/acme/net/{}/docs/resources/network)",
				version.unwrap_or("latest"),
			)));
		}
	}

	#[test]
	fn a_provider_doc_requires_a_matching_index_entry_and_a_successful_content_fetch() {
		let url = "https://registry.terraform.io/providers/acme/net/4.0/docs/data-sources/network/";
		for status in [200, 404] {
			let done = run(url, |request| match request.url.as_str() {
				"https://registry.terraform.io/v1/providers/acme/net/4.0" => Fetched::json(&json!({
					"namespace": "acme", "name": "net", "version": "4.0", "docs": [
						{"id": 1, "category": "resources", "slug": "network"},
						{"id": 2, "category": "data-sources", "slug": "network"}
					]
				})),
				"https://registry.terraform.io/v2/provider-docs/2" if status == 200 => Fetched::json(
					&json!({"data": {"attributes": {"content": "# Network data source\n\nFind a network."}}}),
				),
				"https://registry.terraform.io/v2/provider-docs/2" => Fetched::status(status),
				url => panic!("unexpected fetch: {url}"),
			});
			if status == 200 {
				let done = done.unwrap();
				assert_eq!(done.markdown, "# Network data source\n\nFind a network.");
				assert_eq!(done.notes, ["Fetched acme/net 4.0 docs via Terraform Registry API"]);
			} else {
				assert_eq!(done, None);
			}
		}
		assert_eq!(
			run("https://registry.terraform.io/providers/acme/net/latest/docs/guides", |_| panic!(
				"no fetch expected"
			)),
			None
		);
	}
}
