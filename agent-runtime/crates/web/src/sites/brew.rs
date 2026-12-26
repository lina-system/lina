//! Homebrew (`formulae.brew.sh/formula/<name>` and `/cask/<token>`): version,
//! install counts, dependency and caveat lists from the formulae.brew.sh API in
//! one request.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, arr_of, format_number,
	helpers::{Md, decode_lossy, fetch_json, host_segs},
	segment, str_of, strs_of,
};

pub const SITE: Site = Site { name: "brew", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["formulae.brew.sh"])?;
	let &[kind @ ("formula" | "cask"), raw] = segs.as_slice() else {
		return None;
	};
	let name = decode_lossy(raw);
	let api = format!("https://formulae.brew.sh/api/{kind}/{}.json", segment(&name));
	let kind = kind.to_owned();
	fetch_json(api, move |item, _| {
		Done::new(render(&item, kind == "cask"), "brew")
			.note(format!("Fetched via Homebrew {kind} API"))
			.finish()
	})
}

fn render(item: &Value, is_cask: bool) -> String {
	let (name, version, cmd) = if is_cask {
		let tok = str_of(item, "token").unwrap_or("Cask");
		(
			arr_of(item, "name")
				.first()
				.and_then(Value::as_str)
				.unwrap_or(tok),
			str_of(item, "version").unwrap_or("unknown"),
			format!("--cask {tok}"),
		)
	} else {
		(
			str_of(item, "full_name")
				.or_else(|| str_of(item, "name"))
				.unwrap_or("Formula"),
			item
				.get("versions")
				.and_then(|v| str_of(v, "stable"))
				.unwrap_or("unknown"),
			str_of(item, "name").unwrap_or_default().to_owned(),
		)
	};
	let mut md = Md::new(name);
	md.desc(str_of(item, "desc")).row(&[
		("Version", Some(version)),
		("License", (!is_cask).then(|| str_of(item, "license")).flatten()),
	]);
	if let Some(n) = install_count(item) {
		md.kv_req("Installs (30d)", format_number(n));
	}
	md.fmt(format_args!("\n```bash\nbrew install {cmd}\n```\n\n"))
		.kv("Homepage", str_of(item, "homepage"));
	if is_cask {
		let conflicts: Vec<_> = item
			.pointer("/conflicts_with/cask")
			.and_then(Value::as_array)
			.map_or_default(|a| a.iter().filter_map(Value::as_str).collect());
		md.bullets("Conflicts With", &conflicts);
	} else {
		md.bullets("Dependencies", &strs_of(item, "dependencies"))
			.bullets("Build Dependencies", &strs_of(item, "build_dependencies"))
			.bullets("Conflicts With", &strs_of(item, "conflicts_with"));
	}
	md.section("Caveats", str_of(item, "caveats"));
	md.finish()
}

fn install_count(item: &Value) -> Option<f64> {
	let counts = item.pointer("/analytics/install/30d")?.as_object()?;
	Some(counts.values().filter_map(Value::as_f64).sum())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_formula_page_renders_the_api_response() {
		let formula = json!({
			"name": "wget", "full_name": "wget", "desc": "Internet file retriever",
			"homepage": "https://www.gnu.org/software/wget/", "license": "GPL-3.0-or-later",
			"versions": { "stable": "1.24.5", "head": null, "bottle": true },
			"dependencies": ["libidn2", "openssl@3"], "build_dependencies": ["pkg-config"],
			"conflicts_with": ["wget2"], "caveats": "The first `brew install` may take a while.",
			"analytics": { "install": { "30d": { "wget": 1_200_000, "wget--HEAD": 300 } } }
		});
		let mut requests = Vec::new();
		let done = run("https://formulae.brew.sh/formula/wget", |request| {
			requests.push(request.url.clone());
			Fetched::json(&formula)
		})
		.unwrap();
		assert_eq!(requests, ["https://formulae.brew.sh/api/formula/wget.json"]);
		assert_eq!(done.method, "brew");
		assert_eq!(done.notes, ["Fetched via Homebrew formula API"]);
		let md = &done.markdown;
		assert!(md.starts_with("# wget\n\nInternet file retriever\n\n**Version:** 1.24.5 · **License:** GPL-3.0-or-later\n**Installs (30d):** 1.2M\n\n```bash\nbrew install wget\n```\n\n**Homepage:** https://www.gnu.org/software/wget/\n"));
		assert!(md.contains("\n## Dependencies\n\n- libidn2\n- openssl@3\n"));
		assert!(md.contains("\n## Build Dependencies\n\n- pkg-config\n"));
		assert!(md.contains("\n## Conflicts With\n\n- wget2\n"));
		assert!(md.contains("\n## Caveats\n\nThe first `brew install` may take a while.\n"));
	}

	#[test]
	fn a_cask_page_renders_its_conflicts_and_caveats() {
		let cask = json!({
			"token": "firefox", "name": ["Mozilla Firefox"], "desc": "Web browser",
			"homepage": "https://www.mozilla.org/firefox/", "version": "132.0", "sha256": "abc",
			"caveats": "Requires a manual update.", "depends_on": { "macos": {} },
			"conflicts_with": { "cask": ["firefox-esr"] },
			"analytics": { "install": { "30d": { "firefox": 2_000_000 } } }
		});
		let done = run("https://formulae.brew.sh/cask/firefox", |_| Fetched::json(&cask)).unwrap();
		assert_eq!(done.notes, ["Fetched via Homebrew cask API"]);
		let md = &done.markdown;
		assert!(md.starts_with("# Mozilla Firefox\n\nWeb browser\n\n**Version:** 132.0\n**Installs (30d):** 2M\n\n```bash\nbrew install --cask firefox\n```\n\n**Homepage:** https://www.mozilla.org/firefox/\n"));
		assert!(md.contains("\n## Conflicts With\n\n- firefox-esr\n"));
		assert!(md.contains("\n## Caveats\n\nRequires a manual update.\n"));
	}

	#[test]
	fn an_encoded_name_is_decoded_before_the_api_lookup() {
		let mut requests = Vec::new();
		let _ = run("https://formulae.brew.sh/formula/foo%40bar", |request| {
			requests.push(request.url.clone());
			Fetched::json(&json!({ "name": "foo@bar" }))
		});
		assert_eq!(requests, ["https://formulae.brew.sh/api/formula/foo%40bar.json"]);
	}

	#[test]
	fn missing_metadata_is_left_out() {
		let done =
			run("https://formulae.brew.sh/cask/tiny", |_| Fetched::json(&json!({ "token": "tiny" })))
				.unwrap();
		let md = &done.markdown;
		assert!(md.starts_with(
			"# tiny\n\n**Version:** unknown\n\n```bash\nbrew install --cask tiny\n```\n"
		));
		assert!(!md.contains("Installs"));
		assert!(!md.contains("Homepage"));
		assert!(!md.contains("Caveats"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://formulae.brew.sh/formula/wget/1.24", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://formulae.brew.sh/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/formula/wget", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://formulae.brew.sh/formula/wget", |_| Fetched::status(404)), None);
	}
}
