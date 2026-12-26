//! `CoinGecko` (`coingecko.com/coins/<id>` and `/en/coins/<id>`): price, market
//! data, supply, links and the description of one asset from the public API.

use serde_json::Value;
use url::Url;

use super::{
	Action, Context, Site, arr_of, f64_of, format_number,
	helpers::{Md, decode_lossy, fetch_json, path_segs},
	iso_date, str_of,
};

pub const SITE: Site = Site { name: "coingecko", open };

const MONTHS: [&str; 12] =
	["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn open(url: &Url, _: &Context) -> Option<Action> {
	if !url.host_str()?.contains("coingecko.com") {
		return None;
	}
	let segs = path_segs(url)?;
	let coin_id = match segs.as_slice() {
		["coins", id, ..] => *id,
		[loc, "coins", id, ..] if loc.len() == 2 && loc.bytes().all(|b| b.is_ascii_lowercase()) => {
			*id
		},
		_ => return None,
	};
	let coin_id = decode_lossy(coin_id);
	let api = format!(
		"https://api.coingecko.com/api/v3/coins/{coin_id}?localization=false&tickers=false&community_data=false&developer_data=false"
	);
	fetch_json(api, move |coin, _| {
		let name = str_of(&coin, "name").unwrap_or(&coin_id);
		let sym = str_of(&coin, "symbol").unwrap_or_default().to_uppercase();
		let title = format!("{name} ({sym})");
		let mkt = coin.get("market_data");
		let usd = |k: &str| mkt.and_then(|m| f64_of(m.get(k)?, "usd"));
		let mut md = Md::new(&title);
		if let Some(p) = usd("current_price") {
			md.fmt(format_args!("**Price:** ${}", fmt_price(p)));
			if let Some(ch) = mkt.and_then(|m| f64_of(m, "price_change_percentage_24h")) {
				md.fmt(format_args!(" ({}{ch:.2}% 24h)", if ch >= 0.0 { "+" } else { "" }));
			}
			md.nl();
		}
		if let Some(v) = usd("market_cap").filter(|&v| v != 0.0) {
			md.kv_req("Market Cap", format_args!("${}", format_number(v)));
		}
		if let Some(v) = usd("total_volume").filter(|&v| v != 0.0) {
			md.kv_req("24h Volume", format_args!("${}", format_number(v)));
		}
		if let Some(ath) = usd("ath") {
			md.fmt(format_args!("**All-Time High:** ${}", fmt_price(ath)));
			if let Some(d) = mkt
				.and_then(|m| str_of(m.get("ath_date")?, "usd"))
				.and_then(short_date)
			{
				md.fmt(format_args!(" ({d})"));
			}
			md.nl();
		}
		md.nl();
		if let Some(c) = mkt
			.and_then(|m| f64_of(m, "circulating_supply"))
			.filter(|&v| v != 0.0)
		{
			md.fmt(format_args!("**Circulating Supply:** {}", format_number(c.round())));
			if let Some(mx) = mkt
				.and_then(|m| f64_of(m, "max_supply"))
				.filter(|&v| v != 0.0)
			{
				md.fmt(format_args!(" / {} ({:.1}%)", format_number(mx.round()), c / mx * 100.0));
			} else if let Some(t) = mkt
				.and_then(|m| f64_of(m, "total_supply"))
				.filter(|&v| v != 0.0)
			{
				md.fmt(format_args!(" / {} total", format_number(t.round())));
			}
			md.nl();
		}
		md.kv("Launch Date", str_of(&coin, "genesis_date")).list_kv(
			"Categories",
			&arr_of(&coin, "categories")
				.iter()
				.filter_map(Value::as_str)
				.collect::<Vec<_>>(),
		);
		let links = coin.get("links");
		let row: Vec<_> = [
			("Website", first_link(links, "homepage")),
			("Explorer", first_link(links, "blockchain_site")),
			("GitHub", first_link(links.and_then(|l| l.get("repos_url")), "github")),
		]
		.into_iter()
		.filter_map(|(l, u)| Some(format!("[{l}]({})", u?)))
		.collect();
		if !row.is_empty() {
			md.kv_req("Links", row.join(" · "));
		}
		if let Some(d) = coin.get("description").and_then(|d| str_of(d, "en")) {
			let d = strip_tags(d).replace("\r\n", "\n");
			md.section("About", Some(d.trim()).filter(|s| !s.is_empty()));
		}
		md.done("coingecko", title, "Fetched via CoinGecko API")
	})
}

fn first_link<'a>(sec: Option<&'a Value>, key: &str) -> Option<&'a str> {
	arr_of(sec?, key)
		.first()?
		.as_str()
		.map(str::trim)
		.filter(|s| !s.is_empty())
}

fn fmt_price(p: f64) -> String {
	if p >= 1_000.0 {
		let s = format!("{:.2}", (p * 100.0).round() / 100.0);
		let s = s.trim_end_matches('0').trim_end_matches('.');
		let (int, frac) = s.split_once('.').unwrap_or((s, ""));
		let mut out = String::with_capacity(s.len() + int.len() / 3);
		for (i, ch) in int.chars().enumerate() {
			if i > 0 && (int.len() - i).is_multiple_of(3) {
				out.push(',');
			}
			out.push(ch);
		}
		if !frac.is_empty() {
			out.push('.');
			out.push_str(frac);
		}
		out
	} else if p >= 1.0 {
		format!("{p:.2}")
	} else if p >= 0.01 {
		format!("{p:.4}")
	} else if p >= 0.0001 {
		format!("{p:.6}")
	} else {
		format!("{p:.8}")
	}
}

