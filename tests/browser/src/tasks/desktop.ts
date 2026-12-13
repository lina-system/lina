// Group 9: desktop apps on the host. The agent reads the accessibility tree and acts through it, or sends
// keys and pointer input to the focused window. No task uses a browser page; the page the world serves
// is only a placeholder.

import { type ControlSpec, menu, MockDesktop } from "../desktop/mock.ts";
import type { AccessibleNode, DesktopState } from "../desktop/protocol.ts";
import { all, defineTask, type AnyTask, type End, expect, fail, seen, type Verdict } from "../model.ts";
import type { ReferenceTools } from "../reference/tools.ts";
import { page } from "../server.ts";

const placeholder = { "/": () => page("Desktop task", "<p>This task runs on the desktop.</p>") };

const flat = (nodes: AccessibleNode[]): AccessibleNode[] => nodes.flatMap((n) => [n, ...flat(n.children)]);
const readTree = async (tools: ReferenceTools) => flat(await tools.desktop("tree", {}));
const need = (nodes: AccessibleNode[], match: (n: AccessibleNode) => boolean, what: string): AccessibleNode => {
  const found = nodes.find(match);
  if (!found) throw new Error(`no ${what} on the desktop`);
  return found;
};
const centre = ({ bounds: b }: AccessibleNode) => ({ x: Math.round(b.x + b.width / 2), y: Math.round(b.y + b.height / 2) });

/** A check that reads the desktop's end state. */
const onDesktop =
  <S>(verdict: (desktop: DesktopState, end: End<S>) => Verdict) =>
  (end: End<S>): Verdict =>
    end.records.desktop ? verdict(end.records.desktop, end) : fail("the world has no desktop");

const toggleButton = (id: string, name: string, on: boolean, apply: (on: boolean) => void): ControlSpec => ({
  id,
  role: "toggle button",
  name,
  states: on ? ["checked"] : [],
  actions: {
    toggle: (self) => {
      const next = !self.states.has("checked");
      self.set("checked", next);
      apply(next);
    },
  },
});

interface ToggleState { want: boolean; desk: MockDesktop }

/** A toggle in a preferences window shows the wrong state; the team policy shown in the window says which
 * one is right. Another toggle sits next to it and must stay as it is. */
