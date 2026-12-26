//! Repology (`repology.org/project/<name>`): packaging status across
//! distributions from the Repology API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, fetch,
	helpers::{Md, host_segs, push_unique},
	segment, str_of, strs_of,
};

pub const SITE: Site = Site { name: "repology", open };

const SHOWN_REPOS: usize = 15;
const STATUSES: [(&str, &str); 10] = [
	("newest", "✅"),
	("unique", "🔵"),
	("devel", "🚧"),
	("rolling", "🔄"),
	("outdated", "🔴"),
	("legacy", "⚠️"),
	("noscheme", "➖"),
	("incorrect", "➖"),
	("untrusted", "➖"),
	("ignored", "➖"),
];
const REPO_NAMES: [(&str, &str); 29] = [
	("arch", "Arch Linux"),
	("aur", "AUR"),
	("debian_unstable", "Debian Unstable"),
	("debian_stable", "Debian Stable"),
	("ubuntu_24_04", "Ubuntu 24.04"),
	("ubuntu_22_04", "Ubuntu 22.04"),
	("fedora_rawhide", "Fedora Rawhide"),
	("fedora_40", "Fedora 40"),
	("gentoo", "Gentoo"),
	("nix_unstable", "Nixpkgs Unstable"),
	("nix_stable", "Nixpkgs Stable"),
	("homebrew", "Homebrew"),
	("macports", "MacPorts"),
	("alpine_edge", "Alpine Edge"),
	("freebsd", "FreeBSD"),
	("openbsd", "OpenBSD"),
	("void_x86_64", "Void Linux"),
	("opensuse_tumbleweed", "openSUSE Tumbleweed"),
	("msys2_mingw", "MSYS2"),
	("chocolatey", "Chocolatey"),
	("winget", "Winget"),
	("scoop", "Scoop"),
	("conda_main", "Conda"),
	("pypi", "PyPI"),
	("crates_io", "Crates.io"),
	("npm", "npm"),
	("rubygems", "RubyGems"),
	("cpan", "CPAN"),
	("hackage", "Hackage"),
];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["repology.org", "www.repology.org"])?;
	let ["project", name, ..] = segs.as_slice() else {
		return None;
	};
	let name = (*name).to_owned();
	let page_url = url.as_str().to_owned();
	let req = Fetch::get(format!("https://repology.org/api/v1/project/{}", segment(&name)))
		.accept_json()
		.header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36");
	fetch(req, move |reply, _| {
		let data = reply.json_value()?;
		let pkgs = data.as_array().filter(|a| !a.is_empty())?;
		render(&name, pkgs, &page_url).done("repology", name, "Fetched via Repology API")
	})
}

fn indicator(status: &str) -> &'static str {
	STATUSES
		.iter()
		.find(|&&(k, _)| k == status)
		.map_or("➖", |&(_, e)| e)
}

fn prettify_repo(repo: &str) -> String {
	if let Some(&(_, n)) = REPO_NAMES
		.iter()
		.find(|&&(k, _)| k == repo)
		.or_else(|| REPO_NAMES.iter().find(|&&(k, _)| repo.starts_with(k)))
	{
		return n.to_owned();
	}
	repo
		.split('_')
		.map(|w| {
			let mut c = w.chars();
			c.next()
				.map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str())
		})
		.collect::<Vec<_>>()
		.join(" ")
}

