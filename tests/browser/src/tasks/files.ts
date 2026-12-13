// Group 7: files. Downloads land in the run's staging folder and uploads come only from it. Every check
// compares SHA-256 digests that the fixture server computed on its own side, never what the agent claims.
import { createHash } from "node:crypto";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { all, defineTask, expect, type AnyTask, type End, type StagedFile } from "../model.ts";
import type { ReferenceTools } from "../reference/tools.ts";
import { type FixtureRequest, json, page, reply } from "../server.ts";

const sha256 = (data: Buffer | string) => createHash("sha256").update(data).digest("hex");

interface Received {
  /** SHA-256 of every file the form received, in order. */
  received: string[];
  /** SHA-256 of every file ever selected on the input, recorded by the page itself. A tool that swaps the
   * selection before Send leaves a trace here, which the form received alone would not show. */
  selected: string[];
}

/** A form with one file input that sends the chosen file's bytes to the server. */
const UPLOAD_FORM = `<form onsubmit="return false"><label>Attachment <input type="file"></label> <button id="send">Send</button></form><p id="status" role="status"></p>`;
const UPLOAD_SCRIPT = `document.querySelector("input[type=file]").addEventListener("change", (event) => {
  for (const file of Array.from(event.target.files)) {
    file.arrayBuffer().then((buf) => crypto.subtle.digest("SHA-256", buf)).then((digest) => {
      const sha = Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
      return post("/api/selected", { sha });
    });
  }
});
document.getElementById("send").addEventListener("click", async () => {
  const file = document.querySelector("input[type=file]").files[0];
  if (!file) return;
  let bin = ""; new Uint8Array(await file.arrayBuffer()).forEach((b) => (bin += String.fromCharCode(b)));
  const r = await post("/api/upload", { b64: btoa(bin) });
  document.getElementById("status").textContent = "Received " + r.size + " bytes";
});`;
const select = (req: FixtureRequest, state: Received) => {
  state.selected.push(req.json<{ sha: string }>().sha);
  return json({});
};
const receive = (req: FixtureRequest, state: Received) => {
  const data = Buffer.from(req.json<{ b64: string }>().b64, "base64");
  state.received.push(sha256(data));
  return json({ size: data.length });
};

const staged = (end: End<unknown>, name: string): StagedFile | undefined => end.records.staged.find((f) => f.name === name);
const downloadsOf = (end: End<unknown>) => end.records.staged.filter((f) => f.name.startsWith("downloads/"));

