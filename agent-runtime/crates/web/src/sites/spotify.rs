//! Spotify tracks, albums, playlists, shows and episodes. Fetch oEmbed for
//! basic metadata, then enrich it with Open Graph metadata from the page.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{Md, fetch_json, fmt_duration},
	segment, str_of,
};
use crate::dom::{self, Doc, Node};

pub const SITE: Site = Site { name: "spotify", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	if url.host_str()? != "open.spotify.com" {
		return None;
	}
	let kind = [
		("/episode/", "podcast-episode"),
		("/show/", "podcast-show"),
		("/track/", "track"),
		("/album/", "album"),
		("/playlist/", "playlist"),
	]
	.into_iter()
	.find_map(|(part, kind)| url.path().contains(part).then_some(kind))?;
	let url = url.to_string();
	fetch_json(format!("https://open.spotify.com/oembed?url={}", segment(&url)), move |embed, _| {
		if !embed.is_object() {
			return None;
		}
		fetch(Fetch::get(url.clone()), move |reply, _| {
			let html = reply.body_text();
			let (nodes, note) = match html.as_deref() {
				Some(html) => match dom::parse(html) {
					Ok(nodes) => (nodes, "Parsed Open Graph metadata from page HTML".to_owned()),
					Err(err) => (Doc::default(), format!("Failed to parse page HTML: {err}")),
				},
				None if reply.status == 0 => {
					(Doc::default(), "Page fetch returned status error".to_owned())
				},
				None => (Doc::default(), format!("Page fetch returned status {}", reply.status)),
			};
			let og = OpenGraph::from_nodes(&nodes);
			let title = og
				.title
				.or_else(|| str_of(&embed, "title"))
				.unwrap_or("Unknown");
			render(kind, title, &url, &embed, &og)
				.note("Retrieved metadata via Spotify oEmbed API")
				.note(note)
				.finish()
		})
	})
}

#[derive(Default)]
struct OpenGraph<'a> {
	title:        Option<&'a str>,
	description:  Option<&'a str>,
	image:        Option<&'a str>,
	duration:     Option<&'a str>,
	album:        Option<&'a str>,
	musician:     Option<&'a str>,
	artist:       Option<&'a str>,
	release_date: Option<&'a str>,
}

impl<'a> OpenGraph<'a> {
	fn from_nodes(nodes: &'a Doc<'a>) -> Self {
		let mut g = Self::default();
		for node in nodes {
			let Node::Tag(tag) = node else { continue };
			if tag.name() != "meta" {
				continue;
			}
			let field = match tag.attr("property").or_else(|| tag.attr("name")) {
				Some("og:title") => &mut g.title,
				Some("og:description") => &mut g.description,
				Some("og:image") => &mut g.image,
				Some("music:duration") => &mut g.duration,
				Some("music:album") => &mut g.album,
				Some("music:musician") => &mut g.musician,
				Some("music:release_date") => &mut g.release_date,
				Some("twitter:audio:artist_name") => &mut g.artist,
				_ => continue,
			};
			if let Some(content) = tag.attr("content") {
				*field = Some(content).filter(|s| !s.is_empty());
			}
		}
		g
	}
}

