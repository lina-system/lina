//! Browser profiles LINA owns, one for each account of a site (lina#168), and the lease one run at a time holds.
//!
//! A profile is found by its owner, site and vault item, never by its name or a path. Claiming a run whose task names a
//! profile takes it ([`hold`]) in the claim's transaction. Nothing gives it back when the run ends: a holder that no
//! longer runs reads as `flushing` ([`state_sql`]) until the node confirms the exit and the save of that generation
//! ([`confirm`]), so a lost confirmation keeps only this profile waiting.

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::{Kind, RunId, TaskId, emit};
use crate::nodes::{BROWSER_HOSTS, MachineId, removed_nodes, takes_new_work_sql};
use crate::store::{StoreError, Transaction};

/// The longest a run keeps a profile, a node's default wall time. The browser host refuses every call after it.
const LEASE_SECS: f64 = 12.0 * 60.0 * 60.0;

const RETIRE: &str =
    "UPDATE goals.browser_profiles SET retired_at = now(), run_id = NULL, claim_generation = NULL,
    expires_at = NULL WHERE profile_id = $1";
const MAKE: &str = "INSERT INTO goals.browser_profiles (profile_id, node_id, name, site, item)
    VALUES ($1, $2, $3, $4, $5)";
/// Says whether the run now has all it needs: the profile, or none because its task names none.
const HOLD: &str = "WITH held AS (UPDATE goals.browser_profiles p
        SET generation = p.generation + 1, run_id = $2, claim_generation = $3,
            expires_at = now() + make_interval(secs => $4), last_used_at = now()
        FROM goals.tasks t
        WHERE t.task_id = $1 AND p.profile_id = (t.needs #>> '{browser,profile}')::uuid AND p.run_id IS NULL
        RETURNING p.profile_id)
    SELECT t.needs->'browser' IS NULL OR EXISTS (SELECT FROM held) FROM goals.tasks t WHERE t.task_id = $1";
const LEASE: &str = "SELECT p.profile_id, p.generation, p.name, p.site,
        floor(extract(epoch FROM p.expires_at))::bigint,
        coalesce((t.needs #>> '{browser,headed}')::boolean, false)
    FROM goals.browser_profiles p JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
    WHERE p.run_id = $1 AND p.claim_generation = $2";

/// The profile a task's run needs (`goals.tasks.needs.browser`), as `plan` found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Need {
    pub profile: Uuid,
    /// The node that holds the profile: the only one that can claim the run.
    pub node: Uuid,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub headed: bool,
}

/// What a claim gives the node for a run that names a profile (`BrowserLease` in contracts/openapi/platform-node.yaml).
/// It holds no path and no address: the node that holds the profile finds both.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Lease {
    pub run: Uuid,
    pub claim_generation: i64,
    pub profile: Uuid,
    pub profile_generation: i64,
    pub name: String,
    /// The origins the profile is for. The first is the site the account signs in to.
    pub sites: Vec<String>,
    /// Seconds since the epoch.
    pub expires_at: i64,
    #[serde(default)]
    pub headed: bool,
}

/// One generation of a profile whose run is over. The core asks the node to close it, and the node answers with the same
/// two values once the browser exited and its storage is saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Closing {
    pub profile: Uuid,
    pub profile_generation: i64,
}

/// The origin of an address a person signs in to. Only `https` with no user, path or query names a site.
pub fn site(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    (plain && url.scheme() == "https" && url.host_str().is_some())
        .then(|| url.origin().ascii_serialization())
}

/// The state of profile `p`: `available`, `held` or `flushing`.
pub fn state_sql(p: &str) -> String {
    format!(
        "CASE WHEN {p}.run_id IS NULL THEN 'available'
            WHEN EXISTS (SELECT FROM goals.runs h WHERE h.run_id = {p}.run_id AND h.state = 'running'
                AND h.claim_generation = {p}.claim_generation) THEN 'held'
            ELSE 'flushing' END"
    )
}

