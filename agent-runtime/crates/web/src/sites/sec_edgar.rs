//! SEC EDGAR (`sec.gov`). A company URL — `?CIK=` query, `/cik/<n>` or
//! `/Archives/edgar/data/<n>/` directory — becomes the submissions profile from
//! the `data.sec.gov` API. Deeper Archives paths name a filing or one of its
//! documents and are left to the generic reader.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of,
	helpers::{Md, fetch_json, is_digits},
	segment, str_of, strs_of,
};

/// Registry entry.
pub const SITE: Site = Site { name: "sec-edgar", open };

const KEY_FORMS: &[&str] = &["10-K", "10-K/A", "10-Q", "10-Q/A", "8-K", "8-K/A"];

fn open(url: &Url, _: &Context) -> Option<Action> {
	let cik = extract_cik(url)?;
	fetch_json(format!("https://data.sec.gov/submissions/CIK{cik}.json"), move |co, _| {
		let name = str_of(&co, "name").unwrap_or("Unknown company").to_owned();
		profile(&cik, &co, &name).done("sec-edgar", name, "Fetched via SEC EDGAR API")
	})
}

fn extract_cik(url: &Url) -> Option<String> {
	if !url.host_str()?.contains("sec.gov") {
		return None;
	}
	if let Some((_, cik)) = url
		.query_pairs()
		.find(|(k, _)| k.eq_ignore_ascii_case("cik"))
	{
		return Some(pad_cik(&cik));
	}
	let path = url.path();
	let lower = path.to_ascii_lowercase();
	for rest in lower.split("/cik/").skip(1) {
		let d = leading_digits(rest);
		if !d.is_empty() {
			return Some(pad_cik(d));
		}
	}
	if let Some(rest) = lower.split("/submissions/cik").nth(1) {
		let d = leading_digits(rest);
		if !d.is_empty() && rest[d.len()..].starts_with(".json") {
			return Some(pad_cik(d));
		}
	}
	if path.contains("/cgi-bin/browse-edgar")
		&& url
			.query_pairs()
			.any(|(k, v)| k == "company" && !v.is_empty())
	{
		return None;
	}
	let d = path
		.strip_prefix("/Archives/edgar/data/")?
		.trim_end_matches('/');
	is_digits(d).then(|| pad_cik(d))
}

fn pad_cik(cik: &str) -> String {
	format!("{:0>10}", cik.chars().filter(char::is_ascii_digit).collect::<String>())
}

fn leading_digits(text: &str) -> &str {
	&text[..text.bytes().take_while(u8::is_ascii_digit).count()]
}

fn profile(cik: &str, co: &Value, name: &str) -> Md {
	let mut md = Md::new(name);
	md.fmt(format_args!("**CIK:** {}", str_of(co, "cik").unwrap_or(cik)));
	let tickers = strs_of(co, "tickers");
	if !tickers.is_empty() {
		let label = if tickers.len() > 1 {
			"Tickers"
		} else {
			"Ticker"
		};
		md.fmt(format_args!(" · **{label}:** {}", tickers.join(", ")));
	}
	let ex = strs_of(co, "exchanges");
	if !ex.is_empty() {
		md.fmt(format_args!(" ({})", ex.join(", ")));
	}
	md.nl().kv("Entity Type", str_of(co, "entityType"));
	if let Some(sic) = str_of(co, "sic") {
		md.fmt(format_args!(
			"**SIC:** {sic} - {}\n",
			str_of(co, "sicDescription").unwrap_or_default()
		));
	}
	md.kvs(co, &[("State of Incorporation", "stateOfIncorporation"), ("EIN", "ein")]);
	if let Some(fy) = str_of(co, "fiscalYearEnd") {
		md.fmt(format_args!(
			"**Fiscal Year End:** {}/{}\n",
			fy.get(..2).unwrap_or(fy),
			fy.get(2..).unwrap_or_default()
		));
	}
	md.nl();
	if let Some(addr) = co.get("addresses").and_then(|a| a.get("business")) {
		let mut lines: Vec<String> = ["street1", "street2"]
			.into_iter()
			.filter_map(|k| str_of(addr, k).map(str::to_owned))
			.collect();
		let city: Vec<_> = ["city", "stateOrCountry", "zipCode"]
			.into_iter()
			.filter_map(|k| str_of(addr, k))
			.collect();
		if !city.is_empty() {
			lines.push(city.join(", "));
		}
		if !lines.is_empty() {
			md.fmt(format_args!("## Business Address\n\n{}\n\n", lines.join("\n")));
		}
	}
	write_filings(&mut md, cik, co, KEY_FORMS, 15, "Recent Filings (10-K, 10-Q, 8-K)");
	write_filings(&mut md, cik, co, &[], 20, "All Recent Filings");
	md.fmt(format_args!(
		"## Links\n\n- [SEC EDGAR Filings](https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK={cik}&type=&dateb=&owner=include&count=40)\n\
		 - [Company Search](https://www.sec.gov/cgi-bin/browse-edgar?company={}&CIK=&type=&owner=include&count=40&action=getcompany)\n",
		segment(name)
	));
	md
}

