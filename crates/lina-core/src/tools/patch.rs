//! patch: a targeted edit of files, by fuzzy find-and-replace in one file or by a V4A patch over several. Every
//! target is checked and every new content is made in memory before the checkpoint and the first write, so a
//! refusal changes nothing.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use super::checkpoint::Checkpoint;
use super::v4a::{self, Operation};
use super::{Entry, Needs, Sharing, Step, Tools, fuzzy};
use crate::ask::Question;
use crate::policy;
use crate::policy::read::Identity;
use crate::policy::write::Target;
use crate::redact;

/// patch in the table. One fixed schema carries both modes, so the offered tools never vary by model.
pub fn register(tools: &mut Tools, needs: &Needs, checkpoint: &Arc<Checkpoint>) {
    tools.register(
        "patch",
        entry(
            needs.workdir.clone(),
            needs.services.home.clone(),
            checkpoint.clone(),
        ),
    );
}

fn entry(workdir: Option<PathBuf>, home: PathBuf, checkpoint: Arc<Checkpoint>) -> Entry {
    let (scope, asked_in) = (workdir.clone(), workdir.clone());
    Entry {
        description: "Targeted edits in files. Use this instead of sed/awk in terminal. Uses fuzzy matching (9 strategies) so minor whitespace/indentation differences won't break it. Editing an instruction file such as AGENTS.md asks the person first.\n\nREPLACE MODE (mode='replace', default): find a unique string and replace it. REQUIRED PARAMETERS: path, old_string, new_string.\nPATCH MODE (mode='patch'): apply a V4A multi-file patch for bulk changes. REQUIRED PARAMETERS: mode, patch.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "mode": {"type": "string", "enum": ["replace", "patch"], "description": "Edit mode. 'replace' (default): requires path + old_string + new_string. 'patch': requires patch content only.", "default": "replace"},
                "path": {"type": "string", "description": "File path to edit."},
                "old_string": {"type": "string", "description": "Exact text to find and replace. Must be unique in the file unless replace_all=true. Include surrounding context lines to ensure uniqueness."},
                "new_string": {"type": "string", "description": "Changed replacement text; it must differ from old_string. Pass empty string '' to delete the matched text."},
                "replace_all": {"type": "boolean", "description": "Replace all occurrences instead of requiring a unique match (default: false)", "default": false},
                "patch": {"type": "string", "description": "REQUIRED when mode='patch'. V4A format patch content. Format:\n*** Begin Patch\n*** Update File: path/to/file\n@@ context hint @@\n context line\n-removed line\n+added line\n*** End Patch"}
            },
            "required": []
        }),
        step: Step::WritingAFile,
        preview: Box::new(|args| paths(args).iter().map(|path| redact::file_content(path, false)).collect::<Vec<_>>().join(", ")),
        sharing: Box::new(move |args| Sharing {
            paths: paths(args)
                .iter()
                .filter_map(|raw| policy::read::resolve(raw, scope.as_deref()))
                .map(|path| fs::canonicalize(&path).unwrap_or(path))
                .collect(),
            writes: true,
        }),
        budget: Some(100_000),
        ask: Box::new(move |args| {
            let named = paths(args);
            if !named.iter().any(|raw| policy::write::asks(raw, asked_in.as_deref())) {
                return None;
            }
            let target = named
                .iter()
                .map(|raw| redact::file_content(raw, false))
                .collect::<Vec<_>>()
                .join(", ");
            Some(Question::Approval {
                summary: format!("patch: edit {target}"),
                target,
                code: None,
                data: None,
            })
        }),
        body: Box::new(move |args, _, _, _| {
            let (workdir, home, checkpoint) = (workdir.clone(), home.clone(), checkpoint.clone());
            Box::pin(async move { patch(&args, workdir, home, &checkpoint).await })
        }),
    }
}

