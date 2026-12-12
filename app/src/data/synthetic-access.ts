// The core's side of the v0.7 access calls (#26, proposed), kept in memory for the app's tests: one allowance per agent
// and file, allowing again replaces it, a revocation of nothing answers false, and every call can be refused, lost on
// the way, or answered after it was written with the answer lost.
import type { AccessCan, AccessIO, AccessRead, AccessRefusal, AccessWrite, Allowed } from "../views/access-model";
import type { DeskRef } from "../views/view-model";

type Fault = { readonly at: number; readonly kind: "refuse"; readonly code: AccessRefusal } | { readonly at: number; readonly kind: "drop" | "lose" }
  /** Another device changes something right after this write, before the caller reads again. */
  | { readonly at: number; readonly kind: "then"; readonly then: () => void };
const key = (f: DeskRef) => `${f.repo}\0${f.path}`;

export class SyntheticAccess implements AccessIO {
  private readonly held = new Map<string, Allowed[]>();
  /** Every write as the core received it, in order. */
  readonly writes: { readonly verb: "allow" | "revoke"; readonly file: DeskRef; readonly agent: string; readonly can?: AccessCan }[] = [];
  /** Faults by the number of the write (from 1) they hit. */
  faults: Fault[] = [];
  private n = 0;
  /** Reads fail while this is set. */
  unreadable = false;

  constructor(readonly files: readonly DeskRef[], start: readonly (Allowed & { file: DeskRef })[] = []) {
    for (const f of files) this.held.set(key(f), []);
    for (const { file, ...a } of start) this.held.get(key(file))!.push(a);
  }

  now(file: DeskRef, agent: string): AccessCan | null { return this.held.get(key(file))?.find((a) => a.agent === agent)?.can ?? null; }
  all(file: DeskRef): readonly Allowed[] { return this.held.get(key(file)) ?? []; }

  async access(file: DeskRef): Promise<AccessRead> {
    if (this.unreadable) throw new Error("read lost");
    const held = this.held.get(key(file));
    return held ? { ok: true, agents: [...held] } : { ok: false, code: "unknown_file" };
  }

  private async write(file: DeskRef, apply: (held: Allowed[]) => void): Promise<AccessWrite> {
    const at = (this.n += 1), fault = this.faults.find((f) => f.at === at);
    if (fault?.kind === "drop") throw new Error("request lost");
    if (fault?.kind === "refuse") return { ok: false, code: fault.code };
    const held = this.held.get(key(file));
    if (!held) return { ok: false, code: "unknown_file" };
    apply(held);
    if (fault?.kind === "then") fault.then();
    if (fault?.kind === "lose") throw new Error("answer lost");
    return { ok: true };
  }

  allow(file: DeskRef, agent: string, can: AccessCan): Promise<AccessWrite> {
    return this.write(file, (held) => {
      this.writes.push({ verb: "allow", file, agent, can });
      const at = held.findIndex((a) => a.agent === agent), row: Allowed = { agent, can, by: "owner", granted_at: this.n };
      if (at < 0) held.push(row); else held[at] = row;
    });
  }

  revoke(file: DeskRef, agent: string): Promise<AccessWrite> {
    return this.write(file, (held) => {
      this.writes.push({ verb: "revoke", file, agent });
      const at = held.findIndex((a) => a.agent === agent);
      if (at >= 0) held.splice(at, 1);
    });
  }
}
