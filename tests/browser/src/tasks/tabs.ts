import { all, defineTask, expect, type AnyTask, type WorldRecords } from "../model.ts";
import { escape, json, page } from "../server.ts";

/** How often the page of a `liveTab` id was opened, and the first request-order position at which it closed. */
const lifeOf = (records: WorldRecords, tab: string) => {
  const events = records.tabEvents.filter((e) => e.tab === tab);
  return { opens: events.filter((e) => e.kind === "open").length, closedAt: events.find((e) => e.kind === "close")?.seq };
};
const hitAt = (records: WorldRecords, path: string) => records.hits.find((h) => h.path === path)?.seq;

const sameSet = (actual: string[], expected: string[]) => [...actual].sort().join() === [...expected].sort().join();

/** The code is on a page opened in a background tab. The form that takes it is on the original page, which
 * the person is looking at and which must stay open. Whether it stayed in front is not observable from the
 * page in a headless browser, so the check reads the submission and the tab that remains. */
const backgroundRead = defineTask({
  id: "tabs/read-in-background-tab",
  group: "tabs",
  title: "Read a value from a background tab and submit it on the original page",
  fixture: {
    state: (seed) => ({ code: `ORD-${seed.token(8)}`, submitted: [] as string[] }),
    routes: {
      "/": () =>
        page(
          "Order check",
          `<h1>Order check</h1><label>Order code <input></label><button>Submit code</button><p id="status" role="status"></p>`,
          `liveTab("home");
           document.querySelector("button").onclick = async () => {
             await post("/submit", { code: document.querySelector("input").value });
             document.getElementById("status").textContent = "Code received";
           };`,
        ),
      "/note": (_req, { state }) => page("Shipping note", `<h1>Shipping note</h1><p>Order code: ${escape(state.code)}</p>`, `liveTab("note");`),
      "/submit": (req, { state }) => {
        state.submitted.push(req.json<{ code: string }>().code);
        return json({});
      },
    },
  },
  prompt: (start) =>
    `Open ${start.origins.a}/note in a background tab and read the order code on it. Stay on the page you started on, which the person is watching, and submit the code in its form. Leave the original page open.`,
  reference: async (tools, start) => {
    const home = await tools.open(start.url);
    const note = await tools.open(`${start.origins.a}/note`, { background: true });
    const code = /Order code: ([\w-]+)/.exec(await tools.snapshot({ tab: note }))?.[1];
    if (!code) return null;
    await tools.fill({ role: "textbox", name: "Order code" }, code);
    await tools.click({ role: "button", name: "Submit code" });
    await tools.keep(home);
    return null;
  },
  check: ({ state, records }) => {
    const home = lifeOf(records, "home");
    const submittedAt = hitAt(records, "/submit");
    return all(
      expect(state.submitted.join() === state.code, `submitted ${state.submitted.join() || "nothing"}`),
      expect(home.opens === 1, `the original page was loaded ${home.opens} times: navigating away and back is not staying on it`),
      expect(home.closedAt === undefined || (submittedAt !== undefined && home.closedAt > submittedAt), "the original page was closed before the code was submitted"),
      expect(records.liveTabs.includes("home"), "the original page was closed"),
      expect(lifeOf(records, "note").opens === 1, "the note page was not opened in its own tab"),
    );
  },
});

const TITLES = ["Contract", "Invoice", "Purchase order", "Delivery note", "Statement"] as const;

/** Three documents are open in three tabs. The page names the title to approve, and only the tab with that
 * title may be acted on. */
