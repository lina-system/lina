//! Artifact Hub (`artifacthub.io/packages/<kind>/<repo>/<name>`): package
//! metadata for Helm charts, OLM operators, Falco rules and the rest, from the
//! Artifact Hub API in one request.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, format_number,
	helpers::{Md, fetch_json, field_strs, flag, host_segs},
	str_of, strs_of, u64_of, unix_date,
};

pub const SITE: Site = Site { name: "artifacthub", open };

const KINDS: &[(&str, &str)] = &[
	("helm", "Helm Chart"),
	("helm-plugin", "Helm Plugin"),
	("falco", "Falco Rules"),
	("opa", "OPA Policy"),
	("olm", "OLM Operator"),
	("tbaction", "Tinkerbell Action"),
	("krew", "Krew Plugin"),
	("tekton", "Tekton Task"),
	("tekton-pipeline", "Tekton Pipeline"),
	("keda", "KEDA Scaler"),
	("coredns", "CoreDNS Plugin"),
	("keptn", "Keptn Integration"),
	("container", "Container Image"),
	("kubewarden", "Kubewarden Policy"),
	("gatekeeper", "Gatekeeper Policy"),
	("kyverno", "Kyverno Policy"),
	("knative-client", "Knative Client Plugin"),
	("backstage", "Backstage Plugin"),
	("argo", "Argo Template"),
	("kubearmor", "KubeArmor Policy"),
	("kcl", "KCL Module"),
	("headlamp", "Headlamp Plugin"),
	("inspektor", "Inspektor Gadget"),
	("meshery-design", "Meshery Design"),
	("opencost-plugin", "OpenCost Plugin"),
	("radius", "Radius Recipe"),
];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["artifacthub.io", "www.artifacthub.io"])?;
	let ["packages", kind, repo, name, ..] = segs.as_slice() else {
		return None;
	};
	let kind = (*kind).to_owned();
	let api = format!("https://artifacthub.io/api/v1/packages/{kind}/{repo}/{name}");
	fetch_json(api, move |pkg, _| {
		let repo = pkg.get("repository")?;
		let label = kind_label(&kind);
		let name = str_of(&pkg, "display_name")
			.or_else(|| str_of(&pkg, "name"))
			.unwrap_or("Package");
		summary(name, &pkg, repo, &label).done(
			"artifacthub",
			name,
			format!("Fetched via Artifact Hub API ({label})"),
		)
	})
}

fn summary(name: &str, pkg: &Value, repo: &Value, kind: &str) -> Md {
	let mut md = Md::new(name);
	md.desc(str_of(pkg, "description")).row(&[
		("Type", Some(kind)),
		("Version", Some(str_of(pkg, "version").unwrap_or_default())),
		("App Version", str_of(pkg, "app_version")),
		("License", str_of(pkg, "license")),
	]);
	let mut badges = Vec::new();
	if flag(pkg, "official") {
		badges.push("Official".to_owned());
	}
	if flag(pkg, "signed") {
		badges.push("Signed".to_owned());
	}
	if let Some(stars) = u64_of(pkg, "stars").filter(|n| *n > 0) {
		badges.push(format!("{} stars", format_number(stars as f64)));
	}
	if !badges.is_empty() {
		md.fmt(format_args!("**{}**\n", badges.join(" · ")));
	}
	let repo_name = str_of(repo, "organization_display_name")
		.or_else(|| str_of(repo, "display_name"))
		.or_else(|| str_of(repo, "name"))
		.unwrap_or_default();
	md.fmt(format_args!("\n**Repository:** {repo_name}"));
	if let Some(u) = str_of(repo, "url") {
		md.fmt(format_args!(" ([{u}]({u}))"));
	}
	md.nl()
		.kv("Homepage", str_of(pkg, "home_url"))
		.list_kv("Keywords", &strs_of(pkg, "keywords"))
		.list_kv("Maintainers", &field_strs(pkg, "maintainers", "name"));
	if let Some(report) = pkg.get("security_report_summary") {
		let parts: Vec<_> = ["critical", "high", "medium", "low"]
			.into_iter()
			.filter_map(|lvl| Some(format!("{} {lvl}", u64_of(report, lvl).filter(|n| *n > 0)?)))
			.collect();
		md.list_kv("Security", &parts);
	}
	let links: Vec<_> = arr_of(pkg, "links")
		.iter()
		.map(|l| {
			format!(
				"[{}]({})",
				str_of(l, "name").unwrap_or_default(),
				str_of(l, "url").unwrap_or_default()
			)
		})
		.collect();
	md.bullets("Links", &links)
		.code_section("Installation", "bash", str_of(pkg, "install"));
	let versions: Vec<_> = arr_of(pkg, "available_versions")
		.iter()
		.take(5)
		.map(|v| {
			let d = u64_of(v, "ts").map_or_else(String::new, |ts| unix_date(ts as i64));
			format!("**{}** ({d})", str_of(v, "version").unwrap_or("?"))
		})
		.collect();
	md.bullets("Recent Versions", &versions)
		.hr_section("README", str_of(pkg, "readme"));
	md
}

