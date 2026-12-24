// What a published timetable workbook says about one request. Nothing here opens a connection: the caller hands over
// the workbook's bytes, and the stations, date and times stay in this process.
import { createHash } from 'node:crypto';
import { readSheets } from './xlsx.mjs';

const TRAIN = '열차번호';
const TYPE = '편성';
const DAYS = '비고';
const WEEK = '월화수목금토일';
const DAY_MINUTES = 24 * 60;
// Longer than any train of the network runs: a larger gap means the columns or times are not what they were.
const LONGEST_TRIP = 12 * 60;
const NOT_CHECKED = ['live_service', 'delays', 'seats', 'fares', 'public_holidays'];

/** Results that answer the request. Any other result says why there is no answer. */
export const ANSWERS = ['matched', 'no_match', 'station_not_found', 'outside_coverage'];

class Unreadable extends Error {
  constructor(reason, detail) {
    super(detail);
    this.reason = reason;
  }
}

const clock = (text) => {
  const match = /^([01]\d|2[0-3]):([0-5]\d)$/.exec(text ?? '');
  return match ? Number(match[1]) * 60 + Number(match[2]) : undefined;
};
const shown = (minutes) =>
  `${String(Math.floor(minutes / 60)).padStart(2, '0')}:${String(minutes % 60).padStart(2, '0')}`;
const isDate = (text) =>
  /^\d{4}-\d{2}-\d{2}$/.test(text ?? '') &&
  !Number.isNaN(Date.parse(text)) &&
  new Date(text).toISOString().startsWith(text);
const plain = (cell) => String(cell ?? '').replace(/\s+/g, '');
const station = (cell) => plain(cell).replace(/(?<=.)역$/, '');

function requestProblems({ from, to, date, after, before }) {
  const problems = [];
  if (!station(from)) problems.push('from names no station');
  if (!station(to)) problems.push('to names no station');
  if (station(from) && station(from) === station(to)) problems.push('from and to are the same station');
  if (!isDate(date)) problems.push('date is not a day such as 2026-12-28');
  if (clock(after) === undefined) problems.push('after is not a time such as 08:00');
  if (clock(before) === undefined) problems.push('before is not a time such as 09:00');
  if (clock(after) > clock(before)) problems.push('after is later than before');
  return problems;
}

/** Why the reviewed source may not be used, or undefined when it may. */
function unavailable({ host, permission, workbook }) {
  if (permission.status !== 'confirmed') return { code: permission.code, reason: permission.reason };
  const reviewed =
    workbook &&
    /^[0-9a-f]{64}$/.test(workbook.sha256) &&
    [workbook.reference_date, workbook.effective_from, workbook.effective_to].every(isDate);
  if (!reviewed) {
    return { code: 'workbook_unreviewed', reason: 'The source record holds no workbook with a digest, a reference date and both ends of its effective period.' };
  }
  const url = URL.parse(workbook.url);
  if (url?.protocol !== 'https:' || url.host !== host || url.search || url.username || url.password) {
    return { code: 'undeclared_destination', reason: `The workbook is not a plain https address on ${host}.` };
  }
  return undefined;
}

const origin = ({ operator, page, workbook }) => ({
  operator,
  page,
  title: workbook.title,
  url: workbook.url,
  sha256: workbook.sha256,
  reference_date: workbook.reference_date,
  effective_from: workbook.effective_from,
  effective_to: workbook.effective_to,
});

/** The result that needs no workbook, or undefined when the workbook decides. */
export function withoutWorkbook(source, request) {
  const closed = unavailable(source);
  if (closed) return { result: 'unavailable', ...closed, request };
  const problems = requestProblems(request);
  if (problems.length) return { result: 'invalid_request', problems, request };
  const { effective_from: first, effective_to: last } = source.workbook;
  if (request.date < first || request.date > last) {
    return { result: 'outside_coverage', request, source: origin(source) };
  }
  return undefined;
}

