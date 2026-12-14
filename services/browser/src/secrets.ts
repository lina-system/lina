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
      const escaped = form.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      this.#patterns.push({ form, pattern: new RegExp(kind === "code" ? `(?<!\\d)${escaped}(?!\\d)` : escaped, "g") });
    }
    this.#patterns.sort((a, b) => b.form.length - a.form.length);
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
