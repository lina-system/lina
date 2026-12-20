import path from 'node:path';
import { esc } from './markdown.mjs';
import { readFileSync } from 'node:fs';
import { digest } from './changes.mjs';

export const assets = new Map(
  ['reader.js', 'reader.css'].map((name) => [name, readFileSync(new URL(name, import.meta.url), 'utf8')]),
);
const assetURL = (name) => name + '?v=' + digest(assets.get(name)).slice(0, 16);
export const icon = (name) =>
  `<svg class="icon" aria-hidden="true" viewBox="0 0 16 16"><use href="#${name}-icon"></use></svg>`;
const icons = `<svg class="symbols" aria-hidden="true" xmlns="http://www.w3.org/2000/svg"><defs>
<symbol id="folder-icon" viewBox="0 0 16 16"><path d="M1.5 4a1 1 0 0 1 1-1H6l1.7 1.7h5.8a1 1 0 0 1 1 1V13H1.5zM1.7 7h12.5"/></symbol>
<symbol id="file-icon" viewBox="0 0 16 16"><path d="M3 1.5h6l4 4v9H3zM9 2v4h3.5M5.7 8.7h4.6M5.7 11.1h3.2"/></symbol>
<symbol id="search-icon" viewBox="0 0 16 16"><circle cx="6.8" cy="6.8" r="4.7"/><path d="m10.4 10.4 3.8 3.8"/></symbol>
<symbol id="menu-icon" viewBox="0 0 16 16"><path d="M1.5 3h13M1.5 8h13M1.5 13h13"/></symbol></defs></svg>`;
const aliases = { 'docs/': 'docs', 'docs/design/': 'design', 'docs/core/': 'core', 'library/': 'library-root' };
export const folderId = (dir) => aliases[dir] || 'folder-' + dir.slice(0, -1).replaceAll('/', '--');
const rank = (key) => (key === 'docs/' ? -2 : key === 'library/' ? -1 : 0);
export function entries(node, current) {
  const items = node.items.sort(
    (a, b) => +!a.path.endsWith('README.md') - +!b.path.endsWith('README.md') || a.path.localeCompare(b.path),
  );
  const dirs = [...node.children.values()].sort((a, b) => rank(a.dir) - rank(b.dir) || a.dir.localeCompare(b.dir));
  return `<ul>${items.map((d) => fileRow(d, current)).join('')}${dirs
    .map((child) => {
      const dir = child.dir;
      const active = current?.path.startsWith(dir);
      const target = current ? '' : ` id="${esc(folderId(dir))}"`;
      return `<li class="branch"><details data-dir="${esc(dir)}" open${active ? ' class="parent"' : ''}><summary${target}>${icon('folder')}<b>${esc(path.basename(dir))}/</b><small>${child.total}</small></summary>${entries(child, current)}</details></li>`;
    })
    .join('')}</ul>`;
}
export function skeleton(title, content, cur) {
  return `<!doctype html><html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex,nofollow"><meta name="referrer" content="no-referrer"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; object-src 'none'"><title>${esc(title)} · LINA 문서</title><link rel="stylesheet" href="${assetURL('reader.css')}"><script defer src="${assetURL('reader.js')}"></script></head><body id="top" data-page="${cur ? 'doc' : 'index'}">${icons}${content}</body></html>`;
}
export const brand = '<a class="brand" href="index.html">LINA</a>';

const states = { applied: '반영됨', pending: '미반영', diverged: '확인 필요' };
function fileRow(d, current) {
  const selected = current && (current === d || current === d.peer);
  const terms = [d, d.peer]
    .filter(Boolean)
    .flatMap((e) => [e.path, e.title, e.group, ...Array.from(e.pages.values(), (page) => page.heads[0]?.label)]);
  const search = terms.join(' ').normalize().toLowerCase();
  const flags = d.changed
    .map(
      (e) =>
        `<a class="delta" href="${e.file}?view=changes">${d.peer ? e.lang.toUpperCase() + ' ' : ''}${states[e.state]} ${e.hunks.length}곳</a>`,
    )
    .join('');
  const language = d.peer ? '한영' : d.pages.has('ko') ? '번역' : '';
  return `<li class="leaf" id="file-${d.file.slice(0, -5)}" data-scopes="${d.scopes.join(' ')}" data-search="${esc(search)}">
    <a class="doclink" href="${d.file}" title="${esc(d.path)}"${selected ? ' aria-current="page"' : ''}>${icon('file')}
    <span class="filename">${esc(path.basename(d.path))}</span><span class="description">${esc(d.title)} <small>${language}</small></span></a>${flags}</li>`;
}

