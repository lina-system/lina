// A synthetic timetable workbook. Every train, time and address in it is invented.
import { createHash } from 'node:crypto';
import { deflateRawSync } from 'node:zlib';

const escape = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;');
const letter = (i) => String.fromCharCode(65 + i);
/** `HH:MM` as a time cell stores it. */
export const fraction = (text) => (Number(text.slice(0, 2)) * 60 + Number(text.slice(3))) / 1440;

function zip(files) {
  const bodies = [];
  const directory = [];
  let offset = 0;
  for (const [name, text] of Object.entries(files)) {
    const data = deflateRawSync(Buffer.from(text));
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(8, 8);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt16LE(name.length, 26);
    const entry = Buffer.alloc(46);
    entry.writeUInt32LE(0x02014b50, 0);
    entry.writeUInt16LE(8, 10);
    entry.writeUInt32LE(data.length, 20);
    entry.writeUInt16LE(name.length, 28);
    entry.writeUInt32LE(offset, 42);
    bodies.push(local, Buffer.from(name), data);
    directory.push(entry, Buffer.from(name));
    offset += 30 + name.length + data.length;
  }
  const listing = Buffer.concat(directory);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(Object.keys(files).length, 10);
  end.writeUInt32LE(listing.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...bodies, listing, end]);
}

/** A cell whose formula has no stored value. */
export const FORMULA = Symbol('formula');

/** `sheets` maps a sheet's name to rows of strings (shared texts), numbers, FORMULA and undefined (no cell). */
export function workbook(sheets, { hidden = [] } = {}) {
  const texts = [];
  const cell = (value, ref) => {
    if (value === undefined) return '';
    if (value === FORMULA) return `<c r="${ref}"><f>A1</f></c>`;
    if (typeof value === 'number') return `<c r="${ref}" s="1"><v>${value}</v></c>`;
    if (!texts.includes(value)) texts.push(value);
    return `<c r="${ref}" t="s"><v>${texts.indexOf(value)}</v></c>`;
  };
  const names = Object.keys(sheets);
  const parts = names.map((name) => {
    const rows = sheets[name].map((row, r) => `<row r="${r + 1}">${row.map((v, c) => cell(v, letter(c) + (r + 1))).join('')}</row>`);
    return `<worksheet><sheetData>${rows.join('')}</sheetData></worksheet>`;
  });
  return zip({
    'xl/workbook.xml': `<workbook><sheets>${names.map((n, i) => `<sheet name="${escape(n)}" sheetId="${i + 1}" r:id="r${i + 1}"${hidden.includes(n) ? ' state="hidden"' : ''}/>`).join('')}</sheets></workbook>`,
    'xl/_rels/workbook.xml.rels': `<Relationships>${names.map((_, i) => `<Relationship Id="r${i + 1}" Type="x/worksheet" Target="worksheets/sheet${i + 1}.xml"/>`).join('')}<Relationship Id="rs" Type="x/sharedStrings" Target="sharedStrings.xml"/></Relationships>`,
    'xl/sharedStrings.xml': `<sst>${texts.map((t) => `<si><t>${escape(t)}</t></si>`).join('')}</sst>`,
    ...Object.fromEntries(parts.map((xml, i) => [`xl/worksheets/sheet${i + 1}.xml`, xml])),
  });
}

export const HEADER = ['열차번호', '편성', '서울', '대전', '부산', '비고'];
const BACK = ['열차번호', '편성', '부산', '대전', '서울', '비고'];

/** Two trains from Seoul to Busan, at 08:10 and 10:20, beside the trains of the other direction. */
export const SHEET = [
  ['가상 시간표'],
  [...HEADER, ...BACK],
  ['901', 'KTX', fraction('08:10'), fraction('09:12'), fraction('10:48'), '매일', '902', 'KTX', '08:30', '10:05', '11:09', '매일'],
  ['903', 'KTX-산천', fraction('10:20'), undefined, fraction('12:50'), '매일'],
];

export const HOST = 'timetable.example';

/** A reviewed source whose period is one week, Monday 2027-03-01 to Sunday 2027-03-07. */
export const sourceOf = (bytes, more) => ({
  operator: '가상철도',
  page: `https://${HOST}/timetables`,
  host: HOST,
  permission: { status: 'confirmed' },
  workbook: {
    title: '가상 시간표 (2027. 3. 1. 기준)',
    url: `https://${HOST}/files/plan.xlsx`,
    sha256: createHash('sha256').update(bytes).digest('hex'),
    reference_date: '2027-03-01',
    effective_from: '2027-03-01',
    effective_to: '2027-03-07',
  },
  ...more,
});
