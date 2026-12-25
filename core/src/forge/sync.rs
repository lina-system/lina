//! The copy of chosen repositories' branches, and of the tags a [`Scope`] names, to an outside Git host (lina#649,
//! lina#1139). It is off unless `serve` names both the address and the repositories. No outside branch is imported
//! into the Forge.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

use url::Url;

use super::ci::Ci;
use super::{
    Branches, CommitError, ForgeError, GIT_LIMIT, Git, ScratchDir, cause, git, git_out, sign_in,
    trim_lossy,
};
use crate::goals::forge_outside::{SyncRef, sync_ref_keep, sync_refs};
use crate::store::{Store, StoreError};

/// How long a repository whose copy failed is left alone, and the refused refs of one once every other ref had its turn,
/// so an outside host that refuses is not asked on every pass.
const RETRY: Duration = Duration::from_secs(300);
/// How many refs one push names, so its command line stays within the system's limit.
const BATCH: usize = 500;
/// How many pushes one [`push`] lets end without an answer before it leaves the rest for the next pass. Of a full
/// batch, the halves down to the push of one ref alone are ten pushes, so every pass settles at least one ref. All
/// pushes of one [`push`] together take no longer than this many that run into its limit, answered or not.
const UNANSWERED: u32 = 12;
/// Why a ref is left as it is outside: somebody else's commits are on it, and no push is forced over them.
const THEIRS: &str = "the outside host holds other commits under this name";
/// Why a branch the Forge deleted stays outside, though the host might take the deletion.
const DEFAULT: &str = "it is the outside host's default branch";
const NO_DEFAULT: &str = "the outside host does not say which branch is its default";

#[derive(Debug, thiserror::Error)]
#[error(
    "--forge-sync and --forge-sync-repos go together, with --forge and {{repo}} in the address: one without the others is refused"
)]
pub struct HalfSync;

#[derive(Debug, thiserror::Error)]
pub enum BadSync {
    #[error("--forge-sync-refs and --forge-ci need --forge-sync")]
    NoSync,
    #[error(
        "--forge-sync-refs takes refs/heads/ and refs/tags/ names with at most one *, each as <ref>, <ref>:<outside ref> or ^<ref> to leave it out, and at least one that is copied: {0}"
    )]
    Refs(String),
    #[error("--forge-ci needs --forge-sync-refs, so that no internal branch goes outside unnamed")]
    NoRefs,
    #[error(
        "--forge-ci takes <repo>=<workflow file> for repositories of --forge-sync-repos on github.com: {0}"
    )]
    Ci(String),
    #[error(
        "LINA_FORGE_SYNC_SIGN_IN is <user>:<password>, for an http or https address in --forge-sync"
    )]
    SignIn,
    #[error(
        "the password in --forge-sync holds a /, ? or # as it is: write it percent-encoded, or leave it out and set LINA_FORGE_SYNC_SIGN_IN=<user>:<password>"
    )]
    Unencoded,
}

/// Refs by full name, each with the object it names: the tag object for an annotated tag.
pub(super) type Refs = BTreeMap<String, String>;

struct Rule {
    from: String,
    /// The name outside, or `None` for a rule that leaves refs out.
    to: Option<String>,
}

impl Rule {
    fn parse(text: &str) -> Option<Self> {
        let (from, to) = match text.strip_prefix('^') {
            Some(from) => (from, None),
            None => {
                let (from, to) = text.split_once(':').unwrap_or((text, text));
                (from, Some(to))
            }
        };
        let stars = |name: &str| name.matches('*').count();
        let named = |name: &str| {
            !name.ends_with('/')
                && !name.contains(|c: char| c == ':' || c == '^' || c.is_whitespace())
        };
        let valid = (from.starts_with("refs/heads/") || from.starts_with("refs/tags/"))
            && named(from)
            && stars(from) <= 1
            && to.is_none_or(|to| to.starts_with("refs/") && named(to) && stars(to) == stars(from));
        valid.then(|| Self {
            from: from.to_owned(),
            to: to.map(str::to_owned),
        })
    }

