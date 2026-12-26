//! Hackage (`hackage.haskell.org/package/<name>`): the package's latest version
//! from the JSON version map, then its metadata from the latest `.cabal` file.

use std::cmp::Ordering;

use url::Url;

use super::{
	Action, Context, Fetch, Site, decode_segment, fetch,
	helpers::{Md, fetch_json, host_segs, is_digits},
	segment,
};

pub const SITE: Site = Site { name: "hackage", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["hackage.haskell.org"])?;
	let ["package", raw, ..] = segs.as_slice() else {
		return None;
	};
	let pkg = decode_segment(raw)?.into_owned();
	let versions = format!("https://hackage.haskell.org/package/{}.json", segment(&pkg));
	fetch_json(versions, move |versions, _| {
		let latest = versions
			.as_object()?
			.keys()
			.max_by(|a, b| compare_versions(a, b))?
			.to_owned();
		let cabal = format!(
			"https://hackage.haskell.org/package/{}-{}/{}.cabal",
			segment(&pkg),
			segment(&latest),
			segment(&pkg)
		);
		fetch(Fetch::get(cabal).header("Accept", "text/plain"), move |reply, _| {
			let body = reply.body_text()?;
			let f = |k| field(&body, k);
			let title = f("name").unwrap_or_else(|| pkg.clone());
			let mut md = Md::new(&title);
			md.desc(f("synopsis")).row_str(&[
				("Version", Some(f("version").unwrap_or(latest))),
				("License", f("license")),
			]);
			for (label, key) in [
				("Author", "author"),
				("Maintainer", "maintainer"),
				("Category", "category"),
				("Stability", "stability"),
				("Homepage", "homepage"),
				("Bug Reports", "bug-reports"),
			] {
				md.kv(label, f(key));
			}
			md.section("Description", description(&body)).done(
				"hackage",
				title,
				"Fetched via Hackage API",
			)
		})
	})
}

fn field(content: &str, name: &str) -> Option<String> {
	let lower = content.to_ascii_lowercase();
	let mut offset = 0;
	while let Some(found) = lower[offset..].find(name) {
		let start = offset + found;
		let at_bol = start == 0 || content.as_bytes()[start - 1] == b'\n';
		if at_bol && let Some(rest) = content.get(start + name.len()..)?.strip_prefix(':') {
			let line = rest
				.trim_start()
				.split(['\n', '\r'])
				.next()
				.unwrap_or_default()
				.trim();
			return (!line.is_empty()).then(|| line.to_owned());
		}
		offset = start + name.len();
	}
	None
}

fn description(content: &str) -> Option<String> {
	let lines: Vec<_> = content.split('\n').collect();
	let i = lines
		.iter()
		.position(|l| l.to_ascii_lowercase().starts_with("description:"))?;
	let mut chunks = vec![lines[i].get(12..)?.trim()];
	for line in &lines[i + 1..] {
		if !line.starts_with("  ") {
			break;
		}
		chunks.push(line.trim());
	}
	let text = chunks.join("\n");
	let text = text.trim();
	(!text.is_empty()).then(|| text.to_owned())
}

