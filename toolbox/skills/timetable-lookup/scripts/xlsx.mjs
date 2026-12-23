// Read the visible sheets of an .xlsx file with Node alone: a zip of XML parts. A formula gives its stored value.
// The file is outside data, so sizes are bounded and anything unexpected throws.
import { inflateRawSync } from 'node:zlib';

const MAX_PART = 64 * 1024 * 1024;
const END = 0x06054b50;
const ENTRY = 0x02014b50;
const LOCAL = 0x04034b50;

function unzip(bytes) {
  let end = bytes.length - 22;
  while (end >= 0 && bytes.readUInt32LE(end) !== END) end -= 1;
  if (end < 0) throw new Error('not a zip file');
  const parts = new Map();
  let at = bytes.readUInt32LE(end + 16);
  for (let left = bytes.readUInt16LE(end + 10); left > 0; left -= 1) {
    if (bytes.readUInt32LE(at) !== ENTRY) throw new Error('the zip directory is broken');
    const [name, extra, comment] = [28, 30, 32].map((field) => bytes.readUInt16LE(at + field));
    parts.set(bytes.toString('utf8', at + 46, at + 46 + name), {
      method: bytes.readUInt16LE(at + 10),
      size: bytes.readUInt32LE(at + 20),
      local: bytes.readUInt32LE(at + 42),
    });
    at += 46 + name + extra + comment;
  }
  return (name) => {
    const part = parts.get(name);
    if (!part) throw new Error(`${name} is missing`);
    if (bytes.readUInt32LE(part.local) !== LOCAL) throw new Error(`${name} is broken`);
    const start = part.local + 30 + bytes.readUInt16LE(part.local + 26) + bytes.readUInt16LE(part.local + 28);
    const data = bytes.subarray(start, start + part.size);
    if (part.method === 0) return data.toString('utf8');
    if (part.method !== 8) throw new Error(`${name} uses an unknown compression`);
    return inflateRawSync(data, { maxOutputLength: MAX_PART }).toString('utf8');
  };
}

const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };
const decode = (text) =>
  text.replace(/&(?:#x([0-9a-f]+)|#(\d+)|(\w+));/gi, (whole, hex, dec, name) => {
    if (name) return NAMED[name] ?? whole;
    return String.fromCodePoint(hex ? parseInt(hex, 16) : Number(dec));
  });

const attributes = (tag) =>
  Object.fromEntries([...tag.matchAll(/([\w:]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g)].map((m) => [m[1], decode(m[2] ?? m[3])]));

// Every `name` element, with or without a namespace prefix, as its attributes and inner XML.
const elements = (xml, name) =>
  [...xml.matchAll(new RegExp(`<((?:\\w+:)?${name})(\\s[^>]*?)?(?:/>|>([\\s\\S]*?)</\\1>)`, 'g'))].map((m) => ({
    attrs: attributes(m[2] ?? ''),
    inner: m[3] ?? '',
  }));

const textOf = (xml) =>
  elements(xml.replace(/<(?:\w+:)?rPh[\s>][\s\S]*?<\/(?:\w+:)?rPh>/g, ''), 't')
    .map((t) => decode(t.inner))
    .join('');

function column(ref) {
  const letters = /^[A-Z]{1,3}(?=\d)/.exec(ref ?? '')?.[0];
  if (!letters) throw new Error('a cell has no position');
  return [...letters].reduce((sum, letter) => sum * 26 + letter.charCodeAt(0) - 64, 0) - 1;
}

function value({ attrs, inner }, shared) {
  if (attrs.t === 'inlineStr') return textOf(inner);
  const raw = elements(inner, 'v')[0]?.inner;
  if (raw === undefined || raw === '') {
    // A stored empty text is blank. Any other formula without a value was never calculated, so the file cannot say.
    if (attrs.t !== 'str' && elements(inner, 'f').length) throw new Error(`the formula in ${attrs.r} has no stored value`);
    return undefined;
  }
  if (attrs.t === 's') {
    if (shared[raw] === undefined) throw new Error('a cell names a text the file does not hold');
    return shared[raw];
  }
  return attrs.t === undefined || attrs.t === 'n' ? Number(raw) : decode(raw);
}

/** `[{ name, rows }]`: a row is a sparse array of strings and numbers by column. */
export function readSheets(bytes) {
  const part = unzip(bytes);
  const links = new Map(
    elements(part('xl/_rels/workbook.xml.rels'), 'Relationship').map(({ attrs }) => [attrs.Id, attrs]),
  );
  const texts = [...links.values()].some((link) => link.Type?.endsWith('/sharedStrings'));
  const shared = texts ? elements(part('xl/sharedStrings.xml'), 'si').map((si) => textOf(si.inner)) : [];
  return elements(part('xl/workbook.xml'), 'sheet')
    .filter(({ attrs }) => !attrs.state || attrs.state === 'visible')
    .map(({ attrs }) => {
      const target = links.get(attrs['r:id'])?.Target;
      if (!target) throw new Error(`the sheet ${attrs.name} has no part`);
      const xml = part(target.startsWith('/') ? target.slice(1) : `xl/${target}`);
      const rows = elements(xml, 'row').map(({ inner }) => {
        const row = [];
        for (const cell of elements(inner, 'c')) row[column(cell.attrs.r)] = value(cell, shared);
        return row;
      });
      return { name: attrs.name, rows };
    });
}
