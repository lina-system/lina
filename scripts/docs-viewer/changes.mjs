import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export function status({ base, review, current }) {
  if (review === base) return 'unchanged';
  if (current === review) return 'applied';
  if (current === base) return 'pending';
  if ([base, review, current].includes(null)) return 'diverged';

  const cwd = mkdtempSync(join(tmpdir(), 'docs-review-'));
  try {
    for (const [name, text] of Object.entries({ base, review, current })) writeFileSync(join(cwd, name), text);
    function mergeLeavesCurrentUnchanged(from, to) {
      const result = spawnSync('git', ['merge-file', '-p', 'current', from, to], {
        cwd,
        encoding: 'utf8',
        maxBuffer: 8 * 1024 * 1024,
      });
      return result.status === 0 && result.stdout === current;
    }
    const applied = mergeLeavesCurrentUnchanged('base', 'review');
    const pending = mergeLeavesCurrentUnchanged('review', 'base');
    return applied === pending ? 'diverged' : applied ? 'applied' : 'pending';
  } finally {
    rmSync(cwd, { recursive: true });
  }
}

export const digest = (text) => createHash('sha256').update(text).digest('hex');

export function splitBlocks(text) {
  const lines = text.replaceAll('\r\n', '\n').split('\n');
  const result = [];
  const fence = /^ {0,3}(`{3,}|~{3,})/;
  const boundary = /^(?: {0,3}#{1,6}(?: |$)|[ \t]*(?:[-*+]|\d+[.)])\s)/;
  for (let i = 0; i < lines.length;) {
    const start = i++;
    const first = lines[start];
    if (!first.trim()) continue;
    const opener = first.match(fence)?.[1];
    if (opener) {
      const end = new RegExp(`^ {0,3}${opener[0]}{${opener.length},}\\s*$`);
      while (i < lines.length && !end.test(lines[i++])) {}
    } else if (!/^ {0,3}#{1,6} /.test(first)) {
      while (lines[i]?.trim() && !boundary.test(lines[i]) && !fence.test(lines[i])) i++;
    }
    result.push({ line: start + 1, raw: lines.slice(start, i).join('\n') });
  }
  return result;
}

// Repeated passages share their text, so a link also needs their order in the base. An addition has
// no old passage: its place is the line it follows, and beside removed passages that can be any of several.
export function origins(base) {
  const lines = base.split('\n').map((line) => line.trimEnd());
  function locate(start, end) {
    const part = lines.slice(start, end);
    let order = 0;
    for (let i = 0; i < start; i++) if (part.every((line, k) => lines[i + k] === line)) order++;
    return { text: part.join('\n'), order };
  }
  function place(end) {
    while (end && !lines[end - 1]) end--;
    return locate(Math.max(end - 1, 0), end);
  }
  return (before, line) => {
    const ranges = splitBlocks(before).map((block) => {
      const start = line + block.line - 2;
      return [start, start + block.raw.split('\n').length];
    });
    return {
      removed: ranges.map(([start, end]) => locate(start, end)),
      places: [line - 1, ...ranges.map(([, end]) => end)].map(place),
    };
  };
}

export function diff(before, after) {
  const a = splitBlocks(before);
  const b = splitBlocks(after);
  if (a.length * b.length > 8_000_000) throw new RangeError('Too many passages to compare');
  const lengths = Array.from({ length: a.length + 1 }, () => new Uint32Array(b.length + 1));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      lengths[i][j] =
        a[i].raw === b[j].raw ? 1 + lengths[i + 1][j + 1] : Math.max(lengths[i + 1][j], lengths[i][j + 1]);
    }
  }
  let i = 0,
    j = 0;
  const hunks = [];
  const same = () => a[i] && b[j] && a[i].raw === b[j].raw;
  const oldLines = before.split('\n'),
    newLines = after.split('\n');
  const origin = origins(before);
  const fragment = (lines, list, start, end) =>
    lines
      .slice(list[start].line - 1, list[end] ? list[end].line - 1 : lines.length)
      .join('\n')
      .trimEnd();
  while (i < a.length || j < b.length) {
    if (same()) {
      i++;
      j++;
      continue;
    }
    const left = i,
      right = j;
    while ((i < a.length || j < b.length) && !same()) {
      if (j === b.length || (i < a.length && lengths[i + 1][j] >= lengths[i][j + 1])) i++;
      else j++;
    }
    const old = i === left ? '' : fragment(oldLines, a, left, i);
    hunks.push({
      oldStart: (a[left] ?? a.at(-1))?.line ?? 1,
      newStart: (b[right] ?? b.at(-1))?.line ?? 1,
      before: old,
      after: j === right ? '' : fragment(newLines, b, right, j),
      ...origin(old, a[left]?.line ?? oldLines.length + 1),
    });
  }
  return hunks;
}

export function checkedHunks({ base, review, hunks, path }) {
  if (hunks === undefined) return diff(base ?? '', review ?? '');
  const invalid = () => {
    throw new Error(`Invalid change ranges for ${path}`);
  };
  if (!Array.isArray(hunks) || !hunks.length) invalid();
  function gapReader(text) {
    const lines = text.split('\n');
    let cursor = 0;
    return (line, part) => {
      const start = line - 1;
      if (!Number.isSafeInteger(line) || start < cursor || start > lines.length || typeof part !== 'string')
        invalid();
      // An inserted or removed passage shifts blank lines, but leading spaces can turn text into code.
      const unchanged = lines.slice(cursor, start).join('\n').replace(/^\s*\n/, '').trimEnd();
      cursor = start + (part ? part.split('\n').length : 0);
      if (lines.slice(start, cursor).join('\n') !== part) invalid();
      return unchanged;
    };
  }
  const left = gapReader(base),
    right = gapReader(review);
  for (const { oldStart, newStart, before, after } of hunks) {
    if (before === after || left(oldStart, before) !== right(newStart, after)) invalid();
  }
  if (left(base.split('\n').length + 1, '') !== right(review.split('\n').length + 1, '')) invalid();
  const origin = origins(base);
  return hunks.map((hunk) => ({ ...hunk, ...origin(hunk.before, hunk.oldStart) }));
}