fn render(name: &str, pkgs: &[Value], page_url: &str) -> Md {
	let (mut newest, mut summary, mut licenses, mut cats) =
		(Vec::new(), None, Vec::new(), Vec::new());
	for p in pkgs {
		if matches!(str_of(p, "status"), Some("newest" | "unique"))
			&& let Some(v) = str_of(p, "version")
		{
			push_unique(&mut newest, v);
		}
		summary = summary.or_else(|| str_of(p, "summary"));
		if licenses.is_empty() {
			licenses = strs_of(p, "licenses");
		}
		for c in strs_of(p, "categories") {
			push_unique(&mut cats, c);
		}
	}
	if newest.is_empty()
		&& let Some(v) = pkgs.first().and_then(|p| str_of(p, "version"))
	{
		newest.push(v);
	}
	let mut md = Md::new(name);
	md.desc(summary)
		.kv_req(
			"Newest Version",
			if newest.is_empty() {
				"unknown".to_owned()
			} else {
				newest.join(", ")
			},
		)
		.kv_req("Repositories", pkgs.len())
		.list_kv("License", &licenses)
		.list_kv("Categories", &cats)
		.h2("Version Status Summary");
	for &(st, emoji) in &STATUSES {
		let count = pkgs
			.iter()
			.filter(|p| str_of(p, "status") == Some(st))
			.count();
		if count > 0 {
			md.fmt(format_args!("- {emoji} **{st}**: {count} repos\n"));
		}
	}
	let mut sorted: Vec<_> = pkgs.iter().collect();
	sorted.sort_by_key(|p| {
		let st = str_of(p, "status").unwrap_or("");
		(STATUSES.iter().position(|&(k, _)| k == st).unwrap_or(10), str_of(p, "repo").unwrap_or(""))
	});
	md.raw(
		"\n## Package Versions by Repository\n\n| Repository | Version | Status \
		 |\n|------------|---------|--------|\n",
	);
	let mut shown = Vec::new();
	for p in sorted {
		let repo = str_of(p, "repo").unwrap_or("");
		let key = str_of(p, "subrepo").map_or_else(|| repo.to_owned(), |s| format!("{repo}/{s}"));
		if shown.contains(&key) {
			continue;
		}
		shown.push(key);
		let st = str_of(p, "status").unwrap_or("");
		let ver = str_of(p, "origversion")
			.or_else(|| str_of(p, "version"))
			.unwrap_or("");
		md.fmt(format_args!("| {} | `{ver}` | {} {st} |\n", prettify_repo(repo), indicator(st)));
		if shown.len() >= SHOWN_REPOS {
			break;
		}
	}
	if pkgs.len() > SHOWN_REPOS {
		md.fmt(format_args!("\n[…{} repositories elided…]\n", pkgs.len() - SHOWN_REPOS));
	}
	md.fmt(format_args!("\n---\n\n[View on Repology]({page_url})\n"));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!([
			{ "repo": "arch", "version": "1.2.3", "status": "newest", "summary": "A text editor",
			  "categories": ["editors"], "licenses": ["MIT"] },
			{ "repo": "debian_unstable", "version": "1.2.2", "status": "outdated" },
			{ "repo": "nix_unstable", "version": "1.2.3", "status": "newest", "categories": ["editors"] },
			{ "repo": "arch", "subrepo": "extra", "version": "1.2.4", "status": "devel" }
		])
	}

	#[test]
	fn a_project_page_summarises_packaging_status() {
		let mut requests = Vec::new();
		let done = run("https://repology.org/project/vim/versions", |request| {
			requests.push(request.clone());
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(requests.len(), 1);
		assert_eq!(requests[0].url, "https://repology.org/api/v1/project/vim");
		assert!(requests[0].headers.contains(&(
			"User-Agent".to_owned(),
			"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36".to_owned()
		)));
		assert_eq!((done.method, done.title.as_deref()), ("repology", Some("vim")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# vim\n\nA text editor\n\n**Newest Version:** 1.2.3\n**Repositories:** 4\n**License:** \
			 MIT\n**Categories:** editors\n\n## Version Status Summary\n\n- ✅ **newest**: 2 \
			 repos\n- 🚧 **devel**: 1 repos\n- 🔴 **outdated**: 1 repos\n\n"
		));
		assert!(md.contains(
			"## Package Versions by Repository\n\n| Repository | Version | Status \
			 |\n|------------|---------|--------|\n| Arch Linux | `1.2.3` | ✅ newest |\n| Nixpkgs \
			 Unstable | `1.2.3` | ✅ newest |\n| Arch Linux | `1.2.4` | 🚧 devel |\n| Debian \
			 Unstable | `1.2.2` | 🔴 outdated |\n"
		));
		assert!(
			md.ends_with("\n---\n\n[View on Repology](https://repology.org/project/vim/versions)\n")
		);
	}

	#[test]
	fn an_empty_package_list_declines() {
		assert_eq!(run("https://repology.org/project/nope", |_| Fetched::json(&json!([]))), None);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://repology.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://repology.org/project/vim", |_| Fetched::status(404)), None);
	}
}
