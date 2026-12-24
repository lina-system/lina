import path from 'node:path/posix';
import { splitBlocks, digest } from './changes.mjs';

export const esc = (value) =>
  String(value).replace(
    /[&<>"']/g,
    (c) =>
      ({
        '&': '&amp;',
        '<': '&lt;',
        '>': '&gt;',
        '"': '&quot;',
        "'": '&#39;',
      })[c],
  );
const plain = (html) =>
  html
    .replace(/<[^>]*>/g, '')
    .replaceAll('&amp;', '&')
    .replaceAll('&#39;', "'")
    .replaceAll('&quot;', '"')
    .replaceAll('&lt;', '<')
    .replaceAll('&gt;', '>');
const wrap = (tag) => (text) => `<${tag}>${text}</${tag}>`;
const renderer = {
  text: esc,
  html: wrap('pre'),
  paragraph: wrap('p'),
  blockquote: wrap('blockquote'),
  emphasis: wrap('em'),
  strong: wrap('strong'),
  strikethrough: wrap('del'),
  codespan: wrap('code'),
  code: (text, { language } = {}) =>
    `<pre${language === 'mermaid' ? ' class="mermaid"' : ''}><code>${text}</code></pre>`,
  hr: () => '<hr>',
  image: (alt) => alt,
  listItem: wrap('li'),
  list: (text, { ordered, start }) => (ordered ? `<ol start="${Number(start)}">${text}</ol>` : `<ul>${text}</ul>`),
  table: (text) => `<div class="tablebox"><table>${text}</table></div>`,
  thead: wrap('thead'),
  tbody: wrap('tbody'),
  tr: wrap('tr'),
  th: wrap('th'),
  td: wrap('td'),
};
const parse = (source, handlers) =>
  Bun.markdown.render(
    source,
    { ...renderer, ...handlers },
    {
      tables: true,
      strikethrough: true,
    },
  );

function unique(ids, name) {
  let id = name;
  for (let i = 1; ids.has(id); i++) id = `${name}-${i}`;
  ids.add(id);
  return id;
}

function itemCount(text) {
  let count = 0;
  Bun.markdown.render(text, {
    listItem() {
      count++;
      return '';
    },
  });
  return count;
}

function containers(text, parts) {
  const lines = text.split(/\r?\n/);
  const list = /^[ \t]*(?:[-*+]|\d+[.)])\s/;
  const groups = [];
  for (let i = 0; i < parts.length;) {
    const first = parts[i++];
    if (!list.test(first.raw) || /^(?: {4}|\t)/.test(first.raw)) {
      groups.push(first);
      continue;
    }
    const items = new Map();
    const start = i - 1;
    while (i < parts.length && (list.test(parts[i].raw) || /^\s/.test(parts[i].raw))) i++;
    const raw = lines.slice(first.line - 1, parts[i] ? parts[i].line - 1 : lines.length).join('\n');
    const candidates = parts.slice(start, i).filter((part) => list.test(part.raw));
    const complete = itemCount(raw) === candidates.length;
    for (const [n, part] of candidates.entries()) {
      const position = complete ? n + 1 : itemCount(lines.slice(first.line - 1, part.line).join('\n'));
      if (position && !items.has(position)) items.set(position, part);
    }
    groups.push({ line: first.line, raw, items });
  }
  return groups;
}

export function edition(text, version, lang) {
  const heads = [],
    ids = new Set();
  const parts = splitBlocks(text);
  for (const part of parts) part.id = unique(ids, `p-${digest(part.raw).slice(0, 16)}`);
  const groups = containers(text, parts);
  for (const block of groups) {
    parse(block.raw, {
      heading(html, { level }) {
        const label = plain(html);
        const slug = label
          .toLowerCase()
          .trim()
          .replace(/[^\p{L}\p{M}\p{N}_· -]/gu, '')
          .replaceAll(' ', '-');
        const id = unique(ids, slug || 'heading');
        heads.push({ id, level, label, line: block.line });
        return '';
      },
    });
  }
  const lines = groups.flatMap((block) =>
    block.items ? Array.from(block.items.values(), (item) => item.line) : [block.line],
  );
  return { text, lines, groups, version, lang, heads, ids, hash: digest(text) };
}

export function sameOutline(a, b) {
  return a.heads.length === b.heads.length && a.heads.every((h, i) => b.heads[i].level === h.level);
}