    /// What the rule's `*` stands for in `name`, empty for a rule without one, or `None` when it does not fit.
    fn fits<'a>(&self, name: &'a str) -> Option<&'a str> {
        match self.from.split_once('*') {
            Some((before, after)) => name.strip_prefix(before)?.strip_suffix(after),
            None => (self.from == name).then_some(""),
        }
    }
}

/// Which refs of the Forge go outside and what they are called there.
pub struct Scope(Vec<Rule>);

impl Scope {
    pub fn parse(text: &str) -> Result<Self, BadSync> {
        let rules: Option<Vec<_>> = text
            .split(',')
            .map(|rule| Rule::parse(rule.trim()))
            .collect();
        rules
            .filter(|rules| rules.iter().any(|rule| rule.to.is_some()))
            .map(Self)
            .ok_or_else(|| BadSync::Refs(text.to_owned()))
    }

    /// The outside name of the Forge's ref `name`, or `None` when it stays inside. The first rule that fits names it.
    pub(super) fn outside(&self, name: &str) -> Option<String> {
        if self
            .0
            .iter()
            .any(|r| r.to.is_none() && r.fits(name).is_some())
        {
            return None;
        }
        self.0
            .iter()
            .find_map(|rule| Some(rule.to.as_ref()?.replacen('*', rule.fits(name)?, 1)))
    }
}

/// What the last pass did with a repository.
enum Last {
    Copied {
        /// The Forge's refs as they were.
        inside: Refs,
        /// The outside refs that were refused, each with the object it was to name, or `None` for a deletion.
        refused: HashMap<String, Option<String>>,
        /// The pass gave up before every ref had its turn. The next one goes on with the rest.
        unfinished: bool,
        /// When the refused refs began to rest.
        at: Instant,
    },
    Failed(Instant, String),
}

/// Whether the address holds a password. Whoever gave it as an argument showed it to every local user.
pub fn shows_a_password(address: &str) -> Result<bool, BadSync> {
    if sign_in::unencoded(address) {
        return Err(BadSync::Unencoded);
    }
    Ok(sign_in::shown(address))
}

pub struct OutsideSync {
    url: String,
    repos: Vec<String>,
    scope: Scope,
    ci: Option<Ci>,
    push_limit: Duration,
    last: HashMap<String, Last>,
}

/// One ref of a push.
pub(super) struct Change {
    pub name: String,
    /// The full id of the object it is to name, or `None` to delete it.
    pub object: Option<String>,
    /// The commit a deleted ref must still be at.
    pub lease: Option<String>,
}

pub(super) enum Took {
    Made,
    /// Moved on from the commit whose id begins like this. For a deletion the text means nothing.
    Moved(String),
    /// The host holds what the change wants, but nobody confirmed that this push did it.
    There,
    Refused(String),
}