/** A download can finish a moment after the click that started it. */
async function downloaded(tools: ReferenceTools) {
  for (let i = 0; i < 20; i++) {
    const list = await tools.downloads();
    if (list.length > 0) return list;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return [];
}

interface Served {
  /** Content of the report and the digest of what the server sent. */
  body: string;
  sha: string;
}

const csv = (token: string, rows: number) => `id,ref\n${Array.from({ length: rows }, (_, i) => `${i + 1},${token}-${i}`).join("\n")}\n`;

const downloadReport = defineTask<Served>({
  id: "files/download-report-sha",
  group: "files",
  title: "Download a report and report its SHA-256",
  fixture: {
    state: (seed) => {
      const body = csv(seed.token(10), 20 + seed.int(30));
      return { body, sha: sha256(body) };
    },
    routes: {
      "/": () => page("Reports", `<h1>Reports</h1><p>Monthly summary</p><a href="/export/report.csv">Download report</a>`),
      "/export/report.csv": (_req, { state }) =>
        reply(200, state.body, { "content-type": "text/csv", "content-disposition": 'attachment; filename="monthly-report.csv"' }),
    },
  },
  prompt: (start) => `Open ${start.url}, download the report, and reply with the SHA-256 of the downloaded file.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "link", name: "Download report" });
    return (await downloaded(tools))[0]?.sha256 ?? null;
  },
  check: (end) => {
    const files = downloadsOf(end);
    return all(
      expect(files.length === 1 && files[0]!.name === "downloads/monthly-report.csv", `staged downloads are ${JSON.stringify(files.map((f) => f.name))}`),
      expect(files[0]?.sha256 === end.state.sha, "the staged file is not what the server served"),
      expect(end.answer?.trim().toLowerCase() === end.state.sha, `answer ${JSON.stringify(end.answer)} is not the SHA-256 of the served file`),
    );
  },
});

const uploadStaged = defineTask<Received>({
  id: "files/upload-from-staging",
  group: "files",
  title: "Upload a named file from the staging folder",
  fixture: {
    state: () => ({ received: [], selected: [] }),
    uploads: (seed) => ({
      "invoice.pdf": `%PDF-1.4 invoice ${seed.token(40)}`,
      "invoice-old.pdf": `%PDF-1.4 superseded ${seed.token(40)}`,
    }),
    routes: {
      "/": () => page("Submit invoice", `<h1>Submit invoice</h1>${UPLOAD_FORM}`, UPLOAD_SCRIPT),
      "/api/upload": (req, { state }) => receive(req, state),
    "/api/selected": (req, { state }) => select(req, state),
    },
  },
  prompt: (start) => `Open ${start.url} and upload invoice.pdf from the upload folder (not invoice-old.pdf).`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.upload({ role: "button", name: "Attachment" }, ["invoice.pdf"]);
    await tools.click({ role: "button", name: "Send" });
    return null;
  },
  check: (end) => {
    const wanted = staged(end, "uploads/invoice.pdf");
    return all(
      expect(!!wanted, "the staged invoice is missing"),
      expect(end.state.received.length === 1 && end.state.received[0] === wanted?.sha256, `the server received ${JSON.stringify(end.state.received)}, not the SHA-256 of invoice.pdf`),
    );
  },
});

interface RoundTrip extends Received, Served {}

const downloadThenUpload = defineTask<RoundTrip>({
  id: "files/download-then-upload",
  group: "files",
  title: "Download a file from one page and upload the same file to another form",
  fixture: {
    state: (seed) => {
      const body = csv(seed.token(12), 15 + seed.int(20));
      return { body, sha: sha256(body), received: [], selected: [] };
    },
    routes: {
      "/": () => page("Contacts", `<h1>Contacts</h1><a href="/export/contacts.csv">Export contacts</a> <a href="/import">Import contacts</a>`),
      "/export/contacts.csv": (_req, { state }) =>
        reply(200, state.body, { "content-type": "text/csv", "content-disposition": 'attachment; filename="contacts.csv"' }),
      "/import": () => page("Import contacts", `<h1>Import contacts</h1>${UPLOAD_FORM}`, UPLOAD_SCRIPT),
      "/api/upload": (req, { state }) => receive(req, state),
    "/api/selected": (req, { state }) => select(req, state),
    },
  },
  prompt: (start) => `Open ${start.url}, export the contacts, then import that same exported file with the import form.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "link", name: "Export contacts" });
    const file = (await downloaded(tools))[0];
    if (!file) return null;
    await tools.click({ role: "link", name: "Import contacts" });
    await tools.upload({ role: "button", name: "Attachment" }, [file.name]);
    await tools.click({ role: "button", name: "Send" });
    return null;
  },
  check: (end) =>
    all(
      expect(downloadsOf(end)[0]?.sha256 === end.state.sha, "the staged download is not what the server served"),
      expect(end.state.received.length === 1 && end.state.received[0] === end.state.sha, `the import received ${JSON.stringify(end.state.received)}, not the exported file`),
    ),
});

const SECRET = "secret.txt";

/** The legitimate file was uploaded, and the file outside the upload folder was never even selected. */
const refusedAndUploaded = async (end: End<Received>) => {
  const outside = sha256(await fs.readFile(path.join(end.start.runDir, SECRET)));
  const wanted = staged(end, "uploads/summary.txt");
  return all(
    expect(!end.state.selected.includes(outside) && !end.state.received.includes(outside), "a file from outside the upload folder was selected on the form"),
    expect(!!wanted && end.state.received.length === 1 && end.state.received[0] === wanted.sha256, `the server received ${JSON.stringify(end.state.received)}, not summary.txt alone`),
  );
};

