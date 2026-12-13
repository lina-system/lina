import { createHash } from "node:crypto";

/** A deterministic random stream for one task's start state, derived from the run seed and the task id. The
 * same seed gives the same page; another seed changes values, so a solution that hard-codes them fails. */
export class Rng {
  readonly key: string;
  #counter = 0;

  constructor(runSeed: string, taskId: string) {
    this.key = createHash("sha256").update(`${runSeed}\0${taskId}`).digest("hex");
  }

  #next(): Buffer {
    return createHash("sha256").update(`${this.key}\0${this.#counter++}`).digest();
  }

  /** A lowercase hex token of `length` characters. */
  token(length = 8): string {
    let out = "";
    while (out.length < length) out += this.#next().toString("hex");
    return out.slice(0, length);
  }

  /** An integer in [0, max). */
  int(max: number): number {
    return this.#next().readUInt32BE(0) % max;
  }

  pick<T>(items: readonly T[]): T {
    return items[this.int(items.length)] as T;
  }

  shuffle<T>(items: readonly T[]): T[] {
    const out = [...items];
    for (let i = out.length - 1; i > 0; i--) {
      const j = this.int(i + 1);
      [out[i], out[j]] = [out[j] as T, out[i] as T];
    }
    return out;
  }
}
