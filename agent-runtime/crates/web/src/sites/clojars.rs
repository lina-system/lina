//! Clojars (`clojars.org/<artifact>` and `clojars.org/<group>/<artifact>`):
//! artifact metadata, licenses and dependencies from the Clojars API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, f64_of, format_number,
	helpers::{Md, decode_lossy, fetch_json, first_str, host_segs},
	segment, str_of,
};

pub const SITE: Site = Site { name: "clojars", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["clojars.org", "www.clojars.org"])?;
	let (group, artifact, api) = match segs.as_slice() {
		[g, a] => {
			let (g, a) = (decode_lossy(g), decode_lossy(a));
			let api = format!("https://clojars.org/api/artifacts/{}/{}", segment(&g), segment(&a));
			(Some(g), a, api)
		},
		[a] => {
			let a = decode_lossy(a);
			let api = format!("https://clojars.org/api/artifacts/{}", segment(&a));
			(None, a, api)
		},
		_ => return None,
	};
	fetch_json(api, move |payload, _| {
		let data = payload
			.as_array()
			.map_or(&payload, |a| a.first().unwrap_or(&Value::Null));
		if !data.is_object() {
			return None;
		}
		let group_name = first_str(data, &["group_name", "group"]).or(group.as_deref());
		let artifact_name = first_str(data, &["jar_name", "artifact", "name"]).unwrap_or(&artifact);
		let downloads = ["downloads", "downloads_total", "total_downloads"]
			.into_iter()
			.find_map(|k| f64_of(data, k));
		let display = match group_name {
			Some(g) if g != artifact_name => format!("{g}/{artifact_name}"),
			_ => artifact_name.to_owned(),
		};
		let deps = data
			.get("dependencies")
			.filter(|v| !v.is_null())
			.or_else(|| data.get("deps"));
		let mut md = Md::new(&display);
		md.desc(first_str(data, &["description", "summary"]))
			.kv("Group", group_name)
			.kv_req("Artifact", artifact_name)
			.kv("Latest", first_str(data, &["latest_version", "version"]))
			.kv("Downloads", downloads.map(format_number))
			.kv("Homepage", first_str(data, &["homepage", "url"]))
			.list_kv("Licenses", &format_licenses(data.get("licenses")))
			.bullets("Dependencies", &format_deps(deps))
			.done("clojars", display, "Fetched via Clojars API")
	})
}

fn format_licenses(value: Option<&Value>) -> Vec<String> {
	let Some(entries) = value.and_then(Value::as_array) else {
		return Vec::new();
	};
	entries
		.iter()
		.filter_map(|e| {
			if let Some(s) = e.as_str().map(str::trim).filter(|s| !s.is_empty()) {
				return Some(s.to_owned());
			}
			match (str_of(e, "name"), str_of(e, "url")) {
				(Some(n), Some(u)) => Some(format!("{n} ({u})")),
				(n, u) => n.or(u).map(str::to_owned),
			}
		})
		.collect()
}

fn pair_str(name: &str, ver: Option<&str>) -> String {
	ver.map_or_else(|| name.to_owned(), |v| format!("{name}: {v}"))
}

fn format_deps(value: Option<&Value>) -> Vec<String> {
	let Some(val) = value else { return Vec::new() };
	if let Some(entries) = val.as_array() {
		return entries
			.iter()
			.filter_map(|e| {
				if let Some(s) = e.as_str().map(str::trim).filter(|s| !s.is_empty()) {
					return Some(s.to_owned());
				}
				if let Some(p) = e.as_array() {
					let n = p.first()?.as_str()?.trim();
					let v = p
						.get(1)
						.and_then(Value::as_str)
						.map(str::trim)
						.filter(|s| !s.is_empty());
					return (!n.is_empty()).then(|| pair_str(n, v));
				}
				let n = first_str(e, &["name", "artifact", "jar_name"])?;
				Some(pair_str(n, str_of(e, "version")))
			})
			.collect();
	}
	val.as_object()
		.into_iter()
		.flatten()
		.filter_map(|(k, v)| {
			let ver = v.as_str().map(str::trim).filter(|s| !s.is_empty());
			(ver.is_some() || !k.trim().is_empty()).then(|| pair_str(k, ver))
		})
		.collect()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_two_segment_page_uses_the_group_and_artifact_api() {
		let entry = json!({
			"group_name": "org.clojure", "jar_name": "clojure", "latest_version": "1.11.1",
			"description": "Clojure core", "downloads": 5_432_100, "homepage": "https://clojure.org",
			"licenses": [{ "name": "EPL-1.0", "url": "https://www.eclipse.org/legal/epl-v10.html" }, "MIT"],
			"dependencies": [["org.clojure", "spec.alpha"], { "name": "core.specs.alpha", "version": "0.2.62" }]
		});
		let mut requests = Vec::new();
		let done = run("https://clojars.org/org.clojure/clojure", |request| {
			requests.push(request.url.clone());
			Fetched::json(&entry)
		})
		.unwrap();
		assert_eq!(requests, ["https://clojars.org/api/artifacts/org.clojure/clojure"]);
		assert_eq!((done.method, done.title.as_deref()), ("clojars", Some("org.clojure/clojure")));
		assert_eq!(
			done.markdown,
			"# org.clojure/clojure\n\nClojure core\n\n**Group:** org.clojure\n**Artifact:** clojure\n**Latest:** 1.11.1\n**Downloads:** 5.4M\n**Homepage:** https://clojure.org\n**Licenses:** EPL-1.0 (https://www.eclipse.org/legal/epl-v10.html), MIT\n\n## Dependencies\n\n- org.clojure: spec.alpha\n- core.specs.alpha: 0.2.62\n"
		);
	}

	#[test]
	fn a_single_segment_page_reads_the_first_element_of_an_array_payload() {
		let done = run("https://clojars.org/ring", |request| {
			assert_eq!(request.url, "https://clojars.org/api/artifacts/ring");
			Fetched::json(&json!([{
				"artifact": "ring", "version": "1.9.0", "description": "HTTP server",
				"dependencies": { "ring-core": "1.9.0" }
			}]))
		})
		.unwrap();
		assert_eq!(
			done.markdown,
			"# ring\n\nHTTP server\n\n**Artifact:** ring\n**Latest:** 1.9.0\n\n## Dependencies\n\n- \
			 ring-core: 1.9.0\n"
		);
	}

	#[test]
	fn other_hosts_deep_paths_and_failures_fall_through() {
		assert_eq!(run("https://example.com/ring", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://clojars.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://clojars.org/group/artifact/extra", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://clojars.org/ring", |_| Fetched::status(404)), None);
		assert_eq!(run("https://clojars.org/ring", |_| Fetched::json(&json!("nope"))), None);
	}
}
