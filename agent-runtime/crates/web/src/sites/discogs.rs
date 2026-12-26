//! Discogs (`discogs.com/release|master/<id>`): release and master metadata
//! from the Discogs API, rendered as a tracklist with credits.

use std::fmt::Write as _;

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of,
	helpers::{Md, fetch_json},
	str_of, strs_of, u64_of,
};

pub const SITE: Site = Site { name: "discogs", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("discogs.com") {
		return None;
	}
	let path = url.path();
	let find_id = |needle: &str| {
		let rest = path.split_once(needle)?.1;
		let n = rest.bytes().take_while(u8::is_ascii_digit).count();
		(n > 0).then(|| rest[..n].to_owned())
	};
	let (kind, id) = find_id("/release/")
		.map(|id| ("release", id))
		.or_else(|| find_id("/master/").map(|id| ("master", id)))?;
	fetch_json(format!("https://api.discogs.com/{kind}s/{id}"), move |rec, _| {
		render(&rec, kind == "release").done(
			"discogs",
			str_of(&rec, "title").unwrap_or_default(),
			format!("Fetched via Discogs API ({kind})"),
		)
	})
}

fn format_artists(artists: &[Value]) -> String {
	if artists.is_empty() {
		return "Unknown Artist".to_owned();
	}
	let mut out = String::new();
	for a in artists {
		out.push_str(
			str_of(a, "anv")
				.or_else(|| str_of(a, "name"))
				.unwrap_or_default(),
		);
		if let Some(j) = str_of(a, "join") {
			let _ = write!(out, " {j} ");
		}
	}
	out.trim_end()
		.trim_end_matches([',', '&'])
		.trim()
		.to_owned()
}

