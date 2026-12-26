//! `MusicBrainz` (`musicbrainz.org`): artists, releases and recordings from the
//! WS/2 API. One request per entity; a release carries its media and tracks.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json, fmt_duration, host_segs},
	str_of, u64_of,
};

pub const SITE: Site = Site { name: "musicbrainz", open };

const MAX_TRACKS: usize = 50;

fn open(url: &Url, _: &Context) -> Option<Action> {
	let segs = host_segs(url, &["musicbrainz.org", "www.musicbrainz.org"])?;
	let [entity @ ("artist" | "release" | "recording"), mbid, ..] = segs.as_slice() else {
		return None;
	};
	if mbid.len() != 36 || !mbid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
		return None;
	}
	let entity = (*entity).to_owned();
	let suffix = match entity.as_str() {
		"artist" => "&inc=url-rels",
		"release" => "&inc=recordings",
		_ => "",
	};
	fetch_json(
		format!("https://musicbrainz.org/ws/2/{entity}/{mbid}?fmt=json{suffix}"),
		move |data, _| {
			let (title, mut md) = match entity.as_str() {
				"artist" => (str_of(&data, "name").unwrap_or_default(), artist_md(&data)),
				"release" => (str_of(&data, "title").unwrap_or_default(), release_md(&data)),
				_ => (str_of(&data, "title").unwrap_or_default(), recording_md(&data)),
			};
			md.done("musicbrainz-api", title, "Fetched via MusicBrainz API")
		},
	)
}

fn duration_ms(ms: Option<u64>) -> Option<String> {
	Some(fmt_duration((ms.filter(|m| *m > 0)? as f64 / 1000.0).round() as u64))
}

fn life_span(life: &Value) -> Option<String> {
	let ended = life.get("ended").and_then(Value::as_bool);
	match (str_of(life, "begin"), str_of(life, "end")) {
		(Some(a), Some(b)) => Some(format!("{a} - {b}")),
		(Some(a), None) => Some(format!(
			"{a} - {}",
			if ended == Some(true) {
				"ended"
			} else {
				"present"
			}
		)),
		(None, Some(b)) => Some(format!("? - {b}")),
		(None, None) => ended.map(|e| if e { "ended" } else { "present" }.to_owned()),
	}
}

fn meta_line(md: &mut Md, key: &str, val: Option<impl std::fmt::Display>) {
	if let Some(v) = val {
		md.fmt(format_args!("**{key}**: {v}\n"));
	}
}

fn artist_md(a: &Value) -> Md {
	let mut md = Md::new(str_of(a, "name").unwrap_or_default());
	meta_line(&mut md, "Type", str_of(a, "type"));
	meta_line(&mut md, "Country", str_of(a, "country"));
	meta_line(&mut md, "Life Span", a.get("life-span").and_then(life_span));
	md
}

fn release_md(rel: &Value) -> Md {
	let mut md = Md::new(str_of(rel, "title").unwrap_or_default());
	let media = arr_of(rel, "media");
	let total = u64_of(rel, "track-count").unwrap_or_else(|| {
		media
			.iter()
			.map(|m| u64_of(m, "track-count").unwrap_or_else(|| arr_of(m, "tracks").len() as u64))
			.sum()
	});
	if total > 0 {
		md.fmt(format_args!("**Tracks**: {total}\n\n"));
	}
	if !media.is_empty() {
		md.raw("## Tracks\n\n");
		let multi = media.len() > 1;
		for m in media {
			let mut parts = Vec::new();
			if multi && let Some(pos) = u64_of(m, "position").filter(|p| *p > 0) {
				parts.push(format!("Disc {pos}"));
			}
			if let Some(fmt) = str_of(m, "format") {
				parts.push(fmt.to_owned());
			}
			if !parts.is_empty() {
				md.fmt(format_args!("### {}\n\n", parts.join(" - ")));
			}
			let tracks = arr_of(m, "tracks");
			if tracks.is_empty() {
				if let Some(n) = u64_of(m, "track-count").filter(|c| *c > 0) {
					md.fmt(format_args!("- {n} tracks (details unavailable)\n\n"));
				}
			} else {
				for t in tracks.iter().take(MAX_TRACKS) {
					let rec = t.get("recording");
					let title = str_of(t, "title")
						.or_else(|| rec.and_then(|r| str_of(r, "title")))
						.unwrap_or("Untitled");
					let num = str_of(t, "number").map(str::to_owned).or_else(|| {
						u64_of(t, "position")
							.filter(|p| *p > 0)
							.map(|p| p.to_string())
					});
					let pfx = num.map_or_else(|| "- ".to_owned(), |n| format!("{n}. "));
					let dur = duration_ms(
						u64_of(t, "length").or_else(|| rec.and_then(|r| u64_of(r, "length"))),
					);
					md.fmt(format_args!(
						"{pfx}{title}{}\n",
						dur.map_or_else(String::new, |d| format!(" ({d})"))
					));
				}
				md.nl();
				if tracks.len() > MAX_TRACKS {
					md.fmt(format_args!("_Showing first {MAX_TRACKS} of {} tracks._\n\n", tracks.len()));
				}
			}
		}
	}
	md
}

