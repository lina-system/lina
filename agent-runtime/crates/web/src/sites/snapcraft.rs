//! Snapcraft (`snapcraft.io/<snap>`, `/install/<snap>`). One request to the
//! Snap Store API carries the snap, its publisher and its channel map.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Fetch, Site, arr_of, decode_segment, fetch, format_number,
	helpers::{Md, host_is, push_unique},
	segment, str_of,
};

pub const SITE: Site = Site { name: "snapcraft", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["snapcraft.io", "www.snapcraft.io"]) {
		return None;
	}
	let mut segs: Vec<_> = url.path_segments()?.collect();
	if segs.last() == Some(&"") {
		segs.pop();
	}
	let encoded = match segs.as_slice() {
		[only] | ["install", only] if !only.is_empty() => *only,
		_ => return None,
	};
	let name = decode_segment(encoded)?.into_owned();
	let req = Fetch::get(format!("https://api.snapcraft.io/v2/snaps/info/{}", segment(&name)))
		.accept_json()
		.header("Snap-Device-Series", "16");
	fetch(req, move |reply, _| {
		let data = reply.json_value()?;
		let snap = data.get("snap").filter(|v| !v.is_null()).unwrap_or(&data);
		let get = |k| {
			snap
				.get(k)
				.and_then(Value::as_str)
				.or_else(|| data.get(k).and_then(Value::as_str))
		};
		let title = get("title").or_else(|| get("name")).unwrap_or(&name);
		let summary = get("summary");
		let cmap = arr_of(&data, "channel-map");
		let version = get("version")
			.filter(|v| !v.is_empty())
			.or_else(|| {
				cmap
					.iter()
					.find(|e| e.pointer("/channel/risk").and_then(Value::as_str) == Some("stable"))
					.or_else(|| cmap.first())
					.and_then(|e| str_of(e, "version"))
			})
			.unwrap_or("unknown");
		let publisher = snap
			.get("publisher")
			.filter(|v| !v.is_null())
			.or_else(|| data.get("publisher").filter(|v| !v.is_null()))
			.and_then(|p| {
				let d = p["display-name"]
					.as_str()
					.or_else(|| p["username"].as_str())
					.or_else(|| p["id"].as_str())
					.filter(|s| !s.is_empty())?;
				Some(
					p["username"]
						.as_str()
						.filter(|u| *u != d)
						.map_or_else(|| d.to_owned(), |u| format!("{d} (@{u})")),
				)
			});
		let downloads = |v: &Value| {
			["downloads", "download"]
				.into_iter()
				.find_map(|k| v.get(k).and_then(Value::as_f64))
		};
		let mut md = Md::new(title);
		md.desc(summary)
			.row(&[
				("Version", Some(version)),
				("Confinement", get("confinement")),
				("Base", get("base")),
			])
			.kv("Publisher", publisher)
			.kv(
				"Downloads",
				downloads(snap)
					.or_else(|| downloads(&data))
					.map(format_number),
			)
			.nl();
		let mut channels: Vec<(String, Option<&str>, Vec<&str>)> = Vec::new();
		for e in cmap {
			let Some(ch) = e.get("channel") else { continue };
			let cname = if let Some(n) = ch["name"].as_str().filter(|n| n.contains('/')) {
				n.to_owned()
			} else if let (Some(t), Some(r)) = (str_of(ch, "track"), str_of(ch, "risk")) {
				let br = str_of(ch, "branch").map_or_else(String::new, |b| format!("/{b}"));
				format!("{t}/{r}{br}")
			} else if let Some(n) = ch["name"].as_str() {
				n.to_owned()
			} else {
				continue;
			};
			let idx = channels
				.iter()
				.position(|(n, ..)| *n == cname)
				.unwrap_or_else(|| {
					channels.push((cname, None, Vec::new()));
					channels.len() - 1
				});
			channels[idx].1 = channels[idx].1.or_else(|| str_of(e, "version"));
			if let Some(a) = str_of(ch, "architecture") {
				push_unique(&mut channels[idx].2, a);
			}
		}
		channels.sort_by(|a, b| a.0.cmp(&b.0));
		let lines: Vec<_> = channels
			.into_iter()
			.map(|(n, v, archs)| {
				let mut s = n;
				if let Some(v) = v {
					s.push_str(": ");
					s.push_str(v);
				}
				if !archs.is_empty() {
					s.push_str(" (");
					s.push_str(&archs.join(", "));
					s.push(')');
				}
				s
			})
			.collect();
		md.bullets("Channels", &lines);
		if !lines.is_empty() {
			md.nl();
		}
		if let Some(desc) = get("description").or(summary) {
			md.fmt(format_args!("## Description\n\n{desc}\n"));
		}
		md.done("snapcraft", title, "Fetched via Snapcraft API")
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_snap_page_lists_its_channels_sorted_by_name() {
		let data = json!({
			"name": "hello-world", "title": "Hello World", "summary": "A hello world snap",
			"publisher": { "display-name": "Canonical", "username": "canonical" },
			"confinement": "strict", "base": "core22",
			"channel-map": [
				{ "channel": { "track": "latest", "risk": "stable", "architecture": "amd64" }, "version": "1.0.2" },
				{ "channel": { "track": "latest", "risk": "stable", "architecture": "arm64" }, "version": "1.0.2" },
				{ "channel": { "name": "latest/edge", "architecture": "amd64" }, "version": "1.0.3" }
			]
		});
		let mut requests = Vec::new();
		let done = run("https://snapcraft.io/install/hello-world", |request| {
			requests.push(request.url.clone());
			Fetched::json(&data)
		})
		.unwrap();
		assert_eq!(requests, ["https://api.snapcraft.io/v2/snaps/info/hello-world"]);
		assert_eq!((done.method, done.title.as_deref()), ("snapcraft", Some("Hello World")));
		let md = &done.markdown;
		assert!(md.starts_with("# Hello World\n\nA hello world snap\n\n"));
		assert!(md.contains(
			"**Version:** 1.0.2 · **Confinement:** strict · **Base:** core22\n**Publisher:** \
			 Canonical (@canonical)\n\n"
		));
		assert!(md.contains(
			"## Channels\n\n- latest/edge: 1.0.3 (amd64)\n- latest/stable: 1.0.2 (amd64, arm64)\n\n"
		));
		assert!(md.ends_with("## Description\n\nA hello world snap\n"));
		assert_eq!(done.notes, ["Fetched via Snapcraft API"]);
	}

	#[test]
	fn a_nested_snap_takes_its_version_from_the_channel_map() {
		let done = run("https://snapcraft.io/install/hello%20world", |request| {
			assert_eq!(request.url, "https://api.snapcraft.io/v2/snaps/info/hello%20world");
			assert!(
				request
					.headers
					.iter()
					.any(|(name, value)| name == "Snap-Device-Series" && value == "16")
			);
			Fetched::json(&json!({
				"snap": { "name": "hello", "downloads": 1234 },
				"channel-map": [{ "channel": { "track": "latest", "risk": "beta" }, "version": "2.0" }]
			}))
		})
		.unwrap();
		assert_eq!(done.title.as_deref(), Some("hello"));
		assert!(
			done
				.markdown
				.starts_with("# hello\n\n**Version:** 2.0\n**Downloads:** 1.2K\n\n")
		);
		assert!(
			done
				.markdown
				.contains("## Channels\n\n- latest/beta: 2.0\n\n")
		);
		assert!(!done.markdown.contains("## Description"));
	}

	#[test]
	fn other_paths_and_api_failures_fall_through() {
		for url in ["https://snapcraft.io/", "https://snapcraft.io/a/b", "https://example.test/hello"]
		{
			assert_eq!(run(url, |_| panic!("no fetch expected")), None, "{url}");
		}
		assert_eq!(run("https://snapcraft.io/install/hello-world", |_| Fetched::status(404)), None);
	}
}
