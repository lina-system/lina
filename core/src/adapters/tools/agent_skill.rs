//! agent_skill: agent-callable lifecycle for versioned agent-maintained skills.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::{Ctx, Needs, Step, ToolErr, Tools, err, parse_args, refuse};
use crate::goals::RunId;
use crate::goals::agent_skills::{
    self, AgentSkillVersion, Error as SkillError, RevisionDraft, TransferProvenance,
};
use crate::goals::run_skills::SkillFile;

const BUDGET: usize = 16_000;

#[derive(Deserialize)]
struct FileArg {
    path: String,
    content: String,
    #[serde(default)]
    executable: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    List,
    Get {
        #[serde(default)]
        skill_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        version: Option<i32>,
    },
    Create {
        name: String,
        files: Vec<FileArg>,
        #[serde(default)]
        source_run_id: Option<String>,
        #[serde(default)]
        note: String,
    },
    Draft {
        skill_id: String,
        base_version: i32,
        files: Vec<FileArg>,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        source_run_id: Option<String>,
    },
    Check {
        revision_id: String,
    },
    Promote {
        revision_id: String,
    },
    Reject {
        revision_id: String,
    },
    Rollback {
        skill_id: String,
        target_version: i32,
        reason: String,
    },
}

fn parse_uuid(field: &str, raw: &str) -> Result<Uuid, ToolErr> {
    Uuid::parse_str(raw.trim()).map_err(|_| err(format!("{field} must be a UUID")).into())
}

fn parse_opt_uuid(field: &str, raw: Option<&str>) -> Result<Option<Uuid>, ToolErr> {
    raw.map(|v| parse_uuid(field, v)).transpose()
}

fn skill_files(files: Vec<FileArg>) -> Vec<SkillFile> {
    files
        .into_iter()
        .map(|f| SkillFile {
            path: f.path,
            content: f.content.into_bytes(),
            executable: f.executable,
        })
        .collect()
}

fn map_skill_err(error: SkillError) -> ToolErr {
    match error {
        SkillError::Store(e) => ToolErr::Store(e),
        SkillError::Postgres(e) if e.code() == Some(&SqlState::UNIQUE_VIOLATION) => {
            ToolErr::Refusal(err("an agent skill with that name already exists"))
        }
        SkillError::Postgres(e) => ToolErr::Store(e.into()),
        other => ToolErr::Refusal(err(other.to_string())),
    }
}

fn provenance_json(p: &TransferProvenance) -> Value {
    json!({
        "source_agent_id": p.source_agent_id,
        "source_skill_id": p.source_skill_id,
        "source_version": p.source_version,
        "source_content_hash": p.source_content_hash,
        "transfer_area": p.transfer_area,
        "transfer_scope": p.transfer_scope,
    })
}

fn version_json(v: &AgentSkillVersion, include_files: bool) -> Value {
    let mut out = json!({
        "skill_id": v.skill_id,
        "name": v.name,
        "version": v.version,
        "content_hash": v.content_hash,
        "origin": v.origin,
        "parent_version": v.parent_version,
        "source_revision_id": v.source_revision_id,
        "source_run_id": v.source_run_id.map(|r| r.0),
        "note": v.note,
    });
    if let Some(p) = &v.provenance {
        out["provenance"] = provenance_json(p);
    }
    if include_files {
        let files: Vec<Value> = v
            .files
            .iter()
            .map(|f| match std::str::from_utf8(&f.content) {
                Ok(text) => json!({
                    "path": f.path,
                    "executable": f.executable,
                    "content": text,
                }),
                Err(_) => json!({
                    "path": f.path,
                    "executable": f.executable,
                    "binary_len": f.content.len(),
                }),
            })
            .collect();
        out["files"] = json!(files);
    }
    out
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "agent_skill",
        "Maintain your own versioned skills (separate from official library and user skills). Actions: list, get (by skill_id or name, optional version), create (v1 in library skill format), draft (candidate revision against base_version), check (deterministic format, frontmatter, needs, credential-file, and secret-value validation; no host script execution), promote (requires passed check on matching base_version), reject, rollback (restores an earlier version with a reason).",
        obj!({
            "action": {"type": "string", "enum": ["list", "get", "create", "draft", "check", "promote", "reject", "rollback"]},
            "skill_id": {"type": "string", "format": "uuid"},
            "name": {"type": "string", "description": "Skill folder name"},
            "version": {"type": "integer", "minimum": 1},
            "base_version": {"type": "integer", "minimum": 1},
            "target_version": {"type": "integer", "minimum": 1},
            "revision_id": {"type": "string", "format": "uuid"},
            "source_run_id": {"type": "string", "format": "uuid"},
            "note": {"type": "string"},
            "summary": {"type": "string"},
            "reason": {"type": "string"},
            "files": {
                "type": "array",
                "items": obj!({
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                    "executable": {"type": "boolean"}
                }, "path", "content")
            }
        }, "action"),
        Step::Other,
        Some(BUDGET),
        |args| {
            let action = args["action"].as_str().unwrap_or_default();
            let target = args["name"]
                .as_str()
                .or_else(|| args["skill_id"].as_str())
                .or_else(|| args["revision_id"].as_str())
                .unwrap_or_default();
            if target.is_empty() {
                action.to_owned()
            } else {
                format!("{action} {target}")
            }
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let action = parse_args::<Action>("agent_skill", args)?;
            Ok(run(ctx, action).await)
        },
    );
}

