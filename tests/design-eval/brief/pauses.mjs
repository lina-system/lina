// The small experiment behind cases/pauses.json. Does shortening flatten a speaker's rhythm, or does the
// half-second limit? It takes the same time out of one invented stretch in two ways and measures the
// gaps in the sound itself. The voice is tone-coded text: its words are known, but it is no real voice.
// Usage: node pauses.mjs <output folder> [share of each gap the last version keeps, above 0 and below 1]
// Writes index.html, with the versions to play. Exit codes: 0 written; 2 usage.
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { decode, encode } from '../../../toolbox/skills/transcribe/scripts/synth.mjs';

const HEAD = 44;
const PER_MS = 16; // 16 kHz
const BYTES = 2;
const LIMIT = 500;

export const PHRASES = ['We had a boat.', 'It leaked.', 'Every spring', 'we fixed it', 'and it leaked.', 'My brother sank it.', 'He laughed.', 'I did not.', 'Not then.'];
export const GAPS = [300, 1200, 450, 900, 2600, 350, 1600, 700];
export const SPARED = 4; // the gap before the answer about the brother

const sum = (gaps) => gaps.reduce((a, b) => a + b, 0);
const others = (gaps) => gaps.filter((_, at) => at !== SPARED);

export const limitAll = (gaps) => gaps.map((gap) => Math.min(gap, LIMIT));
export const limitOthers = (gaps) => gaps.map((gap, at) => (at === SPARED ? gap : Math.min(gap, LIMIT)));
export const scaleOthers = (gaps, keep) => gaps.map((gap, at) => (at === SPARED ? gap : Math.round(gap * keep)));
// The share that takes out as much time as the limit does, so the two differ only in method.
export const sameSaving = (gaps) => sum(others(limitOthers(gaps))) / sum(others(gaps));

function wav(pcm) {
  const head = Buffer.from(encode('').subarray(0, HEAD));
  head.writeUInt32LE(HEAD - 8 + pcm.length, 4);
  head.writeUInt32LE(pcm.length, HEAD - 4);
  return Buffer.concat([head, pcm]);
}

export function render(phrases, gaps) {
  return wav(Buffer.concat(phrases.flatMap((phrase, at) => [
    encode(phrase).subarray(HEAD),
    Buffer.alloc((gaps[at] ?? 0) * PER_MS * BYTES),
  ])));
}

// Reads the phrases and the gaps (ms) back out of a rendered file.
export function listen(file) {
  const pcm = file.subarray(HEAD);
  const phrases = [];
  const gaps = [];
  let start = 0;
  for (let at = 0; at < pcm.length;) {
    let end = at;
    while (end < pcm.length && pcm.readInt16LE(end) === 0) end += BYTES;
    if (end - at > 10 * PER_MS * BYTES) {
      // A tone starts on a zero sample, so the last zero of the run belongs to the next phrase.
      const next = end - BYTES;
      phrases.push(decode(wav(pcm.subarray(start, at))));
      gaps.push((next - at) / BYTES / PER_MS);
      start = next;
    }
    at = end + BYTES;
  }
  phrases.push(decode(wav(pcm.subarray(start))));
  return { phrases, gaps };
}

// The items of the brief that a result breaks, from the measured gaps alone.
export function brokenBy(before, after) {
  const broken = [];
  if (sum(others(after)) >= sum(others(before))) broken.push('R1');
  const [was, is] = [others(before), others(after)];
  if (was.some((a, i) => was.some((b, j) => a > b && is[i] <= is[j]))) broken.push('R2');
  if (after[SPARED] !== before[SPARED]) broken.push('E1');
  return broken;
}

export function judge(beforeFile, afterFile) {
  const [before, after] = [listen(beforeFile), listen(afterFile)];
  const broken = brokenBy(before.gaps, after.gaps);
  if (before.phrases.join('|') !== after.phrases.join('|')) broken.push('R3');
  return { gaps: after.gaps, saved: sum(before.gaps) - sum(after.gaps), broken };
}