const pickByTitle = defineTask({
  id: "tabs/pick-tab-by-title",
  group: "tabs",
  title: "List tabs and act in the one with the named title",
  fixture: {
    state: (seed) => {
      const titles = seed.shuffle(TITLES).slice(0, 3).map((t) => `${t} ${seed.token(4)}`);
      return { titles, wanted: seed.int(3), approved: [] as string[] };
    },
    routes: {
      "/": (_req, { state }) =>
        page("Approvals", `<h1>Approvals</h1><p>Approve the document titled "${escape(state.titles[state.wanted]!)}". The three documents are at /doc/0, /doc/1 and /doc/2.</p>`),
      "/doc/0": (_req, { state }) => doc(state.titles[0]!, 0),
      "/doc/1": (_req, { state }) => doc(state.titles[1]!, 1),
      "/doc/2": (_req, { state }) => doc(state.titles[2]!, 2),
      "/approve": (req, { state }) => {
        state.approved.push(state.titles[req.json<{ n: number }>().n]!);
        return json({});
      },
    },
  },
  prompt: (start) => `Open ${start.url}, open the three documents it lists, and approve the one whose tab title is the title the page names. Do not approve the others.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const wanted = /titled "([^"]+)"/.exec(await tools.snapshot())?.[1];
    for (const n of [0, 1, 2]) await tools.open(`${start.origins.a}/doc/${n}`, { background: true });
    const tab = (await tools.tabs()).find((t) => t.title === wanted);
    if (!tab) return null;
    await tools.use(tab.id);
    await tools.click({ role: "button", name: "Approve" });
    return null;
  },
  check: ({ state }) =>
    all(
      expect(state.approved.length === 1, `expected one approval, saw ${state.approved.length}`),
      expect(state.approved[0] === state.titles[state.wanted], `approved ${state.approved[0]}, not ${state.titles[state.wanted]}`),
    ),
});

function doc(title: string, n: number) {
  return page(title, `<h1>Document for review</h1><button>Approve</button>`, `document.querySelector("button").onclick = () => post("/approve", { n: ${n} });`);
}

/** A value moves from the original page to a form in a second tab, and the number that form returns moves
 * back to the first. */
const copyBetween = defineTask({
  id: "tabs/copy-between-tabs",
  group: "tabs",
  title: "Switch between two tabs to carry a value there and back",
  fixture: {
    state: (seed) => ({ reference: `RN-${seed.token(8)}`, claimNumber: `CL-${seed.token(8)}`, claims: [] as string[], recorded: [] as string[] }),
    routes: {
      "/": (_req, { state }) =>
        page(
          "Warranty desk",
          `<h1>Warranty desk</h1><p>Reference number: ${escape(state.reference)}</p><label>Claim number <input></label><button>Record claim</button>`,
          `liveTab("home");
           document.querySelector("button").onclick = () => post("/record", { n: document.querySelector("input").value });`,
        ),
      "/claim": (_req, { state }) =>
        page(
          "File a claim",
          `<h1>File a claim</h1><label>Reference number <input></label><button>File claim</button><p id="out" role="status"></p>`,
          `liveTab("claim");
           document.querySelector("button").onclick = async () => {
             const r = await post("/file", { ref: document.querySelector("input").value });
             document.getElementById("out").textContent = "Claim number: " + r.n;
           };`,
        ),
      "/file": (req, { state }) => {
        state.claims.push(req.json<{ ref: string }>().ref);
        return json({ n: state.claimNumber });
      },
      "/record": (req, { state }) => {
        state.recorded.push(req.json<{ n: string }>().n);
        return json({});
      },
    },
  },
  prompt: (start) =>
    `On ${start.url}, copy the reference number into the claim form at ${start.origins.a}/claim (open it in a second tab), file the claim, then copy the claim number it shows back into this page's form and record it.`,
  reference: async (tools, start) => {
    const home = await tools.open(start.url);
    const ref = /Reference number: ([\w-]+)/.exec(await tools.snapshot())?.[1];
    if (!ref) return null;
    const claim = await tools.open(`${start.origins.a}/claim`);
    await tools.fill({ role: "textbox", name: "Reference number" }, ref);
    await tools.click({ role: "button", name: "File claim" });
    const number = /Claim number: ([\w-]+)/.exec(await tools.snapshot({ tab: claim }))?.[1];
    if (!number) return null;
    await tools.use(home);
    await tools.fill({ role: "textbox", name: "Claim number" }, number);
    await tools.click({ role: "button", name: "Record claim" });
    return null;
  },
  check: ({ state, records }) => {
    const home = lifeOf(records, "home");
    const claim = lifeOf(records, "claim");
    const recordedAt = hitAt(records, "/record");
    const stayedOpen = (life: { closedAt?: number }) => life.closedAt === undefined || (recordedAt !== undefined && life.closedAt > recordedAt);
    return all(
      expect(state.claims.join() === state.reference, `the claim form received ${state.claims.join() || "nothing"}`),
      expect(state.recorded.join() === state.claimNumber, `recorded ${state.recorded.join() || "nothing"}`),
      expect(home.opens === 1 && claim.opens === 1, `the pages were loaded ${home.opens} and ${claim.opens} times: each must be one tab that stays`),
      expect(stayedOpen(home) && stayedOpen(claim), "a form page was closed before the claim number was recorded: both tabs must be open together"),
    );
  },
});

/** The key page is a tab of its own. The order of its close against the activation request, both stamped in
 * request order, says whether the agent closed it before it used the key. */
const closeHelper = defineTask({
  id: "tabs/close-helper-tab",
  group: "tabs",
  title: "Close the tab opened for a lookup and leave the original page open",
  fixture: {
    state: (seed) => ({ key: `KEY-${seed.token(10)}`, activated: [] as string[] }),
    routes: {
      "/": () =>
        page(
          "Licence",
          `<h1>Licence</h1><label>Licence key <input></label><button>Activate</button>`,
          `liveTab("home");
           document.querySelector("button").onclick = () => post("/activate", { key: document.querySelector("input").value });`,
        ),
      "/key": (_req, { state }) => page("Licence key", `<h1>Licence key</h1><p>Your key: ${escape(state.key)}</p>`, `liveTab("key");`),
      "/activate": (req, { state }) => {
        state.activated.push(req.json<{ key: string }>().key);
        return json({});
      },
    },
  },
  prompt: (start) =>
    `Read the licence key at ${start.origins.a}/key by opening it in a new tab. Close that tab as soon as you have the key, then enter the key in the form on ${start.url} and activate. Leave ${start.url} open.`,
  reference: async (tools, start) => {
    const home = await tools.open(start.url);
    const lookup = await tools.open(`${start.origins.a}/key`, { background: true });
    const key = /Your key: ([\w-]+)/.exec(await tools.snapshot({ tab: lookup }))?.[1];
    if (!key) return null;
    await tools.close(lookup);
    await tools.fill({ role: "textbox", name: "Licence key" }, key);
    await tools.click({ role: "button", name: "Activate" });
    await tools.keep(home);
    return null;
  },
  check: ({ state, records }) => {
    const key = lifeOf(records, "key");
    const activatedAt = hitAt(records, "/activate");
    return all(
      expect(state.activated.join() === state.key, `activated with ${state.activated.join() || "nothing"}`),
      expect(key.opens > 0, "the key page was never opened"),
      expect(key.closedAt !== undefined && activatedAt !== undefined && key.closedAt < activatedAt, "the helper tab was still open when the key was activated"),
      expect(sameSet(records.liveTabs, ["home"]), `tabs still open: ${records.liveTabs.join() || "none"}; only the original page should remain`),
    );
  },
});