/// Pushes each change on its own terms: one that is refused holds back no other. Some hosts refuse a whole push for
/// one ref in it (a `pre-receive` hook, a file over the size limit), or hang up, answer an HTTP error or take longer
/// than `limit` over it. Such a push is halved until the refs that cause it are alone. The last changes go first. A
/// change that is missing from the answers had no turn before the bound of [`UNANSWERED`]. An error means that the host
/// is down; what went through before it is returned with it.
pub(super) async fn push(
    dir: &Path,
    to: &str,
    changes: &[Change],
    limit: Duration,
) -> (HashMap<String, Took>, Result<(), CommitError>) {
    let (mut took, mut unanswered, mut spent) = (HashMap::new(), 0, Duration::ZERO);
    let mut batches: Vec<Vec<&Change>> = changes
        .chunks(BATCH)
        .map(|batch| batch.iter().collect())
        .collect();
    while let Some(batch) = batches.pop() {
        if unanswered == UNANSWERED || spent > limit * (UNANSWERED - 1) {
            break;
        }
        let mut args = vec!["push".to_owned(), "--porcelain".to_owned()];
        // A `push.followTags` of the machine's own settings would publish tags nobody named.
        args.push("--no-follow-tags".to_owned());
        for change in &batch {
            if let Some(at) = &change.lease {
                args.push(format!("--force-with-lease={}:{at}", change.name));
            }
        }
        args.extend(["--".to_owned(), to.to_owned()]);
        for change in &batch {
            let object = change.object.as_deref().unwrap_or_default();
            args.push(format!("{object}:{}", change.name));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let began = Instant::now();
        let pushed = tokio::time::timeout(limit, git_out(dir, &args, None, &[])).await;
        spent += began.elapsed();
        let pushed = pushed.unwrap_or_else(|_| Err(ForgeError::Timeout("push".to_owned())));
        let (said, error) = match pushed {
            Ok(output) => (
                String::from_utf8_lossy(&output.stdout).into_owned(),
                ForgeError::Git("push".to_owned(), trim_lossy(&output.stderr)),
            ),
            Err(error @ ForgeError::Timeout(_)) => (String::new(), error),
            Err(error) => return (took, Err(error.into())),
        };
        // `<flag>\t<from>:<to>\t<summary>`, one line for each ref that has an answer. git rejects a diverged ref by
        // itself before it sends anything, so that line can be there when the host answered for no other ref.
        let answers: Vec<(&str, &str, &str)> = said
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                let (flag, refs, summary) = (fields.next()?, fields.next()?, fields.next()?);
                Some((flag, refs.rsplit_once(':')?.1, summary))
            })
            // git's own word for a ref it sent and got no answer for.
            .filter(|(.., summary)| !summary.starts_with("[remote failure]"))
            .collect();
        let mut left: Vec<&Change> = batch
            .iter()
            .copied()
            .filter(|change| answers.iter().all(|(_, name, _)| *name != change.name))
            .collect();
        let declined = |summary: &str| summary.starts_with("[remote rejected]");
        let (none_taken, refused) = (
            answers.iter().all(|(flag, ..)| *flag == "!"),
            answers
                .iter()
                .filter(|(.., summary)| declined(summary))
                .count(),
        );
        let halve = none_taken && refused > 1;
        let mut again = Vec::new();
        for (flag, name, summary) in answers {
            if halve && declined(summary) {
                again.extend(batch.iter().find(|change| change.name == name).copied());
                continue;
            }
            let answer = match flag {
                "*" => Took::Made,
                "=" => Took::There,
                "!" if declined(summary) => Took::Refused("the outside host refused it".to_owned()),
                "!" if summary.starts_with("[rejected]") => Took::Refused(THEIRS.to_owned()),
                "!" => Took::Refused("the outside host did not take it".to_owned()),
                _ => Took::Moved(summary.split("..").next().unwrap_or_default().to_owned()),
            };
            took.insert(name.to_owned(), answer);
        }
        if !again.is_empty() {
            let (one, other) = again.split_at(again.len() / 2);
            batches.extend([one.to_vec(), other.to_vec()]);
        }
        if left.is_empty() {
            continue;
        }
        // Only the answer may be lost. A host that lists nothing either is down, whatever was in the push.
        let Ok(there) = listed(dir, to).await else {
            return (took, Err(error.into()));
        };
        left.retain(|change| {
            let arrived = there.get(&change.name) == change.object.as_ref();
            if arrived {
                took.insert(change.name.clone(), Took::There);
            }
            !arrived
        });
        unanswered += 1;
        match left[..] {
            [] => (),
            [change] if batch.len() == 1 => {
                took.insert(change.name.clone(), Took::Refused(cause(&error.into())));
            }
            [change] => batches.push(vec![change]),
            _ => {
                let (one, other) = left.split_at(left.len() / 2);
                batches.extend([one.to_vec(), other.to_vec()]);
            }
        }
    }
    (took, Ok(()))
}

