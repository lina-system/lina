//! GitHub's commit endpoint includes the message, statistics, and per-file
//! diff.

use std::fmt::Write as _;

use super::{Action, Context, Repo, api, api_done, arr_of, fetch, str_of, u64_of};

pub(super) fn read(context: &Context, repo: Repo<'_>, reference: &str) -> Option<Action> {
	fetch(
		api(context, format_args!("/repos/{}/{}/commits/{reference}", repo.owner, repo.name)),
		|reply, _| {
			let data = reply.json_value()?;
			let sha = str_of(&data, "sha")?;
			let commit = data.get("commit")?.as_object()?;
			let msg = commit
				.get("message")
				.and_then(|v| v.as_str())
				.unwrap_or_default();
			let (subj, body) = msg.split_once('\n').unwrap_or((msg, ""));
			let author = commit.get("author");
			let who = str_of(&data["author"], "login").map_or_else(
				|| {
					author
						.and_then(|a| str_of(a, "name"))
						.unwrap_or("unknown")
						.to_owned()
				},
				|l| format!("@{l}"),
			);
			let mut md = format!(
				"# {}\n\n**{}** · authored by {who}",
				if subj.is_empty() { short(sha, 7) } else { subj },
				short(sha, 12)
			);
			if let Some(date) = author.and_then(|a| str_of(a, "date")) {
				let _ = write!(md, " · {date}");
			}
			md.push('\n');
			let files = arr_of(&data, "files");
			if let Some(stats) = data.get("stats").filter(|s| s.is_object()) {
				let _ = writeln!(
					md,
					"{} file{} changed · +{} −{}",
					files.len(),
					if files.len() == 1 { "" } else { "s" },
					u64_of(stats, "additions").unwrap_or(0),
					u64_of(stats, "deletions").unwrap_or(0)
				);
			}
			let parents: Vec<_> = arr_of(&data, "parents")
				.iter()
				.filter_map(|v| Some(short(str_of(v, "sha")?, 12)))
				.collect();
			if !parents.is_empty() {
				let _ = writeln!(md, "Parents: {}", parents.join(", "));
			}
			if !body.trim().is_empty() {
				let _ = write!(md, "\n{}\n", body.trim());
			}
			if !files.is_empty() {
				let _ = write!(md, "\n---\n\n## Files ({})\n\n", files.len());
				for f in files {
					let prev =
						str_of(f, "previous_filename").map_or_else(String::new, |p| format!("{p} → "));
					let _ = write!(
						md,
						"### {prev}{}\n\n{} · +{} −{}\n\n",
						str_of(f, "filename")?,
						str_of(f, "status")?,
						u64_of(f, "additions").unwrap_or(0),
						u64_of(f, "deletions").unwrap_or(0)
					);
					match f["patch"].as_str().filter(|s| !s.is_empty()) {
						Some(patch) => {
							let _ = write!(md, "```diff\n{patch}\n```\n\n");
						},
						None => md.push_str("*No textual diff (binary or too large).*\n\n"),
					}
				}
			}
			api_done(md, "github-commit").finish()
		},
	)
}

pub(super) fn short(sha: &str, len: usize) -> &str {
	sha.get(..len).unwrap_or(sha)
}
