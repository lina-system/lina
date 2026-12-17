//! A saved Desk revision travels with the owner's goal message. Only the live handoff contains its text.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Uri, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, AppState, Refusal, Res, desk, gate::Device, items, query};
use crate::forge::{self, Forge};
use crate::goals::{self, GoalId};
use crate::large_files::Pointer;
use crate::permissions::redact;
use crate::quoted::{self, Quoted};
use crate::store::AgentId;
use crate::talk::input::DeskSource;
use crate::views::{self, Access, Can, FileRef, access::DeskAccess};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub goal: Uuid,
    file: FileRef,
    identity: String,
    version: String,
}

pub(super) fn unavailable() -> Refusal {
    Refusal::not_found(
        "goal_source_unavailable",
        "the goal or selected source is unavailable",
    )
}

fn text(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 16 * 1024 || bytes.contains(&0) || Pointer::parse(bytes).is_some() {
        return None;
    }
    let words = std::str::from_utf8(bytes).ok()?;
    (!words.trim().is_empty()).then(|| redact::stored(words))
}

impl Selection {
    pub async fn pin(self, app: &App, agent: &AgentId) -> Result<DeskSource, Refusal> {
        let file = self.file;
        if !crate::artifacts::valid(&file.path)
            || file.repo == forge::BRAIN
            || (file.repo != forge::INBOX && !desk::areas(app).await?.contains(&file.repo))
        {
            return Err(unavailable());
        }
        let git = desk::forge(app)?;
        let _writes = git.lock().await;
        let commit = git
            .head(&file.repo)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let source = DeskSource {
            born: git
                .born(&file.repo, &file.path)
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?,
            file,
            commit,
            version: self.version,
        };
        if views::file_id(&source.file, &source.born) != self.identity
            || source.read(app, agent.as_str(), None).await.is_none()
        {
            return Err(unavailable());
        }
        Ok(source)
    }
}

impl DeskSource {
    async fn read(&self, app: &App, keeper: &str, worker: Option<&str>) -> Option<String> {
        let git = app.services.forge.as_deref()?;
        let FileRef { repo, path } = &self.file;
        if git.born(repo, path).await.ok()?? != self.born {
            return None;
        }
        let (bytes, version) = git
            .read_version(repo, Some(&self.commit), path)
            .await
            .ok()?;
        if version != self.version {
            return None;
        }
        let access = DeskAccess {
            store: &app.services.store,
            forge: git,
        };
        for agent in [Some(keeper), worker].into_iter().flatten() {
            if !access.may(agent, &self.file, &self.born, Can::Read).await {
                return None;
            }
        }
        text(&bytes)
    }
}

const WORK: &str = "SELECT g.agent, n.keeper, t.added_turn, g.conversation_id
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    JOIN public.nodes n ON n.node_id = r.node_id
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND g.state = 'open'
      AND t.added_turn IS NOT NULL AND n.removed_at IS NULL";
const SOURCE: &str = "SELECT message_id, native -> 'desk_source' FROM talk.messages
    WHERE agent_id = $1 AND conversation_id = $2 AND turn_id = $3 AND role = 'user' AND speaker = 'owner'
      AND native ? 'desk_source'";
pub(super) async fn check_retry(
    app: &App,
    agent: &AgentId,
    conversation: Uuid,
    id: Uuid,
) -> Result<(), Refusal> {
    app.scoped(agent, async |tx| {
        Ok(tx
            .query_opt(SOURCE, &[&agent.as_str(), &conversation.to_string(), &id])
            .await?)
    })
    .await?
    .ok_or_else(unavailable)?;
    Ok(())
}

const HANDOFF: &str = "UPDATE talk.messages SET native = native || jsonb_build_object('sent_sources',
        CASE WHEN $4::uuid IS NULL THEN coalesce(native -> 'sent_sources', '{}') - $2::uuid::text
             ELSE coalesce(native -> 'sent_sources', '{}') || jsonb_build_object($2::uuid::text, $4::uuid) END)
    WHERE message_id = $1 AND EXISTS (SELECT FROM goals.runs r JOIN public.nodes n USING (node_id)
        JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        WHERE r.run_id = $2 AND r.claim = $3 AND r.state = 'running' AND g.state = 'open'
          AND n.removed_at IS NULL AND n.keeper = $5 AND g.agent = $6 AND t.added_turn = talk.messages.turn_id)";

pub(super) async fn handoff(
    app: &App,
    run: Uuid,
    claim: Uuid,
    brief: &mut String,
) -> Result<Option<(i64, String)>, Refusal> {
    if app.services.forge.is_none() {
        return Ok(None);
    }
    let Some(task) = app
        .shared(async |tx| Ok(tx.query_opt(WORK, &[&run, &claim]).await?))
        .await?
    else {
        return Ok(None);
    };
    let agent = AgentId::new(task.get::<_, String>(0));
    let worker: String = task.get(1);
    let turn: Uuid = task.get(2);
    let conversation: Uuid = task.get(3);
    let Some(row) = app
        .scoped(&agent, async |tx| {
            Ok(tx
                .query_opt(SOURCE, &[&agent.as_str(), &conversation.to_string(), &turn])
                .await?)
        })
        .await?
    else {
        return Ok(None);
    };
    let id: i64 = row.get(0);
    let Ok(source) = serde_json::from_value::<DeskSource>(row.get(1)) else {
        return Ok(None);
    };
    // A usage limit can queue the same run for another worker. Replace or clear its previous receipt.
    let words = source.read(app, agent.as_str(), Some(&worker)).await;
    let receipt = words.as_ref().map(|_| Uuid::new_v4());
    let recorded = app
        .scoped(&agent, async |tx| {
            Ok(tx
                .execute(
                    HANDOFF,
                    &[&id, &run, &claim, &receipt, &worker, &agent.as_str()],
                )
                .await?)
        })
        .await?;
    if let (1, Some(receipt), Some(words)) = (recorded, receipt, words) {
        let data = quoted::block(&[Quoted {
            source: "Desk",
            date: "",
            origin: "selected by the owner",
            text: &words,
        }]);
        brief.push_str(&format!("\nIf this source informed a file, add a line `source {receipt} <exact artifact name>` in the body of RESULT.md for that file. Keep private material out of shared files.\n{data}\n"));
        return Ok(Some((id, crate::goals::resume::hash(words.as_bytes()))));
    }
    Ok(None)
}