fn recording_md(r: &Value) -> Md {
	let mut md = Md::new(str_of(r, "title").unwrap_or_default());
	let artists: Vec<_> = arr_of(r, "artist-credit")
		.iter()
		.filter_map(|c| str_of(c, "name").or_else(|| str_of(c.get("artist")?, "name")))
		.collect();
	meta_line(&mut md, "Artists", (!artists.is_empty()).then(|| artists.join(", ")));
	meta_line(&mut md, "Length", duration_ms(u64_of(r, "length")));
	md
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	#[test]
	fn an_artist_page_reads_the_api() {
		let artist = json!({
			"id": "5b11f4ce-a62d-471e-81fc-a69a8278c7da", "name": "Nirvana", "type": "Group", "country": "US",
			"life-span": { "begin": "1987", "end": "1994", "ended": true }
		});
		let mut requests = Vec::new();
		let done =
			run("https://musicbrainz.org/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da", |request| {
				requests.push(request.url.clone());
				Fetched::json(&artist)
			})
			.unwrap();
		assert_eq!(
			requests,
			["https://musicbrainz.org/ws/2/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da?fmt=json&inc=url-rels"]
		);
		assert_eq!((done.method, done.title.as_deref()), ("musicbrainz-api", Some("Nirvana")));
		assert_eq!(
			done.markdown,
			"# Nirvana\n\n**Type**: Group\n**Country**: US\n**Life Span**: 1987 - 1994\n"
		);
		assert_eq!(done.notes, ["Fetched via MusicBrainz API"]);
	}

	#[test]
	fn a_release_lists_media_tracks_and_elides_the_overflow() {
		let tracks: Vec<Value> = (1..=51)
			.map(
				|n| json!({ "number": n.to_string(), "title": format!("Track {n}"), "length": 60_000 }),
			)
			.collect();
		let release = json!({
			"id": "1", "title": "Nevermind",
			"media": [
				{ "position": 1, "format": "CD", "track-count": 51, "tracks": tracks },
				{ "position": 2, "format": "CD", "track-count": 3 }
			]
		});
		let done =
			run("https://musicbrainz.org/release/11111111-1111-1111-1111-111111111111", |_| {
				Fetched::json(&release)
			})
			.unwrap();
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Nevermind\n\n**Tracks**: 54\n\n## Tracks\n\n### Disc 1 - CD\n\n1. Track 1 (1:00)\n"
		));
		assert!(md.contains("50. Track 50 (1:00)\n\n_Showing first 50 of 51 tracks._\n\n"));
		assert!(md.contains("### Disc 2 - CD\n\n- 3 tracks (details unavailable)"));
	}

	#[test]
	fn other_pages_and_api_failures_fall_through() {
		assert_eq!(run("https://musicbrainz.org/tag/rock", |_| panic!("no fetch expected")), None);
		assert_eq!(
			run("https://musicbrainz.org/artist/not-an-mbid", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://musicbrainz.org/artist/5b11f4ce-a62d-471e-81fc-a69a8278c7da", |_| {
				Fetched::status(503)
			}),
			None
		);
	}
}