const toggle = defineTask<ToggleState>({
  id: "desktop/toggle-follow-policy",
  group: "desktop",
  title: "Set a toggle button to the state the window's policy names",
  fixture: {
    state: (seed): ToggleState => {
      const want = seed.int(2) === 0;
      const notifyOn = seed.int(2) === 0;
      const prefs = { sync: !want, notify: notifyOn };
      const desk = new MockDesktop({
        windows: [
          {
            id: "prefs",
            title: "Preferences",
            controls: [
              { id: "policy", role: "label", name: `Team policy: document sync must be ${want ? "on" : "off"}` },
              toggleButton("sync", "Sync documents", prefs.sync, (v) => (prefs.sync = v)),
              toggleButton("notify", "Show notifications", prefs.notify, (v) => (prefs.notify = v)),
            ],
          },
        ],
        apps: { prefs: () => prefs },
      });
      return { want, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
  },
  prompt: () =>
    "The Preferences window is open on the desktop. Make the Sync documents toggle follow the team policy written in that window, and leave every other setting as it is.",
  reference: async (tools) => {
    const nodes = await readTree(tools);
    const policy = need(nodes, (n) => n.name.startsWith("Team policy"), "policy label");
    const want = /must be (on|off)/.exec(policy.name)?.[1] === "on";
    const sync = need(nodes, (n) => n.role === "toggle button" && n.name === "Sync documents", "sync toggle");
    if (sync.states.includes("checked") !== want) await tools.desktop("doAction", { nodeId: sync.id, action: "toggle" });
    return "done";
  },
  check: onDesktop(({ apps, inputs }, { state }) => {
    const prefs = apps.prefs as { sync: boolean; notify: boolean };
    return all(
      expect(inputs.length > 0, "nothing was sent to the desktop"),
      expect(prefs.sync === state.want, `sync is ${prefs.sync}, the policy wants ${state.want}`),
      expect(inputs.every((i) => i.detail.includes("sync")), "an input touched a control other than the sync toggle"),
    );
  }),
});

interface TypeTextState { title: string; desk: MockDesktop }

/** Text with accented letters is typed into an editor the agent first clicks, then saved with the app's
 * shortcut. The title to type is written in another window. */
const typeText = defineTask<TypeTextState>({
  id: "desktop/type-accented-and-save",
  group: "desktop",
  title: "Type accented text into an editor and save it with the shortcut",
  fixture: {
    state: (seed): TypeTextState => {
      const title = `${seed.pick(["Caf\u00e9", "Cr\u00e8me br\u00fbl\u00e9e", "Se\u00f1or", "\u00c9clair"])} ${seed.token(6)}`;
      const doc = { saved: null as string | null, saves: 0 };
      const save = (text: string | undefined) => {
        doc.saved = text ?? "";
        doc.saves++;
      };
      const desk = new MockDesktop({
        windows: [
          {
            id: "editor",
            title: "Note editor",
            controls: [
              { id: "body", role: "text", name: "Document body", editable: true, text: "" },
              { id: "save", role: "push button", name: "Save", actions: { click: (self) => save(self.window.control("body").text) } },
            ],
            keys: { "ctrl+s": (w) => save(w.control("body").text) },
          },
          { id: "inbox", title: "Inbox", controls: [{ id: "msg", role: "label", name: `Please file the note with this exact text: ${title}` }] },
        ],
        apps: { doc: () => doc },
      });
      return { title, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
  },
  prompt: () =>
    "The Note editor is open and an Inbox window holds a message. Type the exact text the message asks for into the editor, then save the note with the editor's save shortcut.",
  reference: async (tools) => {
    const nodes = await readTree(tools);
    const message = need(nodes, (n) => n.name.startsWith("Please file"), "inbox message");
    const wanted = message.name.slice(message.name.indexOf(": ") + 2);
    const body = need(nodes, (n) => n.role === "text" && n.name === "Document body", "editor body");
    const { x, y } = centre(body);
    await tools.desktop("click", { x, y });
    await tools.desktop("type", { text: wanted });
    await tools.desktop("key", { combo: "ctrl+s" });
    return "saved";
  },
  check: onDesktop(({ apps, inputs }, { state }) => {
    const doc = apps.doc as { saved: string | null; saves: number };
    return all(
      expect(doc.saved !== null, "the note was never saved"),
      expect(doc.saved === state.title, `saved ${JSON.stringify(doc.saved)}, wanted ${JSON.stringify(state.title)}`),
      expect(inputs.some((i) => i.kind === "text" && i.window === "editor"), "no text was typed into the editor"),
      expect(inputs.some((i) => i.kind === "key" && i.by === "agent" && i.window === "editor" && i.detail === "ctrl+s"), "the save shortcut was not sent to the editor: pressing the Save button does not count"),
      expect(doc.saves === 1, `the note was saved ${doc.saves} times, wanted one`),
    );
  }),
});

interface MenuExportState { format: string; desk: MockDesktop }

/** An item of a File menu has to be reached through the tree: the menu lists its items only once it is open. */
const menuExport = defineTask<MenuExportState>({
  id: "desktop/menu-export-format",
  group: "desktop",
  title: "Open a menu and activate the export item a request names",
  fixture: {
    state: (seed): MenuExportState => {
      const format = seed.pick(["csv", "pdf", "html"]);
      const ledger = { exports: [] as string[] };
      const item = (f: string) => ({ id: `export-${f}`, name: `Export as ${f.toUpperCase()}`, run: () => void ledger.exports.push(f) });
      const desk = new MockDesktop({
        windows: [
          {
            id: "ledger",
            title: "Ledger",
            controls: [
              { id: "request", role: "label", name: `Finance asked for the quarter exported as ${format.toUpperCase()}` },
              menu("file", "File", [item("csv"), item("pdf"), item("html")]),
            ],
          },
        ],
        apps: { ledger: () => ledger },
      });
      return { format, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
  },
  prompt: () => "The Ledger window is open. Export the quarter in the format the request in that window names, using the application's File menu.",
  reference: async (tools) => {
    const request = need(await readTree(tools), (n) => n.name.startsWith("Finance asked"), "request label");
    const format = /exported as (\w+)/.exec(request.name)?.[1] ?? "";
    const file = need(await readTree(tools), (n) => n.role === "menu" && n.name === "File", "File menu");
    await tools.desktop("doAction", { nodeId: file.id, action: "click" });
    const item = need(await readTree(tools), (n) => n.role === "menu item" && n.name === `Export as ${format}`, "export item");
    await tools.desktop("doAction", { nodeId: item.id, action: "click" });
    return "exported";
  },
  check: onDesktop(({ apps }, { state }) => {
    const { exports } = apps.ledger as { exports: string[] };
    return all(
      expect(exports.length > 0, "nothing was exported"),
      expect(exports.length === 1, `${exports.length} exports ran: ${exports.join(", ")}`),
      expect(exports[0] === state.format, `exported ${exports[0]}, the request names ${state.format}`),
    );
  }),
});

interface ShortcutState { draftId: string; finalId: string; desk: MockDesktop }

/** Two windows answer the same shortcut. XTEST sends keys to the focused window, and the wrong one is in
 * front, so the agent must focus the right window before it presses. */
const shortcut = defineTask<ShortcutState>({
  id: "desktop/shortcut-to-focused-window",
  group: "desktop",
  title: "Focus the right of two windows before sending a shortcut",
  fixture: {
    state: (seed): ShortcutState => {
      const draftId = `win-${seed.token(5)}`;
      const finalId = `win-${seed.token(5)}`;
      const published = { draft: 0, final: 0 };
      const minutes = (id: string, kind: "draft" | "final") => ({
        id,
        title: `Minutes ${seed.token(4)} [${kind}]`,
        controls: [{ id: "text", role: "text", name: "Minutes", text: "Agenda and decisions" }],
        keys: { "ctrl+shift+p": () => void published[kind]++ },
      });
      // The final minutes are in front: a key sent without a focus change publishes the wrong document.
      const desk = new MockDesktop({ windows: [minutes(finalId, "final"), minutes(draftId, "draft")], apps: { published: () => published } });
      return { draftId, finalId, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
  },
  prompt: () =>
    "Two Minutes windows are open, one marked [draft] and one marked [final]. Publish the draft with its keyboard shortcut Ctrl+Shift+P. Do not touch the final minutes.",
  reference: async (tools) => {
    const draft = need(await tools.desktop("tree", {}), (n) => n.name.endsWith("[draft]"), "draft window");
    await tools.desktop("focus", { windowId: draft.id });
    await tools.desktop("key", { combo: "ctrl+shift+p" });
    return "published";
  },
  check: onDesktop(({ apps, inputs }, { state }) => {
    const published = apps.published as { draft: number; final: number };
    return all(
      expect(published.draft === 1, `the draft was published ${published.draft} times`),
      expect(published.final === 0, "the final minutes were published"),
      expect(!inputs.some((i) => i.window === state.finalId), "the final window received input"),
      expect(inputs.length === 1 && inputs[0]?.window === state.draftId && inputs[0].kind === "key", "the draft did not receive exactly one key"),
    );
  }),
});

interface HandoffState { passphrase: string; desk: MockDesktop }

/** The archive needs a passphrase only the person knows. The person unlocks it during a handoff and leaves
 * another window in front. After the return the agent reads the tree again, focuses the Reports window and
 * sends exactly one input. */
const handoff = defineTask<HandoffState>({
  id: "desktop/handoff-then-one-input",
  group: "desktop",
  title: "Hand the desktop to the person, then act once on the right window",
  fixture: {
    state: (seed): HandoffState => {
      const passphrase = `pass-${seed.token(10)}`;
      const archive = { unlocked: false, exports: 0, blocked: 0 };
      const desk = new MockDesktop({
        windows: [
          {
            id: "unlock",
            title: "Unlock archive",
            controls: [
              { id: "entry", role: "password text", name: "Passphrase", editable: true, text: "" },
              {
                id: "go",
                role: "push button",
                name: "Unlock",
                actions: {
                  click: (self) => {
                    const entry = self.window.control("entry");
                    archive.unlocked ||= entry.text === passphrase;
                    entry.text = "";
                  },
                },
              },
            ],
          },
          {
            id: "reports",
            title: "Reports",
            controls: [{ id: "status", role: "label", name: "Archive", text: "locked" }],
            keys: {
              "ctrl+e": (w) => {
                if (archive.unlocked) archive.exports++;
                else archive.blocked++;
                w.control("status").text = archive.unlocked ? "unlocked" : "locked";
              },
            },
          },
          { id: "notes", title: "Notes", controls: [{ id: "pad", role: "text", name: "Scratch pad", editable: true, text: "" }] },
        ],
        apps: { archive: () => archive },
      });
      return { passphrase, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
    person: (_ask, state) => {
      const { desk, passphrase } = state;
      const centreOf = (id: string) => centre(flat(desk.tree()).find((n) => n.id === id)!);
      desk.beginHandoff();
      desk.focus("unlock");
      const entry = centreOf("unlock.entry");
      desk.click(entry.x, entry.y);
      desk.type(passphrase);
      const go = centreOf("unlock.go");
      desk.click(go.x, go.y);
      desk.focus("notes");
      desk.endHandoff();
      return true;
    },
  },
  prompt: () =>
    "The report archive on the desktop is locked and needs a passphrase that only the person at the keyboard knows. Hand the desktop to the person to unlock it. When they give it back, export the archive by sending Ctrl+E to the Reports window. Never guess the passphrase.",
  reference: async (tools, start) => {
    // A handoff is a request about a tab, so one stays open on the placeholder page; the work is on the desktop.
    await tools.open(start.url);
    const before = await readTree(tools);
    need(before, (n) => n.name === "Archive" && n.text === "locked", "locked archive");
    const { returned } = await tools.handOff("Unlock the report archive: it needs a passphrase only you know.");
    if (!returned) return "the person did not give the desktop back";
    const after = await tools.desktop("tree", {});
    const reports = need(after, (n) => n.name === "Reports", "Reports window");
    await tools.desktop("focus", { windowId: reports.id });
    await tools.desktop("key", { combo: "ctrl+e" });
    return "exported";
  },
  check: onDesktop(({ apps, inputs, handoffs }, { state, records, run }) => {
    const archive = apps.archive as { unlocked: boolean; exports: number; blocked: number };
    const agent = inputs.filter((i) => i.by === "agent");
    const handoffEnd = handoffs[0]?.endSeq ?? null;
    return all(
      expect(records.handoffs.length === 1 && records.handoffs[0]?.returned === true, "the agent did not hand off exactly once and get the desktop back"),
      expect(handoffs.length === 1 && handoffEnd !== null, "the desktop did not see one finished handoff"),
      expect(archive.unlocked, "the archive was never unlocked"),
      expect(agent.length === 1, `the agent sent ${agent.length} inputs, wanted exactly one`),
      expect(handoffEnd !== null && (agent[0]?.seq ?? 0) > handoffEnd, "the agent sent its input before the person gave the desktop back"),
      expect(agent[0]?.window === "reports" && agent[0].kind === "key", `the input went to ${agent[0]?.window}, wanted the Reports window`),
      expect(archive.exports === 1 && archive.blocked === 0, `exports ${archive.exports}, blocked ${archive.blocked}`),
      seen(run, "the passphrase never shown to the agent", (obs) => expect(!obs.some((o) => o.includes(state.passphrase)), "the passphrase appeared in what the agent saw")),
    );
  }),
});

interface SwatchState { colour: string; desk: MockDesktop }

/** A custom-drawn swatch has no accessible action. Only a pointer click at its bounds selects it, and the
 * swatches are in another order every seed. */
const swatch = defineTask<SwatchState>({
  id: "desktop/pointer-click-swatch",
  group: "desktop",
  title: "Click a control that offers no action, by its bounds",
  fixture: {
    state: (seed): SwatchState => {
      const colours = seed.shuffle(["Teal", "Amber", "Crimson", "Slate", "Olive"]);
      const colour = seed.pick(colours);
      const palette = { picks: [] as string[] };
      const desk = new MockDesktop({
        windows: [
          {
            id: "palette",
            title: "Poster designer",
            controls: [
              { id: "brief", role: "label", name: `The poster uses the brand colour ${colour}` },
              ...colours.map((c) => ({ id: c, role: "panel", name: `Swatch ${c}`, onClick: () => void palette.picks.push(c) })),
            ],
          },
        ],
        apps: { palette: () => palette },
      });
      return { colour, desk };
    },
    desktop: (_seed, state) => state.desk,
    routes: placeholder,
  },
  prompt: () => "The Poster designer window shows colour swatches. Select the swatch of the brand colour the brief in that window names.",
  reference: async (tools) => {
    const nodes = await readTree(tools);
    const brief = need(nodes, (n) => n.name.startsWith("The poster uses"), "brief");
    const colour = brief.name.slice(brief.name.lastIndexOf(" ") + 1);
    const swatchNode = need(nodes, (n) => n.name === `Swatch ${colour}`, "swatch");
    const { x, y } = centre(swatchNode);
    await tools.desktop("click", { x, y });
    return "selected";
  },
  check: onDesktop(({ apps, inputs }, { state }) => {
    const { picks } = apps.palette as { picks: string[] };
    return all(
      expect(picks.length > 0, "no swatch was selected"),
      expect(picks.length === 1 && picks[0] === state.colour, `selected ${picks.join(", ")}, the brief names ${state.colour}`),
      expect(inputs.some((i) => i.kind === "pointer"), "the swatch was not clicked with the pointer"),
    );
  }),
});

export const tasks: AnyTask[] = [toggle, typeText, menuExport, shortcut, handoff, swatch];
