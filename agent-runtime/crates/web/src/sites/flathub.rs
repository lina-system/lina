//! Flathub (`flathub.org/apps/<id>`): app metadata, description, permissions,
//! screenshots and releases from the Flathub `AppStream` API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, decode_segment, format_number,
	helpers::{Md, fetch_json, host_segs, push_unique},
	html_to_markdown, segment, str_of, unix_date,
};

pub const SITE: Site = Site { name: "flathub", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["flathub.org", "www.flathub.org"])?;
	let raw = match segs.as_slice() {
		["apps", "details", id] => *id,
		["apps", id] if *id != "details" => *id,
		_ => return None,
	};
	let app_id = decode_segment(raw)?.into_owned();
	let api = format!("https://flathub.org/api/v2/appstream/{}", segment(&app_id));
	fetch_json(api, move |app, _| {
		let (name, mut md) = summary(&app_id, &app);
		md.done("flathub-appstream", name, "Fetched via Flathub Appstream API")
	})
}

fn summary(app_id: &str, app: &Value) -> (String, Md) {
	let name = str_of(app, "name")
		.or_else(|| str_of(app, "id"))
		.unwrap_or(app_id)
		.to_owned();
	let mut md = Md::new(&name);
	md.desc(str_of(app, "summary"))
		.raw("## Metadata\n\n")
		.kv_req("App ID", str_of(app, "id").unwrap_or(app_id))
		.kv("Developer", str_of(app, "developer_name"))
		.kv("Installs", installs(app).map(format_number))
		.bullets(
			"Categories",
			&arr_of(app, "categories")
				.iter()
				.filter_map(Value::as_str)
				.collect::<Vec<_>>(),
		);
	if let Some(d) = str_of(app, "description").map(|h| html_to_markdown(h, None)) {
		md.section("Description", Some(d.trim()).filter(|s| !s.is_empty()));
	}
	md.bullets("Permissions", &permissions(app));
	let shots: Vec<_> = arr_of(app, "screenshots")
		.iter()
		.take(5)
		.filter_map(|s| {
			let src = best_screenshot(arr_of(s, "sizes")).filter(|u| !u.is_empty())?;
			Some(str_of(s, "caption").map_or_else(|| src.to_owned(), |c| format!("{src} - {c}")))
		})
		.collect();
	md.bullets("Screenshots", &shots);
	let releases = arr_of(app, "releases");
	if !releases.is_empty() {
		md.h2("Releases");
		for rel in releases.iter().take(5) {
			md.fmt(format_args!("- **{}**", str_of(rel, "version").unwrap_or("unknown")));
			if let Some(d) = release_date(rel) {
				md.fmt(format_args!(" ({d})"));
			}
			for k in ["type", "url"] {
				if let Some(v) = str_of(rel, k) {
					md.fmt(format_args!(" · {v}"));
				}
			}
			md.nl();
			if let Some(d) = str_of(rel, "description").map(|h| html_to_markdown(h, None)) {
				let line: String = d
					.split('\n')
					.filter(|l| !l.is_empty())
					.collect::<Vec<_>>()
					.join(" ");
				if !line.trim().is_empty() {
					md.fmt(format_args!("  - {}\n", line.trim()));
				}
			}
		}
	}
	(name, md)
}

fn release_date(rel: &Value) -> Option<String> {
	let secs = match rel.get("timestamp")? {
		Value::Number(n) => n.as_f64().filter(|s| *s != 0.0),
		Value::String(s) if !s.is_empty() => s.trim().parse().ok(),
		_ => None,
	}?;
	Some(unix_date(secs as i64))
}

fn installs(app: &Value) -> Option<f64> {
	parse_number(app.get("installs")).or_else(|| {
		app.get("metadata")?
			.as_object()?
			.iter()
			.filter(|(k, _)| k.to_ascii_lowercase().contains("install"))
			.find_map(|(_, v)| parse_number(Some(v)))
	})
}

fn permissions(app: &Value) -> Vec<String> {
	let mut out = Vec::new();
	for v in string_list(app.get("permissions")) {
		push_unique(&mut out, v);
	}
	for (k, v) in app
		.get("metadata")
		.and_then(Value::as_object)
		.into_iter()
		.flatten()
	{
		if !k.to_ascii_lowercase().contains("permission") {
			continue;
		}
		let list = string_list(Some(v));
		if !list.is_empty() {
			for item in list {
				push_unique(&mut out, item);
			}
		} else if let Some(s) = match v {
			Value::String(s) => Some(s.clone()),
			Value::Number(n) => Some(n.to_string()),
			Value::Bool(b) => Some(b.to_string()),
			_ => None,
		} {
			push_unique(&mut out, format!("{k}: {s}"));
		}
	}
	out
}

