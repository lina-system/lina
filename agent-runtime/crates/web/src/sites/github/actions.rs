//! Workflow runs and jobs, including a job's plain-text log.

use std::fmt::Write as _;

use jiff::Timestamp;

use super::{
	Action, Context, Fetch, Repo, Value, api, api_done, arr_of, commit::short, fetch, str_of, u64_of,
};

pub(super) fn run(context: &Context, repo: Repo<'_>, id: u64) -> Option<Action> {
	let endpoint = repo.endpoint();
	fetch(api(context, format_args!("{endpoint}/actions/runs/{id}")), move |reply, ctx| {
		let run = reply.json_value()?;
		let number = u64_of(&run, "run_number")?;
		let mut md = match str_of(&run, "display_title").or_else(|| str_of(&run, "name")) {
			Some(title) => format!("# {title}\n\n"),
			None => format!("# Run #{number}\n\n"),
		};
		write_run_meta(&mut md, &run, number);
		md.push_str("\n---\n\n");
		fetch(
			api(ctx, format_args!("{endpoint}/actions/runs/{id}/jobs?per_page=100")),
			move |reply, _| {
				if let Some(data) = reply.json_value().filter(Value::is_object) {
					let jobs = arr_of(&data, "jobs");
					let _ = write!(md, "## Jobs ({})\n\n", jobs.len());
					for job in jobs {
						md.push_str("### ");
						write_cell(&mut md, str_of(job, "name").unwrap_or_default());
						md.push_str(" — ");
						write_status(&mut md, job);
						if let Some(d) = duration(str_of(job, "started_at"), str_of(job, "completed_at"))
						{
							let _ = write!(md, " ({d})");
						}
						md.push_str("\n\n");
						if job["conclusion"] != "success" {
							write_steps(&mut md, arr_of(job, "steps"));
						}
					}
				}
				api_done(md, "github-actions-run").finish()
			},
		)
	})
}

pub(super) fn job(context: &Context, repo: Repo<'_>, url_run: u64, id: u64) -> Option<Action> {
	let endpoint = repo.endpoint();
	fetch(api(context, format_args!("{endpoint}/actions/jobs/{id}")), move |reply, ctx| {
		let job = reply.json_value()?;
		let id = u64_of(&job, "id")?;
		let run_id = u64_of(&job, "run_id").unwrap_or(url_run);
		fetch(api(ctx, format_args!("{endpoint}/actions/runs/{run_id}")), move |reply, ctx| {
			let run = reply.json_value();
			let name = str_of(&job, "name")?;
			let mut md = String::from("# ");
			write_cell(&mut md, name);
			md.push_str("\n\n");
			if let Some(run) = run.as_ref()
				&& let Some(number) = u64_of(run, "run_number")
			{
				write_run_meta(&mut md, run, number);
			} else if let Some(wf) = str_of(&job, "workflow_name") {
				let _ = writeln!(md, "**Workflow:** {wf}");
				if let Some(b) = str_of(&job, "head_branch") {
					let _ = writeln!(md, "**Branch:** {b}");
				}
			}
			md.push_str("**Job:** ");
			write_cell(&mut md, name);
			md.push_str(" · ");
			write_status(&mut md, &job);
			if let Some(d) = duration(str_of(&job, "started_at"), str_of(&job, "completed_at")) {
				let _ = write!(md, " · {d}");
			}
			md.push('\n');
			if let Some(r) = str_of(&job, "runner_name") {
				let _ = writeln!(md, "**Runner:** {r}");
			}
			if let Some(link) = str_of(&job, "html_url") {
				let _ = writeln!(md, "URL: {link}");
			}
			md.push_str("\n---\n\n");
			let steps = arr_of(&job, "steps");
			if !steps.is_empty() {
				md.push_str("## Steps\n\n");
				write_steps(&mut md, steps);
			}
			let req = Fetch::get(format!("https://api.github.com{endpoint}/actions/jobs/{id}/logs"))
				.header("Accept", "application/vnd.github+json")
				.header("X-GitHub-Api-Version", "2022-11-28")
				.bearer(ctx.credential("github"));
			fetch(req, move |reply, _| {
				md.push_str("## Logs\n\n");
				let truncated = if let Some(logs) = reply.body_text().filter(|t| !t.is_empty()) {
					for line in logs
						.strip_prefix('\u{feff}')
						.unwrap_or(&logs)
						.split_inclusive('\n')
					{
						md.push_str(strip_log_ts(line));
					}
					reply.truncated
				} else {
					md.push_str(
						"*Logs unavailable — requires a GITHUB_TOKEN/GH_TOKEN with read access, or the \
						 run's logs have expired.*\n",
					);
					false
				};
				let mut done = api_done(md, "github-actions-job");
				done.truncated = truncated;
				done.finish()
			})
		})
	})
}

