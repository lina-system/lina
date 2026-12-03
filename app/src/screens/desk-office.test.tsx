import { render, waitFor } from "@testing-library/preact";
import JSZip from "jszip";
import { expect, test } from "vitest";
import { OfficePreview } from "./desk-office";

const W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

const RELS = "http://schemas.openxmlformats.org/package/2006/relationships";

/** The content types of a package: each part named with its type. */
function types(parts: Readonly<Record<string, string>>): string {
  const overrides = Object.entries(parts).map(([part, type]) => `<Override PartName="/${part}" ContentType="application/vnd.openxmlformats-officedocument.${type}+xml"/>`);
  return `<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="html" ContentType="text/html"/>${overrides.join("")}</Types>`;
}

function relations(...links: readonly string[]): string {
  return `<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="${RELS}">${links.join("")}</Relationships>`;
}

/**
 * A docx a run could write to make the page run script: a paragraph, an altChunk (an HTML part Word imports in its
 * place) and a link to a `javascript:` address.
 */
async function hostileDocx(): Promise<Blob> {
  const zip = new JSZip();
  zip.file("[Content_Types].xml", types({ "word/document.xml": "wordprocessingml.document.main" }));
  zip.file("_rels/.rels", relations(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="word/document.xml"/>`));
  zip.file(
    "word/_rels/document.xml.rels",
    relations(`<Relationship Id="chunk1" Type="${R_NS}/aFChunk" Target="chunk.html"/>`, `<Relationship Id="link1" Type="${R_NS}/hyperlink" Target="javascript:parent.pwned=1" TargetMode="External"/>`),
  );
  zip.file("word/chunk.html", "<html><body><script>parent.pwned = true</script>chunk</body></html>");
  zip.file(
    "word/document.xml",
    `<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="${W_NS}" xmlns:r="${R_NS}"><w:body><w:p><w:r><w:t>본문</w:t></w:r></w:p><w:altChunk r:id="chunk1"/><w:p><w:hyperlink r:id="link1"><w:r><w:t>링크</w:t></w:r></w:hyperlink></w:p></w:body></w:document>`,
  );
  return zip.generateAsync({ type: "blob" });
}

/** An xlsx whose one cell is rich text spelling an HTML element with a handler. */
async function hostileXlsx(): Promise<Blob> {
  const S_NS = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
  const zip = new JSZip();
  zip.file("[Content_Types].xml", types({ "xl/workbook.xml": "spreadsheetml.sheet.main", "xl/worksheets/sheet1.xml": "spreadsheetml.worksheet", "xl/sharedStrings.xml": "spreadsheetml.sharedStrings" }));
  zip.file("_rels/.rels", relations(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="xl/workbook.xml"/>`));
  zip.file(
    "xl/_rels/workbook.xml.rels",
    relations(`<Relationship Id="rId1" Type="${R_NS}/worksheet" Target="worksheets/sheet1.xml"/>`, `<Relationship Id="rId2" Type="${R_NS}/sharedStrings" Target="sharedStrings.xml"/>`),
  );
  zip.file("xl/workbook.xml", `<workbook xmlns="${S_NS}" xmlns:r="${R_NS}"><sheets><sheet name="예산" sheetId="1" r:id="rId1"/></sheets></workbook>`);
  zip.file("xl/sharedStrings.xml", `<sst xmlns="${S_NS}" count="1" uniqueCount="1"><si><r><t>&lt;img src=x onerror="parent.pwned=1"&gt;</t></r></si></sst>`);
  zip.file("xl/worksheets/sheet1.xml", `<worksheet xmlns="${S_NS}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>`);
  return zip.generateAsync({ type: "blob" });
}

/** The drawn document: it stands in its own shadow root. */
async function drawnDocx(): Promise<ShadowRoot> {
  const { container } = render(<OfficePreview kind="document" content={await hostileDocx()} />);
  let root: ShadowRoot | null = null;
  await waitFor(() => {
    root = container.querySelector(".desk-office > div")?.shadowRoot ?? null;
    expect(root?.textContent).toContain("링크");
  });
  return root!;
}

test("a docx's altChunk HTML is never drawn: no frame, only the document's own text", async () => {
  const root = await drawnDocx();
  expect(root.textContent).toContain("본문");
  expect(root.querySelector("iframe")).toBeNull();
  expect(root.textContent).not.toContain("chunk");
});

test("a docx's link to a javascript: address is drawn with no address", async () => {
  const root = await drawnDocx();
  const link = [...root.querySelectorAll("a")].find((anchor) => anchor.textContent === "링크");
  expect(link).toBeDefined();
  expect(link!.hasAttribute("href")).toBe(false);
});

test("an xlsx cell whose rich text spells HTML is drawn as that text, never as an element", async () => {
  const { container } = render(<OfficePreview kind="sheet" content={await hostileXlsx()} />);
  await waitFor(() => expect(container.querySelector("td")).not.toBeNull());
  expect(container.querySelector("td")!.textContent).toBe('<img src=x onerror="parent.pwned=1">');
  expect(container.querySelector("img")).toBeNull();
});
