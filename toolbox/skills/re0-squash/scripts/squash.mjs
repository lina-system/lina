#!/usr/bin/env node
// Republish a GitHub repository as one signed commit: audit losses, squash to one commit, delete/recreate/push.
// Usage: node squash.mjs audit [--repo <owner/name>]
//        node squash.mjs squash --message-file <file> [--bundle <path>]
//        node squash.mjs republish --confirm <owner/name> [--accept-loss] [--repo <owner/name>]
// Exit codes: 0 done; 1 refused or failed; 2 usage; 3 audit found blockers.
import { execFileSync } from 'node:child_process';
import { existsSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import { basename, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const USAGE = 'usage: node squash.mjs audit [--repo <owner/name>]\n       node squash.mjs squash --message-file <file> [--bundle <path>]\n       node squash.mjs republish --confirm <owner/name> [--accept-loss] [--repo <owner/name>]';
export class Refusal extends Error {}
export class UsageError extends Error {}
export class CommandError extends Error { constructor(bin, args, stderr) { super(bin + ' ' + args.join(' ') + ': ' + (stderr.trim().split('\n')[0] || 'failed')); this.stderr = stderr; } }

export function runner(bin) {
  return (args, { env } = {}) => {
    try { return execFileSync(bin, args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 1 << 26, env: env ? { ...process.env, ...env } : process.env }).trim(); }
    catch (error) { if (error && typeof error === 'object' && 'status' in error) throw new CommandError(bin, args, String(error.stderr ?? '')); throw error; }
  };
}

const defaults = () => ({ git: runner('git'), gh: runner('gh'), now: () => new Date().toISOString(), home: homedir() }), UNREADABLE = 'unreadable';
export function parseRepo(url) { const m = /github\.com[/:]([^/\s]+\/[^/\s]+?)(?:\.git)?\/?$/.exec(url); if (!m) throw new Refusal('origin is not a GitHub repository: ' + url); return m[1]; }
const readJson = (gh, route) => { try { return { value: JSON.parse(gh(['api', route]) || 'null') }; } catch (e) { if (e instanceof CommandError) return { error: e }; throw e; } };
const count = (gh, route) => {
  const { value, error } = readJson(gh, route); if (error) return UNREADABLE;
  if (Array.isArray(value)) return value.length; if (value && typeof value.total_count === 'number') return value.total_count;
  return value && Array.isArray(value.secrets) ? value.secrets.length : value && Array.isArray(value.variables) ? value.variables.length : UNREADABLE;
};
const names = (gh, route, pick) => { const { value, error } = readJson(gh, route); return error || !Array.isArray(value) ? UNREADABLE : value.map(pick); };
export const SETTINGS = Object.freeze(['has_issues', 'has_wiki', 'has_projects', 'has_discussions', 'allow_squash_merge', 'allow_merge_commit', 'allow_rebase_merge', 'delete_branch_on_merge']);

export function blockersOf(local, remote, defaultBranch) {
  const blockers = [];
  for (const [k, v] of Object.entries(remote)) { if (v === UNREADABLE) blockers.push(k + ': unreadable, so its loss cannot be ruled out'); else if (Array.isArray(v) ? v.length : v) blockers.push(k + ': ' + (Array.isArray(v) ? v.join(', ') : v)); }
  if (local.dirty) blockers.push('working tree has uncommitted changes');
  if (local.branch !== defaultBranch) blockers.push('current branch ' + local.branch + ' is not the default ' + defaultBranch);
  return blockers;
}

export function audit(repo, deps = defaults()) {
  const { git, gh } = deps, meta = JSON.parse(gh(['api', 'repos/' + repo])), owner = meta.owner.login, branch = git(['rev-parse', '--abbrev-ref', 'HEAD']), lines = (t) => t.split('\n').filter(Boolean);
  const local = { branch, head: git(['rev-parse', 'HEAD']), commits: Number(git(['rev-list', '--count', 'HEAD'])), dirty: git(['status', '--porcelain']) !== '', otherBranches: lines(git(['for-each-ref', '--format=%(refname:short)', 'refs/heads'])).filter((n) => n !== branch), tags: lines(git(['tag'])), stashes: lines(git(['stash', 'list'])).length };
  const branches = names(gh, 'repos/' + repo + '/branches?per_page=100', (b) => b.name), collaborators = names(gh, 'repos/' + repo + '/collaborators?per_page=100', (c) => c.login), pages = readJson(gh, 'repos/' + repo + '/pages');
  const remote = {
    issues: count(gh, 'search/issues?q=repo:' + repo + '+is:issue'), pullRequests: count(gh, 'search/issues?q=repo:' + repo + '+is:pr'),
    releases: count(gh, 'repos/' + repo + '/releases?per_page=100'), otherBranches: branches === UNREADABLE ? UNREADABLE : branches.filter((n) => n !== meta.default_branch),
    tags: count(gh, 'repos/' + repo + '/tags?per_page=100'), webhooks: count(gh, 'repos/' + repo + '/hooks'), secrets: count(gh, 'repos/' + repo + '/actions/secrets'),
    variables: count(gh, 'repos/' + repo + '/actions/variables'), rulesets: count(gh, 'repos/' + repo + '/rulesets'), deployKeys: count(gh, 'repos/' + repo + '/keys'),
    pages: pages.error ? (/HTTP 404/.test(pages.error.stderr) ? false : UNREADABLE) : pages.value?.html_url || true,
    collaborators: collaborators === UNREADABLE ? UNREADABLE : collaborators.filter((l) => l !== owner), forks: meta.forks_count, stars: meta.stargazers_count,
  };
  const settings = { visibility: meta.visibility, description: meta.description || '', homepage: meta.homepage || '', topics: meta.topics || [], default_branch: meta.default_branch, ...Object.fromEntries(SETTINGS.map((k) => [k, meta[k]])) }, notes = [];
  if (local.otherBranches.length || local.tags.length) notes.push('local branches and tags keep the old commits and are not pushed');
  if (typeof remote.secrets === 'number' && remote.secrets > 0) notes.push('secret values cannot be read back; they must be re-entered by hand');
  return { repo, local, remote, settings, blockers: blockersOf(local, remote, meta.default_branch), notes };
}

export function squash({ messageFile, bundle }, deps = defaults()) {
  const { git, now, home } = deps;
  if (!messageFile || !existsSync(messageFile)) throw new UsageError('--message-file <file> is required');
  if (git(['status', '--porcelain']) !== '') throw new Refusal('working tree is dirty; commit or stash first');
  const old = git(['rev-parse', 'HEAD']), branch = git(['rev-parse', '--abbrev-ref', 'HEAD']);
  if (branch === 'HEAD') throw new Refusal('HEAD is detached; check out the branch to republish');
  const target = bundle ?? join(home, basename(git(['rev-parse', '--show-toplevel'])) + '-history-' + old.slice(0, 7) + '.bundle');
  git(['bundle', 'create', target, branch]); git(['bundle', 'verify', target]);
  const tree = git(['rev-parse', 'HEAD^{tree}']), stamp = now(), commit = git(['commit-tree', tree, '-S', '-F', messageFile], { env: { GIT_AUTHOR_DATE: stamp, GIT_COMMITTER_DATE: stamp } });
  git(['reset', '--soft', commit]);
  if (git(['rev-parse', 'HEAD^{tree}']) !== tree || git(['diff', old, 'HEAD']) !== '') throw new Refusal('tree changed after squash; the old tip is ' + old);
  return { old, new: commit, commits: Number(git(['rev-list', '--count', 'HEAD'])), signature: git(['log', '-1', '--format=%G?']), bundle: target };
}

export function republish(repo, { confirm, acceptLoss = false }, deps = defaults()) {
  const { git, gh } = deps; if (confirm !== repo) throw new Refusal('--confirm must repeat ' + repo + ' exactly');
  const before = audit(repo, deps);
  if (before.blockers.length && !acceptLoss) throw new Refusal('blockers present; brief the user, then pass --accept-loss if they accept: ' + before.blockers.join('; '));
  if (before.local.commits !== 1) throw new Refusal('local ' + before.local.branch + ' has ' + before.local.commits + ' commits; run squash first');
  const s = before.settings, create = ['repo', 'create', repo, '--' + (s.visibility === 'public' ? 'public' : s.visibility === 'internal' ? 'internal' : 'private')];
  if (s.description) create.push('--description', s.description); if (s.homepage) create.push('--homepage', s.homepage);
  gh(['repo', 'delete', repo, '--yes']); gh(create);
  gh(['api', '-X', 'PATCH', 'repos/' + repo, ...SETTINGS.flatMap((k) => ['-F', k + '=' + s[k]]), '--silent']);
  if (s.topics.length) gh(['api', '-X', 'PUT', 'repos/' + repo + '/topics', ...s.topics.flatMap((t) => ['-f', 'names[]=' + t]), '--silent']);
  git(['push', '-u', 'origin', before.local.branch]); gh(['api', '-X', 'PATCH', 'repos/' + repo, '-f', 'default_branch=' + before.local.branch, '--silent']);
  const after = JSON.parse(gh(['api', 'repos/' + repo])), pushed = git(['ls-remote', 'origin', 'refs/heads/' + before.local.branch]).split(/\s/)[0];
  const settingsDrift = Object.keys(s).filter((k) => k !== 'topics' && after[k] !== undefined && String(after[k] ?? '') !== String(s[k] ?? '')), matchesLocal = pushed === before.local.head;
  return { repo, pushed, matchesLocal, settingsDrift, notRestored: ['secrets', 'variables', 'webhooks', 'rulesets', 'deploy keys', 'collaborators'], ok: matchesLocal && settingsDrift.length === 0 };
}

export function main(argv, deps = defaults()) {
  let values, command;
  try {
    ({ values, positionals: [command] } = parseArgs({ args: argv, allowPositionals: true, options: { repo: { type: 'string' }, 'message-file': { type: 'string' }, bundle: { type: 'string' }, confirm: { type: 'string' }, 'accept-loss': { type: 'boolean' }, help: { type: 'boolean' } } }));
    if (values.help) { console.log(USAGE); return 0; }
    if (!['audit', 'squash', 'republish'].includes(command)) throw new UsageError('name audit, squash or republish');
  } catch (error) { if (error instanceof TypeError || error instanceof UsageError) { console.error(error.message + '\n' + USAGE); return 2; } throw error; }
  try {
    const repo = () => values.repo ?? parseRepo(deps.git(['remote', 'get-url', 'origin']));
    const result = command === 'audit' ? audit(repo(), deps) : command === 'squash' ? squash({ messageFile: values['message-file'], bundle: values.bundle }, deps) : republish(repo(), { confirm: values.confirm, acceptLoss: values['accept-loss'] === true }, deps);
    console.log(JSON.stringify(result, null, 2));
    return command === 'audit' ? (result.blockers.length ? 3 : 0) : command === 'republish' && !result.ok ? 1 : 0;
  } catch (error) { if (error instanceof UsageError) { console.error(error.message + '\n' + USAGE); return 2; } if (error instanceof Refusal || error instanceof CommandError) { console.error('re0-squash: ' + error.message); return 1; } throw error; }
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) process.exitCode = main(process.argv.slice(2));