fn write_status(md: &mut String, data: &Value) {
	md.push_str(str_of(data, "status").unwrap_or_default());
	if let Some(c) = str_of(data, "conclusion") {
		let _ = write!(md, " ({c})");
	}
}

fn write_run_meta(md: &mut String, run: &Value, number: u64) {
	let _ = write!(
		md,
		"**Workflow:** {}\n**Run:** #{number}",
		str_of(run, "name").unwrap_or("(unknown)")
	);
	if let Some(a) = u64_of(run, "run_attempt").filter(|&a| a > 1) {
		let _ = write!(md, " (attempt {a})");
	}
	md.push_str(" · ");
	write_status(md, run);
	md.push('\n');
	if let Some(branch) = str_of(run, "head_branch") {
		let _ = write!(md, "**Branch:** {branch}");
		if let Some(sha) = str_of(run, "head_sha") {
			let _ = write!(md, " @ {}", short(sha, 7));
		}
		md.push('\n');
	}
	let _ = write!(md, "**Event:** {}", str_of(run, "event").unwrap_or_default());
	if let Some(actor) =
		str_of(&run["triggering_actor"], "login").or_else(|| str_of(&run["actor"], "login"))
	{
		let _ = write!(md, " · by @{actor}");
	}
	let started = str_of(run, "run_started_at").or_else(|| str_of(run, "created_at"));
	let _ = write!(md, "\nStarted: {}", started.unwrap_or_default());
	if let Some(d) = duration(started, str_of(run, "updated_at")) {
		let _ = write!(md, " · Duration: {d}");
	}
	let _ = write!(md, "\nURL: {}\n", str_of(run, "html_url").unwrap_or_default());
}

fn write_steps(md: &mut String, steps: &[Value]) {
	if steps.is_empty() {
		return;
	}
	md.push_str(
		"| # | Step | Status | Conclusion | Duration \
		 |\n|---|------|--------|------------|----------|\n",
	);
	for step in steps {
		let _ = write!(md, "| {} | ", u64_of(step, "number").unwrap_or(0));
		write_cell(md, str_of(step, "name").unwrap_or_default());
		let dur = duration(str_of(step, "started_at"), str_of(step, "completed_at"));
		let _ = writeln!(
			md,
			" | {} | {} | {} |",
			str_of(step, "status").unwrap_or_default(),
			str_of(step, "conclusion").unwrap_or("-"),
			dur.as_deref().unwrap_or("-")
		);
	}
	md.push('\n');
}

fn write_cell(md: &mut String, text: &str) {
	for part in text.split_inclusive('|') {
		match part.strip_suffix('|') {
			Some(p) => {
				md.push_str(p);
				md.push_str("\\|");
			},
			None => md.push_str(part),
		}
	}
}

fn strip_log_ts(line: &str) -> &str {
	let b = line.as_bytes();
	if b.len() < 14
		|| b[4] != b'-'
		|| b[7] != b'-'
		|| b[10] != b'T'
		|| ![0..4, 5..7, 8..10]
			.into_iter()
			.all(|r| b[r].iter().all(u8::is_ascii_digit))
	{
		return line;
	}
	let mut i = 11;
	while i < b.len() && (b[i].is_ascii_digit() || matches!(b[i], b':' | b'.')) {
		i += 1;
	}
	if i > 11 && b.get(i) == Some(&b'Z') && b.get(i + 1) == Some(&b' ') {
		&line[i + 2..]
	} else {
		line
	}
}

fn duration(start: Option<&str>, end: Option<&str>) -> Option<String> {
	let ms = u64::try_from(
		end?.parse::<Timestamp>().ok()?.as_millisecond()
			- start?.parse::<Timestamp>().ok()?.as_millisecond(),
	)
	.ok()?;
	let total = (ms + 500) / 1_000;
	let (h, m, s) = (total / 3_600, total / 60 % 60, total % 60);
	Some(if h == 0 {
		format!("{m:02}:{s:02}")
	} else {
		format!("{h}:{m:02}:{s:02}")
	})
}
