//! Maven Central (`search.maven.org/artifact/...`,
//! `mvnrepository.com/artifact/...`): artifact metadata from the Solr API plus
//! dependency snippets.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of, format_number,
	helpers::{Md, fetch_json, host_segs},
	iso_date, segment, str_of, strs_of, u64_of, unix_date,
};

pub const SITE: Site = Site { name: "maven", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["search.maven.org", "mvnrepository.com", "www.mvnrepository.com"])?;
	let ["artifact", group, artifact, rest @ ..] = segs.as_slice() else {
		return None;
	};
	let (group, artifact) = ((*group).to_owned(), (*artifact).to_owned());
	let version = rest.first().copied().map(str::to_owned);
	let api = format!(
		"https://search.maven.org/solrsearch/select?q=g:{}+AND+a:{}&wt=json&rows=1",
		segment(&group),
		segment(&artifact)
	);
	fetch_json(api, move |data, _| {
		let resp = data.get("response")?;
		if u64_of(resp, "numFound").unwrap_or(0) == 0 {
			return None;
		}
		let doc = arr_of(resp, "docs").first()?;
		let g = str_of(doc, "g").unwrap_or(&group);
		let a = str_of(doc, "a").unwrap_or(&artifact);
		let latest = str_of(doc, "latestVersion").unwrap_or_default();
		let ver = version.as_deref().unwrap_or(latest);
		let title = format!("{g}:{a}");
		let mut md = Md::new(&title);
		md.kv_req("Group ID", g)
			.kv_req("Artifact ID", a)
			.fmt(format_args!("**Latest Version:** {latest}"));
		if let Some(v) = version.as_deref().filter(|v| *v != latest) {
			md.fmt(format_args!(" (viewing {v})"));
		}
		md.nl()
			.kv("Packaging", str_of(doc, "p"))
			.kv(
				"Versions",
				f64_of(doc, "versionCount")
					.filter(|c| *c != 0.0)
					.map(format_number),
			)
			.kv("Last Updated", iso_from_millis(doc.get("timestamp")))
			.fmt(format_args!(
				"\n## Maven Dependency\n\n```xml\n<dependency>\n    <groupId>{g}</groupId>\n    \
				 <artifactId>{a}</artifactId>\n    <version>{ver}</version>\n</dependency>\n```\n\n## \
				 Gradle Dependency\n\n```groovy\nimplementation '{g}:{a}:{ver}'\n```\n\n## Gradle \
				 (Kotlin DSL)\n\n```kotlin\nimplementation(\"{g}:{a}:{ver}\")\n```\n"
			));
		let exts: Vec<_> = strs_of(doc, "ec")
			.into_iter()
			.filter(|e| *e != "-")
			.collect();
		md.bullets("Available Extensions", &exts)
			.fmt(format_args!(
				"\n## Links\n\n- [Maven Central](https://search.maven.org/artifact/{g}/{a}/{ver}/jar)\n\
				 - [MVN Repository](https://mvnrepository.com/artifact/{g}/{a}/{ver})\n"
			))
			.done("maven", title, "Fetched via Maven Central API")
	})
}

fn iso_from_millis(value: Option<&Value>) -> Option<String> {
	match value? {
		Value::Number(n) => n.as_i64().filter(|m| *m != 0).map(|m| unix_date(m / 1000)),
		Value::String(s) => {
			let s = s.trim();
			iso_date(s).map(str::to_owned).or_else(|| {
				s.parse::<i64>()
					.ok()
					.filter(|m| *m != 0)
					.map(|m| unix_date(m / 1000))
			})
		},
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn search() -> Value {
		json!({ "response": { "numFound": 1, "docs": [{
			"id": "org.apache.commons:commons-lang3:3.12.0", "g": "org.apache.commons", "a": "commons-lang3",
			"latestVersion": "3.12.0", "p": "jar", "timestamp": 1_704_067_200_000_i64, "versionCount": 22,
			"ec": ["-sources.jar", "-javadoc.jar", "-"]
		}] } })
	}

	#[test]
	fn an_artifact_renders_with_dependency_snippets() {
		let mut requests = Vec::new();
		let done =
			run("https://search.maven.org/artifact/org.apache.commons/commons-lang3", |request| {
				requests.push(request.url.clone());
				Fetched::json(&search())
			})
			.unwrap();
		assert_eq!(requests, [
			"https://search.maven.org/solrsearch/select?q=g:org.apache.commons+AND+a:commons-lang3&wt=json&rows=1"
		]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("maven", Some("org.apache.commons:commons-lang3"))
		);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# org.apache.commons:commons-lang3\n\n**Group ID:** org.apache.commons\n**Artifact \
			 ID:** commons-lang3\n**Latest Version:** 3.12.0\n**Packaging:** jar\n**Versions:** \
			 22\n**Last Updated:** 2024-01-01\n"
		));
		assert!(md.contains(
			"## Maven Dependency\n\n```xml\n<dependency>\n    \
			 <groupId>org.apache.commons</groupId>\n    <artifactId>commons-lang3</artifactId>\n    \
			 <version>3.12.0</version>\n</dependency>\n```\n"
		));
		assert!(md.contains(
			"## Gradle Dependency\n\n```groovy\nimplementation \
			 'org.apache.commons:commons-lang3:3.12.0'\n```\n"
		));
		assert!(md.contains(
			"## Gradle (Kotlin \
			 DSL)\n\n```kotlin\nimplementation(\"org.apache.commons:commons-lang3:3.12.0\")\n```\n"
		));
		assert!(md.contains("## Available Extensions\n\n- -sources.jar\n- -javadoc.jar\n"));
		assert!(md.ends_with("## Links\n\n- [Maven Central](https://search.maven.org/artifact/org.apache.commons/commons-lang3/3.12.0/jar)\n- [MVN Repository](https://mvnrepository.com/artifact/org.apache.commons/commons-lang3/3.12.0)\n"));
		assert_eq!(done.notes, ["Fetched via Maven Central API"]);
	}

	#[test]
	fn a_viewed_version_is_flagged_but_the_latest_version_is_displayed() {
		let done =
			run("https://mvnrepository.com/artifact/org.apache.commons/commons-lang3/3.11.0", |_| {
				Fetched::json(&search())
			})
			.unwrap();
		assert!(
			done
				.markdown
				.contains("**Latest Version:** 3.12.0 (viewing 3.11.0)\n")
		);
		assert!(done.markdown.contains("<version>3.11.0</version>"));
	}

	#[test]
	fn other_pages_and_failed_lookups_fall_through() {
		assert_eq!(run("https://search.maven.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/artifact/a/b", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://search.maven.org/artifact/org.apache.commons/commons-lang3", |_| {
				Fetched::json(&json!({ "response": { "numFound": 0, "docs": [] } }))
			}),
			None
		);
	}
}
