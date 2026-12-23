import { CreateStartUpPageContainer, RebuildPageContainer, TextContainerUpgrade, type EvenAppBridge, type EvenHubEvent } from "@evenrealities/even_hub_sdk";
import { cut } from "./conversation";
import { containers, type LensBridge } from "./lens";

declare global {
  interface Window {
    /** The SDK's entry for what the phone app pushes: a message or its JSON. */
    _listenEvenAppMessage(message: unknown): void;
  }
}

export type InputBridge = LensBridge & Pick<EvenAppBridge, "textContainerUpgrade">;

const SURFACES = ["text", "list"] as const, GESTURES = ["press", "double press", "swipe up", "swipe down"] as const;
const STEPS = SURFACES.flatMap((surface) => GESTURES.map((gesture) => ({ surface, gesture, name: `${surface} | ${gesture}` })));
type Step = (typeof STEPS)[number];

interface Seen { readonly step: Step | null; readonly order: number; readonly ms: number; readonly kind: string; readonly name: string; readonly type: string; readonly index: string; readonly raw: string; }

const ITEMS = ["Item 1", "Item 2", "Item 3"], LENS_ROWS = 5;
const HEAD = "| Container | Gesture | Order | Time (ms) | Event kind | Event container | Raw type | Index | Raw event |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |";

/** The raw payload's field, which the host names `eventType` or `Event_Type`; "-" when it sent none. */
function field(raw: Record<string, unknown>, name: string): string {
  const sent = Object.entries(raw).find(([key]) => key.replaceAll("_", "").toLowerCase() === name.toLowerCase());
  return sent ? String(sent[1]) : "-";
}

/** The event in the phone app's message, or the whole message when it has another form. */
function eventIn(message: unknown) {
  const sent = typeof message === "string" ? JSON.parse(message) : message;
  return sent?.data ?? sent;
}

/** The kind as the phone app named it, in either form the SDK reads: `{ type, jsonData }` or `[type, jsonData]`. */
const kindOf = (sent: ReturnType<typeof eventIn>) => String((Array.isArray(sent) ? sent[0] : sent?.type) ?? "-");
const rowOf = (seen: Seen) => `| ${seen.step?.name ?? "- | -"} | ${seen.order} | ${seen.ms} | ${seen.kind} | ${seen.name} | ${seen.type} | ${seen.index} | \`${seen.raw}\` |`;

/** Shows and records each input event before the client reads it. The steps are chosen on the phone: a gesture under test cannot steer its own test. */
export class InputCheck {
  private step: Step | null = null;
  private readonly tried = new Set<Step>();
  private readonly seen: Seen[] = [];
  private pushed: unknown;
  private drawing: Promise<unknown> = Promise.resolve();
  private readonly note = Object.assign(document.createElement("p"), { role: "status" });
  private readonly record = Object.assign(document.createElement("textarea"), { readOnly: true, rows: 24, cols: 80 });
  constructor(private readonly bridge: InputBridge, private readonly root: HTMLElement, private readonly now: () => number = () => Math.round(performance.now())) {}

  start(): void {
    const buttons = STEPS.map((step) => {
      const button = Object.assign(document.createElement("button"), { type: "button", textContent: step.name });
      button.addEventListener("click", () => {
        for (const other of buttons) other.setAttribute("aria-pressed", String(other === button));
        this.choose(step);
      });
      return button;
    });
    this.record.setAttribute("aria-label", "Record");
    this.record.addEventListener("focus", () => this.record.select());
    this.root.replaceChildren(...buttons, this.note, this.record);
    // The SDK drops the name of a kind it does not know. It passes an event on before its entry returns, so `keep` reads the message of its own event.
    const listen = window._listenEvenAppMessage;
    window._listenEvenAppMessage = (message) => {
      this.pushed = message;
      listen(message);
    };
    this.bridge.onEvenHubEvent((event) => this.keep(event));
    this.sendPage(async () => (await this.bridge.createStartUpPageContainer(new CreateStartUpPageContainer(this.page()))) === 0);
    this.write();
  }

  private choose(step: Step): void {
    const moved = step.surface !== (this.step?.surface ?? "text");
    this.step = step;
    this.tried.add(step);
    if (moved) this.sendPage(() => this.bridge.rebuildPageContainer(new RebuildPageContainer(this.page())));
    else this.update();
    this.write();
  }

  private keep(event: EvenHubEvent): void {
    const raw = event.jsonData ?? {}, sent = eventIn(this.pushed);
    this.seen.push({ step: this.step, order: this.seen.length + 1, ms: this.now(), kind: kindOf(sent), name: field(raw, "containerName"), type: field(raw, "eventType"), index: field(raw, "currentSelectItemIndex"), raw: JSON.stringify(sent) });
    this.update();
    this.write();
  }

  // A rebuild puts a list's highlight back on its first row, so an event changes only the text.
  private update(): void {
    this.send(() => this.bridge.textContainerUpgrade(new TextContainerUpgrade({ containerID: 1, containerName: "talk", content: this.text() })));
  }

  private send(draw: () => Promise<boolean>): void {
    this.drawing = this.drawing.then(draw).catch(() => false).then((drawn) => {
      if (!drawn) this.note.textContent = "The glasses refused the last page. Restart the check before you record anything more.";
    });
  }

  // Only a page the glasses accept ends the warning: a new text also reaches the page that stayed when they refused one.
  private sendPage(draw: () => Promise<boolean>): void {
    this.send(async () => {
      const drawn = await draw();
      if (drawn) this.note.textContent = "";
      return drawn;
    });
  }

  private page() {
    return containers({ text: this.text(), options: this.step?.surface === "list" ? ITEMS : null });
  }

  private text(): string {
    const lines = this.seen.slice(1 - LENS_ROWS).reverse().map((seen) => `#${seen.order} ${seen.ms} ${seen.kind} ${seen.name} type ${seen.type} index ${seen.index}`);
    return cut([this.step?.name ?? "Choose a step on the phone", ...lines].join("\n"), LENS_ROWS);
  }

  private write(): void {
    const rows = STEPS.flatMap((step) => {
      const seen = this.seen.filter((one) => one.step === step);
      return seen.length ? seen.map(rowOf) : [`| ${step.name} | ${this.tried.has(step) ? "no event" : "not run"} | | | | | | |`];
    });
    this.record.value = [HEAD, ...this.seen.filter((one) => one.step === null).map(rowOf), ...rows].join("\n");
  }
}
