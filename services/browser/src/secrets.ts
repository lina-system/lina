// The vault values a run injected into pages, in every form a page, a URL or a JSON result can carry them. The model
// never reads one: results are masked with them, captures of a page that shows one are refused, and navigations
// whose URL carries one are blocked.

const MASK = "[secret]";

export function decoded(text: string): string {
  try {
    return decodeURIComponent(text.replace(/\+/g, " "));
  } catch {
    return text;
  }
}

/** The forms a value takes in text, JSON, and URLs. */
function forms(value: string): string[] {
  const all = [value, JSON.stringify(value).slice(1, -1), encodeURIComponent(value), new URLSearchParams({ v: value }).toString().slice(2)];
  return [...new Set(all)];
}

/** Below this many characters a field's value is ordinary text (a month, a quantity) wherever else it appears. */
const MIN_TYPED = 3;

/** What a page puts between groups of one value: spaces, dots and every kind of dash. */
const SEPARATOR = /[\s.\p{Pd}\u2212]/gu;

const escaped = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

const GROUPED = /^[a-z0-9]+$/i;

/** A page decides how much there is to search and what for, and the search holds up the whole host. So the typed values
 * may have this many characters together, and a search with them may take this many steps, one for each value at each
 * character of the text. */
const MAX_TYPED = 20_000;
const MAX_STEPS = 1e8;
/** What starting one search costs, in characters of text, and what preparing a text costs, in values. */
const START = 32;
const PREPARE = 8;

/** For each UTF-16 unit: its lower case, 0 for a separator that is no white space, and 1 for white space. */
const FOLDED = Uint16Array.from({ length: 0x10000 }, (_, unit) => {
  const char = String.fromCharCode(unit);
  if (/\s/.test(char)) return 1;
  if (char.replace(SEPARATOR, "") === "") return 0;
  const lower = char.toLowerCase();
  return lower.length === 1 ? lower.charCodeAt(0) : unit;
});

/** A text as typed values are looked for in it, and where each unit of it was. Without `separators` they are left out;
 * with them a run of white space is one space, because accessible names collapse it. */
interface View {
  units: Uint16Array;
  at: Uint32Array;
}

function viewOf(text: string, separators: boolean): View {
  const units = new Uint16Array(text.length);
  const at = new Uint32Array(text.length);
  let length = 0;
  for (let i = 0; i < text.length; i++) {
    const unit = text.charCodeAt(i);
    const folded = FOLDED[unit]!;
    if (folded <= 1 && unit > 1) {
      if (!separators || (folded === 1 && length > 0 && units[length - 1] === 32)) continue;
      units[length] = folded === 1 ? 32 : unit;
    } else units[length] = folded;
    at[length++] = i;
  }
  return { units: units.subarray(0, length), at: at.subarray(0, length) };
}

/** A value typed into a field, to be found where the page repeats it in any case. Letters and digits also match in
 * groups (`4242 4242`), except in a short value, which counts only as a whole word or number. */
interface Typed {
  units: Uint16Array;
  /** For each unit, how many units before it and with it are also the start of the value. */
  borders: Uint32Array;
  grouped: boolean;
  /** What may not stand next to a short value. */
  edge: RegExp | null;
}

function typedOf(value: string, grouped: boolean, edge: RegExp | null): Typed {
  const { units } = viewOf(value, !grouped);
  const borders = new Uint32Array(units.length);
  for (let i = 1, n = 0; i < units.length; i++) {
    while (n > 0 && units[i] !== units[n]) n = borders[n - 1]!;
    if (units[i] === units[n]) n++;
    borders[i] = n;
  }
  return { units, borders, grouped, edge };
}

/** Whether an escape of a URL (`%20`) or of JSON (`\n`) ends right before the place. Its last character is no part of a word
 * or number that starts there. */
