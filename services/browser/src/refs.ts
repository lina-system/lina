// The refs a run prints are the host's own. Playwright's raw refs restart in every new document and repeat across
// tabs, so an old `e5` could name a new element, or an element of another tab. The host rewrites each raw ref to a
// ref `e<n>` that is unique within the run and never reused: one (tab, document generation, raw ref) always gets
// the same host ref, and a host ref resolves only on its own tab, in the generation that minted it.
import { ToolError } from "./protocol.ts";

export interface MintedRef {
  tab: string;
  generation: number;
  raw: string;
  role: string;
  name: string;
  /** The role and name named exactly one element of the whole page in every snapshot that printed the ref. A scoped
   * snapshot cannot see the rest of the page, so a ref it prints first is never unique. */
  unique: boolean;
}

const REF = /\[ref=([a-z0-9]+)\]/;
const NAMED = /^\s*- ([a-z]+)(?: "((?:[^"\\]|\\.)*)")?/;
const unescape = (name: string) => name.replace(/\\(.)/g, "$1");

export class Refs {
  /** Starts every ref of a signed-in run, so a ref of an earlier assignment of the profile names nothing here. */
  readonly #prefix: string;
  #next = 1;
  readonly #byRaw = new Map<string, string>();
  readonly #minted = new Map<string, MintedRef>();
  readonly #generations = new Map<string, number>();

  constructor(prefix = "") {
    this.#prefix = prefix;
  }

  generation(tab: string): number {
    return this.#generations.get(tab) ?? 0;
  }

  /** A new document or frame replaced the old one: every ref the tab minted so far is refused from now on. */
  advance(tab: string): void {
    this.#generations.set(tab, this.generation(tab) + 1);
  }

  forget(tab: string): void {
    this.#generations.delete(tab);
  }

  /** The snapshot lines with every raw ref replaced by its host ref. Each is remembered with its role and name, and
   * whether that pair was unique on the page: only a snapshot of the `wholePage` can say so, and a ref once seen
   * beside a namesake stays not unique. `generation` is the tab's from before the page was read: when the document was
   * replaced meanwhile, the lines may be the old one's, and their refs are refused. */
  mint(tab: string, generation: number, lines: string[], wholePage: boolean): string[] {
    const seen = new Map<string, number>();
    for (const line of lines) {
      const m = NAMED.exec(line);
      if (m) seen.set(`${m[1]}|${m[2] ?? ""}`, (seen.get(`${m[1]}|${m[2] ?? ""}`) ?? 0) + 1);
    }
    return lines.map((line) => {
      const raw = REF.exec(line)?.[1];
      if (raw === undefined) return line;
      const key = `${tab}|${generation}|${raw}`;
      let ref = this.#byRaw.get(key);
      if (ref === undefined) {
        ref = `${this.#prefix}e${this.#next++}`;
        this.#byRaw.set(key, ref);
      }
      const m = NAMED.exec(line);
      const role = m?.[1] ?? "";
      const name = unescape(m?.[2] ?? "");
      const unique = wholePage && seen.get(`${role}|${m?.[2] ?? ""}`) === 1 && (this.#minted.get(ref)?.unique ?? true);
      this.#minted.set(ref, { tab, generation, raw, role, name, unique });
      return line.replace(REF, `[ref=${ref}]`);
    });
  }

  /** What a host ref names on `tab`, or the reason it must not be acted on. */
  resolve(tab: string, ref: string): MintedRef {
    const minted = this.#minted.get(ref);
    if (!minted) throw new ToolError(`ref ${ref} is not one this run printed; take a new snapshot`);
    if (minted.tab !== tab) throw new ToolError(`ref ${ref} belongs to tab ${minted.tab}, not ${tab}; use that tab or take a new snapshot`);
    if (minted.generation < this.generation(tab)) throw new ToolError(`ref ${ref} is from before the page changed; take a new snapshot`);
    return minted;
  }
}
