// Tool steps of an agent turn. Adapted from prompt-kit's Steps and TextShimmer (ibelick/prompt-kit, MIT,
// LICENSES/prompt-kit-MIT.txt) and AI Elements' Tool (vercel/ai-elements, Apache-2.0, LICENSES/ai-elements-NOTICE.txt):
// Tailwind, Radix and lucide replaced by chat.css, local state and inline SVG; the words are the app's (docs/licenses.md).
import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { AgentTalkEvent, CallDecision, ToolStep, UsedTool } from "../../../client/src/api/client";
import type { ReadResult } from "../../../client/src/data/source";
import type { TalkBubble } from "../screens/talk";
import { useApp } from "../ui/parts";
import { REASON_WORD, REMEMBER_WORD, SEP, STEP_DONE_WORD, STEP_WORD, stepTook, W } from "../../../client/src/words";

type FoundPage = NonNullable<UsedTool["found"]>["pages"][number];

export interface StepView {
  readonly call: string; readonly step: ToolStep; readonly name: string; readonly preview: string;
  readonly state: "running" | "done" | "failed"; readonly ms?: number; readonly started?: number;
  /** What a web search or a page read found (lina#686): untrusted, written by the web, drawn only as plain text. */
  readonly found?: readonly FoundPage[];
  /** The decision that let the call run or stopped it (lina#586), read only when the owner opens the call. */
  readonly decision?: number;
}

const foundOf = (found: UsedTool["found"]) => (found?.trust === "untrusted" && found.pages.length > 0 ? { found: found.pages.slice(0, 3) } : {});

export const keptStep = (used: UsedTool): StepView => ({ call: used.call_id, step: used.step, name: used.tool_name, preview: used.preview, state: used.state, ...(used.ms === undefined ? {} : { ms: used.ms }), ...foundOf(used.found), ...(used.decision === undefined ? {} : { decision: used.decision }) });

/** A live tool frame: a started call joins the bubble that is open for what comes next; an ended one closes in place. */
export function withStep(bubbles: readonly TalkBubble[], event: AgentTalkEvent): readonly TalkBubble[] {
  if (event.event !== "tool.started" && event.event !== "tool.completed" && event.event !== "tool.failed") return bubbles;
  const { call_id: call, step, tool_name: name, preview } = event.data;
  if (event.event === "tool.started") {
    let at = bubbles.length - 1;
    while (at >= 0 && !(bubbles[at].open && !bubbles[at].text && !bubbles[at].ref && !bubbles[at].draft)) at -= 1;
    const started: StepView = { call, step, name, preview, state: "running", started: Date.now() };
    // Before the turn's first words nothing is open yet: the steps open the place those words will take.
    return at < 0 ? [...bubbles, { id: null, text: "", open: true, steps: [started] }] : bubbles.map((b, i) => (i === at ? { ...b, steps: [...(b.steps ?? []), started] } : b));
  }
  const state = event.event === "tool.completed" ? "done" : "failed", found = state === "done" ? foundOf(event.data.found) : {};
  return bubbles.map((b) => (b.steps?.some((s) => s.call === call) ? { ...b, steps: b.steps.map((s) => (s.call === call ? { ...s, state, ms: Date.now() - (s.started ?? Date.now()), ...found } : s)) } : b));
}