fn render(kind: &str, title: &str, url: &str, embed: &Value, og: &OpenGraph<'_>) -> Done {
	let mut md = Md::new(title);
	md.fmt(format_args!("**Type**: {kind}\n"));
	if let Some(v) = og.description {
		md.fmt(format_args!("\n**Description**: {v}\n"));
	}
	if matches!(kind, "track" | "podcast-episode") {
		if let Some(v) = og.artist.or(og.musician) {
			md.fmt(format_args!("\n**Artist**: {v}\n"));
		}
		if let Some(v) = og.album {
			md.fmt(format_args!("\n**Album**: {v}\n"));
		}
		if let Some(total) = og.duration.and_then(|s| s.trim().parse::<u64>().ok()) {
			md.fmt(format_args!("\n**Duration**: {}\n", fmt_duration(total)));
		}
	}
	if kind == "album"
		&& let Some(date) = og.release_date
	{
		md.fmt(format_args!("\n**Release Date**: {date}\n"));
	}
	md.raw("\n---\n");
	let limit = match kind {
		"playlist" => Some("Playlist details (tracks, creator, follower count)"),
		"album" => Some("Track listing and detailed album information"),
		"podcast-show" => Some("Episode listing and detailed show information"),
		_ => None,
	};
	if let Some(limit) = limit {
		md.fmt(format_args!(
			"\n**Note**: {limit} require authentication. Only basic metadata is available without \
			 Spotify API credentials.\n"
		));
	}
	md.fmt(format_args!("\n**URL**: {url}\n"));
	if let Some(thumb) = str_of(embed, "thumbnail_url") {
		md.fmt(format_args!("\n**Thumbnail**: {thumb}\n"));
	} else if let Some(img) = og.image {
		md.fmt(format_args!("\n**Image**: {img}\n"));
	}
	Done::new(md.finish(), "spotify").title(title)
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	#[test]
	fn a_localized_track_combines_oembed_and_open_graph_metadata() {
		let url = "https://open.spotify.com/intl-de/track/trackId?si=abc";
		let mut requests = 0;
		let done = run(url, |request| {
			requests += 1;
			match requests {
				1 => {
					assert_eq!(request.url, "https://open.spotify.com/oembed?url=https%3A%2F%2Fopen.spotify.com%2Fintl-de%2Ftrack%2FtrackId%3Fsi%3Dabc");
					Fetched::json(&json!({"title": "Embed Title", "thumbnail_url": "https://cdn.example/cover.jpg"}))
				},
				2 => {
					assert_eq!(request.url, url);
					Fetched::text("text/html", r#"
						<meta property="og:title" content="Open &amp; Graph Title">
						<meta property="og:description" content="About this track.">
						<meta property="music:musician" content="Backup">
						<meta name="twitter:audio:artist_name" content="Artist">
						<meta property="music:album" content="Album">
						<meta property="music:duration" content="3671">
						<meta property="og:image" content="https://cdn.example/og.jpg">
					"#)
				},
				_ => panic!("only two requests expected"),
			}
		})
		.unwrap();
		assert_eq!((done.method, done.title.as_deref()), ("spotify", Some("Open & Graph Title")));
		assert!(done.markdown.contains(
			"**Type**: track\n\n**Description**: About this track.\n\n**Artist**: \
			 Artist\n\n**Album**: Album\n\n**Duration**: 1:01:11\n"
		));
		assert!(
			done
				.markdown
				.ends_with("**Thumbnail**: https://cdn.example/cover.jpg\n")
		);
	}

	#[test]
	fn the_other_spotify_shapes_keep_their_type_and_authentication_note() {
		for (path, kind, note) in [
			("episode", "podcast-episode", None),
			("show", "podcast-show", Some("Episode listing and detailed show information")),
			("album", "album", Some("Track listing and detailed album information")),
			("playlist", "playlist", Some("Playlist details (tracks, creator, follower count)")),
		] {
			let url = format!("https://open.spotify.com/{path}/id");
			let done = run(&url, |request| {
				if request.url == url {
					Fetched::text(
						"text/html",
						r#"<meta property="music:release_date" content="2024-08-13">"#,
					)
				} else {
					Fetched::json(&json!({"title": "Embed Title"}))
				}
			})
			.unwrap();
			assert_eq!(done.title.as_deref(), Some("Embed Title"));
			assert!(done.markdown.contains(&format!("**Type**: {kind}\n")));
			assert_eq!(done.markdown.contains("**Release Date**: 2024-08-13"), path == "album");
			assert_eq!(done.markdown.contains("require authentication"), note.is_some());
			if let Some(note) = note {
				assert!(done.markdown.contains(note));
			}
		}
	}

	#[test]
	fn unrelated_urls_and_a_failed_oembed_request_fall_through() {
		for url in
			["https://example.com/open.spotify.com/track/id", "https://open.spotify.com/artist/id"]
		{
			assert_eq!(run(url, |_| panic!("no fetch expected")), None);
		}
		assert_eq!(
			run("https://open.spotify.com/track/id", |request| {
				assert!(request.url.starts_with("https://open.spotify.com/oembed?"));
				Fetched::status(404)
			}),
			None
		);
	}
}
