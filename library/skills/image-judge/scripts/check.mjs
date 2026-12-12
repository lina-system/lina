#!/usr/bin/env node
// The run's mechanical check: files and rentals are proven by rereading them; the vote stays judged.
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, realpathSync, statSync, writeFileSync } from 'node:fs';
import { isAbsolute, join, normalize, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { readVotes, tally } from './vote.mjs';

const usage = `Usage: node check.mjs files <run folder> <image...>   writes files.json with each image's size and hash
       node check.mjs [verify <run folder>]             rereads files.json, rental.json, votes.jsonl and vote.json
                                                       (with no arguments, in the current folder)
verify prints one JSON object and exits 0 only when every proven fact holds; the vote's verdict never changes the exit code.`;

const sha256 = path => createHash('sha256').update(readFileSync(path)).digest('hex');

const outside = rel => rel === '' || rel === '..' || rel.startsWith(`..${sep}`) || isAbsolute(rel);

// The path of an existing file relative to the run folder, or null when it resolves outside it (a symlink included).
function inside(run, path) {
  const root = realpathSync(run);
  const rel = relative(root, realpathSync(resolve(root, path)));
  return outside(rel) ? null : rel;
}

function recordFiles(run, images) {
  const files = images.map(image => {
    const path = inside(run, resolve(image));
    if (path === null) throw new Error(`${image} is not inside the run folder`);
    return { path, bytes: statSync(join(run, path)).size, sha256: sha256(join(run, path)) };
  });
  writeFileSync(join(run, 'files.json'), `${JSON.stringify({ files }, null, 2)}\n`);
}

function readJson(run, name, problems) {
  try { return JSON.parse(readFileSync(join(run, name), 'utf8')); } catch (e) {
    problems.push(e.code === 'ENOENT' ? `${name} is missing` : `${name} is not valid JSON`);
    return null;
  }
}

function verify(run) {
  const problems = [];
  const files = readJson(run, 'files.json', problems)?.files ?? [];
  if (files.length === 0) problems.push('files.json lists no image');
  for (const f of files) {
    if (typeof f.path !== 'string' || isAbsolute(f.path) || outside(normalize(f.path))) problems.push(`${f.path} is not inside the run folder`);
    else if (!existsSync(join(run, f.path))) problems.push(`${f.path} is missing`);
    else if (inside(run, f.path) === null) problems.push(`${f.path} leads outside the run folder`);
    else if (!statSync(join(run, f.path)).isFile()) problems.push(`${f.path} is not a file`);
    else if (statSync(join(run, f.path)).size !== f.bytes) problems.push(`${f.path} is ${statSync(join(run, f.path)).size} bytes, not ${f.bytes}`);
    else if (sha256(join(run, f.path)) !== f.sha256) problems.push(`${f.path} does not match its sha256`);
  }

  const leases = readJson(run, 'rental.json', problems)?.leases ?? [];
  for (const l of leases) {
    if (l.state === 'requested') problems.push(`a rental requested at ${l.requested_at} has no lease id and may still be billing`);
    else if (l.state !== 'released' && l.state !== 'not-rented') problems.push(`rental ${l.lease} is not released`);
  }

  const vote = readJson(run, 'vote.json', problems);
  let judged = null;
  if (vote) {
    let recount = null;
    try {
      recount = tally(readVotes(readFileSync(join(run, 'votes.jsonl'), 'utf8')),
        { judges: vote.judges, quorum: vote.quorum, threshold: vote.threshold }, files.map(f => f.path));
    } catch (e) {
      problems.push(e.code === 'ENOENT' ? 'votes.jsonl is missing' : `votes.jsonl does not tally: ${e.message}`);
    }
    if (recount && JSON.stringify(recount) !== JSON.stringify(vote)) problems.push('vote.json does not match a recount of votes.jsonl');
    if (recount) judged = { passed: recount.images.filter(i => i.passed).map(i => i.image), failed: recount.images.filter(i => !i.passed).map(i => i.image) };
  }

  return {
    proven: { files: files.length, rentals: leases.filter(l => l.state === 'released').length },
    judged,
    problems,
  };
}

function main([verb, run, ...images]) {
  if (verb === 'files' && run && images.length > 0) {
    recordFiles(run, images);
    return 0;
  }
  if (verb === undefined || (verb === 'verify' && run && images.length === 0)) {
    const result = verify(run ?? '.');
    console.log(JSON.stringify(result, null, 2));
    return result.problems.length === 0 ? 0 : 1;
  }
  console.error(usage);
  return 2;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { process.exit(main(process.argv.slice(2))); } catch (error) { console.error(`check: ${error.message}`); process.exit(2); }
}
