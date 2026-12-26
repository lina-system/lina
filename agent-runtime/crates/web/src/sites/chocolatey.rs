//! Chocolatey (`community.chocolatey.org/packages/<name>[/<version>]`): package
//! metadata from the `NuGet` v2 `OData` endpoint, which answers JSON when asked
//! for it and Atom XML otherwise.

use url::Url;

use super::{
	Action, Context, Fetch, Fetched, Site, arr_of, fetch, format_number,
	helpers::{Md, path_segs},
	iso_date, segment, str_of, u64_of,
};

pub const SITE: Site = Site { name: "chocolatey", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("chocolatey.org") {
		return None;
	}
	let segs = path_segs(url)?;
	let ["packages", name, rest @ ..] = segs.as_slice() else {
		return None;
	};
	let name = (*name).to_owned();
	let filter = format!("Id%20eq%20'{}'", segment(&name));
	let query = match rest.first() {
		Some(v) => format!("$filter={filter}%20and%20Version%20eq%20'{}'", segment(v)),
		None => format!("$filter={filter}&$orderby=Version%20desc&$top=1"),
	};
	let api = format!("https://community.chocolatey.org/api/v2/Packages()?{query}");
	let req = Fetch::get(api).header("Accept", "application/atom+xml, application/xml");
	fetch(req, move |reply, _| {
		if !reply.ok() {
			return None;
		}
		let pkg = parse_json(&reply).or_else(|| parse_xml(&reply))?;
		let title = pkg
			.s("Title")
			.unwrap_or_else(|| pkg.s("Id").unwrap_or_default());
		render(&pkg, &name).done("chocolatey", title, "Fetched via Chocolatey NuGet API")
	})
}

enum Entry {
	Json(serde_json::Value),
	Xml(String),
}

impl Entry {
	fn s(&self, key: &str) -> Option<String> {
		match self {
			Self::Json(v) => str_of(v, key).map(str::to_owned),
			Self::Xml(xml) => xml_field(xml, key),
		}
	}

	fn n(&self, key: &str) -> Option<u64> {
		match self {
			Self::Json(v) => u64_of(v, key),
			Self::Xml(xml) => xml_field(xml, key)?.parse().ok(),
		}
	}
}

fn parse_json(reply: &Fetched) -> Option<Entry> {
	let data = reply.json_value()?;
	let entry = arr_of(data.get("d")?, "results").first()?;
	Some(Entry::Json(entry.clone()))
}

fn parse_xml(reply: &Fetched) -> Option<Entry> {
	let xml = reply.body_text()?;
	xml_field(&xml, "Id")?;
	Some(Entry::Xml(xml))
}

fn xml_field(xml: &str, field: &str) -> Option<String> {
	let lower = xml.to_ascii_lowercase();
	let field = field.to_ascii_lowercase();
	let (open, close) = (format!("<d:{field}"), format!("</d:{field}>"));
	let mut pos = 0;
	while let Some(off) = lower[pos..].find(&open) {
		pos += off + open.len();
		let Some(gt) = lower[pos..].find('>') else {
			continue;
		};
		let start = pos + gt + 1;
		let Some(end) = lower[start..].find(&close) else {
			continue;
		};
		if let Some(val) = xml
			.get(start..start + end)
			.map(str::trim)
			.filter(|s| !s.is_empty())
		{
			return Some(val.to_owned());
		}
		pos = start;
	}
	None
}

