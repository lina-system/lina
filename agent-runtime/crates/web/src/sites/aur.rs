//! AUR (`aur.archlinux.org/packages/<name>`): package metadata, dependencies
//! and install instructions from the AUR RPC API in one request.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of,
	helpers::{Md, count_str, decode_lossy, fetch_json, host_segs},
	segment, str_of, strs_of, u64_of, unix_date,
};

pub const SITE: Site = Site { name: "aur", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["aur.archlinux.org"])?;
	let ["packages", raw, ..] = segs.as_slice() else {
		return None;
	};
	let name = decode_lossy(raw);
	let api = format!("https://aur.archlinux.org/rpc/?v=5&type=info&arg={}", segment(&name));
	fetch_json(api, move |data, _| {
		if u64_of(&data, "resultcount").unwrap_or(0) == 0 {
			return None;
		}
		let pkg = arr_of(&data, "results").first()?;
		markdown(pkg).done("aur", str_of(pkg, "Name").unwrap_or(&name), "Fetched via AUR RPC API")
	})
}

fn ts_or_unknown(pkg: &Value, key: &str) -> String {
	u64_of(pkg, key).map_or_else(|| "unknown".to_owned(), |d| unix_date(d as i64))
}

fn markdown(pkg: &Value) -> Md {
	let name = str_of(pkg, "Name").unwrap_or("Unknown");
	let mut md = Md::new(name);
	md.desc(str_of(pkg, "Description"))
		.fmt(format_args!("**Version:** {}", str_of(pkg, "Version").unwrap_or("unknown")));
	if let Some(ood) = u64_of(pkg, "OutOfDate").filter(|d| *d > 0) {
		md.fmt(format_args!(" (flagged out-of-date: {})", unix_date(ood as i64)));
	}
	md.nl();
	match str_of(pkg, "Maintainer") {
		Some(m) => {
			md.kv_req("Maintainer", format_args!("[{m}](https://aur.archlinux.org/account/{m})"))
		},
		None => md.kv_req("Maintainer", "Orphaned"),
	}
	.fmt(format_args!(
		"**Votes:** {} · **Popularity:** {:.2}\n**Last Updated:** {} · **First Submitted:** {}\n",
		count_str(pkg, "NumVotes"),
		f64_of(pkg, "Popularity").unwrap_or(0.0),
		ts_or_unknown(pkg, "LastModified"),
		ts_or_unknown(pkg, "FirstSubmitted"),
	))
	.list_kv("License", &strs_of(pkg, "License"))
	.kv("Upstream", str_of(pkg, "URL"))
	.list_kv("Keywords", &strs_of(pkg, "Keywords"))
	.bullets_counted("Dependencies", &strs_of(pkg, "Depends"))
	.bullets_counted("Make Dependencies", &strs_of(pkg, "MakeDepends"));
	for (key, heading) in [
		("OptDepends", "Optional Dependencies"),
		("CheckDepends", "Check Dependencies"),
		("Provides", "Provides"),
		("Conflicts", "Conflicts"),
		("Replaces", "Replaces"),
	] {
		md.bullets(heading, &strs_of(pkg, key));
	}
	let base = str_of(pkg, "PackageBase").unwrap_or(name);
	md.fmt(format_args!(
		"\n---\n\n## Installation\n\n```bash\n# Using an AUR helper (e.g., yay, paru)\nyay -S \
		 {name}\n\n# Manual installation\ngit clone https://aur.archlinux.org/{base}.git\ncd \
		 {base}\nmakepkg -si\n```\n"
	));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api(out_of_date: serde_json::Value, maintainer: serde_json::Value) -> serde_json::Value {
		json!({
			"version": 5, "type": "multiinfo", "resultcount": 1, "results": [{
				"Name": "yay", "Version": "12.3.5", "Description": "Yet another yogurt. Pacman wrapper.",
				"Maintainer": maintainer, "NumVotes": 2345, "Popularity": 25.678,
				"Depends": ["git", "pacman"], "MakeDepends": ["go"], "OptDepends": ["sudo: privilege escalation"],
				"LastModified": 1_700_000_000, "FirstSubmitted": 1_500_000_000,
				"URL": "https://github.com/Jguer/yay", "PackageBase": "yay",
				"License": ["GPL-3.0-only"], "Keywords": ["aur", "helper"], "Provides": ["yay-bin"],
				"Conflicts": ["yay-git"], "OutOfDate": out_of_date
			}]
		})
	}

	#[test]
	fn a_package_page_renders_the_rpc_response() {
		let mut requests = Vec::new();
		let done = run("https://aur.archlinux.org/packages/yay", |request| {
			requests.push(request.url.clone());
			Fetched::json(&api(serde_json::Value::Null, json!("jguer")))
		})
		.unwrap();
		assert_eq!(requests, ["https://aur.archlinux.org/rpc/?v=5&type=info&arg=yay"]);
		assert_eq!((done.method, done.title.as_deref()), ("aur", Some("yay")));
		assert_eq!(done.notes, ["Fetched via AUR RPC API"]);
		let md = &done.markdown;
		assert!(md.starts_with("# yay\n\nYet another yogurt. Pacman wrapper.\n\n**Version:** 12.3.5\n**Maintainer:** [jguer](https://aur.archlinux.org/account/jguer)\n"));
		assert!(md.contains("**Votes:** 2.3K · **Popularity:** 25.68\n"));
		assert!(md.contains("**Last Updated:** 2023-11-14 · **First Submitted:** 2017-07-14\n"));
		assert!(md.contains(
			"**License:** GPL-3.0-only\n**Upstream:** https://github.com/Jguer/yay\n**Keywords:** \
			 aur, helper\n"
		));
		assert!(md.contains("## Dependencies (2)\n\n- git\n- pacman\n"));
		assert!(md.contains("## Make Dependencies (1)\n\n- go\n"));
		assert!(md.contains("## Optional Dependencies\n\n- sudo: privilege escalation\n"));
		assert!(md.contains("## Provides\n\n- yay-bin\n\n## Conflicts\n\n- yay-git\n"));
		assert!(!md.contains("## Replaces"));
		assert!(md.contains("---\n\n## Installation\n\n```bash\n# Using an AUR helper (e.g., yay, paru)\nyay -S yay\n\n# Manual installation\ngit clone https://aur.archlinux.org/yay.git\ncd yay\nmakepkg -si\n```\n"));
	}

	#[test]
	fn an_orphaned_flagged_package_says_so() {
		let done = run("https://aur.archlinux.org/packages/yay", |_| {
			Fetched::json(&api(json!(1_700_000_000), serde_json::Value::Null))
		})
		.unwrap();
		assert!(
			done
				.markdown
				.contains("**Version:** 12.3.5 (flagged out-of-date: 2023-11-14)\n")
		);
		assert!(done.markdown.contains("**Maintainer:** Orphaned\n"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://aur.archlinux.org/rpc/?v=5&type=search&arg=yay", |_| panic!(
				"no fetch expected"
			)),
			None
		);
		assert_eq!(run("https://example.test/packages/yay", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://aur.archlinux.org/packages/yay", |_| Fetched::status(500)), None);
		let empty = json!({ "version": 5, "type": "multiinfo", "resultcount": 0, "results": [] });
		assert_eq!(run("https://aur.archlinux.org/packages/nope", |_| Fetched::json(&empty)), None);
	}
}