/** The result the workbook's bytes give for a request `withoutWorkbook` let through. */
export function fromWorkbook(source, request, bytes) {
  const about = { request, source: origin(source) };
  try {
    if (createHash('sha256').update(bytes).digest('hex') !== source.workbook.sha256) {
      throw new Unreadable('not_the_reviewed_file', 'the file differs from the one that was reviewed');
    }
    let sheets;
    try {
      sheets = readSheets(bytes);
    } catch (error) {
      throw new Unreadable('not_a_workbook', error.message);
    }
    return { ...search(sheets, request), ...about, not_checked: NOT_CHECKED };
  } catch (error) {
    if (!(error instanceof Unreadable)) throw error;
    return { result: 'unreadable', reason: error.reason, detail: error.message, ...about };
  }
}

// A sheet sets several tables side by side. Each starts at a train number column, and its stations stand in the order
// the trains reach them.
function tables(header, sheet) {
  const names = Array.from(header, station);
  const starts = names.flatMap((name, i) => (name === TRAIN ? [i] : []));
  if (names.slice(0, starts[0]).some(Boolean)) throw new Unreadable('columns_changed', `${sheet}: a heading stands before the first ${TRAIN} column`);
  if (names.some((name) => name.startsWith('#'))) throw new Unreadable('columns_changed', `${sheet}: a heading holds an error`);
  return starts.map((start, i) => {
    const end = starts[i + 1] ?? Infinity;
    const at = (name) => {
      const found = names.flatMap((n, c) => (c >= start && c < end && n === name ? [c] : []));
      if (found.length > 1) throw new Unreadable('columns_changed', `${sheet}: ${name} heads two columns of one table`);
      return found[0];
    };
    if (at(DAYS) === undefined) throw new Unreadable('columns_changed', `${sheet}: a table has no ${DAYS} column`);
    const headings = names.slice(start, end);
    if (headings.slice(0, headings.findLastIndex(Boolean)).some((name) => !name)) {
      throw new Unreadable('columns_changed', `${sheet}: a column inside a table has no heading`);
    }
    const stations = headings.filter((name) => name && ![TRAIN, TYPE, DAYS].includes(name));
    return { start, end, at, headings, stations };
  });
}

/** Wider than what `time` reads, to notice times that stand where none belong. */
// A time can be stored with its day, as in 46082.35.
const isTime = (cell) => (typeof cell === 'number' ? cell > 0 && cell % 1 !== 0 : /^\d{1,2}:\d{2}(:\d{2})?$/.test(plain(cell)));

function time(cell, where) {
  if (['', '-'].includes(plain(cell))) return undefined;
  // A time cell stores a fraction of a day. Zero is refused: it is midnight or an empty formula, and the file cannot say.
  const minutes = typeof cell === 'number' && cell > 0 && cell < 1 ? Math.round(cell * DAY_MINUTES) : clock(plain(cell));
  if (minutes === undefined || minutes === DAY_MINUTES) {
    throw new Unreadable('time_unknown', `${where}: ${JSON.stringify(cell)} is not a time`);
  }
  return minutes;
}

function runsOn(cell, date, where) {
  const text = plain(cell);
  const weekday = (new Date(date).getUTCDay() + 6) % 7;
  if (text === '매일') return true;
  if (text === '평일') return weekday < 5;
  if (text === '주말') return weekday > 4;
  const days = text.split(/[,.·/]/).flatMap((token) => {
    const range = /^([월화수목금토일])[~-]([월화수목금토일])$/.exec(token);
    if (range) {
      const [first, last] = [WEEK.indexOf(range[1]), WEEK.indexOf(range[2])];
      return Array.from({ length: ((last - first + 7) % 7) + 1 }, (_, i) => (first + i) % 7);
    }
    if (!/^[월화수목금토일]+$/.test(token)) {
      throw new Unreadable('days_unknown', `${where}: ${JSON.stringify(cell ?? '')} does not say on which days it runs`);
    }
    return [...token].map((day) => WEEK.indexOf(day));
  });
  return days.includes(weekday);
}