fn string_list(value: Option<&Value>) -> Vec<String> {
	match value {
		Some(Value::Array(items)) => items
			.iter()
			.filter_map(Value::as_str)
			.filter(|s| !s.trim().is_empty())
			.map(str::to_owned)
			.collect(),
		Some(Value::String(s)) => s
			.split([',', ';', '\n'])
			.map(str::trim)
			.filter(|p| !p.is_empty())
			.map(str::to_owned)
			.collect(),
		_ => Vec::new(),
	}
}

fn parse_number(value: Option<&Value>) -> Option<f64> {
	match value? {
		Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
		Value::String(s) => {
			let c: String = s
				.chars()
				.filter(|ch| ch.is_ascii_digit() || *ch == '.')
				.collect();
			(!c.is_empty())
				.then(|| c.parse::<f64>().ok().filter(|x| x.is_finite()))
				.flatten()
		},
		_ => None,
	}
}

fn best_screenshot(sizes: &[Value]) -> Option<&str> {
	let area = |s: &Value| {
		let num = |k| match s.get(k) {
			None | Some(Value::Null) => 0.0,
			Some(Value::Bool(b)) => f64::from(*b),
			Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
			Some(Value::String(t)) => t.trim().parse().unwrap_or(f64::NAN),
			_ => f64::NAN,
		};
		let (w, h) = (num("width"), num("height"));
		if w.is_finite() && h.is_finite() {
			w * h
		} else {
			0.0
		}
	};
	let first = sizes.first()?;
	let best = sizes
		.iter()
		.fold(first, |b, s| if area(s) > area(b) { s } else { b });
	best
		.get("src")
		.or_else(|| first.get("src"))
		.and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	fn app() -> Value {
		json!({
			"id": "org.mozilla.firefox", "name": "Firefox", "summary": "Fast, private browser",
			"developer_name": "Mozilla", "installs": 3_400_000,
			"categories": ["Network", "WebBrowser"],
			"description": "<p>Firefox is a browser.</p>",
			"permissions": ["network", "shares"],
			"metadata": { "permissions": "device", "other": "x" },
			"screenshots": [
				{ "caption": "Browsing", "sizes": [
					{ "src": "https://dl.flathub.org/small.png", "width": "752", "height": "423" },
					{ "src": "https://dl.flathub.org/big.png", "width": "1248", "height": "702" }
				] },
				{ "sizes": [] }
			],
			"releases": [
				{ "version": "128.0", "timestamp": "1722902400", "type": "stable", "url": "https://mozilla.org/x",
				  "description": "<p>Faster\n\nthan before</p>" },
				{ "timestamp": "" }
			]
		})
	}

	#[test]
	fn an_app_page_renders_the_appstream_record() {
		let done = run("https://flathub.org/apps/details/org.mozilla.firefox", |request| {
			assert_eq!(request.url, "https://flathub.org/api/v2/appstream/org.mozilla.firefox");
			assert_eq!(request.method, "GET");
			Fetched::json(&app())
		})
		.unwrap();
		assert_eq!((done.method, done.title.as_deref()), ("flathub-appstream", Some("Firefox")));
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Firefox\n\nFast, private browser\n\n## Metadata\n\n**App ID:** org.mozilla.firefox\n"
		));
		assert!(md.contains("**Developer:** Mozilla\n**Installs:** 3.4M\n"));
		assert!(md.contains("\n## Categories\n\n- Network\n- WebBrowser\n"));
		assert!(md.contains("\n## Description\n\nFirefox is a browser.\n"));
		assert!(md.contains("\n## Permissions\n\n- network\n- shares\n- device\n"));
		assert!(md.contains("\n## Screenshots\n\n- https://dl.flathub.org/big.png - Browsing\n"));
		assert!(md.contains(
			"\n## Releases\n\n- **128.0** (2024-08-06) · stable · https://mozilla.org/x\n  - Faster \
			 than before\n- **unknown**\n"
		));
		assert_eq!(done.notes, ["Fetched via Flathub Appstream API"]);
	}

	#[test]
	fn metadata_installs_are_read_when_installs_is_absent() {
		let done = run("https://www.flathub.org/apps/org.mozilla.firefox", |_| {
			Fetched::json(&json!({ "name": "Firefox", "metadata": { "installs_total": "1,234" } }))
		})
		.unwrap();
		assert!(done.markdown.contains("**Installs:** 1.2K\n"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://flathub.org/", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://flathub.org/apps/details/a/b", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://example.test/apps/org.mozilla.firefox", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://flathub.org/apps/org.mozilla.firefox", |_| Fetched::status(404)),
			None
		);
	}
}
