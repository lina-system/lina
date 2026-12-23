// The vault values a run injected into pages, in every form a page, a URL or a JSON result can carry them. The model
// never reads one: results are masked with them, captures of a page that shows one are refused, and navigations
// whose URL carries one are blocked.

const MASK = "[secret]";

function decoded(text: string): string {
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
const SEPARATOR = "[\\s.\\p{Pd}\\u2212]";

const escaped = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** Finds a value typed into a field where the page repeats it. Letters and digits also match in groups (`4242 4242`),
 * except in a short value, which counts only as a whole word. In any other value, white space matches any white space,
 * because accessible names collapse it. */
function typedPattern(value: string): string | null {
  const compact = value.replace(new RegExp(SEPARATOR, "gu"), "");
  if (compact.length < MIN_TYPED) return null;
  const short = compact.length < 8;
  const body = !short && /^[a-z0-9]+$/i.test(compact) ? [...compact].join(`${SEPARATOR}*`) : value.split(/\s+/).map(escaped).join("\\s+");
  const edge = /^\d+$/.test(compact) ? "\\d" : short ? "[\\p{L}\\p{N}]" : null;
  return edge === null ? body : `(?<!${edge})${body}(?!${edge})`;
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
  #patterns: { form: string; pattern: RegExp }[] = [];

  get size(): number {
    return this.#patterns.length;
  }

  /** Registers a value. A one-time `code` counts only as a whole run of digits, so a longer number that happens to
   * hold its six digits is not a leak; any other value counts wherever it appears. */
  add(value: string, kind: "value" | "code" = "value"): void {
    if (value === "") return;
    for (const form of forms(value)) {
      if (this.#patterns.some((p) => p.form === form)) continue;
      const body = escaped(form);
      this.#patterns.push({ form, pattern: new RegExp(kind === "code" ? `(?<!\\d)${body}(?!\\d)` : body, "g") });
    }
    this.#patterns.sort((a, b) => b.form.length - a.form.length);
  }

  /** These secrets and the values typed into the sensitive fields of one page. */
  withTyped(values: Iterable<string>): Secrets {
    const all = new Secrets();
    all.#patterns = [...this.#patterns];
    for (const value of values) {
      const typed = typedPattern(value.trim());
      if (typed === null) continue;
      all.#patterns.push({ form: value, pattern: new RegExp(typed, "giu") });
      if (value.trim().length >= 8) all.add(value.trim());
    }
    all.#patterns.sort((a, b) => b.form.length - a.form.length);
    return all;
  }

  /** Where the text holds a secret, as start and end offsets. */
  find(text: string): [number, number][] {
    return this.#patterns.flatMap(({ pattern }) => [...text.matchAll(pattern)].map((m): [number, number] => [m.index, m.index + m[0].length]));
  }

  mask(text: string): string {
    for (const { pattern } of this.#patterns) text = text.replace(pattern, MASK);
    return text;
  }

  maskDeep(value: unknown): unknown {
    if (typeof value === "string") return this.mask(value);
    if (Array.isArray(value)) return value.map((v) => this.maskDeep(v));
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, this.maskDeep(v)]));
    return value;
  }

  carries(text: string): boolean {
    return this.#patterns.some(({ pattern }) => {
      pattern.lastIndex = 0;
      return pattern.test(text);
    });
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