export function markdown(byPath, files, problems) {
  function link(doc, page, href, label) {
    if (/^(?:[a-z][\w+.-]*:|\/\/)/i.test(href)) return label;
    const [raw, anchor = ''] = href.split('#');
    const fail = () => {
      problems.add(`${doc.path} (${page.version}) -> ${href}`);
      return label;
    };
    let relative, id;
    try {
      relative = decodeURIComponent(raw.split('?')[0]);
      id = decodeURIComponent(anchor);
    } catch {
      return fail();
    }
    const name = relative
      ? path
          .normalize(relative.startsWith('/') ? relative.slice(1) : path.join(path.dirname(doc.path), relative))
          .replace(/\/$/, '')
      : doc.path;
    const target = byPath.get(name) ?? byPath.get(`${name}/README.md`);
    const listing = files[page.version];
    if (!target) {
      if (!listing.has(name) && !listing.has(`${name}/README.md`) && /\.md$/i.test(name)) return fail();
      return label;
    }
    let original = target.pages.get(page.version);
    if (doc.note && id && !original?.ids.has(id) && target.pages.get('review')?.ids.has(id)) {
      original = target.pages.get('review');
    }
    if (!original) return fail();
    const translated = page.lang === 'ko' && target.pages.get(original.translation);
    const dest = translated || original;
    if (id && !dest.ids.has(id) && !dest.lines.some((line) => 'L' + line === id)) return fail();
    const mode = translated ? original.translation : original.mode;
    return `<a href="${esc(target.file)}?view=${mode}${id ? '#' + encodeURIComponent(id) : ''}">${label}</a>`;
  }

  return function render(doc, page, fragment) {
    const handlers = { link: (label, { href }) => link(doc, page, href, label) };
    if (fragment !== undefined) return parse(fragment, { ...handlers, heading: wrap('strong') });
    let index = 0;
    handlers.heading = (html, { level }) => {
      const { id, alias, peer } = page.heads[index++];
      return (
        (alias ? `<span id="${esc(alias)}" class="heading-alias"></span>` : '') +
        `<h${level} id="${esc(id)}" data-peer-id="${esc(peer ?? '')}">${html}</h${level}>`
      );
    };
    const marker = (line) => `<span id="L${line}" class="line-target"></span>`;
    return page.groups
      .map(({ line, id, raw, items }) => {
        const html = parse(raw, handlers);
        if (!items) return `${marker(line)}<section class="passage" id="${id}">${html}</section>`;
        let index = 0;
        return html.replace(/<li>/g, () => {
          const item = items.get(++index);
          return item ? `<li class="passage" id="${item.id}">${marker(item.line)}` : '<li>';
        });
      })
      .join('');
  };
}