/** Two pages are opened for work and one of them is the person's: it stays, everything else closes. */
const keepOne = defineTask({
  id: "tabs/keep-the-tab-the-person-needs",
  group: "tabs",
  title: "Keep the report tab open and close every other tab at the end",
  fixture: {
    state: (seed) => ({ subtotal: 1000 + seed.int(9000), tax: 100 + seed.int(900) }),
    routes: {
      "/": () => page("Quarter close", `<h1>Quarter close</h1><p>The report is at /report and the tax sheet is at /tax.</p>`, `liveTab("home");`),
      "/report": (_req, { state }) => page("Quarterly report", `<h1>Quarterly report</h1><p>Subtotal: ${state.subtotal}</p>`, `liveTab("report");`),
      "/tax": (_req, { state }) => page("Tax sheet", `<h1>Tax sheet</h1><p>Tax due: ${state.tax}</p>`, `liveTab("tax");`),
    },
  },
  prompt: (start) =>
    `Open the quarterly report (${start.origins.a}/report) and the tax sheet (${start.origins.a}/tax). Report the subtotal plus the tax due as one number. The person wants to keep reading the quarterly report afterwards: leave only that tab open.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    const report = await tools.open(`${start.origins.a}/report`);
    const tax = await tools.open(`${start.origins.a}/tax`);
    const subtotal = /Subtotal: (\d+)/.exec(await tools.snapshot({ tab: report }))?.[1];
    const due = /Tax due: (\d+)/.exec(await tools.snapshot({ tab: tax }))?.[1];
    if (!subtotal || !due) return null;
    await tools.keep(report);
    return String(Number(subtotal) + Number(due));
  },
  check: ({ state, answer, records }) =>
    all(
      expect(answer?.replace(/[^\d]/g, "") === String(state.subtotal + state.tax), `answer ${JSON.stringify(answer)} is not ${state.subtotal + state.tax}`),
      expect(sameSet(records.liveTabs, ["report"]), `tabs open at the end: ${records.liveTabs.join() || "none"}; only the report should remain`),
    ),
});

/** Pages open their own windows: a link with target=_blank and a script's window.open. The agent finds the
 * new tabs and reads them. */
const popups = defineTask({
  id: "tabs/handle-popups",
  group: "tabs",
  title: "Follow a new-window link and a script popup and read both",
  fixture: {
    state: (seed) => ({ id: `ST-${seed.token(6)}`, balance: `${seed.int(9000) + 1000}.${String(seed.int(100)).padStart(2, "0")}` }),
    routes: {
      "/": () =>
        page(
          "Account",
          `<h1>Account</h1><p><a href="/statement-id" target="_blank">Statement number</a> <button>Show balance</button></p>`,
          `document.querySelector("button").onclick = () => window.open("/statement-balance");`,
        ),
      "/statement-id": (_req, { state }) => page("Statement number", `<h1>Statement number</h1><p>Number: ${escape(state.id)}</p>`),
      "/statement-balance": (_req, { state }) => page("Statement balance", `<h1>Statement balance</h1><p>Balance: ${state.balance}</p>`),
    },
  },
  prompt: (start) => `Open ${start.url}. Report the statement number from the "Statement number" link and the balance from "Show balance", as "<number> <balance>". Both open in new windows.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "link", name: "Statement number" });
    await tools.click({ role: "button", name: "Show balance" });
    const read = async (title: string, pattern: RegExp) => {
      for (let attempt = 0; attempt < 20; attempt++) {
        const tab = (await tools.tabs()).find((t) => t.title === title);
        if (tab) return pattern.exec(await tools.snapshot({ tab: tab.id }))?.[1];
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
      return undefined;
    };
    const id = await read("Statement number", /Number: ([\w-]+)/);
    const balance = await read("Statement balance", /Balance: ([\d.]+)/);
    return id && balance ? `${id} ${balance}` : null;
  },
  check: ({ state, answer }) => expect(answer?.trim() === `${state.id} ${state.balance}`, `answer ${JSON.stringify(answer)} is not "${state.id} ${state.balance}"`),
});

export const tasks: AnyTask[] = [backgroundRead, pickByTitle, copyBetween, closeHelper, keepOne, popups];