/** A found page's site (`restic.net`), or its address as written when it is not one. */
const site = (url: string) => { try { return new URL(url).hostname.replace(/^www\./, ""); } catch { return url; } };
/** A found page's address without its scheme, for a page with no title. */
const address = (url: string) => url.replace(/^https?:\/\//, "");

/** The agent's own note of how it sorted the request (docs/core/kinds.md). It is no work, so no row shows it. */
export const NOTE_TOOL = "kind";
const REMEMBER = "remember";
// What the core counts as a lookup when it labels a reply, and the memory tools that only read.
const LOOKUP_STEPS: ReadonlySet<string> = new Set<ToolStep>(["searching_the_web", "reading_a_page", "reading_a_file", "asking_the_person"]);
const LOOKUP_TOOLS: ReadonlySet<string> = new Set([NOTE_TOOL, "calculate", "search", "open", "expand", "report_guide", "skills_list", "work_list"]);

// The core refuses a line close to one it keeps and asks for the same call again, often in slightly other words.
const wordsOf = (text: string) => new Set(text.toLowerCase().match(/[\p{L}\p{N}]+/gu));
function sameLine(a: string, b: string): boolean {
  const [one, other] = [wordsOf(a), wordsOf(b)];
  return a === b || [...one].filter((word) => other.has(word)).length * 2 > Math.max(one.size, other.size);
}

/**
 * The steps of one turn, reply by reply, as the person sees them: without the agent's note on the kind of task, and
 * without a refused try to remember a line that a later call kept. `idle` says that the turn named a kind and then
 * started nothing: a kind label on its reply would announce work that was not done.
 */
export function turnSteps(replies: readonly (readonly StepView[])[]): { readonly shown: readonly (readonly StepView[])[]; readonly idle: boolean } {
  const all = replies.flat(), settled = new Set<StepView>();
  all.forEach((step, at) => {
    if (step.name !== REMEMBER || step.state !== "done") return;
    const tried = all.slice(0, at).filter((s) => s.name === REMEMBER && s.state === "failed" && !settled.has(s) && sameLine(s.preview, step.preview));
    for (const s of tried) settled.add(s);
  });
  return {
    shown: replies.map((steps) => steps.filter((s) => s.name !== NOTE_TOOL && !settled.has(s))),
    idle: all.some((s) => s.name === NOTE_TOOL) && !all.some((s) => s.state !== "failed" && !LOOKUP_STEPS.has(s.step) && !LOOKUP_TOOLS.has(s.name)),
  };
}

// A step a newer core names that this app does not know reads as "other".
const known = (step: string): ToolStep => (Object.hasOwn(STEP_DONE_WORD, step) ? (step as ToolStep) : "other");
export const doingStep = (step: string, tool: string) => (tool === REMEMBER ? REMEMBER_WORD.running : STEP_WORD[known(step)]);
// A try that kept nothing never reads as done.
const doneStep = (s: StepView) => (s.name !== REMEMBER ? STEP_DONE_WORD[known(s.step)] : s.state === "done" ? REMEMBER_WORD.done : REMEMBER_WORD.running);
const svg = (cls: string, body: ComponentChildren) => <svg class={`step-icon ${cls}`} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{body}</svg>;
const Done = () => svg("is-done", <path d="m5 12.5 4.5 4.5L19 7.5" />);
const Failed = () => svg("is-failed", <path d="m6.5 6.5 11 11M17.5 6.5l-11 11" />);
const Running = () => svg("is-running", <path d="M21 12a9 9 0 1 1-6.2-8.56" />);
const Mark = ({ state }: { state: StepView["state"] }) => (state === "running" ? <Running /> : state === "failed" ? <Failed /> : <Done />);
const Chevron = ({ open }: { open: boolean }) => svg(`step-chevron${open ? " is-open" : ""}`, <path d="m6 9 6 6 6-6" />);

/** prompt-kit's TextShimmer: the live status word with a light passing over it. */
export const Shimmer = ({ children }: { children: ComponentChildren }) => <span class="step-shimmer">{children}</span>;

/** How a step ended and how long it took: a failed one says so in words, since its mark has no colour of its own. */
const ended = (failed: boolean, ms: number | undefined) => [failed ? REASON_WORD.failed : null, ms === undefined ? null : stepTook(ms)].filter(Boolean).join(SEP);

/** One step as a plain line: what it was and what it was given, then how it ended. */
function StepLine({ step, name }: { step: StepView; name: string }) {
  const end = ended(step.state === "failed", step.ms);
  return (
    <>
      <span class="step-words one-line"><span class="step-name">{name}</span>{step.preview ? <>{SEP}<span class="step-input">{step.preview}</span></> : null}</span>
      {end ? <span class="steps-time">{end}</span> : null}
    </>
  );
}

/** The rule or approval behind an opened call, in the core's words. */
function StepRule({ decision }: { decision: number }) {
  const { store } = useApp(), [result, setResult] = useState<ReadResult<CallDecision>>();
  useEffect(() => {
    let active = true;
    void store.source.callDecision(decision).then((read) => { if (active) setResult(read); });
    return () => { active = false; };
  }, [store, decision]);
  const words = () => {
    if (!result) return W.loading;
    if (result.kind !== "data") return result.kind === "missing" ? W.notFound : W.readFailed();
    const { kind, guard, label } = result.data;
    const ran = !guard && (kind === "allowed" || kind === "kept");
    return `${ran ? W.callRan : W.callHeld}${SEP}${guard ?? label ?? W.ruleUnnamed}`;
  };
  return <div class="step-rule" data-testid="step-rule" role="status">{words()}</div>;
}

/** One step of the open list. A call with a decision is a row that opens to its rule. */
function Step({ step, name, alone }: { step: StepView; name: string; alone: boolean }) {
  const [open, setOpen] = useState(alone), line = <><Mark state={step.state} /><StepLine step={step} name={name} /></>;
  return (
    <li class={`step is-${step.state}`}>
      {step.decision === undefined || alone ? <div class="steps-row">{line}</div> : (
        <button type="button" class="steps-row" aria-expanded={open} onClick={() => setOpen(!open)}>{line}<Chevron open={open} /></button>
      )}
      {step.decision !== undefined && open ? <StepRule key={step.decision} decision={step.decision} /> : null}
      {step.found ? (
        <ul class="step-found" data-testid="step-found">
          {step.found.map((p) => <li key={p.url} class="one-line" title={p.url}>{p.title ? `${site(p.url)} · ${p.title}` : address(p.url)}</li>)}
        </ul>
      ) : null}
    </li>
  );
}

/**
 * The steps before a reply: a summary row (what, total time) at the turn's left edge that opens to one row per step,
 * each with its mark, name, input and time. While a step runs, the row says what is going on and how far along it is.
 */
export function ToolSteps({ steps }: { steps: readonly StepView[] }) {
  const running = [...steps].reverse().find((s) => s.state === "running"), [opened, setOpened] = useState<boolean | null>(null);
  const open = opened ?? running !== undefined, failed = steps.some((s) => s.state === "failed");
  const took = steps.reduce((sum, s) => sum + (s.ms ?? 0), 0), done = steps.filter((s) => s.state !== "running").length;
  // A step that found pages or has a decision opens to it, so even one step alone is a row that opens.
  if (steps.length === 1 && !running && !steps[0].found && steps[0].decision === undefined) {
    const [one] = steps;
    return (
      <div class="steps is-one" data-testid="tool-steps">
        <div class="steps-row"><Mark state={one.state} /><StepLine step={one} name={doneStep(one)} /></div>
      </div>
    );
  }
  return (
    <div class={`steps${open ? " is-open" : ""}`} data-testid="tool-steps">
      <button type="button" class="steps-row" aria-expanded={open} onClick={() => setOpened(!open)}>
        {running ? <Running /> : failed ? <Failed /> : <Done />}
        {running ? <Shimmer>{doingStep(running.step, running.name)}</Shimmer> : <span class="steps-title">{doneStep(steps[0])}{steps.length > 1 ? ` ${W.more(steps.length - 1)}` : ""}</span>}
        <span class="steps-time">{running ? `${done}/${steps.length}` : ended(failed, took)}</span>
        <Chevron open={open} />
      </button>
      {open ? (
        <ol class="steps-list">
          {steps.map((s) => <Step key={s.call} step={s} name={doneStep(s)} alone={steps.length === 1} />)}
        </ol>
      ) : null}
    </div>
  );
}
