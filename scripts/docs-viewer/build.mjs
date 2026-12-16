import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { parseArgs } from 'node:util';
import { load } from './source.mjs';
import { digest } from './changes.mjs';
import { documents } from './documents.mjs';
import { markdown, comparison, esc } from './markdown.mjs';
import { brand, skeleton, explorer, reader } from './layout.mjs';

export async function build({ out, check, ...options }) {
  const input = await load(options);
  const data = documents(input);
  const { report, byPath, groups } = data;
  const render = markdown(byPath, input.files, report.issues);
  const shelf = explorer(data);
  const revision = `<span class="revision" title="${input.current}">현재 ${input.current.slice(0, 8)}</span>`;
  const files = new Map();
  const topics = new Map([...groups.values()].map((id) => [id, []]));
  for (const d of data.docs) {
    const views = [];
    for (const page of d.pages.values()) {
      const { version, mode, label, translationState } = page;
      const ref = version === 'review' ? (d.group ? '' : input.compare.slice(0, 8)) : input[version].slice(0, 8);
      const note =
        translationState === 'missing'
          ? ' · 한국어 번역 없음'
          : ['stale', 'invalid'].includes(translationState)
            ? ' · 번역 갱신 필요'
            : '';
      const show = version === 'current' || d.hunks || d[version] !== d.current;
      views.push({
        ...page,
        mode,
        show,
        info: [label, ref].filter(Boolean).join(' · ') + note,
        html: render(d, page),
      });
    }
    if (d.hunks) {
      const html = comparison(d, render);
      views.push({
        mode: 'changes',
        label: '바뀐 부분만',
        show: true,
        lang: 'ko',
        text: '',
        html,
        hash: digest(html),
        info: `기준 ${input.base.slice(0, 8)} · ${d.hunks.length}곳`,
      });
      if (d.pages.has('adopted-ko') || d.pages.has('base-ko')) {
        const original = comparison(d, render, '', false);
        views.push({
          mode: 'changes-en',
          label: '영어 비교',
          show: true,
          lang: 'en',
          text: '',
          html: original,
          hash: digest(original),
          info: '영어 원문 비교',
        });
      }
      for (const [name, id] of groups) {
        const selected = d.hunks.filter((h) => (h.group || d.group) === name);
        if (selected.length)
          topics
            .get(id)
            .push(
              `<section><a href="${d.file}?view=changes">${esc(d.path)}</a>${comparison({ ...d, hunks: selected }, render, id + '-' + d.file + '-')}</section>`,
            );
      }
    }
    files.set(d.file, reader(d, shelf, revision, views));
  }
  const grouped = Array.from(
    groups,
    ([name, id]) => `<div data-topic="${id}" hidden><h2>${esc(name)}</h2>${topics.get(id).join('')}</div>`,
  ).join('');
  files.set(
    'index.html',
    skeleton(
      '폴더와 파일',
      `<header><div class="bar">${brand}<span>문서</span><div class="end"></div>${revision}</div></header>
    <main class="catalog"><div class="intro"><h1>폴더와 파일</h1></div>
    <div class="version">기준 ${input.base.slice(0, 8)} · 비교 ${input.compare.slice(0, 8)}</div>${shelf()}${grouped}</main>`,
    ),
  );
  for (const name of ['reader.js', 'reader.css'])
    files.set(name, readFileSync(new URL(name, import.meta.url), 'utf8'));
  report.issues = [...report.issues];
  if (!check) {
    mkdirSync(out);
    for (const [name, text] of files) writeFileSync(join(out, name), text, { flag: 'wx' });
  }
  return report;
}

if (import.meta.main) {
  const string = { type: 'string' };
  const { values } = parseArgs({
    options: {
      base: string,
      compare: string,
      current: string,
      input: string,
      out: { ...string, default: 'docs-viewer' },
      check: { type: 'boolean' },
    },
  });
  const report = await build(values);
  console.log(JSON.stringify(report));
  if (values.check && report.issues.length) process.exitCode = 1;
}