fn render(pkg: &Entry, name: &str) -> Md {
	let id = pkg.s("Id").unwrap_or_default();
	let title = pkg.s("Title");
	let summary = pkg.s("Summary");
	let desc = pkg.s("Description");
	let mut md = Md::new(title.as_deref().unwrap_or(&id));
	md.desc(
		summary
			.as_deref()
			.or_else(|| desc.as_deref().map(|d| d.split("\n\n").next().unwrap_or(d))),
	)
	.row_str(&[
		("Version", Some(pkg.s("Version").unwrap_or_default())),
		("Authors", pkg.s("Authors")),
	]);
	if let Some(total) = pkg.n("DownloadCount") {
		md.fmt(format_args!("**Total Downloads:** {}", format_number(total as f64)));
		if let Some(vd) = pkg.n("VersionDownloadCount") {
			md.fmt(format_args!(" · **Version Downloads:** {}", format_number(vd as f64)));
		}
		md.nl();
	}
	md.kv("Published", pkg.s("Published").as_deref().and_then(iso_date))
		.nl()
		.kv("Project URL", pkg.s("ProjectUrl"))
		.kv("Source", pkg.s("PackageSourceUrl"))
		.kv("License", pkg.s("LicenseUrl"));
	if let Some(tags) = pkg.s("Tags") {
		let tags: Vec<_> = tags.split_whitespace().collect();
		md.list_kv("Tags", &tags);
	}
	if desc.as_deref() != summary.as_deref() {
		md.section("Description", desc.as_deref());
	}
	md.section("Release Notes", pkg.s("ReleaseNotes"));
	let deps: Vec<_> = pkg
		.s("Dependencies")
		.unwrap_or_default()
		.split('|')
		.filter(|d| !d.trim().is_empty())
		.map(|d| match d.split_once(':') {
			Some((k, v)) => format!("{k}: {}", v.split(':').next().unwrap_or_default()),
			None => d.to_owned(),
		})
		.collect();
	md.bullets("Dependencies", &deps)
		.fmt(format_args!("\n---\n**Install:** `choco install {name}`\n"));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_package_page_renders_the_json_odata_entry() {
		let entry = json!({ "d": { "results": [{
			"Id": "git", "Version": "2.45.1", "Title": "Git", "Summary": "Distributed version control",
			"Authors": "The Git Development Community", "ProjectUrl": "https://git-scm.com/",
			"PackageSourceUrl": "https://github.com/chocolatey-community/chocolatey-packages",
			"Tags": "git  vcs", "DownloadCount": 12_345_678, "VersionDownloadCount": 1_234,
			"Published": "2024-04-30T12:00:00Z", "LicenseUrl": "https://git-scm.com/about/free-and-open-source",
			"ReleaseNotes": "Security fixes", "Dependencies": "chocolatey-core.extension:1.4.0|git.install:2.45.1",
			"Description": "Git is a distributed version control system.\n\nA longer second paragraph."
		}] } });
		let mut requests = Vec::new();
		let done = run("https://community.chocolatey.org/packages/git", |request| {
			requests.push(request.url.clone());
			Fetched::json(&entry)
		})
		.unwrap();
		assert_eq!(
			requests,
			["https://community.chocolatey.org/api/v2/Packages()?$filter=Id%20eq%20'git'&$orderby=Version%20desc&$top=1"]
		);
		assert_eq!((done.method, done.title.as_deref()), ("chocolatey", Some("Git")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Git\n\nDistributed version control\n\n**Version:** 2.45.1 · **Authors:** The Git \
			 Development Community\n**Total Downloads:** 12M · **Version Downloads:** \
			 1.2K\n**Published:** 2024-04-30\n\n"
		));
		assert!(md.contains(
			"**Project URL:** https://git-scm.com/\n**Source:** https://github.com/chocolatey-community/chocolatey-packages\n**License:** https://git-scm.com/about/free-and-open-source\n"
		));
		assert!(md.contains("**Tags:** git, vcs\n"));
		assert!(md.contains(
			"\n## Description\n\nGit is a distributed version control system.\n\nA longer second \
			 paragraph.\n"
		));
		assert!(md.contains("\n## Release Notes\n\nSecurity fixes\n"));
		assert!(md.contains(
			"\n## Dependencies\n\n- chocolatey-core.extension: 1.4.0\n- git.install: 2.45.1\n"
		));
		assert!(md.ends_with("\n---\n**Install:** `choco install git`\n"));
	}

	#[test]
	fn the_atom_xml_reply_is_parsed_when_the_api_answers_xml() {
		let xml = concat!(
			r#"<feed xmlns:d="http://schemas.microsoft.com/ado/2007/08/dataservices">"#,
			r#"<entry><content><m:properties><d:Id>git</d:Id><d:Version>2.44.0</d:Version>"#,
			r#"<d:Description>Git for Windows</d:Description>"#,
			r#"<d:Dependencies>git.install:2.44.0</d:Dependencies></m:properties></content></entry></feed>"#
		);
		let done = run("https://community.chocolatey.org/packages/git/2.44.0", |request| {
			assert_eq!(
				request.url,
				"https://community.chocolatey.org/api/v2/Packages()?$filter=Id%20eq%20'git'%20and%20Version%20eq%20'2.44.0'"
			);
			Fetched::text("application/atom+xml", xml)
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("git"));
		assert!(
			done
				.markdown
				.starts_with("# git\n\nGit for Windows\n\n**Version:** 2.44.0\n")
		);
		assert!(
			done
				.markdown
				.contains("\n## Dependencies\n\n- git.install: 2.44.0\n")
		);
	}

	#[test]
	fn other_hosts_other_paths_and_failures_fall_through() {
		assert_eq!(run("https://example.com/packages/git", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://community.chocolatey.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://community.chocolatey.org/packages/git", |_| Fetched::status(503)),
			None
		);
		assert_eq!(
			run("https://community.chocolatey.org/packages/git", |_| Fetched::text(
				"application/atom+xml",
				"<feed/>"
			)),
			None
		);
	}
}
