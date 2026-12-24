import { checkedHunks, origins, status } from './changes.mjs';
import { edition, sameOutline } from './markdown.mjs';

const versions = [
  ['current', 'dev', 'ko', '현재'],
  ['review', 'review', 'adopted-ko', '검토안'],
  ['base', 'base', 'base-ko', '기준'],
];

function connect(original, translated, aliases) {
  if (!sameOutline(original, translated)) return false;
  original.heads.forEach((head, i) => {
    const counterpart = translated.heads[i];
    head.peer = counterpart.id;
    counterpart.peer = head.id;
    if (aliases && !translated.ids.has(head.id)) {
      translated.ids.add(head.id);
      counterpart.alias = head.id;
    }
  });
  return true;
}

export function documents({ docs, translations, base, compare, current }) {
  const byPath = new Map(docs.map((d) => [d.path, d]));
  const issues = new Set();
  const report = {
    base,
    compare,
    current,
    documents: docs.length,
    pairs: 0,
    changes: [],
    translations: [],
    issues,
  };
  const groups = new Map();
  const scopes = new Map();
  for (const d of docs) {
    const ko = d.path.endsWith('.ko.md');
    d.lang = ko || d.note ? 'ko' : 'en';
    d.peer = byPath.get(ko ? d.path.replace(/\.ko\.md$/, '.md') : d.path.replace(/\.md$/, '.ko.md'));
    d.pages = new Map();
    d.state = status(d);
    if (d.state !== 'unchanged') {
      d.hunks = checkedHunks(d);
      if (!d.hunks.length) {
        const before = d.base ?? '';
        d.hunks.push({ before, after: d.review ?? '', oldStart: 1, newStart: 1, ...origins(before)(before, 1) });
      }
      report.changes.push({ path: d.path, state: d.state, count: d.hunks.length, group: d.group });
      if (d.scope) {
        if (scopes.has(d.scope) && scopes.get(d.scope) !== d.group) throw new Error('Conflicting scope labels');
        scopes.set(d.scope, d.group);
      }
      d.groups = new Set(d.hunks.map((h) => h.group ?? d.group).filter(Boolean));
      for (const group of d.groups) {
        if (typeof group !== 'string' || group.length > 160) throw new Error('Invalid group');
        if (!groups.has(group)) groups.set(group, `group-${groups.size}`);
      }
    }
    const supplied = translations.filter((t) => t.path === d.path);
    for (const [version, mode, translation, label] of versions) {
      if (d[version] === null) continue;
      const page = edition(d[version], version, d.lang);
      Object.assign(page, { mode, label });
      d.pages.set(version, page);
      if (ko || d.note || d.peer?.[version] != null) continue;
      const record = supplied.find((t) => t.sha256 === page.hash);
      let state = supplied.length ? 'stale' : 'missing';
      if (record) {
        const translated = edition(record.text, version, 'ko');
        if (/[가-힣]/.test(record.text) && connect(page, translated, true)) {
          page.translation = translation;
          d.pages.set(translation, { ...translated, mode: translation, label: `${label} 번역` });
          state = 'matched';
        } else {
          issues.add(`${d.path} (${version}): invalid Korean translation or heading structure`);
          state = 'invalid';
        }
      }
      page.translationState = state;
      report.translations.push({ path: d.path, version, sha256: page.hash, state });
    }
    const first = d.pages.get('current') ?? d.pages.get('review') ?? d.pages.get('base');
    const preferred = d.pages.get(first.translation) ?? first;
    d.start = preferred.mode;
    const title = preferred.text.match(/^<h1(?:\s[^>]*)?>([^<>\n]+)<\/h1>\s*$/im)?.[1];
    d.title =
      preferred.heads.find((h) => h.level === 1)?.label ||
      title ||
      preferred.heads[0]?.label ||
      d.path.split('/').at(-1);
  }
  for (const d of docs.filter((d) => d.path.endsWith('.ko.md'))) {
    if (d.peer) report.pairs++;
    for (const [version] of versions) {
      const en = d.peer?.pages.get(version),
        ko = d.pages.get(version);
      if (!en && !ko) continue;
      if (!en || !ko || !connect(en, ko, false))
        issues.add(`${d.path} (${version}): missing edition or heading mismatch`);
    }
  }
  const roots = docs.filter((d) => d.lang === 'ko' || !d.peer);
  for (const d of roots) {
    const editions = [d, d.peer].filter(Boolean);
    d.changed = editions.filter((e) => e.state !== 'unchanged');
    d.scopes = ['all'];
    if (d.changed.length) d.scopes.push('changed');
    for (const e of d.changed) {
      if (e.scope) d.scopes.push(e.scope);
      for (const group of e.groups) d.scopes.push(groups.get(group));
    }
  }
  return { docs, roots, byPath, report, groups, scopes };
}