fn render(rec: &Value, is_release: bool) -> Md {
	let artist = format_artists(arr_of(rec, "artists"));
	let mut md = Md::new(format!("{artist} - {}", str_of(rec, "title").unwrap_or_default()));
	if !is_release {
		md.raw("*Master Release*\n\n");
	}
	let mut meta = Vec::new();
	if let Some(y) = u64_of(rec, "year").filter(|y| *y > 0) {
		meta.push(format!("**Year**: {y}"));
	}
	if is_release {
		if let Some(c) = str_of(rec, "country") {
			meta.push(format!("**Country**: {c}"));
		}
		let fmts: Vec<_> = arr_of(rec, "formats")
			.iter()
			.map(|f| {
				let mut p = Vec::new();
				if let Some(q) = u64_of(f, "qty").filter(|q| *q > 1) {
					p.push(format!("{q}×"));
				}
				if let Some(n) = str_of(f, "name") {
					p.push(n.to_owned());
				}
				let d = strs_of(f, "descriptions");
				if !d.is_empty() {
					p.push(d.join(", "));
				}
				p.join(" ")
			})
			.collect();
		if !fmts.is_empty() {
			meta.push(format!("**Format**: {}", fmts.join(" + ")));
		}
		let labels: Vec<_> = arr_of(rec, "labels")
			.iter()
			.map(|l| {
				let n = str_of(l, "name").unwrap_or_default();
				str_of(l, "catno")
					.filter(|c| *c != "none")
					.map_or_else(|| n.to_owned(), |c| format!("{n} ({c})"))
			})
			.collect();
		if !labels.is_empty() {
			meta.push(format!("**Label**: {}", labels.join(", ")));
		}
	}
	for (k, lbl) in [("genres", "Genre"), ("styles", "Style")] {
		let vals = strs_of(rec, k);
		if !vals.is_empty() {
			meta.push(format!("**{lbl}**: {}", vals.join(", ")));
		}
	}
	if is_release {
		if let Some(m) = u64_of(rec, "master_id").filter(|m| *m > 0) {
			meta.push(format!("**Master Release**: [{m}](https://www.discogs.com/master/{m})"));
		}
	} else {
		if let Some(r) = u64_of(rec, "main_release").filter(|r| *r > 0) {
			meta.push(format!("**Main Release**: [{r}](https://www.discogs.com/release/{r})"));
		}
		if let Some(s) = u64_of(rec, "num_for_sale").filter(|s| *s > 0) {
			meta.push(format!("**For Sale**: {s} copies"));
			if let Some(p) = f64_of(rec, "lowest_price") {
				meta.push(format!("**Lowest Price**: ${p:.2}"));
			}
		}
	}
	if !meta.is_empty() {
		md.fmt(format_args!("{}\n\n", meta.join("\n")));
	}
	let tracks = arr_of(rec, "tracklist");
	if !tracks.is_empty() {
		md.raw("## Tracklist\n\n");
		for t in tracks {
			let pfx = str_of(t, "position").map_or_else(|| "- ".to_owned(), |p| format!("{p}. "));
			md.fmt(format_args!("{pfx}{}", str_of(t, "title").unwrap_or_default()));
			if let Some(d) = str_of(t, "duration") {
				md.fmt(format_args!(" ({d})"));
			}
			let a = arr_of(t, "artists");
			if !a.is_empty() {
				md.fmt(format_args!(" - {}", format_artists(a)));
			}
			md.nl();
		}
		md.nl();
	}
	if is_release {
		let mut roles: Vec<(&str, Vec<&str>)> = Vec::new();
		for a in arr_of(rec, "extraartists") {
			let role = str_of(a, "role").unwrap_or("Other");
			let name = str_of(a, "anv")
				.or_else(|| str_of(a, "name"))
				.unwrap_or_default();
			match roles.iter_mut().find(|(r, _)| *r == role) {
				Some((_, names)) => names.push(name),
				None => roles.push((role, vec![name])),
			}
		}
		if !roles.is_empty() {
			md.raw("## Credits\n\n");
			for (role, names) in roles {
				md.fmt(format_args!("- **{role}**: {}\n", names.join(", ")));
			}
			md.nl();
		}
	}
	if let Some(notes) = str_of(rec, "notes") {
		md.fmt(format_args!("## Notes\n\n{notes}\n"));
	}
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_release_renders_tracks_and_credits() {
		let release = json!({
			"title": "Discovery",
			"artists": [{ "name": "Daft Punk" }],
			"year": 2001, "country": "France",
			"formats": [{ "name": "LP", "qty": "2", "descriptions": ["Album", "Reissue"] }],
			"labels": [{ "name": "Parlophone", "catno": "0190296617164" }],
			"genres": ["Electronic"], "styles": ["House"],
			"master_id": 96559,
			"tracklist": [
				{ "position": "A1", "title": "One More Time", "duration": "5:20", "artists": [{ "name": "Daft Punk" }] },
				{ "title": "Aerodynamic" }
			],
			"extraartists": [
				{ "name": "Guy-Manuel", "role": "Producer" },
				{ "name": "Pedro", "anv": "P. Winter", "role": "Producer" }
			],
			"notes": "Recorded in Paris."
		});
		let mut requests = Vec::new();
		let done = run("https://www.discogs.com/release/249504-Daft-Punk-Discovery", |request| {
			requests.push(request.url.clone());
			Fetched::json(&release)
		})
		.unwrap();
		assert_eq!(requests, ["https://api.discogs.com/releases/249504"]);
		assert_eq!((done.method, done.title.as_deref()), ("discogs", Some("Discovery")));
		let md = &done.markdown;
		assert!(md.starts_with("# Daft Punk - Discovery\n\n**Year**: 2001\n**Country**: France\n**Format**: 2× LP Album, Reissue\n**Label**: Parlophone (0190296617164)\n**Genre**: Electronic\n**Style**: House\n**Master Release**: [96559](https://www.discogs.com/master/96559)\n\n## Tracklist\n\nA1. One More Time (5:20) - Daft Punk\n- Aerodynamic\n"));
		assert!(md.contains("## Credits\n\n- **Producer**: Guy-Manuel, P. Winter\n"));
		assert!(md.contains("## Notes\n\nRecorded in Paris.\n"));
		assert_eq!(done.notes, ["Fetched via Discogs API (release)"]);
	}

	#[test]
	fn a_master_lists_versions_for_sale() {
		let master = json!({
			"title": "Never Gonna Give You Up",
			"artists": [{ "name": "Rick Astley", "join": "&" }, { "name": "Stock Aitken Waterman" }],
			"year": 1987, "main_release": 12345, "num_for_sale": 7, "lowest_price": 3.5
		});
		let done = run("https://www.discogs.com/master/96559", |_| Fetched::json(&master)).unwrap();
		let md = &done.markdown;
		assert!(md.starts_with("# Rick Astley & Stock Aitken Waterman - Never Gonna Give You Up\n\n*Master Release*\n\n**Year**: 1987\n**Main Release**: [12345](https://www.discogs.com/release/12345)\n**For Sale**: 7 copies\n**Lowest Price**: $3.50\n"));
		assert_eq!(done.notes, ["Fetched via Discogs API (master)"]);
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://www.discogs.com/search/", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://example.test/release/1", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://www.discogs.com/release/249504", |_| Fetched::status(500)), None);
	}
}
