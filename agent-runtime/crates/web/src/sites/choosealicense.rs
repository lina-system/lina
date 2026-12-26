//! Choose a License (`choosealicense.com/licenses/<slug>` and `/appendix`):
//! the license's YAML front matter (title, SPDX id, permissions, conditions,
//! limitations) plus its full text, from the site's own raw files.

use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch,
	helpers::{Md, decode_lossy, host_is},
};

pub const SITE: Site = Site { name: "choosealicense", open };

const RAW: &str = "https://raw.githubusercontent.com/github/choosealicense.com/gh-pages";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["choosealicense.com", "www.choosealicense.com"]) {
		return None;
	}
	let path = url.path().strip_suffix('/').unwrap_or_else(|| url.path());
	let (slug, raw, source) = if let Some((pfx, s)) = path.strip_prefix('/')?.split_once('/')
		&& pfx.eq_ignore_ascii_case("licenses")
		&& !s.is_empty()
		&& !s.contains('/')
	{
		let slug = decode_lossy(s).to_lowercase();
		(slug.clone(), format!("{RAW}/_licenses/{slug}.txt"), format!("/licenses/{slug}/"))
	} else if path.eq_ignore_ascii_case("/appendix") {
		("appendix".to_owned(), format!("{RAW}/_pages/appendix.md"), "/appendix".to_owned())
	} else {
		return None;
	};
	fetch(Fetch::get(raw).header("Accept", "text/plain"), move |reply, _| {
		let content = reply.body_text()?;
		let (fm, body) = parse_frontmatter(&content);
		let title = fm.title.unwrap_or_else(|| format_label(&slug));
		let mut md = Md::new(&title);
		md.desc(fm.description.as_deref())
			.kv_req("SPDX ID", fm.spdx_id.as_deref().unwrap_or("Unknown"))
			.kv_req("Source", format_args!("https://choosealicense.com{source}"));
		for (heading, items) in [
			("Permissions", &fm.permissions),
			("Conditions", &fm.conditions),
			("Limitations", &fm.limitations),
		] {
			let items: Vec<_> = if items.is_empty() {
				vec!["None listed".to_owned()]
			} else {
				items.iter().map(|s| format_label(s)).collect()
			};
			md.bullets(heading, &items);
		}
		md.hr_section("License Text", Some(body.trim()).filter(|s| !s.is_empty()))
			.done("choosealicense", title, "Fetched via Choose a License")
	})
}

#[derive(Default)]
struct Frontmatter {
	title:       Option<String>,
	spdx_id:     Option<String>,
	description: Option<String>,
	permissions: Vec<String>,
	conditions:  Vec<String>,
	limitations: Vec<String>,
}

fn parse_frontmatter(content: &str) -> (Frontmatter, String) {
	let norm = content.replace("\r\n", "\n").replace('\r', "\n");
	let mut fm = Frontmatter::default();
	let Some(rest) = norm.strip_prefix("---") else {
		return (fm, norm.trim().to_owned());
	};
	let (meta, body) = if let Some((m, b)) = rest.split_once("\n---\n") {
		(m, b.trim().to_owned())
	} else if let Some(m) = rest.strip_suffix("\n---") {
		(m, String::new())
	} else {
		return (fm, norm.trim().to_owned());
	};
	let mut key = "";
	for line in meta
		.lines()
		.map(str::trim)
		.filter(|l| !l.is_empty() && !l.starts_with('#'))
	{
		if let Some(item) = line
			.strip_prefix("- ")
			.map(str::trim)
			.filter(|s| !s.is_empty())
		{
			let list = match key {
				"permissions" => &mut fm.permissions,
				"conditions" => &mut fm.conditions,
				"limitations" => &mut fm.limitations,
				_ => continue,
			};
			list.push(item.to_owned());
			continue;
		}
		let Some((name, val)) = line.split_once(':') else {
			continue;
		};
		key = name.trim();
		let val = val.trim().trim_matches(['"', '\'']);
		let opt = (!val.is_empty()).then(|| val.to_owned());
		match key {
			"title" => fm.title = opt,
			"spdx-id" | "spdxId" => fm.spdx_id = opt,
			"description" => fm.description = opt,
			"permissions" => fm.permissions = split_list(val),
			"conditions" => fm.conditions = split_list(val),
			"limitations" => fm.limitations = split_list(val),
			_ => {},
		}
	}
	(fm, body)
}

