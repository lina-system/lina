//! SPDX (`spdx.org/licenses/<id>`). The license list's JSON carries the
//! metadata, cross references and full license text in one request.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, decode_segment,
	helpers::{Md, fetch_json, host_segs, push_unique, strip_suffix_icase},
	html_to_markdown, i64_of, segment, str_of, strs_of,
};

pub const SITE: Site = Site { name: "spdx", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["spdx.org", "www.spdx.org"])?;
	let ["licenses", raw] = segs.as_slice() else {
		return None;
	};
	let encoded = strip_suffix_icase(raw, ".html")
		.filter(|s| !s.is_empty())
		.unwrap_or(raw);
	let id = decode_segment(encoded)?.into_owned();
	if id.is_empty() {
		return None;
	}
	fetch_json(format!("https://spdx.org/licenses/{}.json", segment(&id)), move |lic, _| {
		let title = str_of(&lic, "name")
			.or_else(|| str_of(&lic, "licenseId"))
			.unwrap_or(&id);
		let yn = |k| match lic.get(k).and_then(Value::as_bool) {
			Some(true) => "Yes",
			Some(false) => "No",
			None => "Unknown",
		};
		let mut refs: Vec<_> = arr_of(&lic, "crossRef")
			.iter()
			.filter_map(|r| Some((i64_of(r, "order").unwrap_or(0), str_of(r, "url")?)))
			.collect();
		refs.sort_by_key(|&(o, _)| o);
		let mut urls: Vec<_> = refs.into_iter().map(|(_, u)| u).collect();
		for u in strs_of(&lic, "seeAlso") {
			push_unique(&mut urls, u);
		}
		let text = str_of(&lic, "licenseText")
			.map(str::to_owned)
			.or_else(|| str_of(&lic, "licenseTextHtml").map(|h| html_to_markdown(h, None)));
		let mut md = Md::new(title);
		md.kv_req("License ID", format_args!("`{}`", str_of(&lic, "licenseId").unwrap_or(&id)))
			.kv_req("OSI Approved", yn("isOsiApproved"))
			.kv_req("FSF Libre", yn("isFsfLibre"))
			.section(
				"Description",
				str_of(&lic, "licenseComments").or_else(|| str_of(&lic, "comment")),
			)
			.bullets("Cross References", &urls);
		if let Some(t) = text {
			md.fmt(format_args!("\n## License Text\n\n```\n{t}\n```\n"));
		}
		md.done("spdx-api", title, "Fetched via SPDX license API")
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_license_page_renders_metadata_references_and_text() {
		let license = json!({
			"licenseId": "MIT", "name": "MIT License", "isOsiApproved": true, "isFsfLibre": true,
			"licenseText": "Permission is hereby granted, free of charge.",
			"licenseComments": "A permissive license.",
			"crossRef": [
				{ "url": "https://x.test/dup", "order": 2 },
				{ "url": "https://spdx.org/licenses/MIT.json", "order": 1 }
			],
			"seeAlso": ["https://opensource.org/licenses/MIT", "https://x.test/dup"]
		});
		let mut requests = Vec::new();
		let done = run("https://spdx.org/licenses/MIT", |request| {
			requests.push(request.url.clone());
			Fetched::json(&license)
		})
		.unwrap();
		assert_eq!(requests, ["https://spdx.org/licenses/MIT.json"]);
		assert_eq!((done.method, done.title.as_deref()), ("spdx-api", Some("MIT License")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# MIT License\n\n**License ID:** `MIT`\n**OSI Approved:** Yes\n**FSF Libre:** Yes\n"
		));
		assert!(md.contains("\n## Description\n\nA permissive license.\n"));
		assert!(md.contains("\n## Cross References\n\n- https://spdx.org/licenses/MIT.json\n- https://x.test/dup\n- https://opensource.org/licenses/MIT\n"));
		assert!(md.contains(
			"\n## License Text\n\n```\nPermission is hereby granted, free of charge.\n```\n"
		));
		assert_eq!(done.notes, ["Fetched via SPDX license API"]);
	}

	#[test]
	fn the_html_text_and_missing_flags_are_handled() {
		let done = run("https://www.spdx.org/licenses/X.html", |request| {
			assert_eq!(request.url, "https://spdx.org/licenses/X.json");
			Fetched::json(
				&json!({ "licenseId": "X", "name": "X License", "licenseTextHtml": "<p>Read <b>me</b>.</p>" }),
			)
		})
		.unwrap();
		assert!(
			done
				.markdown
				.contains("**OSI Approved:** Unknown\n**FSF Libre:** Unknown\n")
		);
		assert!(
			done
				.markdown
				.contains("\n## License Text\n\n```\nRead **me**.\n```\n")
		);
		assert!(!done.markdown.contains("## Description"));
	}

	#[test]
	fn other_paths_and_api_failures_fall_through() {
		for url in [
			"https://spdx.org/licenses/",
			"https://spdx.org/licenses/MIT/extra",
			"https://example.test/licenses/MIT",
		] {
			assert_eq!(run(url, |_| panic!("no fetch expected")), None, "{url}");
		}
		assert_eq!(run("https://spdx.org/licenses/MIT", |_| Fetched::status(404)), None);
	}
}