fn compare_versions(a: &str, b: &str) -> Ordering {
	fn parts(v: &str) -> (Vec<&str>, Option<Vec<&str>>) {
		let s = v.trim();
		let s = s
			.strip_prefix(['v', 'V'])
			.unwrap_or(s)
			.split('+')
			.next()
			.unwrap_or(s);
		match s.split_once('-') {
			Some((c, p)) => (c.split('.').collect(), Some(p.split('.').collect())),
			None => (s.split('.').collect(), None),
		}
	}
	fn norm(d: &str) -> &str {
		match d.trim_start_matches('0') {
			"" => "0",
			s => s,
		}
	}
	fn at<'a>(v: &'a [&'a str], i: usize) -> &'a str {
		v.get(i).copied().filter(|s| is_digits(s)).unwrap_or("0")
	}
	let cmp_digits = |x: &str, y: &str| {
		let (x, y) = (norm(x), norm(y));
		x.len().cmp(&y.len()).then_with(|| x.cmp(y))
	};
	let (ca, pa) = parts(a);
	let (cb, pb) = parts(b);
	for i in 0..ca.len().max(cb.len()) {
		let o = cmp_digits(at(&ca, i), at(&cb, i));
		if o != Ordering::Equal {
			return o;
		}
	}
	match (pa, pb) {
		(None, None) => Ordering::Equal,
		(None, Some(_)) => Ordering::Greater,
		(Some(_), None) => Ordering::Less,
		(Some(pa), Some(pb)) => {
			for i in 0..pa.len().max(pb.len()) {
				let o = match (pa.get(i), pb.get(i)) {
					(Some(l), Some(r)) => match (is_digits(l), is_digits(r)) {
						(true, true) => cmp_digits(l, r),
						(false, false) => l.cmp(r),
						(true, false) => Ordering::Less,
						(false, true) => Ordering::Greater,
					},
					(None, Some(_)) => return Ordering::Less,
					(Some(_), None) => return Ordering::Greater,
					(None, None) => Ordering::Equal,
				};
				if o != Ordering::Equal {
					return o;
				}
			}
			Ordering::Equal
		},
	}
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	const CABAL: &str = "name:           aeson\nversion:        2.2.3.0\nsynopsis:       Fast JSON parsing\
	                     \ndescription:    A JSON parsing and encoding library.\n                \
	                     Designed for performance.\nlicense:        BSD3\n\
	                     author:         Bryan O'Sullivan <bos@example.com>\nmaintainer:     \
	                     adam@example.com\ncategory:       Text, Web\nstability:      experimental\n\
	                     homepage:       https://github.com/haskell/aeson\nbug-reports:    \
	                     https://github.com/haskell/aeson/issues\n";

	#[test]
	fn a_package_page_reads_versions_then_the_cabal_file() {
		let mut requests = Vec::new();
		let done = run("https://hackage.haskell.org/package/aeson", |request| {
			requests.push(request.url.clone());
			if std::path::Path::new(&request.url)
				.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
			{
				Fetched::json(&json!({ "0.6.0.0": "normal", "2.2.3.0": "normal", "0.7.0.0": "normal" }))
			} else {
				Fetched::text("text/plain", CABAL)
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://hackage.haskell.org/package/aeson.json",
			"https://hackage.haskell.org/package/aeson-2.2.3.0/aeson.cabal"
		]);
		assert_eq!((done.method, done.title.as_deref()), ("hackage", Some("aeson")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# aeson\n\nFast JSON parsing\n\n**Version:** 2.2.3.0 · **License:** BSD3\n"
		));
		assert!(md.contains(
			"**Author:** Bryan O'Sullivan <bos@example.com>\n**Maintainer:** adam@example.com\n"
		));
		assert!(md.contains("**Category:** Text, Web\n**Stability:** experimental\n"));
		assert!(md.contains("**Homepage:** https://github.com/haskell/aeson\n**Bug Reports:** https://github.com/haskell/aeson/issues\n"));
		assert!(md.contains(
			"\n## Description\n\nA JSON parsing and encoding library.\nDesigned for performance.\n"
		));
		assert_eq!(done.notes, ["Fetched via Hackage API"]);
	}

	#[test]
	fn a_bare_field_value_comes_from_the_next_line_and_versions_are_ordered() {
		let mut requests = Vec::new();
		let done = run("https://hackage.haskell.org/package/aeson", |request| {
			requests.push(request.url.clone());
			if std::path::Path::new(&request.url)
				.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
			{
				Fetched::json(
					&json!({ "1.0.0": "normal", "1.0.0-beta": "normal", "v1.0.0.1": "normal" }),
				)
			} else {
				Fetched::text("text/plain", "name:\n  aeson\nversion: 1.0.0\n")
			}
		})
		.unwrap();
		assert_eq!(requests[1], "https://hackage.haskell.org/package/aeson-v1.0.0.1/aeson.cabal");
		assert!(done.markdown.starts_with("# aeson\n\n**Version:** 1.0.0\n"));
		assert_eq!(compare_versions("1.0.0-beta", "1.0.0"), Ordering::Less);
		assert_eq!(compare_versions("1.0.0", "1.0.0.0"), Ordering::Equal);
		assert_eq!(compare_versions("v1.0.0.1", "1.0.0"), Ordering::Greater);
		assert_eq!(compare_versions("1.2", "1.10"), Ordering::Less);
	}

	#[test]
	fn other_pages_and_failed_requests_fall_through() {
		assert_eq!(run("https://hackage.haskell.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/package/aeson", |_| panic!("no fetch expected")), None);
		let no_versions =
			run("https://hackage.haskell.org/package/aeson", |_| Fetched::json(&json!({})));
		assert_eq!(no_versions, None);
		assert_eq!(run("https://hackage.haskell.org/package/aeson", |_| Fetched::status(404)), None);
		let no_cabal = run("https://hackage.haskell.org/package/aeson", |request| {
			if std::path::Path::new(&request.url)
				.extension()
				.is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
			{
				Fetched::json(&json!({ "1.0.0": "normal" }))
			} else {
				Fetched::status(404)
			}
		});
		assert_eq!(no_cabal, None);
	}
}