function afterEscape(text: string, start: number): boolean {
  if (text[start - 2] === "\\") return "bfnrt".includes(text[start - 1]!);
  return text[start - 3] === "%" && /^[0-9a-f]{2}$/i.test(text.slice(start - 2, start));
}

/** Whether nothing of the kind `edge` stands next to the place, so what is there is no part of a longer word or number. One
 * also starts and ends at the `breaks`, where two texts of a page meet. */
function standsAlone(text: string, start: number, end: number, edge: RegExp | null, breaks: Set<number>): boolean {
  if (!edge) return true;
  if (edge.test(text.charAt(start - 1)) && !breaks.has(start) && !afterEscape(text, start)) return false;
  return !edge.test(text.charAt(end)) || breaks.has(end);
}

/** Marks where the text holds the value. Knuth-Morris-Pratt, because its time does not depend on the value: a page can
 * repeat the start of a long value everywhere. */
function mark(text: string, { units: seen, at }: View, { units, borders, edge }: Typed, held: Uint8Array, breaks: Set<number>): void {
  let marked = 0;
  for (let i = 0, n = 0; i < seen.length; i++) {
    while (n > 0 && seen[i] !== units[n]) n = borders[n - 1]!;
    if (seen[i] === units[n]) n++;
    if (n < units.length) continue;
    n = borders[n - 1]!;
    const [start, end] = [at[i - units.length + 1]!, at[i]! + 1];
    if (!standsAlone(text, start, end, edge, breaks)) continue;
    held.fill(1, Math.max(start, marked), end);
    marked = end;
  }
}

/** A form can split one value over boxes: a card number over four, a one-time code over one for each digit. */
const MAX_PARTS = 8;
const MAX_PART = 6;
/** The shortest one-time code. */
const MIN_JOINED = 4;

/** What neighbouring fields hold together, given their values in page order. Where one value ends is unknown (an expiry
 * date can follow the card number), so every run of short values counts. */
export function joinedParts(values: string[]): string[] {
  const all = new Set<string>();
  values.forEach((_, start) => {
    let joined = "";
    for (const [i, value] of values.slice(start, start + MAX_PARTS).entries()) {
      const part = value.trim();
      if (part === "" || part.length > MAX_PART) break;
      joined += part;
      if (i > 0 && joined.length >= MIN_JOINED) all.add(joined);
    }
  });
  return [...all];
}

export class Secrets {
  /** Every form of every value, longest first, so a longer form is masked before a form inside it. */
  #patterns: { form: string; pattern: RegExp; edge: RegExp | null }[] = [];
  #typed: Typed[] = [];
  /** How many steps the searches may still take. */
  #steps = Infinity;

  get size(): number {
    return this.#patterns.length + this.#typed.length;
  }

