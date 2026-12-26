//! Vimeo (`vimeo.com`, `player.vimeo.com`): video metadata from the oEmbed API,
//! plus the available progressive qualities from the player config when it
//! answers.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Site, fetch,
	helpers::{Md, fmt_duration, is_digits},
	segment, str_of, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "vimeo", open };

fn open(url: &Url, _: &Context) -> Option<Action> {
	let host = url.host_str()?;
	if !host.contains("vimeo.com") {
		return None;
	}
	let id = if host == "player.vimeo.com" {
		url.path().strip_prefix("/video/")?.split('/').next()
	} else {
		url.path_segments()?.rfind(|p| !p.is_empty())
	}
	.filter(|id| is_digits(id))?
	.to_owned();
	let oembed = format!(
		"https://vimeo.com/api/oembed.json?url={}",
		segment(&format!("https://vimeo.com/{id}"))
	);
	fetch(Fetch::get(oembed), move |reply, _| {
		let data = reply.json_value()?;
		let mut md = Md::new(str_of(&data, "title").unwrap_or_default());
		md.fmt(format_args!(
			"**Author:** [{}]({})\n",
			str_of(&data, "author_name").unwrap_or_default(),
			str_of(&data, "author_url").unwrap_or_default()
		))
		.kv_req("Duration", fmt_duration(u64_of(&data, "duration").unwrap_or(0)))
		.kv("Uploaded", str_of(&data, "upload_date"))
		.kv_req("Video ID", &id)
		.nl();
		if let Some(desc) = str_of(&data, "description") {
			md.fmt(format_args!("---\n\n## Description\n\n{desc}\n\n"));
		}
		md.fmt(format_args!(
			"---\n\n**Thumbnail:** {}\n",
			str_of(&data, "thumbnail_url").unwrap_or_default()
		));

		fetch(Fetch::get(format!("https://player.vimeo.com/video/{id}/config")), move |reply, _| {
			if let Some(cfg) = reply.json_value() {
				let list = cfg
					.pointer("/request/files/progressive")
					.and_then(Value::as_array)
					.map_or_default(Vec::as_slice);
				if !list.is_empty() {
					md.raw("\n**Available Qualities:**\n");
					for q in list.iter().take(5) {
						md.fmt(format_args!(
							"- {}: {}x{} @ {}fps\n",
							str_of(q, "quality").unwrap_or_default(),
							u64_of(q, "width").unwrap_or(0),
							u64_of(q, "height").unwrap_or(0),
							u64_of(q, "fps").unwrap_or(0)
						));
					}
				}
			}
			Done::new(md.finish(), "vimeo")
				.note("Fetched via Vimeo oEmbed API")
				.finish()
		})
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		*,
	};

	fn oembed() -> Value {
		json!({
			"title": "Test Video", "author_name": "Alice", "author_url": "https://vimeo.com/alice",
			"description": "A description", "duration": 125,
			"thumbnail_url": "https://i.vimeocdn.com/x.jpg", "upload_date": "2020-01-02 03:04:05", "video_id": 1_084_537
		})
	}

	#[test]
	fn a_video_reads_oembed_and_the_player_config() {
		let mut requests = Vec::new();
		let done = run("https://vimeo.com/1084537", |request| {
			requests.push(request.url.clone());
			if request.url.contains("/api/oembed.json") {
				Fetched::json(&oembed())
			} else {
				Fetched::json(&json!({ "request": { "files": { "progressive": [
					{ "quality": "hd", "width": 1920, "height": 1080, "fps": 30 },
					{ "quality": "sd", "width": 640, "height": 360, "fps": 30 }
				] } } }))
			}
		})
		.unwrap();
		assert_eq!(requests, [
			"https://vimeo.com/api/oembed.json?url=https%3A%2F%2Fvimeo.com%2F1084537",
			"https://player.vimeo.com/video/1084537/config"
		]);
		assert_eq!(done.method, "vimeo");
		assert!(done.markdown.starts_with(
			"# Test Video\n\n**Author:** [Alice](https://vimeo.com/alice)\n**Duration:** 2:05\n**Uploaded:** 2020-01-02 03:04:05\n**Video ID:** 1084537\n\n---\n\n## Description\n\nA description\n\n---\n\n**Thumbnail:** https://i.vimeocdn.com/x.jpg\n\n**Available Qualities:**\n- hd: 1920x1080 @ 30fps\n- sd: 640x360 @ 30fps\n"
		));
	}

	#[test]
	fn the_player_and_profile_shapes_are_its_own() {
		for url in ["https://player.vimeo.com/video/1084537", "https://vimeo.com/staffpicks/1084537"]
		{
			let done = run(url, |request| {
				if request.url.contains("oembed") {
					Fetched::json(&oembed())
				} else {
					Fetched::status(404)
				}
			})
			.unwrap();
			assert_eq!(done.method, "vimeo");
			assert!(!done.markdown.contains("Available Qualities"));
		}
	}

	#[test]
	fn other_urls_and_api_failures_fall_through() {
		assert_eq!(run("https://example.com/1084537", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://vimeo.com/invalid", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://vimeo.com/1084537", |_| Fetched::status(404)), None);
	}
}