/// The paths a call names: its `path` in replace mode, every path of the patch in patch mode (none when the patch
/// does not parse).
fn paths(args: &Value) -> Vec<String> {
    if args["mode"] == "patch" {
        let operations = args["patch"].as_str().map(v4a::parse).and_then(Result::ok);
        return operations
            .iter()
            .flatten()
            .flat_map(Operation::paths)
            .map(str::to_owned)
            .collect();
    }
    args["path"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect()
}

async fn patch(
    args: &Value,
    workdir: Option<PathBuf>,
    home: PathBuf,
    checkpoint: &Checkpoint,
) -> Value {
    let plan = match args["mode"].as_str().unwrap_or("replace") {
        "replace" => replace(args, workdir.as_deref(), &home),
        "patch" => match args["patch"].as_str() {
            Some(text) => v4a_plan(text, workdir.as_deref(), &home),
            None => Err(json!({"error": "patch content required"})),
        },
        other => Err(json!({"error": format!("Unknown mode: {other}")})),
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(refusal) => return refusal,
    };
    checkpoint.before_write().await;
    tokio::task::spawn_blocking(move || plan.apply())
        .await
        .unwrap_or_else(|_| json!({"error": "The patch did not finish."}))
}

/// What a patch will do, all of it known before the first write.
struct Plan {
    /// The files the patch ends with, in the order it first touched them: their content, or None for a file it
    /// removes.
    files: Vec<(Target, Option<String>)>,
    /// Added to the result: how the strategy matched, for a replace.
    note: Value,
}

impl Plan {
    fn apply(self) -> Value {
        let (mut modified, mut created, mut deleted) = (Vec::new(), Vec::new(), Vec::new());
        // Writes come before removals, so a failed write leaves the files that a move would have dropped.
        let (kept, removed): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .partition(|(_, content)| content.is_some());
        for (target, content) in kept {
            let content = content.as_deref().unwrap_or_default();
            if let Err(refusal) = policy::write::commit(target, content) {
                return failed(&modified, &created, &deleted, &refusal);
            }
            let shown = target.resolved.display().to_string();
            if target.before.is_some() {
                modified.push(shown);
            } else {
                created.push(shown);
            }
        }
        for (target, _) in removed {
            if target.before.is_none() {
                continue;
            }
            if let Err(refusal) = remove(target) {
                return failed(&modified, &created, &deleted, &refusal);
            }
            deleted.push(target.resolved.display().to_string());
        }
        let mut result = json!({
            "success": true,
            "files_modified": modified,
            "files_created": created,
            "files_deleted": deleted,
        });
        if let (Some(result), Some(note)) = (result.as_object_mut(), self.note.as_object()) {
            result.extend(note.clone());
        }
        result
    }
}

/// A write that failed after others went through: which went through, so the model and the person can tell.
fn failed(modified: &[String], created: &[String], deleted: &[String], refusal: &Value) -> Value {
    let done = [modified, created, deleted].concat();
    let error = refusal["error"].as_str().unwrap_or_default();
    if done.is_empty() {
        return json!({"error": error});
    }
    json!({"error": format!(
        "Apply phase failed (state may be inconsistent — run `git diff` to assess): {error} Already written: {}.",
        done.join(", ")
    )})
}

/// Removes the file while it is still the one that was checked.
fn remove(target: &Target) -> Result<(), Value> {
    let unchanged = fs::symlink_metadata(&target.resolved)
        .is_ok_and(|metadata| target.before.as_ref() == Some(&Identity::of(&metadata)));
    if !unchanged {
        return Err(json!({"error": format!(
            "'{}' changed since it was checked, so it was not deleted. Read it again and redo the edit.",
            target.display
        )}));
    }
    fs::remove_file(&target.resolved)
        .map_err(|error| json!({"error": format!("Cannot delete '{}': {error}", target.display)}))
}

fn replace(
    args: &Value,
    workdir: Option<&std::path::Path>,
    home: &std::path::Path,
) -> Result<Plan, Value> {
    let Some(raw) = args["path"].as_str().filter(|path| !path.is_empty()) else {
        return Err(json!({"error": "path required"}));
    };
    let (Some(old), Some(new)) = (args["old_string"].as_str(), args["new_string"].as_str()) else {
        return Err(json!({"error": "old_string and new_string required"}));
    };
    let target = policy::write::authorize(raw, workdir, home)?;
    let content = read(&target, home)?
        .ok_or_else(|| json!({"error": format!("File not found: {}", target.display)}))?;
    let replace_all = args["replace_all"].as_bool().unwrap_or(false);
    let replaced = fuzzy::find_and_replace(&content, old, new, replace_all)
        .map_err(|error| json!({"error": quoted(&error, &target)}))?;
    Ok(Plan {
        note: json!({"replacements": replaced.count, "strategy": replaced.strategy}),
        files: vec![(target, Some(replaced.content))],
    })
}

/// The text of the file, or None when it does not exist. A file read_file would refuse is refused here too: a
/// failed match quotes its lines back to the model.
fn read(target: &Target, home: &std::path::Path) -> Result<Option<String>, Value> {
    if let Some(block) = policy::read::blocked(&target.resolved, home) {
        return Err(block.refusal(&target.display));
    }
    match fs::read(&target.resolved) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            json!({"error": format!("Cannot patch '{}': it is not UTF-8 text.", target.display)})
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(json!({"error": format!("Cannot read '{}': {error}", target.display)})),
    }
}