export function explorer({ docs, roots, groups, scopes, report }) {
  const folder = (dir) => ({ dir, children: new Map(), items: [], total: 0 });
  const tree = folder('');
  for (const d of roots) {
    let parent = tree;
    for (const name of d.path.split('/').slice(0, -1)) {
      const dir = parent.dir + name + '/';
      if (!parent.children.has(dir)) parent.children.set(dir, folder(dir));
      parent = parent.children.get(dir);
      parent.total++;
    }
    parent.items.push(d);
  }
  const button = (id, label) => {
    const n = roots.filter((d) => d.scopes.includes(id)).length;
    return n
      ? `<button type="button" data-filter="${id}" aria-pressed="${id === 'all'}">${esc(label)} <span>${n}</span></button>`
      : '';
  };
  const choices = Array.from(scopes, ([id, name]) => button(id, name)).join('');
  const filters = Array.from(groups, ([name, id]) => button(id, name)).join('');
  return (current) => `<div class="explorer" data-scope="all"><div class="tools">
    <div class="picker" role="group" aria-label="문서 범위">${button('all', '전체')}${button('changed', '바뀐 문서')}${choices}</div>
    <label class="search">${icon('search')}<input type="search" placeholder="파일명, 경로, 제목 검색" aria-label="파일명, 경로, 제목 검색" autocomplete="off"></label></div>
    ${filters ? `<div class="subtypes">${filters}</div>` : ''}
    <div class="scope-note">파일 ${docs.length}개 · 한영 ${report.pairs}쌍 · 변경 ${report.changes.length}개</div>
    <div class="scrolltree"><div class="root"><strong>lina/</strong><span role="status" aria-live="polite"></span><button type="button" data-fold>모두 접기</button></div>
    <div class="tree">${entries(tree, current)}</div><div class="empty" hidden>일치하는 문서가 없습니다. <button type="button" data-reset>검색 지우기</button></div></div></div>`;
}

export function reader(d, shelf, revision, views) {
  const trail = d.path
    .split('/')
    .slice(0, -1)
    .map(
      (part, i, dirs) =>
        `<a href="index.html#${esc(folderId(dirs.slice(0, i + 1).join('/') + '/'))}">${esc(part)}</a><span>/</span>`,
    )
    .join('');
  const header = `<header><div class="bar">${brand}<button type="button" class="open-tree" aria-expanded="false" aria-controls="shelf">${icon('menu')} 파일</button>
    <a class="browse" href="index.html">폴더와 파일</a><span class="divider">/</span><div class="crumb">${trail}<strong>${esc(path.basename(d.path))}</strong></div><div class="end"></div>${revision}</div></header>`;
  const buttons = views
    .filter((v) => v.show)
    .map(({ mode, label }) => `<a data-view="${mode}" href="${d.file}?view=${mode}">${label}</a>`)
    .join('');
  const templates = views
    .map(
      (v) =>
        `<template data-mode="${v.mode}" data-label="${esc(v.info)}" data-language="${v.lang}" data-version="${v.hash.slice(0, 12)}">${v.html}</template><template>${esc(v.text)}</template>`,
    )
    .join('');
  const other = d.peer;
  const modes = other && Array.from(other.pages.values(), (p) => p.mode).concat(other.hunks ? ['changes'] : []);
  const peer = other
    ? `<a class="language" href="${other.file}" data-peer="${other.file}" data-modes="${modes.join(' ')}">${other.lang === 'en' ? 'English' : '한국어'}</a>`
    : '';
  const status = d.hunks ? (d.group ? esc(d.group) + ' · ' : '') + states[d.state] : '';
  const main = `<main id="reading"><div class="toolbar"><div class="views">${buttons}${peer}<button type="button" data-raw aria-pressed="false">Markdown</button></div>
    <button type="button" class="copy-mode" aria-pressed="false">문단 링크</button></div>
    <div class="notice"><span class="status" role="note"></span><span class="waiting">${status}</span></div><div class="alert" role="alert" hidden></div>
    <details class="compact-toc"><summary>이 문서의 목차</summary><nav></nav></details>
    <article data-default="${d.start}"></article><pre class="source" hidden></pre>${templates}
    <footer><a href="index.html#file-${((d.lang === 'en' && other) || d).file.slice(0, -5)}">폴더와 파일</a><a href="#top">맨 위로 ↑</a></footer><div class="toast" role="status" hidden></div></main>`;
  const side = `<aside id="shelf" aria-label="파일 탐색"><div class="side-title"><a href="index.html">폴더와 파일</a><button class="close-tree" type="button">닫기 ×</button></div>${shelf(d)}</aside><button type="button" class="scrim" aria-label="파일 목록 닫기" tabindex="-1"></button>`;
  return skeleton(
    d.title,
    header +
      `<div class="layout">${side}${main}<nav class="toc" aria-label="이 문서의 목차"><strong>이 문서의 목차</strong></nav></div>`,
    d,
  );
}