/// Every ref `url` lists, an annotated tag by its tag object.
pub(super) async fn listed(dir: &Path, url: &str) -> Result<Refs, ForgeError> {
    let listed = git(dir, &["ls-remote", "--refs", "--", url]).await?;
    Ok(String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(object, name)| (name.to_owned(), object.to_owned()))
        .collect())
}

/// An empty repository in `dir` that names its objects as `object` is named.
pub(super) async fn scratch_for(
    dir: &Path,
    object: &str,
) -> Result<std::path::PathBuf, ForgeError> {
    let like = Branches {
        default: None,
        tips: vec![(String::new(), object.to_owned())],
    };
    like.scratch_repository(dir).await
}

/// The outside address without its sign-in, to name the place in the store.
fn place(address: &str) -> String {
    match Url::parse(address) {
        Ok(mut url) if url.has_host() => {
            // Neither fails on an address with a host.
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.into()
        }
        _ => address.to_owned(),
    }
}

/// Keeps what became of each ref, and says a refusal once for as long as it stays the same.
async fn keep(
    store: &Store,
    repo: &str,
    place: &str,
    rows: &mut HashMap<String, SyncRef>,
    now: Vec<(String, SyncRef)>,
) -> Result<(), StoreError> {
    let changed: Vec<_> = now
        .into_iter()
        .filter(|(name, kept)| rows.get(name) != Some(kept))
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    store
        .shared(async |tx| {
            for (name, kept) in &changed {
                sync_ref_keep(tx, place, name, kept).await?;
            }
            Ok(())
        })
        .await?;
    for (name, kept) in changed {
        if let Some(why) = &kept.refused
            && rows.get(&name).and_then(|was| was.refused.as_ref()) != Some(why)
        {
            eprintln!("lina-core: copying {repo} to the outside host: {name}: {why}");
        }
        rows.insert(name, kept);
    }
    Ok(())
}

impl OutsideSync {
    pub fn checks(&self) -> HashMap<String, String> {
        self.repos
            .iter()
            .filter_map(|repo| {
                let address = sign_in::bare(&self.url).replace("{repo}", repo);
                let path = address
                    .strip_prefix("https://github.com/")
                    .or_else(|| address.strip_prefix("git@github.com:"))?;
                let path = path.strip_suffix(".git").unwrap_or(path);
                let (owner, name) = path.split_once('/')?;
                if [owner, name].iter().any(|s| {
                    s.is_empty()
                        || matches!(*s, "." | "..")
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                }) {
                    return None;
                }
                Some((repo.clone(), format!("https://api.github.com/repos/{path}")))
            })
            .collect()
    }

    /// `None` when neither the address nor the repositories are named: the forge is copied nowhere.
    pub fn new(
        url: Option<&str>,
        repos: Vec<String>,
        forge: bool,
    ) -> Result<Option<Self>, HalfSync> {
        match url {
            None if repos.is_empty() => Ok(None),
            Some(url) if forge && !repos.is_empty() && url.contains("{repo}") => Ok(Some(Self {
                url: url.to_owned(),
                repos,
                // No tag goes outside unnamed: a pushed `v*` tag can start a release there.
                scope: Scope::parse("refs/heads/*").expect("every branch"),
                ci: None,
                push_limit: GIT_LIMIT,
                last: HashMap::new(),
            })),
            _ => Err(HalfSync),
        }
    }

    /// Signs in with `<user>:<password>`, whatever the address itself says.
    pub fn with_sign_in(mut self, sign_in: &str) -> Result<Self, BadSync> {
        self.url = sign_in::with(&self.url, sign_in).ok_or(BadSync::SignIn)?;
        Ok(self)
    }