async fn run(ctx: Ctx, action: Action) -> Value {
    if let Action::Check { revision_id } = action {
        return run_check(ctx, &revision_id).await;
    }
    ctx.tx(async |tx| match action {
        Action::List => {
            let skills = agent_skills::list_active_skills(tx)
                .await
                .map_err(map_skill_err)?;
            let items: Vec<Value> = skills.iter().map(|s| version_json(s, false)).collect();
            Ok(json!({"skills": items}))
        }
        Action::Get {
            skill_id,
            name,
            version,
        } => {
            let skill = match (skill_id.as_deref(), name.as_deref()) {
                (Some(id), _) => {
                    let id = parse_uuid("skill_id", id)?;
                    agent_skills::get_skill(tx, id)
                        .await
                        .map_err(map_skill_err)?
                }
                (None, Some(name)) => agent_skills::get_skill_by_name(tx, name.trim())
                    .await
                    .map_err(map_skill_err)?,
                (None, None) => return refuse("get requires skill_id or name"),
            };
            let Some(skill) = skill else {
                return refuse("agent skill not found");
            };
            let ver = version.unwrap_or(skill.active_version);
            let Some(found) = agent_skills::get_version(tx, skill.skill_id, ver)
                .await
                .map_err(map_skill_err)?
            else {
                return refuse(format!("agent skill version {ver} not found"));
            };
            Ok(json!({
                "skill": version_json(&found, true),
                "active_version": skill.active_version,
            }))
        }
        Action::Create {
            name,
            files,
            source_run_id,
            note,
        } => {
            let run_id = parse_opt_uuid("source_run_id", source_run_id.as_deref())?.map(RunId);
            let files = skill_files(files);
            let created = agent_skills::create_skill(tx, name.trim(), &files, run_id, &note)
                .await
                .map_err(map_skill_err)?;
            Ok(json!({"skill": version_json(&created, false)}))
        }
        Action::Draft {
            skill_id,
            base_version,
            files,
            summary,
            source_run_id,
        } => {
            let skill_id = parse_uuid("skill_id", &skill_id)?;
            let run_id = parse_opt_uuid("source_run_id", source_run_id.as_deref())?.map(RunId);
            let files = skill_files(files);
            let rev = agent_skills::draft_revision(
                tx,
                RevisionDraft {
                    skill_id,
                    base_version,
                    files: &files,
                    summary: &summary,
                    source_run_id: run_id,
                },
            )
            .await
            .map_err(map_skill_err)?;
            Ok(json!({
                "revision_id": rev.revision_id,
                "skill_id": rev.skill_id,
                "name": rev.name,
                "base_version": rev.base_version,
                "content_hash": rev.content_hash,
                "diff_summary": rev.diff_summary,
                "status": rev.status,
                "check_status": rev.check_status,
            }))
        }
        Action::Promote { revision_id } => {
            let revision_id = parse_uuid("revision_id", &revision_id)?;
            let promoted = agent_skills::promote_revision(tx, revision_id)
                .await
                .map_err(map_skill_err)?;
            Ok(json!({"skill": version_json(&promoted, false)}))
        }
        Action::Reject { revision_id } => {
            let revision_id = parse_uuid("revision_id", &revision_id)?;
            let rejected = agent_skills::reject_revision(tx, revision_id)
                .await
                .map_err(map_skill_err)?;
            if !rejected {
                return refuse("revision not found or not in draft state");
            }
            Ok(json!({"revision_id": revision_id, "status": "rejected"}))
        }
        Action::Rollback {
            skill_id,
            target_version,
            reason,
        } => {
            let skill_id = parse_uuid("skill_id", &skill_id)?;
            let record = agent_skills::rollback_skill(tx, skill_id, target_version, &reason)
                .await
                .map_err(map_skill_err)?;
            Ok(json!({
                "rollback_id": record.rollback_id,
                "skill_id": record.skill_id,
                "from_version": record.from_version,
                "to_version": record.to_version,
                "reason": record.reason,
            }))
        }
        Action::Check { .. } => unreachable!("handled before opening transaction"),
    })
    .await
}

async fn run_check(ctx: Ctx, raw_revision_id: &str) -> Value {
    let revision_id = match parse_uuid("revision_id", raw_revision_id) {
        Ok(id) => id,
        Err(ToolErr::Refusal(v)) => return v,
        Err(ToolErr::Store(e)) => return super::store_err(e),
    };
    let mut loaded = None;
    let res = ctx
        .tx(async |tx| {
            let Some(rev) = agent_skills::get_revision(tx, revision_id)
                .await
                .map_err(map_skill_err)?
            else {
                return refuse("agent skill revision not found");
            };
            if rev.status != "draft" {
                return refuse("revision is not in draft state");
            }
            loaded = Some(rev);
            Ok(Value::Null)
        })
        .await;
    let Some(rev) = loaded else {
        return res;
    };
    // Deterministic validation only: never execute agent-authored scripts on the core host.
    let evidence = agent_skills::check_revision(
        &rev.name,
        &rev.files,
        &BTreeMap::new(),
        None,
        agent_skills::DEFAULT_CHECK_LIMIT,
    )
    .await;
    ctx.tx(async |tx| {
        let recorded = agent_skills::record_check(tx, revision_id, &evidence)
            .await
            .map_err(map_skill_err)?;
        if !recorded {
            return refuse("revision not found or no longer in draft state");
        }
        let check_status = if evidence.passed { "passed" } else { "failed" };
        Ok(json!({
            "revision_id": revision_id,
            "check_status": check_status,
            "evidence": evidence,
        }))
    })
    .await
}
