// What the host remembers about the refs it printed, so a ref is never acted on when it may name another element
// than the one the model saw. A ref is minted by a snapshot in one generation of a tab's document. A main-frame
// navigation or a replaced frame starts a new generation, and every ref of an earlier one is refused.

export interface MintedRef {
  generation: number;
  role: string;
  name: string;
}

const LINE = /^\s*- ([a-z]+)(?: "((?:[^"\\]|\\.)*)")?.*\[ref=([a-z0-9]+)\]/;

export class TabRefs {
  generation = 0;
  readonly minted = new Map<string, MintedRef>();

  /** Records the role and name of every ref a snapshot printed, in the current generation. */
  mint(lines: string[]): void {
    for (const line of lines) {
      const m = LINE.exec(line);
      if (m) this.minted.set(m[3]!, { generation: this.generation, role: m[1]!, name: (m[2] ?? "").replace(/\\(.)/g, "$1") });
    }
  }
}