fn split_list(value: &str) -> Vec<String> {
	value
		.strip_prefix('[')
		.and_then(|r| r.strip_suffix(']'))
		.unwrap_or(value)
		.split(',')
		.map(str::trim)
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
		.collect()
}

fn format_label(value: &str) -> String {
	let words: Vec<_> = value
		.split(|c: char| c == '-' || c == '_' || c.is_whitespace())
		.filter(|s| !s.is_empty())
		.collect();
	if words.is_empty() {
		return value.to_owned();
	}
	let joined = words.join(" ");
	let mut chars = joined.chars();
	chars
		.next()
		.unwrap_or_default()
		.to_uppercase()
		.chain(chars)
		.collect()
}

#[cfg(test)]
mod tests {
	use super::super::{Fetched, testing::run};

	const MIT: &str = concat!(
		"---\ntitle: MIT License\nspdx-id: MIT\nfeatured: true\n\n",
		"description: A short and simple permissive license.\n\n",
		"using:\n  Babel: https://github.com/babel/babel/blob/master/LICENSE\n\n",
		"permissions:\n  - commercial-use\n  - modifications\n\nconditions:\n  - \
		 include-copyright\n\n",
		"limitations:\n  - liability\n  - warranty\n\n---\n",
		"MIT License\n\nCopyright (c) [year] [fullname]\n\nPermission is hereby granted...\n"
	);

	#[test]
	fn a_license_page_reads_the_raw_license_and_its_metadata() {
		let mut requests = Vec::new();
		let done = run("https://choosealicense.com/licenses/mit/", |request| {
			requests.push(request.url.clone());
			Fetched::text("text/plain", MIT)
		})
		.unwrap();
		assert_eq!(requests, [
			"https://raw.githubusercontent.com/github/choosealicense.com/gh-pages/_licenses/mit.txt"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("choosealicense", Some("MIT License")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# MIT License\n\nA short and simple permissive license.\n\n**SPDX ID:** MIT\n**Source:** https://choosealicense.com/licenses/mit/\n\n"
		));
		assert!(md.contains("## Permissions\n\n- Commercial use\n- Modifications\n\n"));
		assert!(md.contains("## Conditions\n\n- Include copyright\n\n"));
		assert!(md.contains("## Limitations\n\n- Liability\n- Warranty\n\n"));
		assert!(md.ends_with(
			"---\n\n## License Text\n\nMIT License\n\nCopyright (c) [year] [fullname]\n\nPermission \
			 is hereby granted...\n"
		));
	}

	#[test]
	fn a_page_without_front_matter_gets_placeholder_sections() {
		let done = run("https://www.choosealicense.com/appendix/", |request| {
			assert_eq!(request.url, "https://raw.githubusercontent.com/github/choosealicense.com/gh-pages/_pages/appendix.md");
			Fetched::text("text/plain", "# Appendix\n\nSome prose.\n")
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("Appendix"));
		assert_eq!(
			done.markdown,
			"# Appendix\n\n**SPDX ID:** Unknown\n**Source:** https://choosealicense.com/appendix\n\n## Permissions\n\n- None listed\n\n## Conditions\n\n- None listed\n\n## Limitations\n\n- None listed\n\n---\n\n## License Text\n\n# Appendix\n\nSome prose.\n"
		);
	}

	#[test]
	fn other_hosts_other_paths_and_failures_fall_through() {
		assert_eq!(run("https://choosealicense.com/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.com/licenses/mit", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://choosealicense.com/licenses/mit", |_| Fetched::status(404)), None);
	}
}
