//! Read the public mirror only. A partial list, duplicate producer or missing
//! commit cannot authorize an unavailable platform.
use serde_json::Value;
use std::time::Duration;

pub(super) async fn observe(
    api: &str,
    revision: &str,
    tree: &str,
    name: &str,
    producer: &str,
) -> Option<String> {
    let http = crate::http_client::builder()
        .user_agent("lina-forge")
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let commit: Value = http
        .get(format!("{api}/commits/{revision}"))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let sha = commit["sha"].as_str()?;
    if !crate::goals::branch::commit(sha)
        || commit["commit"]["tree"]["sha"] != tree
        || (crate::goals::branch::commit(revision) && sha != revision)
    {
        return None;
    }
    let page: Value = http
        .get(format!("{api}/commits/{sha}/check-runs"))
        .query(&[
            ("check_name", name),
            ("filter", "latest"),
            ("per_page", "100"),
        ])
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let [run] = page["check_runs"].as_array()?.as_slice() else {
        return None;
    };
    if page["total_count"] != 1
        || run["name"] != name
        || run["app"]["slug"] != producer
        || run["head_sha"] != sha
        || run["status"] != "completed"
        || run["conclusion"] != "success"
    {
        return None;
    }
    let receipt = format!("{} check {} on {sha}", producer, run["id"].as_u64()?);
    if name == "tests" {
        let (green, summary) = crate::forge::jobs::test_report(run["output"]["summary"].as_str()?);
        return green.then(|| format!("{summary}\n{receipt}"));
    }
    Some(receipt)
}