  /** Registers a value. A one-time `code` counts only as a whole run of digits, so a longer number that happens to
   * hold its six digits is not a leak; any other value counts wherever it appears. */
  add(value: string, kind: "value" | "code" = "value"): void {
    if (value === "") return;
    const edge = kind === "code" ? /\d/ : null;
    for (const form of forms(value)) {
      if (this.#patterns.some((p) => p.form === form)) continue;
      // A place that does not count must not hide one that begins inside it, so a code is matched without using it up.
      this.#patterns.push({ form, pattern: new RegExp(edge ? `(?=${escaped(form)})` : escaped(form), "g"), edge });
    }
    this.#patterns.sort((a, b) => b.form.length - a.form.length);
  }

  /** These secrets and the values typed into the sensitive fields of one page, for a bounded amount of searching. Fails
   * when the values are too many. */
  withTyped(values: Iterable<string>): Secrets {
    const all = new Secrets();
    all.#patterns = this.#patterns;
    all.#steps = MAX_STEPS;
    let length = 0;
    for (const value of new Set(Array.from(values, (v) => v.trim()))) {
      length += value.length;
      if (length > MAX_TYPED) throw new Error("the page holds too many values to search for");
      const compact = value.replace(SEPARATOR, "");
      if (compact.length < MIN_TYPED) continue;
      const edge = value.length >= 8 ? null : /^\d+$/.test(compact) ? /\d/ : /[\p{L}\p{N}]/u;
      const grouped = compact.length >= 8 && GROUPED.test(compact);
      if (grouped) all.#typed.push(typedOf(value, true, null));
      // A URL writes a separator as `+` or `%20` and JSON a tab as `\t`, which are no separators themselves.
      all.#typed.push(...forms(value).filter((form) => !grouped || form !== value).map((form) => typedOf(form, false, edge)));
    }
    return all;
  }

  /** Marks the characters of the text that belong to a secret. Null when that is too much to search. */
  #held(text: string, longOnly = false, breaks = new Set<number>()): Uint8Array | null {
    const wanted = longOnly ? this.#typed.filter((t) => t.edge === null) : this.#typed;
    const typed = wanted.length;
    this.#steps -= (text.length + START) * (this.#patterns.length + (typed && typed + PREPARE));
    if (this.#steps < 0) return null;
    const held = new Uint8Array(text.length);
    for (const { form, pattern, edge } of this.#patterns) {
      for (const { index } of text.matchAll(pattern)) if (standsAlone(text, index, index + form.length, edge, breaks)) held.fill(1, index, index + form.length);
    }
    for (const grouped of [true, false]) {
      const values = wanted.filter((t) => t.grouped === grouped);
      if (values.length === 0) continue;
      const view = viewOf(text, !grouped);
      for (const value of values) mark(text, view, value, held, breaks);
    }
    return held;
  }

  /** Which of the texts, put together with `glue` between them, hold a secret or a piece of one. With `longOnly` short
   * typed values do not count. Fails when that is too much to search. */
  within(texts: string[], glue: string, longOnly = false): Set<number> {
    // Two paragraphs are two texts with nothing between them, also when the page has a space there: the browser leaves out
    // texts of white space alone.
    const breaks = new Set<number>();
    let end = 0;
    for (const text of texts) {
      breaks.add(end).add(end + text.length);
      end += text.length + glue.length;
    }
    const held = this.#held(texts.join(glue), longOnly, breaks);
    if (!held) throw new Error("the page holds too much text to search");
    const found = new Set<number>();
    let start = 0;
    texts.forEach((text, i) => {
      if (held.subarray(start, start + text.length).includes(1)) found.add(i);
      start += text.length + glue.length;
    });
    return found;
  }

  /** The text without its secrets, or nothing of a text that is too much to search. */
  mask(text: string): string {
    const held = this.#held(text);
    if (!held) return MASK;
    let masked = "";
    let from = 0;
    for (let start = held.indexOf(1); start >= 0; start = held.indexOf(1, from)) {
      masked += text.slice(from, start) + MASK;
      const end = held.indexOf(0, start);
      from = end < 0 ? text.length : end;
    }
    return masked + text.slice(from);
  }

  maskDeep(value: unknown): unknown {
    if (typeof value === "string") return this.mask(value);
    if (Array.isArray(value)) return value.map((v) => this.maskDeep(v));
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, this.maskDeep(v)]));
    return value;
  }

  carries(text: string): boolean {
    const held = this.#held(text);
    return held === null || held.includes(1);
  }

  /** Whether a URL carries a secret, as written or percent-decoded. */
  inUrl(url: string): boolean {
    return this.carries(url) || this.carries(decoded(url));
  }

  /** The URL without the query parameters and fragment that carry a secret, or null when another part (host,
   * path, user info) carries one and nothing safe is left to go to. */
  sanitize(raw: string): string | null {
    const url = new URL(raw);
    if (this.inUrl(url.hash)) url.hash = "";
    for (const [key, value] of [...url.searchParams]) if (this.carries(key) || this.carries(value)) url.searchParams.delete(key);
    if (url.search === "?") url.search = "";
    return this.inUrl(url.href) ? null : url.href;
  }
}