/// Whether `node` holds the profile the task names and can open it. True for a task that names none.
pub(crate) fn placed_sql(task: &str, node: &str, facts: &str) -> String {
    format!(
        "({task}.needs->'browser' IS NULL OR (coalesce(({facts}->>'browser')::boolean, false)
            AND EXISTS (SELECT FROM goals.browser_profiles p
                WHERE p.profile_id = ({task}.needs #>> '{{browser,profile}}')::uuid AND p.node_id = {node})))"
    )
}

/// Whether the task puts something on the node's screen: a browser window, or computer work.
fn on_screen(task: &str) -> String {
    format!(
        "(coalesce(({task}.needs #>> '{{browser,headed}}')::boolean, false)
            OR coalesce({task}.needs #> '{{joined,permissions}}', '[]'::jsonb) <> '[]'::jsonb)"
    )
}

/// [`placed_sql`], and nothing the run needs alone is in use: the profile, and the node's one screen.
pub(crate) fn allows_claim_sql(task: &str, node: &str, facts: &str) -> String {
    let (placed, wants, busy) = (
        placed_sql(task, node, facts),
        on_screen(task),
        on_screen("bt"),
    );
    format!(
        "({placed}
          AND NOT EXISTS (SELECT FROM goals.browser_profiles p
              WHERE p.profile_id = ({task}.needs #>> '{{browser,profile}}')::uuid AND p.run_id IS NOT NULL)
          AND NOT ({wants} AND EXISTS (SELECT FROM goals.runs b JOIN goals.tasks bt USING (task_id)
              WHERE {busy} AND ((b.node_id = {node} AND (b.state = 'running' OR b.exit_claim_hash IS NOT NULL))
                  OR EXISTS (SELECT FROM goals.browser_profiles p WHERE p.run_id = b.run_id AND p.node_id = {node})))))"
    )
}

/// The profile of an account, or `None` when there is none. One whose node was removed is gone with its folder: it is
/// retired here, so the account can have a new one.
pub async fn find(
    tx: &Transaction<'_>,
    site: &str,
    item: &str,
) -> Result<Option<Need>, StoreError> {
    let sql = format!(
        "SELECT p.profile_id, p.node_id, EXISTS (SELECT FROM {removed} n WHERE n.node_id = p.node_id)
        FROM goals.browser_profiles p
        WHERE p.owner = public.lina_current_person() AND p.site = $1 AND p.item = $2 AND p.retired_at IS NULL",
        removed = removed_nodes!()
    );
    let Some(row) = tx.query_opt(&sql, &[&site, &item]).await? else {
        return Ok(None);
    };
    let profile: Uuid = row.get(0);
    if row.get(2) {
        tx.execute(RETIRE, &[&profile]).await?;
        return Ok(None);
    }
    Ok(Some(Need {
        profile,
        node: row.get(1),
        headed: false,
    }))
}

/// Where a new profile goes: the node with the fewest profiles, so one account's saved state does not decide where every
/// other goes. A node that gets no new work until it is upgraded comes after one that does.
pub async fn place(tx: &Transaction<'_>) -> Result<Option<Uuid>, StoreError> {
    let sql = format!(
        "SELECT n.node_id FROM {BROWSER_HOSTS} n
        ORDER BY n.seen_at > now() - interval '5 minutes' DESC NULLS LAST, {takes} DESC,
            (SELECT count(*) FROM goals.browser_profiles p WHERE p.node_id = n.node_id AND p.retired_at IS NULL), n.name
        LIMIT 1",
        takes = takes_new_work_sql("n.facts")
    );
    Ok(tx.query_opt(&sql, &[]).await?.map(|row| row.get(0)))
}

pub async fn make(
    tx: &Transaction<'_>,
    at: &Need,
    name: &str,
    site: &str,
    item: &str,
) -> Result<(), StoreError> {
    tx.execute(MAKE, &[&at.profile, &at.node, &name, &site, &item])
        .await?;
    Ok(())
}

/// Gives the claimed run the profile its task names, under the next generation. Called in the claim's transaction, whose
/// statement already saw the profile free, so a run left without one is an error that undoes the claim.
pub(super) async fn hold(
    tx: &Transaction<'_>,
    task: TaskId,
    run: RunId,
    claim_generation: i64,
) -> Result<(), StoreError> {
    let held = tx
        .query_one(HOLD, &[&task.0, &run.0, &claim_generation, &LEASE_SECS])
        .await?
        .get(0);
    if held {
        Ok(())
    } else {
        Err(StoreError::ProfileNotHeld(run.0))
    }
}

pub async fn lease(
    tx: &Transaction<'_>,
    run: RunId,
    claim_generation: i64,
) -> Result<Option<Lease>, StoreError> {
    Ok(tx
        .query_opt(LEASE, &[&run.0, &claim_generation])
        .await?
        .map(|row| Lease {
            run: run.0,
            claim_generation,
            profile: row.get(0),
            profile_generation: row.get(1),
            name: row.get(2),
            sites: vec![row.get(3)],
            expires_at: row.get(4),
            headed: row.get(5),
        }))
}

/// The node says the browser of this generation exited and its storage is saved. Only that word on the current
/// generation, after its run is over, makes the profile available. A late word of an earlier generation, one from
/// another node and one that comes while the run still runs change nothing.
pub async fn confirm(
    tx: &Transaction<'_>,
    node: MachineId,
    closed: Closing,
) -> Result<bool, StoreError> {
    super::lock(tx).await?;
    let sql = format!(
        "WITH freed AS (SELECT p.profile_id, p.run_id FROM goals.browser_profiles p
            WHERE p.profile_id = $1 AND p.node_id = $2 AND p.generation = $3 AND {} = 'flushing' FOR UPDATE OF p),
        done AS (UPDATE goals.browser_profiles p SET run_id = NULL, claim_generation = NULL, expires_at = NULL,
            last_used_at = now() FROM freed WHERE p.profile_id = freed.profile_id)
        SELECT freed.run_id, t.goal_id, pg_notify('lina_run_queued', '')::text
            FROM freed JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)",
        state_sql("p")
    );
    let Some(row) = tx
        .query_opt(
            &sql,
            &[&closed.profile, &node.0, &closed.profile_generation],
        )
        .await?
    else {
        return Ok(false);
    };
    emit(tx, Kind::Run, row.get(0), Some(row.get(1))).await?;
    Ok(true)
}

/// The generations on `node` whose run is over and whose close is not confirmed yet. The core asks for them on every
/// poll, so a confirmation lost with its answer is only asked again.
pub async fn flushing(tx: &Transaction<'_>, node: MachineId) -> Result<Vec<Closing>, StoreError> {
    let sql = format!(
        "SELECT p.profile_id, p.generation FROM goals.browser_profiles p
            WHERE p.node_id = $1 AND p.run_id IS NOT NULL AND {} = 'flushing' ORDER BY p.profile_id",
        state_sql("p")
    );
    Ok(tx
        .query(&sql, &[&node.0])
        .await?
        .iter()
        .map(|row| Closing {
            profile: row.get(0),
            profile_generation: row.get(1),
        })
        .collect())
}

/// For a store put back from a backup. A node never opens a generation it has closed, nor an earlier one, and it can have
/// closed later ones than the backup knows. The seconds since the epoch are ahead of any count of runs.
pub(crate) async fn renumber(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let sql = "UPDATE goals.browser_profiles
        SET generation = greatest(generation, extract(epoch FROM clock_timestamp())::bigint)";
    tx.execute(sql, &[]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::site;

    #[test]
    fn a_site_is_the_https_origin_of_an_address_and_nothing_else() {
        for (raw, want) in [
            ("https://shop.example", Some("https://shop.example")),
            (" https://Shop.Example/ ", Some("https://shop.example")),
            (
                "https://shop.example:8443",
                Some("https://shop.example:8443"),
            ),
            ("https://shop.example:443/", Some("https://shop.example")),
            ("http://shop.example", None),
            ("https://user@shop.example", None),
            ("https://shop.example/login", None),
            ("https://shop.example/?next=x", None),
            ("shop.example", None),
            ("file:///etc", None),
            ("", None),
        ] {
            assert_eq!(site(raw).as_deref(), want, "{raw:?}");
        }
    }
}
