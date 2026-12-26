//! Semantic Scholar (`semanticscholar.org/paper/...`). The Graph API answers
//! one paper page in one request; the API's own URLs are left to the reader.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Site, format_number,
	helpers::{Md, fetch_json, field_strs, host_is},
	i64_of, str_of, strs_of, u64_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "semantic-scholar", open };

const FIELDS: &str = "title,abstract,authors,year,citationCount,referenceCount,fieldsOfStudy,\
                      publicationTypes,journal,externalIds,tldr,openAccessPdf";

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !host_is(url, &["semanticscholar.org", "www.semanticscholar.org"]) {
		return None;
	}
	let mut segs = url.path_segments()?;
	segs.find(|s| *s == "paper")?;
	let id = segs
		.find(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))?
		.to_owned();
	let api = format!("https://api.semanticscholar.org/graph/v1/paper/{id}?fields={FIELDS}");
	fetch_json(api, move |paper, _| {
		let title = str_of(&paper, "title").unwrap_or("Untitled").to_owned();
		Done::new(render(&paper, &id), "semantic-scholar")
			.title(title)
			.finish()
	})
}

fn render(paper: &Value, fallback_id: &str) -> String {
	let mut md = Md::new(str_of(paper, "title").unwrap_or("Untitled"));
	let authors = field_strs(paper, "authors", "name");
	if !authors.is_empty() {
		md.fmt(format_args!("**Authors:** {}\n\n", authors.join(", ")));
	}
	let mut meta = Vec::new();
	if let Some(year) = i64_of(paper, "year").filter(|y| *y != 0) {
		meta.push(format!("Year: {year}"));
	}
	if let Some(venue) = paper.get("journal").and_then(|j| str_of(j, "name")) {
		meta.push(format!("Venue: {venue}"));
	}
	if let Some(c) = u64_of(paper, "citationCount") {
		meta.push(format!("Citations: {}", format_number(c as f64)));
	}
	if let Some(r) = u64_of(paper, "referenceCount") {
		meta.push(format!("References: {}", format_number(r as f64)));
	}
	if !meta.is_empty() {
		md.fmt(format_args!("{}\n\n", meta.join(" • ")));
	}
	let fields = strs_of(paper, "fieldsOfStudy");
	if !fields.is_empty() {
		md.fmt(format_args!("**Fields:** {}\n\n", fields.join(", ")));
	}
	for (heading, text) in [
		("TL;DR", paper.get("tldr").and_then(|t| str_of(t, "text"))),
		("Abstract", str_of(paper, "abstract")),
	] {
		if let Some(text) = text {
			md.fmt(format_args!("## {heading}\n\n{text}\n\n"));
		}
	}
	let ext = paper.get("externalIds").unwrap_or(&Value::Null);
	let mut links = Vec::new();
	if let Some(pdf) = paper.get("openAccessPdf").and_then(|p| str_of(p, "url")) {
		links.push(format!("[PDF]({pdf})"));
	}
	for (key, label, prefix) in
		[("ArXiv", "arXiv", "https://arxiv.org/abs/"), ("DOI", "DOI", "https://doi.org/")]
	{
		if let Some(v) = str_of(ext, key) {
			links.push(format!("[{label}]({prefix}{v})"));
		}
	}
	if let Some(pm) = str_of(ext, "PubMed") {
		links.push(format!("[PubMed](https://pubmed.ncbi.nlm.nih.gov/{pm}/)"));
	}
	let id = str_of(paper, "paperId").unwrap_or(fallback_id);
	links.push(format!("[Semantic Scholar](https://www.semanticscholar.org/paper/{id})"));
	md.fmt(format_args!("## Links\n\n{}\n", links.join(" • ")));
	md.finish()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::{
		super::{Fetched, testing::run},
		FIELDS,
	};

	const PAPER_ID: &str = "204e3073870fae3d05bcbc2f6a8e263d9b72e776";

	#[test]
	fn a_paper_page_renders_the_graph_api_reply() {
		let paper = json!({
			"paperId": PAPER_ID, "title": "Attention Is All You Need",
			"abstract": "The dominant sequence transduction models are based on complex recurrent networks.",
			"authors": [{ "name": "Ashish Vaswani" }, { "name": "Noam Shazeer" }],
			"year": 2017, "citationCount": 100_000, "referenceCount": 40,
			"fieldsOfStudy": ["Computer Science"], "publicationTypes": ["JournalArticle"],
			"journal": { "name": "NeurIPS", "volume": "30" },
			"externalIds": { "DOI": "10.5555/3295222", "ArXiv": "1706.03762" },
			"tldr": { "text": "A new simple network architecture." },
			"openAccessPdf": { "url": "https://arxiv.org/pdf/1706.03762" }
		});
		let mut requests = Vec::new();
		let done = run(
			"https://www.semanticscholar.org/paper/Attention-is-All-you-Need-Vaswani-Shazeer/204e3073870fae3d05bcbc2f6a8e263d9b72e776",
			|request| {
				requests.push(request.url.clone());
				Fetched::json(&paper)
			},
		)
		.unwrap();
		assert_eq!(requests, [format!(
			"https://api.semanticscholar.org/graph/v1/paper/{PAPER_ID}?fields={FIELDS}"
		)]);
		assert_eq!(
			(done.method, done.title.as_deref()),
			("semantic-scholar", Some("Attention Is All You Need"))
		);
		let md = &done.markdown;
		assert!(md.starts_with(
			"# Attention Is All You Need\n\n**Authors:** Ashish Vaswani, Noam Shazeer\n\n"
		));
		assert!(md.contains("Year: 2017 • Venue: NeurIPS • Citations: 100K • References: 40\n\n"));
		assert!(md.contains(
			"**Fields:** Computer Science\n\n## TL;DR\n\nA new simple network architecture.\n\n"
		));
		assert!(md.contains(
			"## Abstract\n\nThe dominant sequence transduction models are based on complex recurrent \
			 networks.\n\n"
		));
		assert!(md.contains("## Links\n\n[PDF](https://arxiv.org/pdf/1706.03762) • [arXiv](https://arxiv.org/abs/1706.03762) • [DOI](https://doi.org/10.5555/3295222) • [Semantic Scholar](https://www.semanticscholar.org/paper/204e3073870fae3d05bcbc2f6a8e263d9b72e776)\n"));
		assert!(done.notes.is_empty());
	}

	#[test]
	fn a_paper_id_directly_under_paper_is_accepted() {
		let done = run(&format!("https://semanticscholar.org/paper/{PAPER_ID}"), |request| {
			assert!(
				request
					.url
					.ends_with(&format!("/paper/{PAPER_ID}?fields={FIELDS}"))
			);
			Fetched::json(&json!({ "paperId": PAPER_ID, "title": "Bare", "citationCount": 0 }))
		})
		.unwrap();
		assert!(done.markdown.contains("Citations: 0\n\n"));
	}

	#[test]
	fn other_urls_and_api_failures_fall_through() {
		assert_eq!(
			run("https://www.semanticscholar.org/paper/invalid", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run(
				&format!("https://api.semanticscholar.org/graph/v1/paper/{PAPER_ID}?fields=title"),
				|_| panic!("no fetch expected")
			),
			None
		);
		assert_eq!(
			run(&format!("https://www.semanticscholar.org/paper/{PAPER_ID}"), |_| Fetched::status(
				429
			)),
			None
		);
	}
}