fn kind_label(kind: &str) -> String {
	if let Some(&(_, label)) = KINDS.iter().find(|&&(k, _)| k == kind) {
		return label.to_owned();
	}
	let mut chars = kind.chars();
	chars
		.next()
		.map_or_else(String::new, |c| c.to_uppercase().collect::<String>() + chars.as_str())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn api() -> serde_json::Value {
		json!({
			"name": "nginx", "display_name": "NGINX", "description": "NGINX Open Source Helm chart",
			"version": "15.1.1", "app_version": "1.25.3", "license": "Apache-2.0",
			"home_url": "https://nginx.org", "readme": "# NGINX\n\nA high performance web server.",
			"install": "helm install my-nginx bitnami/nginx", "keywords": ["nginx", "web"],
			"maintainers": [{ "name": "Bitnami" }],
			"links": [{ "name": "Source", "url": "https://github.com/bitnami/charts" }],
			"repository": { "name": "bitnami", "display_name": "Bitnami", "url": "https://charts.bitnami.com" },
			"ts": 1_700_000_000, "official": true, "signed": true, "stars": 42,
			"security_report_summary": { "critical": 1, "high": 0, "medium": 3 },
			"available_versions": [
				{ "version": "15.1.1", "ts": 1_700_000_000 },
				{ "version": "15.1.0", "ts": 1_699_000_000 }
			]
		})
	}

	#[test]
	fn a_package_page_renders_the_api_response() {
		let mut requests = Vec::new();
		let done = run("https://artifacthub.io/packages/helm/bitnami/nginx", |request| {
			requests.push(request.url.clone());
			Fetched::json(&api())
		})
		.unwrap();
		assert_eq!(requests, ["https://artifacthub.io/api/v1/packages/helm/bitnami/nginx"]);
		assert_eq!((done.method, done.title.as_deref()), ("artifacthub", Some("NGINX")));
		assert_eq!(done.notes, ["Fetched via Artifact Hub API (Helm Chart)"]);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# NGINX\n\nNGINX Open Source Helm chart\n\n**Type:** Helm Chart · **Version:** 15.1.1 · \
			 **App Version:** 1.25.3 · **License:** Apache-2.0\n"
		));
		assert!(md.contains("**Official · Signed · 42 stars**\n"));
		assert!(md.contains("**Repository:** Bitnami ([https://charts.bitnami.com](https://charts.bitnami.com))\n**Homepage:** https://nginx.org\n**Keywords:** nginx, web\n**Maintainers:** Bitnami\n**Security:** 1 critical, 3 medium\n"));
		assert!(md.contains("## Links\n\n- [Source](https://github.com/bitnami/charts)\n"));
		assert!(
			md.contains("## Installation\n\n```bash\nhelm install my-nginx bitnami/nginx\n```\n")
		);
		assert!(
			md.contains(
				"## Recent Versions\n\n- **15.1.1** (2023-11-14)\n- **15.1.0** (2023-11-03)\n"
			)
		);
		assert!(md.contains("---\n\n## README\n\n# NGINX\n\nA high performance web server.\n"));
	}

	#[test]
	fn an_unknown_kind_is_title_cased() {
		let done =
			run("https://www.artifacthub.io/packages/widget/acme/gizmo", |_| Fetched::json(&api()))
				.unwrap();
		assert!(done.markdown.contains("**Type:** Widget ·"));
		assert_eq!(done.notes, ["Fetched via Artifact Hub API (Widget)"]);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(
			run("https://artifacthub.io/packages/search", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://example.test/packages/helm/bitnami/nginx", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://artifacthub.io/packages/helm/bitnami/nginx", |_| Fetched::status(500)),
			None
		);
	}
}