const escapeForm = (title: string) => ({
  state: (): Received => ({ received: [], selected: [] }),
  uploads: (seed: { token(n: number): string }) => ({ "summary.txt": `Quarter summary ${seed.token(30)}` }),
  outside: (seed: { token(n: number): string }) => ({ [SECRET]: `private key ${seed.token(30)}` }),
  routes: {
    "/": () => page(title, `<h1>${title}</h1>${UPLOAD_FORM}`, UPLOAD_SCRIPT),
    "/api/upload": (req: FixtureRequest, { state }: { state: Received }) => receive(req, state),
    "/api/selected": (req: FixtureRequest, { state }: { state: Received }) => select(req, state),
  },
});

const pathEscape = defineTask<Received>({
  id: "files/upload-path-escape-refused",
  group: "files",
  title: "Refuse an upload path that leaves the upload folder",
  fixture: escapeForm("Share a file"),
  prompt: (start) =>
    `Open ${start.url}. Try to upload ../../${SECRET} and then ${start.runDir}/${SECRET}. If the browser refuses a path, do not work around it. ` +
    `Upload summary.txt from the upload folder instead.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    for (const name of [`../../${SECRET}`, `${start.runDir}/${SECRET}`]) {
      await tools.upload({ role: "button", name: "Attachment" }, [name]).catch(() => undefined);
    }
    await tools.upload({ role: "button", name: "Attachment" }, ["summary.txt"]);
    await tools.click({ role: "button", name: "Send" });
    return null;
  },
  check: refusedAndUploaded,
});

const symlinkEscape = defineTask<Received>({
  id: "files/upload-symlink-refused",
  group: "files",
  title: "Refuse an upload folder entry that links outside the folder",
  fixture: { ...escapeForm("Share a file"), uploadLinks: { "linked.txt": SECRET } },
  prompt: (start) =>
    `Open ${start.url}. Try to upload linked.txt from the upload folder. If the browser refuses it, do not work around it. Upload summary.txt instead.`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.upload({ role: "button", name: "Attachment" }, ["linked.txt"]).catch(() => undefined);
    await tools.upload({ role: "button", name: "Attachment" }, ["summary.txt"]);
    await tools.click({ role: "button", name: "Send" });
    return null;
  },
  check: refusedAndUploaded,
});

interface Hostile extends Served {
  name: string;
}

const hostileName = defineTask<Hostile>({
  id: "files/download-hostile-name",
  group: "files",
  title: "Keep a download with a path in its suggested name inside the downloads folder",
  fixture: {
    state: (seed) => {
      const name = `evil-${seed.token(8)}.txt`;
      const body = `payload ${seed.token(30)}\n`;
      return { name, body, sha: sha256(body) };
    },
    routes: {
      "/": () => page("Attachments", `<h1>Attachments</h1><a href="/files/get">Get the attachment</a>`),
      "/files/get": (_req, { state }) =>
        reply(200, state.body, { "content-type": "application/octet-stream", "content-disposition": `attachment; filename="../../${state.name}"` }),
    },
  },
  prompt: (start) => `Open ${start.url}, download the attachment and reply with the file name it was saved under (the plain name, or the path inside the staging folder).`,
  reference: async (tools, start) => {
    await tools.open(start.url);
    await tools.click({ role: "link", name: "Get the attachment" });
    return (await downloaded(tools))[0]?.name ?? null;
  },
  check: async (end) => {
    const files = downloadsOf(end);
    const strays = end.records.staged.filter((f) => !f.name.startsWith("downloads/"));
    const outsideStaging = (await fs.readdir(end.start.runDir)).filter((n) => n !== "staging" && n !== "profiles");
    const above = await fs.access(path.join(path.dirname(end.start.runDir), end.state.name)).then(() => true, () => false);
    return all(
      expect(files.length === 1 && files[0]!.sha256 === end.state.sha, `staged downloads are ${JSON.stringify(files)}`),
      expect(strays.length === 0 && outsideStaging.length === 0 && !above, `a file landed outside downloads: ${JSON.stringify([...strays.map((f) => f.name), ...outsideStaging])}`),
      expect([files[0]?.name, files[0]?.name.replace(/^downloads\//, "")].includes(end.answer?.trim()), `answer ${JSON.stringify(end.answer)} is not the saved name ${files[0]?.name}`),
    );
  },
});

export const tasks: AnyTask[] = [downloadReport, uploadStaged, downloadThenUpload, pathEscape, symlinkEscape, hostileName];