fn short_date(iso: &str) -> Option<String> {
	let mut parts = iso_date(iso)?.split('-');
	let y: i32 = parts.next()?.parse().ok()?;
	let m = MONTHS.get(parts.next()?.parse::<usize>().ok()?.checked_sub(1)?)?;
	let d: u32 = parts.next()?.parse().ok()?;
	Some(format!("{m} {d}, {y}"))
}

fn strip_tags(html: &str) -> String {
	let mut out = String::with_capacity(html.len());
	let mut in_tag = false;
	for ch in html.chars() {
		match ch {
			'<' => in_tag = true,
			'>' => in_tag = false,
			_ if !in_tag => out.push(ch),
			_ => {},
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use serde_json::{Value, json};

	use super::super::{Fetched, testing::run};

	fn bitcoin() -> Value {
		json!({
			"id": "bitcoin", "symbol": "btc", "name": "Bitcoin",
			"description": { "en": "<p>Bitcoin is a <b>decentralized</b> digital currency.</p>" },
			"links": {
				"homepage": ["https://bitcoin.org"],
				"blockchain_site": ["https://blockchair.com/bitcoin"],
				"repos_url": { "github": ["https://github.com/bitcoin/bitcoin"] }
			},
			"market_data": {
				"current_price": { "usd": 67_890.12 },
				"market_cap": { "usd": 1_340_000_000.0 },
				"total_volume": { "usd": 42_000_000_000.0 },
				"price_change_percentage_24h": 2.5,
				"ath": { "usd": 69_044.0 },
				"ath_date": { "usd": "2021-11-10T14:24:11.849Z" },
				"circulating_supply": 19_000_000.0,
				"max_supply": 21_000_000.0
			},
			"categories": ["Cryptocurrency", "Proof of Work"],
			"genesis_date": "2009-01-03"
		})
	}

	#[test]
	fn a_coin_page_renders_market_data_links_and_the_stripped_description() {
		let mut requests = Vec::new();
		let done = run("https://www.coingecko.com/en/coins/bitcoin", |request| {
			requests.push(request.url.clone());
			Fetched::json(&bitcoin())
		})
		.unwrap();
		assert_eq!(
			requests,
			["https://api.coingecko.com/api/v3/coins/bitcoin?localization=false&tickers=false&community_data=false&developer_data=false"]
		);
		assert_eq!((done.method, done.title.as_deref()), ("coingecko", Some("Bitcoin (BTC)")));
		let md = &done.markdown;
		assert!(md.starts_with("# Bitcoin (BTC)\n\n**Price:** $67,890.12 (+2.50% 24h)\n"));
		assert!(md.contains("**Market Cap:** $1.3B\n"));
		assert!(md.contains("**24h Volume:** $42B\n"));
		assert!(md.contains("**All-Time High:** $69,044 (Nov 10, 2021)\n"));
		assert!(md.contains("**Circulating Supply:** 19M / 21M (90.5%)\n"));
		assert!(
			md.contains(
				"**Launch Date:** 2009-01-03\n**Categories:** Cryptocurrency, Proof of Work\n"
			)
		);
		assert!(md.contains(
			"**Links:** [Website](https://bitcoin.org) · [Explorer](https://blockchair.com/bitcoin) · [GitHub](https://github.com/bitcoin/bitcoin)\n"
		));
		assert!(md.contains("\n## About\n\nBitcoin is a decentralized digital currency.\n"));
	}

	#[test]
	fn a_small_price_gets_more_decimals_and_an_empty_asset_still_renders() {
		let done = run("https://www.coingecko.com/coins/doge", |request| {
			assert_eq!(
				request.url,
				"https://api.coingecko.com/api/v3/coins/doge?localization=false&tickers=false&community_data=false&developer_data=false"
			);
			Fetched::json(&json!({ "name": "Dogecoin", "symbol": "doge", "market_data": { "current_price": { "usd": 0.5 } } }))
		})
		.unwrap();
		assert_eq!(done.markdown, "# Dogecoin (DOGE)\n\n**Price:** $0.5000\n\n");

		let empty = run("https://www.coingecko.com/en/coins/novalue", |_| {
			Fetched::json(&json!({ "name": "Novalue", "symbol": "nov" }))
		})
		.unwrap();
		assert_eq!(empty.markdown, "# Novalue (NOV)\n\n\n");
	}

	#[test]
	fn other_hosts_other_paths_and_failures_fall_through() {
		assert_eq!(
			run("https://www.coingecko.com/en/categories", |_| panic!("no fetch expected")),
			None
		);
		assert_eq!(run("https://example.com/coins/bitcoin", |_| panic!("no fetch expected")), None);
		assert_eq!(run("https://www.coingecko.com/en/coins/bitcoin", |_| Fetched::status(429)), None);
		assert_eq!(
			run("https://www.coingecko.com/en/coins/bitcoin", |_| Fetched::text(
				"text/html",
				"<html></html>"
			)),
			None
		);
	}
}