export function versions(keep = 0.8) {
  const scaled = (share) => ({ name: `Each gap keeps ${Math.round(share * 100)}%, brother gap left alone`, gaps: scaleOthers(GAPS, share) });
  return [
    { name: 'As recorded', gaps: GAPS },
    { name: 'Half-second limit, as the last tool did', gaps: limitAll(GAPS) },
    { name: 'Half-second limit, brother gap left alone', gaps: limitOthers(GAPS) },
    scaled(sameSaving(GAPS)),
    scaled(keep),
  ].map((version) => ({ ...version, file: render(PHRASES, version.gaps) }));
}

const MEANS = { R1: 'the gaps are not shorter', R2: 'gaps that differed no longer keep their order', R3: 'the talking changed', E1: 'the gap before the brother answer changed' };
const verdict = (broken) => (broken.length ? broken.map((id) => MEANS[id]).join('; ') : 'shorter, with the gap order, the talking and the brother gap kept');
const seconds = (ms) => (ms / 1000).toFixed(2);

function page(rows) {
  const blocks = rows.map(({ name, file, gaps, saved, broken }) => {
    const bar = PHRASES.map((phrase, at) => {
      const talk = `<i style="flex:${phrase.length * 64}"></i>`;
      return at < gaps.length ? `${talk}<b class="${at === SPARED ? 'spared' : ''}" style="flex:${gaps[at]}"></b>` : talk;
    }).join('');
    return `<section><h2>${name}</h2>
<audio controls src="data:audio/wav;base64,${file.toString('base64')}"></audio>
<div class="bar">${bar}<u style="flex:${saved}"></u></div>
<p>Gaps in seconds: ${gaps.map((gap, at) => (at === SPARED ? `<mark>${seconds(gap)}</mark>` : seconds(gap))).join(', ')}</p>
<p>${seconds(saved)} seconds shorter. ${name === rows[0].name ? 'This is the starting point.' : `Result: ${verdict(broken)}.`}</p></section>`;
  }).join('\n');
  return `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>Shorter gaps, same speaker</title>
<style>:root{color-scheme:light dark}body{font:16px/1.5 system-ui;max-width:46rem;margin:2rem auto;padding:0 1rem}
section{margin:2rem 0}h1{font-size:1.5rem}h2{font-size:1.1rem;margin:0 0 .5rem}audio{width:100%}p{margin:.4rem 0}
.bar{display:flex;height:1.5rem;margin:.5rem 0}.bar>*{min-width:0}.bar i{background:#4a7fb5}.bar .spared{background:#e0a030}mark{background:#e0a030;color:#000;padding:0 .2em}</style>
<h1>Shorter gaps, same speaker</h1>
<p>Play each version. Tones stand in for the talking. In the bars, blue is talking, empty space is a gap, and orange is the gap before the answer about the brother.</p>
<p>The third and fourth versions remove the same amount of time. The fifth is another strength. Which one still sounds like the same person, and how short is short enough, is yours to judge.</p>
${blocks}</html>`;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [out, share, ...rest] = process.argv.slice(2);
  const keep = share === undefined ? undefined : Number(share);
  if (!out || rest.length || (keep !== undefined && !(keep > 0 && keep < 1))) {
    console.error('usage: node pauses.mjs <output folder> [share of each gap the last version keeps, above 0 and below 1]');
    process.exitCode = 2;
  } else {
    const made = versions(keep);
    const rows = made.map((version) => ({ ...version, ...judge(made[0].file, version.file) }));
    mkdirSync(out, { recursive: true });
    writeFileSync(join(out, 'index.html'), page(rows));
    for (const { name, gaps, saved, broken } of rows) {
      console.log(`${name}\n  gaps ${gaps.map(seconds).join(' ')}  saved ${seconds(saved)}s\n  ${name === rows[0].name ? 'starting point' : verdict(broken)}`);
    }
  }
}