function highlight(before, after) {
  if (before.includes('<pre') || after.includes('<pre')) return [before, after];
  const tokens = (html) => html.match(/<[^>]+>|&(?:#?\w+);|[\p{L}\p{M}\p{N}_]+|\s+|./gu) || [];
  const parts = [tokens(before), tokens(after)];
  const [a, b] = parts.map((p) => p.filter((t) => !t.startsWith('<') && t.trim()));
  if (!a.length || !b.length || a.length * b.length > 1500000) return [before, after];
  const lengths = Array.from({ length: a.length + 1 }, () => new Uint16Array(b.length + 1));
  for (let i = 1; i <= a.length; i++)
    for (let j = 1; j <= b.length; j++) {
      lengths[i][j] =
        a[i - 1] === b[j - 1] ? lengths[i - 1][j - 1] + 1 : Math.max(lengths[i - 1][j], lengths[i][j - 1]);
    }
  if (lengths[a.length][b.length] < Math.max(a.length, b.length) * 0.5) return [before, after];
  const common = [new Set(), new Set()];
  let i = a.length,
    j = b.length;
  while (i && j) {
    if (a[i - 1] === b[j - 1]) {
      common[0].add(--i);
      common[1].add(--j);
    } else if (lengths[i - 1][j] >= lengths[i][j - 1]) i--;
    else j--;
  }
  return parts.map((tokens, k) => {
    let cursor = 0;
    return tokens
      .map((t) => (t.startsWith('<') || !t.trim() || common[k].has(cursor++) ? t : `<mark>${t}</mark>`))
      .join('')
      .replace(/<\/mark>([ \t]*)<mark>/g, '$1');
  });
}

function passage(doc, page, text, line, useKorean) {
  const original = { page, line, text };
  const ko = doc.pages.get(page?.translation);
  if (!ko || !useKorean || !text) return original;
  const paragraphs = (source) => {
    let line = 1;
    return source
      .trimEnd()
      .split(/\r?\n(?=[ \t]*\r?\n)/)
      .map((raw) => {
        const start = line + (raw.match(/^\s*/)[0].match(/\n/g)?.length ?? 0);
        line += raw.split('\n').length;
        return { start, raw: raw.replace(/^(?:[ \t]*\r?\n)+/, '') };
      })
      .filter((p) => p.raw.trim());
  };
  const a = paragraphs(page.text),
    b = paragraphs(ko.text);
  if (a.length !== b.length) return original;
  const start = a.findIndex((p) => p.start === line);
  const end = a.findIndex((p) => p.start + p.raw.split('\n').length === line + text.split('\n').length);
  if (start < 0 || end < start || !ko.lines.includes(b[start].start)) return original;
  return {
    page: ko,
    line: b[start].start,
    text: b
      .slice(start, end + 1)
      .map((p) => p.raw)
      .join('\n\n'),
  };
}

// Neighbouring edits merge into one hunk, which does not say which old passage became which new one.
// Every pairing is therefore an address, so a link copied before the merge still opens the hunk.
function changeAddresses(hunks, prefix) {
  const address = (...key) => `${prefix}change-${digest(JSON.stringify(key)).slice(0, 16)}`;
  const paired = ({ text, order }, raw) => address('replace', text, order, raw);
  const placed = ({ text, order }, raw) => address('add', text, order, raw);
  const edits = hunks.map(({ after, removed, places }) => ({
    removed,
    places,
    added: [...new Set(splitBlocks(after).map(({ raw }) => raw.trimEnd()))],
  }));
  const counts = new Map();
  for (const raw of edits.flatMap(({ added }) => added)) counts.set(raw, (counts.get(raw) ?? 0) + 1);
  // The longest passage is the least likely to be repeated elsewhere, unlike a short heading.
  const longest = (list, size) => list.reduce((a, b) => (size(b) > size(a) ? b : a), list[0]);
  const ids = new Set();
  const mains = edits.map(({ removed, places, added }) => {
    const from = longest(removed, ({ text }) => text.length);
    const to = longest(added, (raw) => raw.length) ?? '';
    // An addition needs its place only when its text is repeated. Otherwise the link outlives edits to that line.
    return unique(ids, from ? paired(from, to) : counts.get(to) > 1 ? placed(places[0], to) : address('add', to));
  });
  const aliases = edits.map(() => []);
  const claim = (i, name) => {
    if (ids.has(name)) return;
    ids.add(name);
    aliases[i].push(name);
  };
  edits.forEach(({ removed, places, added }, i) => {
    for (const from of removed) for (const to of [...added, '']) claim(i, paired(from, to));
    for (const place of places) for (const to of added) claim(i, placed(place, to));
  });
  // Beside a removed passage an addition may be a rewording, so a plain addition claims its text first.
  for (const alone of [true, false]) {
    edits.forEach(({ removed, added }, i) => {
      if (!removed.length === alone) for (const to of added) claim(i, address('add', to));
    });
  }
  return mains.map((id, i) => ({ id, aliases: aliases[i] }));
}

export function comparison(doc, render, prefix = '', useKorean = true) {
  const base = doc.pages.get('base'),
    review = doc.pages.get('review');
  const addresses = changeAddresses(doc.hunks, prefix);
  const title = `<h1>${esc(doc.title)}</h1><p class="count">${doc.hunks.length}곳</p>`;
  const part = (key, label, page, line, body) => {
    const target = page?.lines.findLast((start) => start <= line) ?? page?.lines[0];
    const link = target && body ? `<a href="${doc.file}?view=${page.mode}#L${target}">${line}행 · 본문 보기</a>` : '';
    return `<section class="${key}"><div class="change-label"><strong>${label}</strong>${link}</div>${body || '<p class="muted">해당 문구 없음</p>'}</section>`;
  };
  return (
    title +
    doc.hunks
      .map(({ before, after, oldStart, newStart }, i) => {
        const a = passage(doc, base, before, oldStart, useKorean);
        const b = passage(doc, review, after, newStart, useKorean);
        const [left, right] = highlight(
          a.text ? render(doc, a.page, a.text) : '',
          b.text ? render(doc, b.page, b.text) : '',
        );
        const heading = (review ?? base)?.heads.findLast((h) => h.line <= (review ? newStart : oldStart));
        const operation = !before ? '추가' : !after ? '삭제' : '수정';
        const { id, aliases } = addresses[i];
        const markers = aliases.map((alias) => `<span id="${alias}" class="heading-alias"></span>`).join('');
        return `<section class="change">${markers}<h2 id="${id}"><span>${i + 1}. ${operation}</span> ${esc(heading?.label || doc.title)}</h2>
      ${part('before', a.page !== base ? '기준 번역' : '기준', a.page, a.line, left)}${part('after', b.page !== review ? '검토안 번역' : '검토안', b.page, b.line, right)}</section>`;
      })
      .join('')
  );
}
