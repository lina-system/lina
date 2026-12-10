import { cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import JSZip from "jszip";
import { afterEach, expect, test, vi } from "vitest";
import type { DeskTree } from "./api/client";
import type { DeskNode } from "./model/desk";
import { Nodes } from "./screens/desk";
import { OfficePreview } from "./screens/desk-office";
import { openApp } from "./test/helpers";
import { SyntheticSource } from "./data/synthetic-source";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test("desk folder tree shows empty label for empty folders and never renders empty lists", async () => {
  const nodes: DeskNode[] = [{ name: "목표", path: "g", kind: "folder", children: [] }];
  const empty = render(<ul><Nodes repo="inbox" nodes={nodes} depth={0} open={new Set(["inbox/g"])} toggle={() => {}} /></ul>);
  expect(empty.container.querySelector("li ul li .empty")).not.toBeNull();
  empty.unmount();

  for (const [repos, opened] of [[[{ repo: "home", entries: [] }], "home"], [[{ repo: "studio", entries: [] }, { repo: "mix", entries: [] }], "mix"]] as const) {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const tree: DeskTree = { areas: [{ area: repos.length === 1 ? opened : "studio", repos: repos.map((r) => ({ ...r, entries: [...r.entries] })) }], inbox: { repo: "inbox", entries: [] } };
    const read = source.read.bind(source);
    source.read = (async (name: string, id?: string) => (name === "desk" ? { kind: "data", data: tree, at: Date.now() / 1000 } : read(name as never, id))) as typeof source.read;
    const view = await openApp("#/desk", { source });
    const scr = await waitFor(() => view.getByTestId("screen-desk"));
    fireEvent.click(await waitFor(() => view.getByRole("button", { name: tree.areas[0].area })));
    if (repos.length > 1) fireEvent.click(await waitFor(() => view.getByRole("button", { name: opened })));
    expect(scr.querySelectorAll(".desk-tree li ul li .empty")).toHaveLength(1);
    expect(scr.querySelector("ul:empty")).toBeNull();
    view.unmount();
  }
});

test("OfficePreview strips docx altChunk/javascript links and escapes HTML in xlsx cells", async () => {
  const W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
  const R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
  const S_NS = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
  const RELS = "http://schemas.openxmlformats.org/package/2006/relationships";
  const types = (parts: Record<string, string>) => `<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="html" ContentType="text/html"/>${Object.entries(parts).map(([p, t]) => `<Override PartName="/${p}" ContentType="application/vnd.openxmlformats-officedocument.${t}+xml"/>`).join("")}</Types>`;
  const rels = (...links: string[]) => `<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="${RELS}">${links.join("")}</Relationships>`;

  const dZip = new JSZip();
  dZip.file("[Content_Types].xml", types({ "word/document.xml": "wordprocessingml.document.main" }));
  dZip.file("_rels/.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="word/document.xml"/>`));
  dZip.file("word/_rels/document.xml.rels", rels(`<Relationship Id="chunk1" Type="${R_NS}/aFChunk" Target="chunk.html"/>`, `<Relationship Id="link1" Type="${R_NS}/hyperlink" Target="javascript:parent.pwned=1" TargetMode="External"/>`));
  dZip.file("word/chunk.html", "<html><body><script>parent.pwned = true</script>chunk</body></html>");
  dZip.file("word/document.xml", `<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="${W_NS}" xmlns:r="${R_NS}"><w:body><w:p><w:r><w:t>본문</w:t></w:r></w:p><w:altChunk r:id="chunk1"/><w:p><w:hyperlink r:id="link1"><w:r><w:t>링크</w:t></w:r></w:hyperlink></w:p></w:body></w:document>`);
  const docx = await dZip.generateAsync({ type: "blob" });

  const { container: dCont } = render(<OfficePreview kind="document" content={docx} />);
  let root: ShadowRoot | null = null;
  await waitFor(() => { root = dCont.querySelector(".desk-office > div")?.shadowRoot ?? null; expect(root?.textContent).toContain("링크"); });
  expect(root!.textContent).toContain("본문");
  expect(root!.querySelector("iframe")).toBeNull();
  expect(root!.textContent).not.toContain("chunk");
  const link = [...root!.querySelectorAll("a")].find((a) => a.textContent === "링크");
  expect(link).toBeDefined();
  expect(link!.hasAttribute("href")).toBe(false);

  const xZip = new JSZip();
  xZip.file("[Content_Types].xml", types({ "xl/workbook.xml": "spreadsheetml.sheet.main", "xl/worksheets/sheet1.xml": "spreadsheetml.worksheet", "xl/sharedStrings.xml": "spreadsheetml.sharedStrings" }));
  xZip.file("_rels/.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="xl/workbook.xml"/>`));
  xZip.file("xl/_rels/workbook.xml.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/worksheet" Target="worksheets/sheet1.xml"/>`, `<Relationship Id="rId2" Type="${R_NS}/sharedStrings" Target="sharedStrings.xml"/>`));
  xZip.file("xl/workbook.xml", `<workbook xmlns="${S_NS}" xmlns:r="${R_NS}"><sheets><sheet name="예산" sheetId="1" r:id="rId1"/></sheets></workbook>`);
  xZip.file("xl/sharedStrings.xml", `<sst xmlns="${S_NS}" count="1" uniqueCount="1"><si><r><t>&lt;img src=x onerror="parent.pwned=1"&gt;</t></r></si></sst>`);
  xZip.file("xl/worksheets/sheet1.xml", `<worksheet xmlns="${S_NS}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>`);
  const { container: xCont } = render(<OfficePreview kind="sheet" content={await xZip.generateAsync({ type: "blob" })} />);
  await waitFor(() => expect(xCont.querySelector("td")).not.toBeNull());
  expect(xCont.querySelector("td")!.textContent).toBe('<img src=x onerror="parent.pwned=1">');
  expect(xCont.querySelector("img")).toBeNull();
});