    /// Copies the branches and tags `scope` names, instead of every branch and no tag.
    pub fn with_refs(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// Has the outside host check the merge candidates of the repositories `ci` names.
    pub fn with_ci(mut self, ci: Ci) -> Self {
        self.ci = Some(ci);
        self
    }

    /// Gives up on one push after `limit` instead of the limit every git command has.
    pub fn with_push_limit(mut self, limit: Duration) -> Self {
        self.push_limit = limit;
        self
    }

    /// Copies the refs of each named repository that moved since its last copy, then asks for the checks its merge
    /// candidates wait for.
    pub async fn drive(&mut self, store: &Store, forge: &Git) {
        for repo in self.repos.clone() {
            let resting =
                matches!(self.last.get(&repo), Some(Last::Failed(at, _)) if at.elapsed() < RETRY);
            if !resting && let Err(error) = self.copy(store, forge, &repo).await {
                // The core's own words: what git printed can name the outside address with its sign-in.
                let said = cause(&error);
                if !matches!(self.last.get(&repo), Some(Last::Failed(_, was)) if *was == said) {
                    eprintln!("lina-core: copying {repo} to the outside host: {said}");
                }
                self.last
                    .insert(repo.clone(), Last::Failed(Instant::now(), said));
            }
            if let Some(ci) = &self.ci {
                let to = self.url.replace("{repo}", &repo);
                if let Err(error) = ci.drive(store, forge, &repo, &to, &self.scope).await {
                    crate::store::report(&error);
                }
            }
        }
    }

    async fn copy(&mut self, store: &Store, forge: &Git, repo: &str) -> Result<(), CommitError> {
        let scratch = ScratchDir::new(&forge.scratch)
            .await
            .map_err(ForgeError::Io)?;
        let from = forge.url(repo);
        let inside = listed(&scratch.0, &from).await?;
        // A refused ref waits out `RETRY` unless the Forge moves it; the others go on meanwhile. The wait begins once no
        // ref is left without a turn, so passes that give up never push the same refs again without a pause.
        let (mut resting, mut since) = (HashMap::new(), None);
        if let Some(Last::Copied {
            inside: was,
            refused,
            unfinished,
            at,
        }) = self.last.get(repo)
        {
            let due = !unfinished && !refused.is_empty() && at.elapsed() >= RETRY;
            if *was == inside && !due && !unfinished {
                return Ok(());
            }
            if !due && !refused.is_empty() {
                resting = refused.clone();
                since = (!unfinished).then_some(*at);
            }
        }
        let mut unfinished = false;
        let mut refused = HashMap::new();
        if let Some(object) = inside.values().next() {
            let to = self.url.replace("{repo}", repo);
            let place = place(&to);
            let rows = store.shared(async |tx| sync_refs(tx, &place).await).await?;
            let mut rows: HashMap<_, _> = rows.into_iter().collect();
            let outside = listed(&scratch.0, &to).await?;
            let dir = scratch_for(&scratch.0, object).await?;

            // Deletions go first: a branch `a` in the way of a new `a/b` is gone before that one is pushed.
            let gone = self.gone(&inside, &rows);
            let (mut settled, mut deletions) = (Vec::new(), Vec::new());
            for (name, row) in gone {
                let there = outside.get(&name);
                if there.is_some() && there == row.commit.as_ref() {
                    if resting.get(&name) == Some(&None) {
                        refused.insert(name, None);
                    } else {
                        deletions.push(Change {
                            name,
                            object: None,
                            lease: row.commit,
                        });
                    }
                    continue;
                }
                if there.is_none()
                    && let Some(commit) = &row.commit
                {
                    // Also a deletion of this copy whose answer was lost.
                    eprintln!(
                        "lina-core: copying {repo} to the outside host: {name} is gone there already; it was last copied at {commit}"
                    );
                }
                // Moved by somebody else, so no longer this copy's to delete, or gone already.
                let row = SyncRef {
                    commit: None,
                    ours: false,
                    refused: there.map(|_| THEIRS.to_owned()),
                    ..row
                };
                settled.push((name, row));
            }
            keep(store, repo, &place, &mut rows, settled).await?;
            if !deletions.is_empty() {
                // Asked just before the deletion: a plain git host may let go of its default branch.
                let default = Branches::listed(&scratch.0, &to).await?.default;
                let default = default.map(|branch| format!("refs/heads/{branch}"));
                let mut settled = Vec::new();
                deletions.retain(|change| {
                    let why = match &default {
                        None => NO_DEFAULT,
                        Some(default) if *default == change.name => DEFAULT,
                        Some(_) => return true,
                    };
                    let row = SyncRef {
                        refused: Some(why.to_owned()),
                        ..rows[&change.name].clone()
                    };
                    refused.insert(change.name.clone(), None);
                    settled.push((change.name.clone(), row));
                    false
                });
                keep(store, repo, &place, &mut rows, settled).await?;
            }
            let (took, deleted) = push(&dir, &to, &deletions, self.push_limit).await;
            unfinished |= took.len() < deletions.len();
            let mut settled = Vec::new();
            for (name, answer) in took {
                let mut row = rows[&name].clone();
                match answer {
                    Took::Refused(why) => {
                        refused.insert(name.clone(), None);
                        // Moved or gone since it was listed. The listing of the next try says which.
                        if why == THEIRS {
                            continue;
                        }
                        row.refused = Some(why);
                    }
                    Took::Made | Took::Moved(_) | Took::There => {
                        // The only trace of the commit, so that the branch can be put back.
                        eprintln!(
                            "lina-core: copying {repo} to the outside host: deleted {name}, which was at {}",
                            row.commit.unwrap_or_default()
                        );
                        (row.commit, row.ours, row.refused) = (None, false, None);
                    }
                }
                settled.push((name, row));
            }
            keep(store, repo, &place, &mut rows, settled).await?;

            let (mut settled, mut wanted) = (Vec::new(), Vec::new());
            for (source, object) in &inside {
                let Some(name) = self.scope.outside(source) else {
                    continue;
                };
                if outside.get(&name) == Some(object) {
                    // A push may arrive after it was given up. Somebody else may have put the commit there as well, so
                    // the ref is no longer said to be this copy's.
                    if let Some(row) = rows.get(&name) {
                        let row = SyncRef {
                            commit: Some(object.clone()),
                            ours: row.ours && row.commit.as_ref() == Some(object),
                            refused: None,
                            ..row.clone()
                        };
                        settled.push((name, row));
                    }
                } else if resting.get(&name) == Some(&Some(object.clone())) {
                    refused.insert(name, Some(object.clone()));
                } else {
                    wanted.push((source.clone(), name));
                }
            }
            keep(store, repo, &place, &mut rows, settled).await?;
            if !wanted.is_empty() {
                let all = ["refs/heads/*:refs/heads/*", "refs/tags/*:refs/tags/*"];
                let fetch = ["fetch", "--quiet", "--no-tags", "--", &from, all[0], all[1]];
                git(&dir, &fetch).await?;
                // The Forge may have moved a ref since it was listed: what was fetched is what is pushed and kept.
                let held = listed(&dir, ".").await?;
                wanted.retain(|(source, _)| held.contains_key(source));
                // As in `gone`, the refs refused before go last.
                let before =
                    |name: &String| rows.get(name).is_some_and(|row| row.refused.is_some());
                wanted.sort_by_key(|(_, name)| !before(name));
                let changes: Vec<Change> = wanted
                    .iter()
                    .map(|(source, name)| Change {
                        name: name.clone(),
                        object: Some(held[source].clone()),
                        lease: None,
                    })
                    .collect();
                // Not forced: a ref the outside host moved by itself is left as it is there, and the pass says so.
                let (took, pushed) = push(&dir, &to, &changes, self.push_limit).await;
                let mut settled = Vec::new();
                for (source, name) in wanted {
                    let Some(answer) = took.get(&name) else {
                        unfinished = true;
                        continue;
                    };
                    let was = rows.get(&name);
                    let object = &held[&source];
                    let mine =
                        was.is_some_and(|w| w.ours && w.commit.as_ref() == outside.get(&name));
                    let row = match answer {
                        Took::Refused(why) => {
                            refused.insert(name.clone(), inside.get(&source).cloned());
                            SyncRef {
                                source,
                                commit: was.and_then(|w| w.commit.clone()),
                                ours: mine,
                                refused: Some(why.clone()),
                            }
                        }
                        Took::Made | Took::Moved(_) | Took::There => SyncRef {
                            source,
                            commit: Some(object.clone()),
                            // Somebody else may have moved the ref since it was listed. Then it is no longer said to be
                            // this copy's.
                            ours: match answer {
                                Took::Made => true,
                                Took::Moved(from) => {
                                    let at = outside.get(&name);
                                    mine && at.is_some_and(|at| at.starts_with(from.as_str()))
                                }
                                _ => false,
                            },
                            refused: None,
                        },
                    };
                    settled.push((name, row));
                }
                keep(store, repo, &place, &mut rows, settled).await?;
                pushed?;
            }
            // Only now, so that deletions that fail hold back no branch.
            deleted?;
        }
        self.last.insert(
            repo.to_owned(),
            Last::Copied {
                inside,
                refused,
                unfinished,
                at: since.filter(|_| !unfinished).unwrap_or_else(Instant::now),
            },
        );
        Ok(())
    }

    /// The outside branches this copy made whose branch the Forge deleted. A Forge without any branch lost its
    /// repository rather than each branch of it, and the outside copy may be the only one left, so nothing is deleted
    /// then. A tag, and a branch the scope no longer names, stay outside. The branches refused before come first, which
    /// [`push`] takes last, so when a pass gives up, the next one gets further even after a restart.
    fn gone(&self, inside: &Refs, rows: &HashMap<String, SyncRef>) -> Vec<(String, SyncRef)> {
        if !inside.keys().any(|name| name.starts_with("refs/heads/")) {
            return Vec::new();
        }
        let mut gone: Vec<_> = rows
            .iter()
            .filter(|(name, row)| {
                row.ours
                    && row.source.starts_with("refs/heads/")
                    && !inside.contains_key(&row.source)
                    && self.scope.outside(&row.source).as_ref() == Some(*name)
            })
            .map(|(name, row)| (name.clone(), row.clone()))
            .collect();
        gone.sort_by_key(|(name, row)| (row.refused.is_none(), name.clone()));
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_names_what_goes_outside_and_refuses_what_it_cannot_read() {
        let scope =
            Scope::parse("refs/heads/*, ^refs/heads/lina/*, refs/tags/v*:refs/lina/tags/v*")
                .unwrap();
        let outside = |name: &str| scope.outside(name);
        assert_eq!(
            outside("refs/heads/main").as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(outside("refs/heads/lina/7"), None);
        assert_eq!(
            outside("refs/tags/v1").as_deref(),
            Some("refs/lina/tags/v1")
        );
        assert_eq!(outside("refs/tags/draft"), None);
        for bad in [
            "",
            "main",
            "refs/heads/",
            "refs/heads/*/*",
            "refs/heads/*:refs/heads/one",
            "refs/notes/*",
            "^refs/heads/lina/*",
            "+refs/heads/main",
            "refs/heads/main,,refs/heads/next",
        ] {
            assert!(Scope::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_kept_place_names_no_sign_in() {
        let kept = place("https://someone:synthetic-sign-in@git.example.com/album.git");
        assert_eq!(kept, "https://git.example.com/album.git");
        for plain in ["git@github.com:example/album.git", "/srv/outside/album.git"] {
            assert_eq!(place(plain), plain);
        }
    }
}
