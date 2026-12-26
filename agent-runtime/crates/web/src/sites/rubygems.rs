//! `RubyGems` (`rubygems.org/gems/<name>`): gem metadata, download counts and
//! dependency lists from the `RubyGems` API.

use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, count_str, fetch_json, host_segs},
	segment, str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "rubygems", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["rubygems.org", "www.rubygems.org"])?;
	let ["gems", name, ..] = segs.as_slice() else {
		return None;
	};
	let name = (*name).to_owned();
	fetch_json(format!("https://rubygems.org/api/v1/gems/{}.json", segment(&name)), move |gem, _| {
		gem.get("name")?;
		let title = str_of(&gem, "name").unwrap_or(&name);
		let lic = strs_of(&gem, "licenses").join(", ");
		let mut md = Md::new(title);
		md.desc(str_of(&gem, "info"))
			.row(&[
				("Version", Some(str_of(&gem, "version").unwrap_or("unknown"))),
				("License", (!lic.is_empty()).then_some(lic.as_str())),
			])
			.fmt(format_args!("**Total Downloads:** {}", count_str(&gem, "downloads")));
		if let Some(vd) = u64_of(&gem, "version_downloads").filter(|n| *n > 0) {
			md.fmt(format_args!(" · **Version Downloads:** {}", format_number(vd as f64)));
		}
		md.raw("\n\n").kvs(&gem, &[
			("Homepage", "homepage_uri"),
			("Source Code", "source_code_uri"),
			("Documentation", "documentation_uri"),
			("Authors", "authors"),
		]);
		for (k, heading) in
			[("runtime", "Runtime Dependencies"), ("development", "Development Dependencies")]
		{
			let items: Vec<_> = gem
				.get("dependencies")
				.map_or(&[][..], |d| arr_of(d, k))
				.iter()
				.map(|d| {
					format!(
						"{} {}",
						str_of(d, "name").unwrap_or(""),
						str_of(d, "requirements").unwrap_or("")
					)
				})
				.collect();
			md.bullets(heading, &items);
		}
		md.done("rubygems", title, "Fetched via RubyGems API")
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"name": "rails", "version": "7.1.3", "info": "Full-stack web framework.",
			"authors": "David Heinemeier Hansson", "licenses": ["MIT"],
			"homepage_uri": "https://rubyonrails.org", "source_code_uri": "https://github.com/rails/rails",
			"documentation_uri": "https://api.rubyonrails.org", "downloads": 456_789_012, "version_downloads": 12_345,
			"dependencies": {
				"runtime": [{ "name": "activesupport", "requirements": "= 7.1.3" }],
				"development": [{ "name": "rake", "requirements": ">= 12.2" }]
			}
		})
	}

	#[test]
	fn a_gem_page_reads_the_api() {
		let mut requests = Vec::new();
		let done = run("https://rubygems.org/gems/rails", |request| {
			requests.push(request.url.clone());
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(requests, ["https://rubygems.org/api/v1/gems/rails.json"]);
		assert_eq!((done.method, done.title.as_deref()), ("rubygems", Some("rails")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# rails\n\nFull-stack web framework.\n\n**Version:** 7.1.3 · **License:** MIT\n**Total Downloads:** 457M · **Version Downloads:** 12K\n\n**Homepage:** https://rubyonrails.org\n**Source Code:** https://github.com/rails/rails\n**Documentation:** https://api.rubyonrails.org\n**Authors:** David Heinemeier Hansson\n"
		));
		assert!(md.contains("\n## Runtime Dependencies\n\n- activesupport = 7.1.3\n"));
		assert!(md.contains("\n## Development Dependencies\n\n- rake >= 12.2\n"));
		assert_eq!(done.notes, ["Fetched via RubyGems API"]);
	}

	#[test]
	fn a_gem_without_links_or_dependencies_is_still_rendered() {
		let done = run("https://www.rubygems.org/gems/sinatra", |_| {
			Fetched::json(&json!({ "name": "sinatra", "version": "4.0.0", "downloads": 999 }))
		})
		.unwrap();
		assert_eq!(done.markdown, "# sinatra\n\n**Version:** 4.0.0\n**Total Downloads:** 999\n\n");
		assert!(!done.markdown.contains("Dependencies"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://rubygems.org/search?q=rails", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://rubygems.org/gems/rails", |_| Fetched::status(404)), None);
	}
}
