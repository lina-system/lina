import type { CitedPassage, SourceLink } from "../../../client/src/api/unbuilt";
import { nowSeconds, type ReadResult } from "../../../client/src/data/source";

/** `demo` answers every read. The others keep the links and change what opening one gives: nothing found, a first read that fails, or no answer yet. */
export type CitedScript = "demo" | "missing" | "failed" | "loading";

interface Cited { readonly message: string; readonly question: string; readonly answer: string; readonly link: SourceLink; readonly text: string }

export const CITED: readonly Cited[] = [
  {
    message: "seed-cited-dated", question: "작은 팀은 배포 전에 무엇부터 확인해요?", answer: "노트를 먼저 확정하고, 백업을 돌린 다음 배포해요.",
    link: { name: "Release checklist for small teams", published: "2026-12-12", span: "span-checklist" },
    text: "Freeze the notes first. Run the backup and read its result.\nShip only after both are done.",
  },
  {
    message: "seed-cited-undated", question: "노트는 누구 눈높이로 써요?", answer: "제품을 쓰는 사람 기준으로 써요. 내부 변경은 빼요.",
    link: { name: "A field guide to writing release notes that the people who use a product can read", span: "span-guide" },
    text: "Write for the person who uses the product. Leave internal changes out.",
  },
];

export class SyntheticCited {
  private kept = CITED;
  private failsNext: boolean;
  private readonly agent: string | undefined;
  private readonly script: CitedScript;

  constructor(agent: string | undefined, script: CitedScript) {
    this.agent = agent;
    this.script = script;
    this.failsNext = script === "failed";
  }

  link(agent: string, message: string): SourceLink | undefined {
    return agent === this.agent ? this.kept.find((each) => each.message === message)?.link : undefined;
  }

  revoke(span: string): void {
    this.kept = this.kept.filter((each) => each.link.span !== span);
  }

  async passage(agent: string, span: string): Promise<ReadResult<CitedPassage>> {
    if (this.script === "loading") return new Promise(() => {});
    const at = nowSeconds();
    if (this.failsNext) { this.failsNext = false; return { kind: "failed", offline: false, at }; }
    const found = agent === this.agent && this.script !== "missing" ? this.kept.find((each) => each.link.span === span) : undefined;
    if (!found) return { kind: "missing", at };
    const { name, published } = found.link;
    return { kind: "data", at, data: { name, ...(published ? { published } : {}), text: found.text } };
  }
}
