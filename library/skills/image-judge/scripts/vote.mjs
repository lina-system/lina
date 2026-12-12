#!/usr/bin/env node
// Records each judge's vote on each image and tallies them. A tally is judged, never proven.
import { createHash } from 'node:crypto';
import { appendFileSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const usage = `Usage: node vote.mjs record --votes <votes.jsonl> --brief <brief file> --judge <name> --image <path> (--score <n> | --no-answer) [--reason <text>]
       node vote.mjs tally --votes <votes.jsonl> --config <kit config> --files <files.json> --out <vote.json>
The config's judging holds the judges' names, the quorum (votes an image needs) and the threshold its mean score must reach.`;

export function readJudging(config) {
  const j = config.judging ?? {};
  const names = Array.isArray(j.judges) && j.judges.length > 0 && j.judges.every(n => typeof n === 'string' && n !== '');
  if (!names || new Set(j.judges).size !== j.judges.length) throw new Error('judging: judges must be a list of distinct names');
  if (!Number.isInteger(j.quorum) || j.quorum < 1 || j.quorum > j.judges.length) throw new Error('judging: quorum must be a whole number from 1 to the number of judges');
  if (!Number.isFinite(j.threshold)) throw new Error('judging: threshold must be a number');
  return { judges: j.judges, quorum: j.quorum, threshold: j.threshold };
}

export function readVotes(text) {
  return text.split('\n').filter(line => line.trim() !== '').map(line => JSON.parse(line));
}

// Throws one error naming every vote that cannot count, so a bad record never yields a tally.
export function tally(votes, judging, images) {
  const problems = [];
  const briefs = new Set(votes.map(v => v.brief_sha256));
  if (briefs.size > 1) problems.push(`votes judge ${briefs.size} different briefs`);
  const scores = new Map(images.map(image => [image, new Map()]));
  for (const v of votes) {
    if (!judging.judges.includes(v.judge)) problems.push(`vote from ${v.judge}, who is not a judge`);
    else if (!scores.has(v.image)) problems.push(`vote by ${v.judge} on ${v.image}, which is not an image of the run`);
    else if (scores.get(v.image).has(v.judge)) problems.push(`${v.judge} voted twice on ${v.image}`);
    else scores.get(v.image).set(v.judge, v.score);
  }
  if (problems.length > 0) throw new Error(problems.join('\n'));
  return {
    evidence: 'judged',
    brief_sha256: [...briefs][0] ?? null,
    ...judging,
    images: images.map(image => {
      const byJudge = scores.get(image);
      const given = judging.judges.filter(j => typeof byJudge.get(j) === 'number');
      const mean = given.length === 0 ? null : given.reduce((sum, j) => sum + byJudge.get(j), 0) / given.length;
      return {
        image,
        scores: Object.fromEntries(given.map(j => [j, byJudge.get(j)])),
        missing: judging.judges.filter(j => !given.includes(j)),
        mean,
        passed: given.length >= judging.quorum && mean >= judging.threshold,
      };
    }),
  };
}

function main(argv) {
  const [verb, ...rest] = argv;
  const { values } = parseArgs({ args: rest, options: {
    votes: { type: 'string' }, brief: { type: 'string' }, judge: { type: 'string' }, image: { type: 'string' },
    score: { type: 'string' }, 'no-answer': { type: 'boolean' }, reason: { type: 'string' },
    config: { type: 'string' }, files: { type: 'string' }, out: { type: 'string' },
  } });
  if (verb === 'record' && values.votes && values.brief && values.judge && values.image && (values.score !== undefined) !== Boolean(values['no-answer'])) {
    const score = values['no-answer'] ? null : Number(values.score);
    if (score !== null && (values.score.trim() === '' || !Number.isFinite(score))) throw new Error(`--score must be a number, not ${values.score}`);
    const brief_sha256 = createHash('sha256').update(readFileSync(values.brief)).digest('hex');
    appendFileSync(values.votes, `${JSON.stringify({ judge: values.judge, image: values.image, brief_sha256, score, reason: values.reason ?? '', at: new Date().toISOString() })}\n`);
    return 0;
  }
  if (verb === 'tally' && values.votes && values.config && values.files && values.out) {
    const images = JSON.parse(readFileSync(values.files, 'utf8')).files.map(f => f.path);
    const result = tally(readVotes(readFileSync(values.votes, 'utf8')), readJudging(JSON.parse(readFileSync(values.config, 'utf8'))), images);
    writeFileSync(values.out, `${JSON.stringify(result, null, 2)}\n`);
    return 0;
  }
  console.error(usage);
  return 1;
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { process.exit(main(process.argv.slice(2))); } catch (error) { console.error(`vote: ${error.message}`); process.exit(1); }
}