const LINKS: &str = "SELECT m.turn_id, m.native -> 'desk_source', t.task_id, r.run_id, a.repo, a.name, a.commit,
        m.native -> 'sent_sources' ->> r.run_id::text, r.result
    FROM talk.messages m LEFT JOIN goals.tasks t ON t.added_turn = m.turn_id AND t.goal_id = $3
    LEFT JOIN goals.runs r ON r.task_id = t.task_id AND r.state IN ('proven', 'accepted')
    LEFT JOIN goals.artifacts a ON a.run_id = r.run_id AND a.name <> 'RESULT.md' AND a.commit IS NOT NULL AND a.repo IS NOT NULL
    WHERE m.agent_id = $1 AND m.conversation_id = $2 AND m.role = 'user' AND m.speaker = 'owner'
      AND m.native ? 'desk_source' AND ($4::uuid IS NULL OR m.turn_id = $4)
    ORDER BY m.message_id, t.n, r.attempt, a.name";

fn evidence(receipt: Option<&str>, report: Option<&str>, name: &str) -> &'static str {
    let Some(id) = receipt else {
        return "attached";
    };
    let citation = format!("source {id} {name}");
    if report
        .and_then(|result| result.split_once("\n\n"))
        .is_some_and(|(_, body)| body.lines().any(|line| line == citation))
    {
        "cited"
    } else {
        "sent"
    }
}

pub(super) async fn list(
    State(app): AppState,
    _device: Device,
    Path(id): Path<Uuid>,
    uri: Uri,
) -> Res {
    let requested = query(&uri, "instruction")
        .map(|s| s.parse::<Uuid>())
        .transpose()
        .map_err(|_| unavailable())?;
    let goal = app
        .shared(async |tx| goals::session::of_goal(tx, GoalId(id)).await)
        .await?
        .ok_or_else(items::unknown_item)?;
    let rows = app
        .scoped(&goal.agent, async |tx| {
            Ok(tx
                .query(
                    LINKS,
                    &[
                        &goal.agent.as_str(),
                        &goal.conversation.to_string(),
                        &id,
                        &requested,
                    ],
                )
                .await?)
        })
        .await?;
    let mut sources = Vec::<Value>::new();
    let mut previous = None;
    for row in rows {
        let turn: Uuid = row.get(0);
        if previous != Some(turn) {
            let mut link = json!({"instruction": turn, "files": []});
            if let Ok(source) = serde_json::from_value::<DeskSource>(row.get(1))
                && let Some(words) = source.read(&app, goal.agent.as_str(), None).await
            {
                link["origin"] =
                    json!({"file":source.file, "commit":source.commit, "version":source.version});
                if requested.is_some() {
                    link["text"] = json!(words);
                }
            }
            sources.push(link);
            previous = Some(turn);
        }
        let Some(commit) = row.get::<_, Option<String>>(6) else {
            continue;
        };
        let repo: String = row.get(4);
        let name: String = row.get(5);
        let path = forge::path(id, &name);
        let Ok((_, version)) = desk::forge(&app)?
            .read_version(&repo, Some(&commit), &path)
            .await
        else {
            continue;
        };
        let link = sources.last_mut().expect("one entry per instruction");
        let mut file = json!({"run":row.get::<_,Uuid>(3), "task":row.get::<_,Uuid>(2), "repo":repo, "path":path, "commit":commit, "version":version});
        if link.get("origin").is_some() {
            file["evidence"] = json!(evidence(row.get(7), row.get(8), &name));
        }
        link["files"]
            .as_array_mut()
            .expect("files is an array")
            .push(file);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"goal": id, "sources": sources})),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::{evidence, text};

    #[test]
    fn a_citation_needs_the_receipt_for_this_run_and_the_exact_file() {
        let report = Some("result: done\n\nsource alpha review.txt\nsource beta other.txt");
        assert_eq!(evidence(None, report, "review.txt"), "attached");
        assert_eq!(evidence(Some("alpha"), None, "review.txt"), "sent");
        assert_eq!(evidence(Some("beta"), report, "review.txt"), "sent");
        assert_eq!(evidence(Some("alpha"), report, "review"), "sent");
        assert_eq!(evidence(Some("alpha"), report, "review.txt"), "cited");
    }

    #[test]
    fn source_text_is_never_silently_truncated_or_replaced() {
        assert_eq!(text("봄 공지".as_bytes()).as_deref(), Some("봄 공지"));
        for bytes in [b" \n".as_slice(), b"\xff", b"a\0b", &[b'x'; 16385]] {
            assert_eq!(text(bytes), None);
        }
    }
}