fn write_filings(md: &mut Md, cik: &str, co: &Value, forms: &[&str], limit: usize, title: &str) {
	let Some(recent) = co.get("filings").and_then(|f| f.get("recent")) else {
		return;
	};
	let (entries, dates, accs, docs, descs) = (
		arr_of(recent, "form"),
		arr_of(recent, "filingDate"),
		arr_of(recent, "accessionNumber"),
		arr_of(recent, "primaryDocument"),
		arr_of(recent, "primaryDocDescription"),
	);
	fn at(vs: &[Value], i: usize) -> &str {
		vs.get(i).and_then(Value::as_str).unwrap_or_default()
	}
	let rows: Vec<_> = entries
		.iter()
		.enumerate()
		.filter_map(|(i, f)| {
			let form = f.as_str()?;
			(forms.is_empty() || forms.contains(&form)).then_some((i, form))
		})
		.take(limit)
		.collect();
	if rows.is_empty() {
		return;
	}
	let cik_num = match cik.trim_start_matches('0') {
		"" => "0",
		s => s,
	};
	md.fmt(format_args!(
		"## {title}\n\n| Date | Form | Description |\n|------|------|-------------|\n"
	));
	for (i, form) in rows {
		let desc = match at(descs, i) {
			"" => form,
			s => s,
		};
		let acc: String = at(accs, i).chars().filter(|&c| c != '-').collect();
		let url = format!("https://www.sec.gov/Archives/edgar/data/{cik_num}/{acc}/{}", at(docs, i));
		md.fmt(format_args!("| {} | [{form}]({url}) | {desc} |\n", at(dates, i)));
	}
	md.nl();
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::{Fetched, testing::run};

	fn company() -> serde_json::Value {
		json!({
			"cik": "0000320193", "entityType": "operating", "sic": "3571", "sicDescription": "Computers",
			"name": "Apple Inc.", "tickers": ["AAPL"], "exchanges": ["Nasdaq"], "ein": "942404110",
			"stateOfIncorporation": "CA", "fiscalYearEnd": "0930",
			"addresses": {
				"business": { "street1": "One Apple Park Way", "city": "Cupertino", "stateOrCountry": "CA", "zipCode": "95014" },
				"mailing": {}
			},
			"filings": { "recent": {
				"accessionNumber": ["0000320193-24-000123", "0000320193-24-000100"],
				"filingDate": ["2024-11-01", "2024-08-02"],
				"reportDate": ["2024-09-28", "2024-06-29"],
				"acceptanceDateTime": ["", ""],
				"form": ["10-K", "10-Q"],
				"primaryDocument": ["aapl-20240928.htm", "aapl-20240629.htm"],
				"primaryDocDescription": ["10-K", ""]
			} }
		})
	}

	#[test]
	fn a_company_directory_reads_the_submissions_api() {
		let mut requests = Vec::new();
		let done = run("https://www.sec.gov/Archives/edgar/data/320193/", |request| {
			requests.push(request.url.clone());
			Fetched::json(&company())
		})
		.unwrap();
		assert_eq!(requests, ["https://data.sec.gov/submissions/CIK0000320193.json"]);
		assert_eq!((done.method, done.title.as_deref()), ("sec-edgar", Some("Apple Inc.")));
		let md = &done.markdown;
		assert!(md.starts_with("# Apple Inc.\n\n**CIK:** 0000320193 · **Ticker:** AAPL (Nasdaq)\n"));
		assert!(md.contains(
			"**Entity Type:** operating\n**SIC:** 3571 - Computers\n**State of Incorporation:** \
			 CA\n**EIN:** 942404110\n**Fiscal Year End:** 09/30\n"
		));
		assert!(md.contains("## Business Address\n\nOne Apple Park Way\nCupertino, CA, 95014\n\n"));
		assert!(md.contains(
			"## Recent Filings (10-K, 10-Q, 8-K)\n\n| Date | Form | Description \
			 |\n|------|------|-------------|\n"
		));
		assert!(md.contains("| 2024-11-01 | [10-K](https://www.sec.gov/Archives/edgar/data/320193/000032019324000123/aapl-20240928.htm) | 10-K |\n"));
		assert!(md.contains("| 2024-08-02 | [10-Q](https://www.sec.gov/Archives/edgar/data/320193/000032019324000100/aapl-20240629.htm) | 10-Q |\n"));
		assert!(md.contains("## All Recent Filings\n\n"));
		assert!(md.contains("## Links\n\n- [SEC EDGAR Filings](https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=0000320193&type=&dateb=&owner=include&count=40)\n- [Company Search](https://www.sec.gov/cgi-bin/browse-edgar?company=Apple%20Inc.&CIK=&type=&owner=include&count=40&action=getcompany)\n"));
		assert_eq!(done.notes, ["Fetched via SEC EDGAR API"]);
	}

	#[test]
	fn a_cik_query_names_the_same_company() {
		let done =
			run("https://www.sec.gov/cgi-bin/browse-edgar?action=getcompany&CIK=320193", |request| {
				assert_eq!(request.url, "https://data.sec.gov/submissions/CIK0000320193.json");
				Fetched::json(&company())
			})
			.unwrap();
		assert!(done.markdown.starts_with("# Apple Inc.\n"));
	}

	#[test]
	fn filings_documents_and_api_failures_fall_through() {
		for url in [
			"https://www.sec.gov/Archives/edgar/data/320193/000032019324000123/aapl-20240928.htm",
			"https://www.sec.gov/Archives/edgar/data/320193/000032019324000123/",
			"https://www.sec.gov/cgi-bin/browse-edgar?company=apple",
			"https://example.test/?CIK=320193",
		] {
			assert_eq!(run(url, |_| panic!("no fetch expected")), None, "{url}");
		}
		assert_eq!(
			run("https://www.sec.gov/Archives/edgar/data/320193/", |_| Fetched::status(403)),
			None
		);
	}
}
