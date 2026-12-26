//! `PubMed` (`pubmed.ncbi.nlm.nih.gov/<pmid>`,
//! `ncbi.nlm.nih.gov/pubmed/<pmid>`): article metadata, abstract and `MeSH`
//! terms from the NCBI E-utilities.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Done, Fetch, Fetched, Next, Site, arr_of, fetch,
	helpers::{Md, field_strs, is_digits},
	str_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "pubmed", open };

const EUTILS: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils";
const TEXT_ACCEPT: &str = "text/plain, */*;q=0.8";

fn open(url: &Url, _: &Context) -> Option<Action> {
	let rest = match url.host_str()? {
		"pubmed.ncbi.nlm.nih.gov" => url.path(),
		"ncbi.nlm.nih.gov" => url.path().strip_prefix("/pubmed/")?,
		_ => return None,
	};
	let pmid = rest.split('/').find(|s| is_digits(s))?.to_owned();
	let summary = format!("{EUTILS}/esummary.fcgi?db=pubmed&id={pmid}&retmode=json");
	fetch_retry(
		Fetch::get(summary).accept_json(),
		Box::new(move |reply: Fetched, _| {
			let article = reply.json_value()?.get("result")?.get(&pmid)?.clone();
			let title = str_of(&article, "title")
				.unwrap_or("PubMed Article")
				.to_owned();
			let abs_url =
				format!("{EUTILS}/efetch.fcgi?db=pubmed&id={pmid}&rettype=abstract&retmode=text");
			fetch_retry(
				Fetch::get(abs_url).header("Accept", TEXT_ACCEPT),
				Box::new(move |abs_reply: Fetched, _| {
					let abs = abs_reply.body_text().map(|t| t.trim().to_owned());
					let mesh_url =
						format!("{EUTILS}/efetch.fcgi?db=pubmed&id={pmid}&rettype=medline&retmode=text");
					fetch(Fetch::get(mesh_url).header("Accept", TEXT_ACCEPT), move |mesh_reply, _| {
						let mesh: Vec<String> = mesh_reply.body_text().map_or_default(|t| {
							t.lines()
								.filter_map(|l| Some(l.strip_prefix("MH  - ")?.trim().to_owned()))
								.filter(|s| !s.is_empty())
								.collect()
						});
						let mut done = Done::new(
							article_md(&pmid, &article, abs.as_deref().filter(|s| !s.is_empty()), &mesh),
							"pubmed",
						)
						.title(title);
						if abs.is_some() {
							done = done.note("Fetched abstract via NCBI E-utilities");
						}
						if !mesh.is_empty() {
							done = done.note("Fetched MeSH terms via NCBI E-utilities");
						}
						if done.notes.is_empty() {
							done = done.note("Fetched via NCBI E-utilities");
						}
						done.finish()
					})
				}),
			)
		}),
	)
}

fn article_md(pmid: &str, article: &Value, abs: Option<&str>, mesh: &[String]) -> String {
	let mut md = Md::new(str_of(article, "title").unwrap_or("PubMed Article"));
	md.list_kv("Authors", &field_strs(article, "authors", "name"));
	if let Some(j) = str_of(article, "fulljournalname") {
		md.fmt(format_args!("**Journal:** {j}"));
		if let Some(d) = str_of(article, "pubdate") {
			md.fmt(format_args!(" ({d})"));
		}
		md.nl();
	}
	let cite: Vec<String> = [("volume", "Vol "), ("issue", "Issue "), ("pages", "pp ")]
		.into_iter()
		.filter_map(|(k, p)| str_of(article, k).map(|v| format!("{p}{v}")))
		.collect();
	md.list_kv("Citation", &cite).kv_req("PMID", pmid);
	let (mut doi, mut pmcid) = (None, None);
	for id in arr_of(article, "articleids") {
		match str_of(id, "idtype") {
			Some("doi") => doi = str_of(id, "value"),
			Some("pmc") => pmcid = str_of(id, "value"),
			_ => {},
		}
	}
	md.kv("DOI", doi.or_else(|| str_of(article, "elocationid")))
		.kv("PMCID", pmcid)
		.fmt(format_args!("\n---\n\n## Abstract\n\n{}\n", abs.unwrap_or("No abstract available.")))
		.bullets("MeSH Terms", mesh);
	md.finish()
}