function search(sheets, { from, to, date, after, before }) {
  const [departure, arrival] = [station(from), station(to)];
  const seen = new Set();
  const trains = new Map();
  const routes = [];
  for (const { name: sheet, rows } of sheets) {
    let current = [];
    let headed = false;
    for (const row of rows) {
      if (Array.from(row, plain).includes(TRAIN)) {
        headed = true;
        current = tables(row, sheet).map((table) => {
          for (const stop of table.stations) seen.add(stop);
          const [dep, arr] = [table.at(departure), table.at(arrival)];
          return { ...table, sheet, dep, arr, direct: dep !== undefined && arr !== undefined && dep < arr, timed: new Set() };
        });
        routes.push(...current.filter(({ direct }) => direct));
        continue;
      }
      if (row.slice(0, current[0]?.start ?? Infinity).some(isTime)) throw new Unreadable('columns_changed', `${sheet}: a time stands before the first ${TRAIN} column`);
      for (const { start, end, at, headings, stations, dep, arr, direct, timed } of current) {
        const number = plain(row[start]);
        const where = `${sheet}, train ${number || '(no number)'}`;
        const times = [];
        row.slice(start, end).forEach((cell, i) => {
          // A heading was lost or the row has moved, so the times no longer stand under their stations.
          if (!stations.includes(headings[i])) {
            if (isTime(cell)) throw new Unreadable('columns_changed', `${sheet}: a time stands under no station`);
            return;
          }
          const minutes = time(cell, where);
          if (minutes === undefined) return;
          timed.add(start + i);
          times.push(minutes);
        });
        // A note or a type that slid down would leave the train above and join the next one.
        if (!number && (times.length || [DAYS, TYPE].some((name) => plain(row[at(name)])))) {
          throw new Unreadable('train_unknown', `${sheet}: a row has times, a day note or a train type but no train number`);
        }
        // A column that moved makes the train arrive before it left, which past midnight reads as almost a day.
        const trip = times.reduce((sum, minutes, i) => sum + (i ? (minutes - times[i - 1] + DAY_MINUTES) % DAY_MINUTES : 0), 0);
        if (trip > LONGEST_TRIP) throw new Unreadable('time_unknown', `${where}: its times do not follow the order of the stations`);
        if (!direct) continue;
        const leaves = time(row[dep], where);
        const reaches = time(row[arr], where);
        if (leaves === undefined || reaches === undefined) continue;
        if (!/^\d{1,5}$/.test(number)) throw new Unreadable('train_unknown', `${where}: times without a train number`);
        if (leaves < clock(after) || leaves > clock(before)) continue;
        if (leaves === reaches) throw new Unreadable('time_unknown', `${where}: it leaves and arrives at ${shown(leaves)}`);
        if (!runsOn(row[at(DAYS)], date, where)) continue;
        const train = {
          train_no: number,
          type: plain(row[at(TYPE)]) || null,
          depart: shown(leaves),
          arrive: shown(reaches),
          arrives_next_day: reaches < leaves,
          days: plain(row[at(DAYS)]),
        };
        // One train can stand on the sheet of each line it runs on.
        trains.set([number, train.depart, train.arrive].join(' '), train);
      }
    }
    if (!headed) throw new Unreadable('columns_changed', `${sheet}: no ${TRAIN} column`);
  }
  // One blank time is a train that skips the station. A column without any has lost its times.
  for (const { sheet, dep, arr, timed } of routes) {
    if (!timed.has(dep) || !timed.has(arr)) throw new Unreadable('columns_changed', `${sheet}: a station's column holds no time`);
  }
  if (!seen.size) throw new Unreadable('columns_changed', 'no sheet names a station');
  const missing = [departure, arrival].filter((name) => !seen.has(name));
  if (missing.length) return { result: 'station_not_found', stations: missing };
  const found = [...trains.values()].sort((a, b) => a.depart.localeCompare(b.depart) || a.train_no - b.train_no);
  return { result: found.length ? 'matched' : 'no_match', direct_route: routes.length > 0, trains: found };
}
