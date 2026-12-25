use super::{ForgeError, Git, RunId, Store, Unsettled, Work, git, line};
use crate::forge::git_in;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

const PATH: &str = "forge-checks.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    checks: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    name: String,
    platform: String,
    command: String,
    #[serde(default)]
    fast: bool,
    github_app: Option<String>,
}

/// The checks of the target's policy at `tip` that an outside result can settle, by name.
pub(in crate::forge) async fn settled_outside(
    dir: &Path,
    tip: &str,
) -> Result<Vec<String>, ForgeError> {
    let bytes = git(dir, &["cat-file", "blob", &format!("{tip}:{PATH}")]).await?;
    // A policy that cannot be read fails its candidate, so none of its checks waits.
    let checks = serde_json::from_slice::<Policy>(&bytes).map_or_else(|_| Vec::new(), |p| p.checks);
    let named = checks.into_iter().filter(|c| c.github_app.is_some());
    Ok(named.map(|c| c.name).collect())
}

pub(super) struct Target<'a> {
    pub run: RunId,
    pub tip: &'a str,
    pub tree: &'a str,
    pub candidate: bool,
    pub repo: &'a str,
}

pub(super) enum ResultSet {
    Green,
    Pending,
    Failed(String),
}

impl Target<'_> {
    /// Reuse only this run's counted node result. A moved tip may still
    /// produce exactly the tested tree, but a changed policy needs a new job.
    async fn tested(&self, store: &Store, work: &Work, policy: &str) -> Result<bool, Unsettled> {
        let prior = store
            .shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT j.tip,j.logs[1] FROM goals.forge_jobs j JOIN goals.pull_request_checks p
                 ON p.run_id=j.run_id AND p.head=j.head AND p.base_tip=j.tip
                 WHERE j.run_id=$1 AND j.head=$2 AND j.tree=$3 AND j.name='tests'
                   AND NOT j.candidate AND j.status='passed' AND j.node_id IS NOT NULL
                   AND cardinality(j.logs)=1 AND p.name='pushed' AND p.passed",
                        &[&self.run.0, &work.head, &self.tree],
                    )
                    .await?)
            })
            .await?;
        let Some(row) = prior else { return Ok(false) };
        let previous: &str = row.get(0);
        if !crate::forge::jobs::test_report(row.get(1)).0 {
            return Ok(false);
        }
        if previous != self.tip
            && (super::commit_at(&work.dir, previous).await.is_none()
                || line(&work.dir, &["ls-tree", previous, "--", PATH]).await? != policy)
        {
            return Ok(false);
        }
        let reused = store.shared(async |tx| {
            Ok(tx.execute("INSERT INTO goals.forge_jobs
                (run_id,tip,head,tree,candidate,name,platform,command,status,finished_at,logs,node_id)
                SELECT run_id,$4,head,tree,true,name,platform,command,status,finished_at,logs,node_id
                FROM goals.forge_jobs WHERE run_id=$1 AND head=$2 AND tree=$3 AND tip=$5
                  AND NOT candidate AND name='tests' AND status='passed' ON CONFLICT DO NOTHING",
                &[&self.run.0,&work.head,&self.tree,&self.tip,&previous]).await?)
        }).await?;
        Ok(reused == 1)
    }

    async fn external_pass(
        &self,
        store: &Store,
        work: &Work,
        check: &Check,
        mirror: Option<&String>,
    ) -> Result<bool, Unsettled> {
        let (Some(api), Some(app)) = (mirror, &check.github_app) else {
            return Ok(false);
        };
        let head_tree = line(
            &work.dir,
            &["rev-parse", &format!("{}^{{tree}}", work.head)],
        )
        .await?;
        let asked = if self.candidate {
            store
                .shared(async |tx| {
                    crate::forge::ci::requested(tx, self.run, self.tip, &work.head).await
                })
                .await?
        } else {
            None
        };
        let attached = asked
            .as_ref()
            .filter(|asked| asked.state == crate::forge::ci::State::Attached);
        let revision = if let Some(commit) = attached.and_then(|asked| asked.commit.clone()) {
            commit
        } else if asked.is_some_and(|asked| asked.attempt > 1) {
            // Somebody asked again: the pass of an earlier attempt no longer counts.
            return Ok(false);
        } else if head_tree == self.tree {
            work.head.clone()
        } else {
            format!("lina-checks-{}", self.tree)
        };
        let Some(receipt) =
            super::external::observe(api, &revision, self.tree, &check.name, app).await
        else {
            return Ok(false);
        };
        let accepted = store
            .shared(async |tx| {
                tx.execute(
                    "UPDATE goals.forge_jobs SET status='passed',finished_at=now(), logs=ARRAY[$7::text],pack=NULL
                WHERE run_id=$1 AND tip=$2 AND head=$3 AND tree=$4 AND candidate=$5 AND name=$6
                AND status='waiting' AND cardinality(logs)=0",
                    &[
                        &self.run.0,
                        &self.tip,
                        &work.head,
                        &self.tree,
                        &self.candidate,
                        &check.name,
                        &receipt,
                    ],
                )
                .await
                .map_err(Into::into)
            })
            .await?;
        Ok(accepted == 1)
    }

    pub async fn check(
        &self,
        store: &Store,
        forge: &Git,
        work: &Work,
    ) -> Result<ResultSet, Unsettled> {
        // A branch cannot opt out of tests or choose the command run on its own behalf.
        let listed = line(&work.dir, &["ls-tree", self.tip, "--", PATH]).await?;
        if listed.is_empty() {
            return Ok(ResultSet::Green);
        }
        let bytes = git(
            &work.dir,
            &["cat-file", "blob", &format!("{}:{PATH}", self.tip)],
        )
        .await?;
        let Ok(policy) = serde_json::from_slice::<Policy>(&bytes) else {
            return Ok(ResultSet::Failed(format!("invalid {PATH}")));
        };
        let mut names = HashSet::new();
        if policy.checks.is_empty()
            || policy.checks.iter().any(|c| {
                c.command.trim().is_empty()
                    || c.platform.trim().is_empty()
                    || c.name.trim().is_empty()
                    || !names.insert(&c.name)
                    || matches!(c.name.as_str(), "pushed" | "changes" | "merges")
            })
        {
            return Ok(ResultSet::Failed(format!("invalid or empty {PATH}")));
        }
        // Only a run on the install's own Forge can supply bytes to a node.
        // An outside repository never gains that privilege through its policy.
        let mirror = forge.checks.get(self.repo);
        let local = forge.local_folder(self.repo).is_some()
            && store
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT FROM goals.runs r JOIN goals.tasks t USING(task_id)
                    WHERE r.run_id=$1 AND r.head=$2 AND (r.pushing=$2 OR
                    (r.started_by='person' AND t.branch_start=$2))",
                            &[&self.run.0, &work.head],
                        )
                        .await?
                        .is_some())
                })
                .await?;
        let mut pending = false;
        let mut pack = None;
        for c in policy
            .checks
            .iter()
            .filter(|c| self.candidate || c.fast || c.name == "tests")
        {
            let existing = store
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT status,cardinality(logs),EXISTS(SELECT FROM goals.forge_offers o
                            WHERE o.platform=j.platform AND o.seen_at>now()-interval '5 minutes')
                            FROM goals.forge_jobs j WHERE run_id=$1 AND tip=$2
                    AND head=$3 AND tree=$4 AND candidate=$5 AND name=$6",
                            &[
                                &self.run.0,
                                &self.tip,
                                &work.head,
                                &self.tree,
                                &self.candidate,
                                &c.name,
                            ],
                        )
                        .await?)
                })
                .await?;
            if let Some(row) = existing {
                match row.get::<_, &str>(0) {
                    "passed" => continue,
                    status @ ("failed" | "flaky") => {
                        return Ok(ResultSet::Failed(format!("{} ({status})", c.name)));
                    }
                    "waiting"
                        if row.get::<_, i32>(1) == 0 && (!local || !row.get::<_, bool>(2)) =>
                    {
                        pending |= !self.external_pass(store, work, c, mirror).await?;
                    }
                    "obsolete" => (),
                    _ => pending = true,
                }
                if row.get::<_, &str>(0) != "obsolete" {
                    continue;
                }
            } else if self.candidate
                && local
                && c.name == "tests"
                && self.tested(store, work, &listed).await?
            {
                continue;
            }
            if local && pack.is_none() {
                pack = Some(
                    git_in(
                        &work.dir,
                        &["pack-objects", "--stdout", "--revs"],
                        Some(format!("{}\n", self.tree).as_bytes()),
                        &[],
                    )
                    .await?,
                );
            }
            store.shared(async |tx| {
                tx.execute("UPDATE goals.forge_jobs SET status='obsolete',finished_at=now(),pack=NULL,claim=NULL
                    WHERE run_id=$1 AND candidate=$2 AND tip<>$3 AND status IN ('waiting','running')",
                    &[&self.run.0,&self.candidate,&self.tip]).await?;
                tx.execute("INSERT INTO goals.forge_jobs(run_id,tip,head,tree,candidate,name,platform,command,pack)
                    VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
                    ON CONFLICT (run_id,tip,head,tree,candidate,name)
                    DO UPDATE SET status='waiting',finished_at=NULL,pack=excluded.pack WHERE forge_jobs.status='obsolete'",
                    &[&self.run.0,&self.tip,&work.head,&self.tree,&self.candidate,&c.name,&c.platform,&c.command,&pack]).await?;
                Ok(())
            }).await?;
            pending = true;
        }
        Ok(if pending {
            ResultSet::Pending
        } else {
            ResultSet::Green
        })
    }
}