fn fetch_retry(request: Fetch, next: Next) -> Option<Action> {
	fetch(request.clone(), move |reply, ctx| {
		if reply.ok() {
			return next(reply, ctx);
		}
		fetch(request, move |reply, ctx| next(reply, ctx))
	})
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn summary() -> serde_json::Value {
		json!({
			"result": {
				"12345678": {
					"title": "A study of things",
					"authors": [{ "name": "Ada Lovelace" }, { "name": "Alan Turing" }],
					"fulljournalname": "Nature",
					"pubdate": "2020 Jan",
					"volume": "10",
					"issue": "2",
					"pages": "1-9",
					"articleids": [
						{ "idtype": "pubmed", "value": "12345678" },
						{ "idtype": "doi", "value": "10.1000/x" },
						{ "idtype": "pmc", "value": "PMC123" }
					]
				}
			}
		})
	}

	fn serve(request: &super::super::Fetch) -> Fetched {
		if request.url.contains("esummary.fcgi") {
			Fetched::json(&summary())
		} else if request.url.contains("rettype=abstract") {
			Fetched::text("text/plain", "  1. Nature. 2020 Jan.\n\nAbstract text here.  ")
		} else if request.url.contains("rettype=medline") {
			Fetched::text("text/plain", "MH  - Humans\nMH  - COVID-19\n")
		} else {
			panic!("unexpected request: {}", request.url)
		}
	}

	#[test]
	fn an_article_renders_metadata_abstract_and_mesh_terms() {
		let mut requests = Vec::new();
		let done = run("https://pubmed.ncbi.nlm.nih.gov/12345678/", |request| {
			requests.push(request.url.clone());
			serve(request)
		})
		.unwrap();
		assert_eq!(requests, [
			"https://eutils.ncbi.nlm.nih.gov/entrez/eutils/esummary.fcgi?db=pubmed&id=12345678&retmode=json",
			"https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi?db=pubmed&id=12345678&rettype=abstract&retmode=text",
			"https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi?db=pubmed&id=12345678&rettype=medline&retmode=text"
		]);
		assert_eq!(done.method, "pubmed");
		assert_eq!(done.title.as_deref(), Some("A study of things"));
		assert_eq!(done.notes, [
			"Fetched abstract via NCBI E-utilities",
			"Fetched MeSH terms via NCBI E-utilities"
		]);
		assert_eq!(
			done.markdown,
			"# A study of things\n\n**Authors:** Ada Lovelace, Alan Turing\n**Journal:** Nature \
			 (2020 Jan)\n**Citation:** Vol 10, Issue 2, pp 1-9\n**PMID:** 12345678\n**DOI:** \
			 10.1000/x\n**PMCID:** PMC123\n\n---\n\n## Abstract\n\n1. Nature. 2020 Jan.\n\nAbstract \
			 text here.\n\n## MeSH Terms\n\n- Humans\n- COVID-19\n"
		);
	}

	#[test]
	fn the_legacy_ncbi_url_and_an_abstractless_record_still_render() {
		let done = run("https://ncbi.nlm.nih.gov/pubmed/87654321", |request| {
			if request.url.contains("esummary.fcgi") {
				Fetched::json(&json!({ "result": { "87654321": { "title": "Old paper" } } }))
			} else if request.url.contains("rettype=abstract") {
				Fetched::status(500)
			} else {
				Fetched::text("text/plain", "no terms here\n")
			}
		})
		.unwrap();
		assert!(done.markdown.starts_with(
			"# Old paper\n\n**PMID:** 87654321\n\n---\n\n## Abstract\n\nNo abstract available.\n"
		));
		assert_eq!(done.notes, ["Fetched via NCBI E-utilities"]);
	}

	#[test]
	fn other_pages_and_summary_failures_fall_through() {
		assert_eq!(
			run("https://ncbi.nlm.nih.gov/books/NBK1/", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(
			run("https://pubmed.ncbi.nlm.nih.gov/?term=things", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://pubmed.ncbi.nlm.nih.gov/12345678/", |_| Fetched::status(500)), None);
	}
}
