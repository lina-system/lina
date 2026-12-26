//! Normalization of line prefixes copied from read/search output.

use super::format::is_snapshot_tag;
use crate::scan;

struct LinePrefix<'a> {
	number: &'a str,
	body:   &'a str,
	plus:   bool,
}

fn split_line_prefix(line: &str) -> Option<LinePrefix<'_>> {
	let line = line.trim_start();
	let line = line
		.strip_prefix(">>>")
		.or_else(|| line.strip_prefix(">>"))
		.map_or(line, str::trim_start);
	let has_plus = line.starts_with('+');
	let (number, rest) = scan::digits(
		line
			.strip_prefix(['+', '*', '-'])
			.map_or(line, str::trim_start),
	)?;
	Some(LinePrefix {
		number,
		body: rest.strip_prefix([':', '|'])?,
		plus: has_plus && rest.starts_with(':'),
	})
}

fn is_numbered_file_header(line: &str) -> bool {
	line
		.trim_start()
		.strip_prefix('[')
		.and_then(|s| s.split_once('#'))
		.is_some_and(|(path, tag)| {
			!path.is_empty()
				&& tag
					.trim_end()
					.strip_suffix(']')
					.is_some_and(is_snapshot_tag)
				&& !path.contains(['\r', '\n'])
		})
}

fn is_read_range_elision(line: &str) -> bool {
	let Some((_, rest)) = scan::digits(line.trim_start()).filter(|(n, _)| !n.starts_with('0'))
	else {
		return false;
	};
	let Some((_, rest)) = rest
		.trim_start()
		.strip_prefix('-')
		.and_then(|t| scan::digits(t.trim_start()))
		.filter(|(n, _)| !n.starts_with('0'))
	else {
		return false;
	};
	rest
		.strip_prefix(':')
		.is_some_and(|b| (b.contains('…') || b.contains("...")) && !b.contains('\n'))
}

pub fn is_read_truncation_notice(line: &str) -> bool {
	let Some(body) = line.trim().strip_circumfix('[', ']') else {
		return false;
	};
	(body.starts_with("Showing ")
		&& (body.contains(" line") || body.contains("lines ") || body.contains("bytes "))
		&& (body.contains(" of ") || body.contains(" elided")))
		|| ((body.starts_with("More lines in ")
			|| body
				.split_once(" more line")
				.is_some_and(|(n, _)| n.parse::<usize>().is_ok()))
			&& body.contains(" in ")
			&& body.contains(". Use ")
			&& body.ends_with(" to continue"))
		|| ((body.starts_with('…') || body.starts_with("..."))
			&& body.contains("ln elided;")
			&& body.contains("re-read needed ranges"))
		|| (body.starts_with("Line ") && body.contains(" exceeds ") && body.contains(" limit."))
}

pub fn is_read_metadata_line(line: &str) -> bool {
	is_read_truncation_notice(line)
		|| is_read_range_elision(line)
		|| matches!(line.trim(), "…" | "...")
}

fn strip_leading_hashline_prefixes(mut line: &str) -> String {
	while let Some(p) = split_line_prefix(line) {
		line = p.body;
	}
	line.to_owned()
}

pub fn strip_one_leading_hashline_prefix(line: &str) -> String {
	split_line_prefix(line).map_or(line, |p| p.body).to_owned()
}

fn collect_stats(lines: &[String]) -> (usize, usize, usize, usize, usize) {
	let (mut non_empty, mut headers, mut hashed, mut plus_hashed, mut diff_plus) = (0, 0, 0, 0, 0);
	for line in lines {
		if line.is_empty() || is_read_metadata_line(line) {
			continue;
		}
		non_empty += 1;
		if is_numbered_file_header(line) {
			headers += 1;
			continue;
		}
		if let Some(p) = split_line_prefix(line) {
			hashed += 1;
			plus_hashed += usize::from(p.plus);
		}
		if line.starts_with('+') && !line.starts_with("++") {
			diff_plus += 1;
		}
	}
	(non_empty, headers, hashed, plus_hashed, diff_plus)
}

pub fn strip_new_line_prefixes(lines: &[String]) -> Vec<String> {
	let (non_empty, headers, hashed, plus_hashed, diff_plus) = collect_stats(lines);
	if non_empty == 0 {
		return lines.to_vec();
	}
	let content = non_empty - headers;
	let strip_hash = content > 0 && hashed == content;
	let strip_plus = !strip_hash
		&& plus_hashed == 0
		&& diff_plus > 0
		&& (diff_plus as f64) >= (non_empty as f64) * 0.5;
	if !strip_hash && !strip_plus && plus_hashed == 0 {
		return lines.to_vec();
	}
	lines
		.iter()
		.filter_map(|line| {
			if is_read_metadata_line(line) || (strip_hash && is_numbered_file_header(line)) {
				return None;
			}
			if strip_hash {
				return Some(strip_leading_hashline_prefixes(line));
			}
			if strip_plus && line.starts_with('+') && !line.starts_with("++") {
				return Some(line[1..].to_string());
			}
			if plus_hashed > 0
				&& let Some(p) = split_line_prefix(line)
				&& p.plus
			{
				return Some(p.body.to_owned());
			}
			Some(line.clone())
		})
		.collect()
}

/// Reject numbered runs with gaps (hex dumps, logs, partial views).
fn numbers_count_up_by_one(lines: &[String]) -> bool {
	let mut prev: Option<u64> = None;
	for line in lines {
		if line.is_empty() || is_read_metadata_line(line) || is_numbered_file_header(line) {
			prev = None;
			continue;
		}
		let Some(n) = split_line_prefix(line).and_then(|p| p.number.parse::<u64>().ok()) else {
			return false;
		};
		if prev.is_some_and(|p| p.checked_add(1) != Some(n)) {
			return false;
		}
		prev = Some(n);
	}
	true
}

pub fn strip_hashline_prefixes(lines: &[String]) -> Vec<String> {
	let (non_empty, headers, hashed, ..) = collect_stats(lines);
	let content = non_empty - headers;
	if non_empty == 0 || content == 0 || hashed != content || !numbers_count_up_by_one(lines) {
		return lines.to_vec();
	}
	lines
		.iter()
		.filter(|l| !is_read_metadata_line(l) && !is_numbered_file_header(l))
		.map(|l| strip_leading_hashline_prefixes(l))
		.collect()
}

pub fn hashline_parse_text(edit: Option<&str>) -> Vec<String> {
	let Some(edit) = edit else { return Vec::new() };
	let trimmed = edit.strip_suffix('\n').unwrap_or(edit).replace('\r', "");
	strip_new_line_prefixes(&trimmed.split('\n').map(str::to_owned).collect::<Vec<_>>())
}