/// A diagnostic that quotes the file's lines, masked as read_file masks a page of it.
fn quoted(diagnostic: &str, target: &Target) -> String {
    redact::file_content(diagnostic, policy::read::is_secret_file(&target.resolved))
}

/// Every operation of a V4A patch, checked against the files as the earlier operations leave them, so that a
/// delete and a re-add, or a move and an update of its destination, are valid in one patch.
fn v4a_plan(
    text: &str,
    workdir: Option<&std::path::Path>,
    home: &std::path::Path,
) -> Result<Plan, Value> {
    let operations = v4a::parse(text)
        .map_err(|error| json!({"error": format!("Failed to parse patch: {error}")}))?;
    if operations.is_empty() {
        return Err(
            json!({"error": "Patch contains no changes (only context lines were provided)"}),
        );
    }
    // The first refusal of a path ends the patch, so nothing is written for a path the policy denies.
    let mut files: Vec<(Target, Option<String>)> = Vec::new();
    let mut index: HashMap<PathBuf, usize> = HashMap::new();
    let mut open = |raw: &str, files: &mut Vec<(Target, Option<String>)>| -> Result<usize, Value> {
        let target = policy::write::authorize(raw, workdir, home)?;
        if let Some(found) = index.get(&target.resolved) {
            return Ok(*found);
        }
        let content = read(&target, home)?;
        index.insert(target.resolved.clone(), files.len());
        files.push((target, content));
        Ok(files.len() - 1)
    };
    let mut errors = Vec::new();
    for operation in &operations {
        match operation {
            Operation::Add { path, content } => {
                let at = open(path, &mut files)?;
                if files[at].1.is_some() {
                    errors.push(format!(
                        "{path}: file already exists — use Update File, not Add File"
                    ));
                } else {
                    files[at].1 = Some(content.clone());
                }
            }
            Operation::Delete { path } => {
                let at = open(path, &mut files)?;
                if files[at].1.is_none() {
                    errors.push(format!("{path}: file not found for deletion"));
                }
                files[at].1 = None;
            }
            Operation::Update {
                path,
                move_to,
                hunks,
            } => {
                let at = open(path, &mut files)?;
                let moved = move_to
                    .as_deref()
                    .map(|to| open(to, &mut files))
                    .transpose()?;
                let Some(content) = files[at].1.clone() else {
                    let reason = if moved.is_some() {
                        "source file not found for move"
                    } else {
                        "file not found"
                    };
                    errors.push(format!("{path}: {reason}"));
                    continue;
                };
                let updated = match v4a::apply(&content, hunks) {
                    Ok(updated) => updated,
                    Err(error) => {
                        errors.push(format!("{path}: {}", quoted(&error, &files[at].0)));
                        continue;
                    }
                };
                match moved {
                    Some(to) if files[to].1.is_some() => errors.push(format!(
                        "{}: destination already exists — move would overwrite",
                        move_to.as_deref().unwrap_or_default()
                    )),
                    Some(to) => {
                        // The destination is written as a new file, so it is told the mode it moves with. A source
                        // made by this patch has none, and the destination keeps its own.
                        files[to].0.mode = files[at].0.mode.or(files[to].0.mode);
                        files[at].1 = None;
                        files[to].1 = Some(updated);
                    }
                    None => files[at].1 = Some(updated),
                }
            }
        }
    }
    if !errors.is_empty() {
        let bullets: Vec<String> = errors.iter().map(|error| format!("  • {error}")).collect();
        return Err(json!({"error": format!(
            "Patch validation failed (no files were modified):\n{}",
            bullets.join("\n")
        )}));
    }
    Ok(Plan {
        files,
        note: json!({}),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_moved_file_keeps_its_mode() {
        let root =
            std::env::temp_dir().join(format!("lina-core-patch-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("a.sh");
        fs::write(&source, "echo one\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o750)).unwrap();
        let text = "*** Begin Patch\n*** Update File: a.sh\n*** Move to: b.sh\n@@\n-echo one\n+echo two\n*** End Patch";
        let result = v4a_plan(text, Some(&root), &root.join("home"))
            .unwrap()
            .apply();
        assert_eq!(result["success"], true, "{result}");
        let moved = root.join("b.sh");
        assert_eq!(fs::read_to_string(&moved).unwrap(), "echo two\n");
        assert_eq!(
            fs::metadata(&moved).unwrap().permissions().mode() & 0o7777,
            0o750
        );
        assert!(!source.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_file_moved_onto_a_deleted_one_keeps_the_deleted_ones_mode() {
        let root =
            std::env::temp_dir().join(format!("lina-core-patch-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let kept = root.join("s");
        fs::write(&kept, "k\n").unwrap();
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o600)).unwrap();
        let text = "*** Begin Patch\n*** Delete File: s\n*** Add File: n\n+k2\n*** Move File: n -> s\n*** End Patch";
        let result = v4a_plan(text, Some(&root), &root.join("home"))
            .unwrap()
            .apply();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(fs::read_to_string(&kept).unwrap(), "k2\n");
        assert_eq!(
            fs::metadata(&kept).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn folder() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("lina-core-patch-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn an_environment_file_is_refused_before_its_lines_are_read() {
        let root = folder();
        fs::write(root.join(".env"), "API_KEY=env-secret-marker-5521\n").unwrap();
        let args = json!({"path": ".env", "old_string": "API_KEY=other", "new_string": "x"});

        let error = replace(&args, Some(&root), &root.join("home"))
            .err()
            .unwrap();

        let error = error["error"].as_str().unwrap();
        assert!(error.contains("secret-bearing environment file"), "{error}");
        assert!(!error.contains("env-secret-marker-5521"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_match_quotes_the_file_with_its_secrets_masked() {
        let root = folder();
        // Built from parts, so no literal here has the shape a secret scanner flags.
        let token = ["ghp", "_", "QwErTyUiOpAsDfGhJkLzXcVbNmQwErTyUiOp"].concat();
        fs::write(
            root.join("notes.txt"),
            format!("github {token}\nplain line\n"),
        )
        .unwrap();
        let home = root.join("home");

        let near =
            json!({"path": "notes.txt", "old_string": "github ghp_other", "new_string": "x"});
        let replaced = replace(&near, Some(&root), &home).err().unwrap();
        let hunk =
            "*** Begin Patch\n*** Update File: notes.txt\n@@\n-github ghp_other\n+x\n*** End Patch";
        let patched = v4a_plan(hunk, Some(&root), &home).err().unwrap();

        for error in [replaced, patched] {
            let error = error["error"].as_str().unwrap();
            assert!(
                error.contains("github "),
                "the hint quotes the near line: {error}"
            );
            assert!(!error.contains(&token), "{error}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
