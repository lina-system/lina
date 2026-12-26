import { describe, expect, it } from "bun:test";
import { encodeArchive } from "@lina-agent-runtime/utils/ar";
import { XlsxConverter } from "../src/markit/converters/xlsx";

const NS = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

interface WorkbookOptions {
	workbookPr?: string;
	stylesXml?: string;
	mergeCellsXml?: string;
}

async function workbook(sharedStrings: string[], rows: string[], options: WorkbookOptions = {}): Promise<Buffer> {
	const sst = sharedStrings.map(text => `<si><t>${text}</t></si>`).join("");
	const sheetRows = rows.map((cells, index) => `<row r="${index + 1}">${cells}</row>`).join("");
	const entries: Array<[string, string]> = [
		[
			"xl/workbook.xml",
			`<workbook xmlns="${NS}" xmlns:r="${REL_NS}">${options.workbookPr ?? ""}<sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>`,
		],
		[
			"xl/_rels/workbook.xml.rels",
			`<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="${REL_NS}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>`,
		],
		["xl/sharedStrings.xml", `<sst xmlns="${NS}">${sst}</sst>`],
		[
			"xl/worksheets/sheet1.xml",
			`<worksheet xmlns="${NS}"><sheetData>${sheetRows}</sheetData>${options.mergeCellsXml ?? ""}</worksheet>`,
		],
	];
	if (options.stylesXml !== undefined) entries.push(["xl/styles.xml", options.stylesXml]);
	const bytes = await encodeArchive("zip", entries);
	return Buffer.from(bytes);
}

const DATE_STYLES = `<styleSheet xmlns="${NS}">
<numFmts count="5">
	<numFmt numFmtId="164" formatCode="yyyy-mm-dd"/>
	<numFmt numFmtId="165" formatCode="&quot;Date:&quot; #,##0.00"/>
	<numFmt numFmtId="166" formatCode="yyyy/mm/dd hh:mm"/>
	<numFmt numFmtId="167" formatCode="[&gt;40000]yyyy-mm-dd;0.00"/>
	<numFmt numFmtId="168" formatCode="yyyy-mm-dd;0.00;0"/>
</numFmts>
<cellXfs count="12">
	<xf numFmtId="0"/>
	<xf numFmtId="14"/>
	<xf numFmtId="22"/>
	<xf numFmtId="20"/>
	<xf numFmtId="164"/>
	<xf numFmtId="165"/>
	<xf numFmtId="166"/>
	<xf numFmtId="199"/>
	<xf numFmtId="167"/>
	<xf numFmtId="2"/>
	<xf/>
	<xf numFmtId="168"/>
</cellXfs>
</styleSheet>`;

const CURRENCY_STYLES = `<styleSheet xmlns="${NS}">
<cellXfs count="7">
	<xf numFmtId="5"/>
	<xf numFmtId="6"/>
	<xf numFmtId="7"/>
	<xf numFmtId="8"/>
	<xf numFmtId="41"/>
	<xf numFmtId="42"/>
	<xf numFmtId="43"/>
</cellXfs>
</styleSheet>`;

describe("XlsxConverter", () => {
	it("keeps numeric-looking text cells verbatim (issue #16831)", async () => {
		const storedAsText = ["id", "12345678901234567890", "12345678901234567891", "00123"];
		const input = await workbook(storedAsText, [
			...storedAsText.map((_, i) => `<c t="s"><v>${i}</v></c>`),
			`<c t="inlineStr"><is><t>0x1A</t></is></c>`,
			`<c><v>42.5</v></c>`,
			`<c t="b"><v>1</v></c>`,
		]);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| id |",
				"| --- |",
				...[...storedAsText.slice(1), "0x1A", "42.5", "TRUE"].map(cell => `| ${cell} |`),
			].join("\n"),
		);
	});

	it("places cells by reference when a row omits empty cells and escapes pipes", async () => {
		const input = await workbook(
			["Date", "Shop", "Memo", "Amount", "Bakery", "A|B", "gift"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>3</v></c>`,
				`<c r="A2" s="1"><v>46361</v></c><c r="B2" t="s"><v>4</v></c><c r="D2"><v>12.5</v></c>`,
				`<c r="A3" s="1"><v>46362</v></c><c r="B3" t="s"><v>5</v></c><c r="C3" t="s"><v>6</v></c><c r="D3"><v>30</v></c>`,
			],
			{ stylesXml: DATE_STYLES },
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Date | Shop | Memo | Amount |",
				"| --- | --- | --- | --- |",
				"| 2026-12-05 | Bakery |  | 12.5 |",
				"| 2026-12-06 | A\\|B | gift | 30 |",
			].join("\n"),
		);
	});

	it("reads multi-column rows without cell references sequentially", async () => {
		const input = await workbook(
			["A", "B", "C"],
			[`<c t="s"><v>0</v></c><c t="s"><v>1</v></c><c t="s"><v>2</v></c>`, `<c><v>1</v></c><c/><c><v>3</v></c>`],
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(["## Data", "", "| A | B | C |", "| --- | --- | --- |", "| 1 |  | 3 |"].join("\n"));
	});

	it("formats built-in, custom, ISO, and 1904 dates and labels only unformattable date or time values as serial numbers", async () => {
		const input = await workbook(
			["Kind", "Value"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="inlineStr"><is><t>builtin-date</t></is></c><c r="B2" s="1"><v>46361</v></c>`,
				`<c r="A3" t="inlineStr"><is><t>before-leap-bug</t></is></c><c r="B3" s="1"><v>59</v></c>`,
				`<c r="A4" t="inlineStr"><is><t>leap-bug</t></is></c><c r="B4" s="1"><v>60</v></c>`,
				`<c r="A5" t="inlineStr"><is><t>after-leap-bug</t></is></c><c r="B5" s="1"><v>61</v></c>`,
				`<c r="A6" t="inlineStr"><is><t>date-zero</t></is></c><c r="B6" s="1"><v>0</v></c>`,
				`<c r="A7" t="inlineStr"><is><t>date-neg</t></is></c><c r="B7" s="1"><v>-5</v></c>`,
				`<c r="A8" t="inlineStr"><is><t>datetime</t></is></c><c r="B8" s="2"><v>46361.5</v></c>`,
				`<c r="A9" t="inlineStr"><is><t>time</t></is></c><c r="B9" s="3"><v>0.25</v></c>`,
				`<c r="A10" t="inlineStr"><is><t>custom-date</t></is></c><c r="B10" s="4"><v>46361</v></c>`,
				`<c r="A11" t="inlineStr"><is><t>quoted-date</t></is></c><c r="B11" s="5"><v>42.5</v></c>`,
				`<c r="A12" t="inlineStr"><is><t>custom-dt</t></is></c><c r="B12" s="6"><v>46361.25</v></c>`,
				`<c r="A13" t="inlineStr"><is><t>iso-date</t></is></c><c r="B13" t="d"><v>2026-12-05</v></c>`,
				`<c r="A14" t="inlineStr"><is><t>undef-fmt</t></is></c><c r="B14" s="7"><v>46361</v></c>`,
				`<c r="A15" t="inlineStr"><is><t>cond-mixed</t></is></c><c r="B15" s="8"><v>46361</v></c>`,
				`<c r="A16" t="inlineStr"><is><t>mixed-pos</t></is></c><c r="B16" s="11"><v>46361</v></c>`,
				`<c r="A17" t="inlineStr"><is><t>mixed-neg</t></is></c><c r="B17" s="11"><v>-5</v></c>`,
				`<c r="A18" t="inlineStr"><is><t>mixed-zero</t></is></c><c r="B18" s="11"><v>0</v></c>`,
				`<c r="A19" t="inlineStr"><is><t>fixed-num</t></is></c><c r="B19" s="9"><v>12.5</v></c>`,
				`<c r="A20" t="inlineStr"><is><t>omitted-fmt</t></is></c><c r="B20" s="10"><v>12.5</v></c>`,
			],
			{ stylesXml: DATE_STYLES },
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Kind | Value |",
				"| --- | --- |",
				"| builtin-date | 2026-12-05 |",
				"| before-leap-bug | 1900-02-28 |",
				"| leap-bug | 1900-02-29 |",
				"| after-leap-bug | 1900-03-01 |",
				"| date-zero | 0 (serial number) |",
				"| date-neg | -5 (serial number) |",
				"| datetime | 2026-12-05 12:00:00 |",
				"| time | 06:00:00 |",
				"| custom-date | 2026-12-05 |",
				"| quoted-date | 42.5 |",
				"| custom-dt | 2026-12-05 06:00:00 |",
				"| iso-date | 2026-12-05 |",
				"| undef-fmt | 46361 |",
				"| cond-mixed | 46361 (serial number) |",
				"| mixed-pos | 2026-12-05 |",
				"| mixed-neg | -5 |",
				"| mixed-zero | 0 |",
				"| fixed-num | 12.5 |",
				"| omitted-fmt | 12.5 |",
			].join("\n"),
		);

		const input1904 = await workbook(
			["Kind", "Value"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="inlineStr"><is><t>epoch</t></is></c><c r="B2" s="1"><v>0</v></c>`,
				`<c r="A3" t="inlineStr"><is><t>date</t></is></c><c r="B3" s="1"><v>44899</v></c>`,
			],
			{ workbookPr: `<workbookPr date1904="1"/>`, stylesXml: DATE_STYLES },
		);

		const res1904 = await new XlsxConverter().convert(input1904, { extension: ".xlsx" });

		expect(res1904.markdown).toBe(
			["## Data", "", "| Kind | Value |", "| --- | --- |", "| epoch | 1904-01-01 |", "| date | 2026-12-05 |"].join(
				"\n",
			),
		);
	});

	it("reads built-in currency and accounting formats 5, 7, 41, and 43 as plain numbers", async () => {
		const input = await workbook(
			["Format", "Amount"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="inlineStr"><is><t>id-5</t></is></c><c r="B2" s="0"><v>1200</v></c>`,
				`<c r="A3" t="inlineStr"><is><t>id-6</t></is></c><c r="B3" s="1"><v>1200</v></c>`,
				`<c r="A4" t="inlineStr"><is><t>id-7</t></is></c><c r="B4" s="2"><v>1200</v></c>`,
				`<c r="A5" t="inlineStr"><is><t>id-8</t></is></c><c r="B5" s="3"><v>1200</v></c>`,
				`<c r="A6" t="inlineStr"><is><t>id-41</t></is></c><c r="B6" s="4"><v>1200</v></c>`,
				`<c r="A7" t="inlineStr"><is><t>id-42</t></is></c><c r="B7" s="5"><v>1200</v></c>`,
				`<c r="A8" t="inlineStr"><is><t>id-43</t></is></c><c r="B8" s="6"><v>1200</v></c>`,
			],
			{ stylesXml: CURRENCY_STYLES },
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Format | Amount |",
				"| --- | --- |",
				"| id-5 | 1200 |",
				"| id-6 | 1200 |",
				"| id-7 | 1200 |",
				"| id-8 | 1200 |",
				"| id-41 | 1200 |",
				"| id-42 | 1200 |",
				"| id-43 | 1200 |",
			].join("\n"),
		);
	});

	it("reads styled numeric cells as plain numbers when styles.xml is missing or the style index is unknown", async () => {
		const noStyles = await workbook(["Amount"], [`<c r="A1" t="s"><v>0</v></c>`, `<c r="A2" s="3"><v>1200</v></c>`]);
		const resNoStyles = await new XlsxConverter().convert(noStyles, { extension: ".xlsx" });
		expect(resNoStyles.markdown).toBe(["## Data", "", "| Amount |", "| --- |", "| 1200 |"].join("\n"));

		const unknownStyle = await workbook(
			["OutOfRange", "UnknownFmt"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" s="99"><v>1200</v></c><c r="B2" s="7"><v>46361</v></c>`,
			],
			{ stylesXml: DATE_STYLES },
		);
		const resUnknown = await new XlsxConverter().convert(unknownStyle, { extension: ".xlsx" });
		expect(resUnknown.markdown).toBe(
			["## Data", "", "| OutOfRange | UnknownFmt |", "| --- | --- |", "| 1200 | 46361 |"].join("\n"),
		);
	});

	it("keeps embedded newlines inside a single Markdown table row", async () => {
		const input = await workbook(
			["Note", "Count"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="inlineStr"><is><t>line1\nline2</t></is></c><c r="B2"><v>2</v></c>`,
			],
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(["## Data", "", "| Note | Count |", "| --- | --- |", "| line1 line2 | 2 |"].join("\n"));
	});

	it("expands the header when a body cell reference lies beyond the header width", async () => {
		const input = await workbook(
			["H1", "H2", "v1", "v2", "extra"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="s"><v>2</v></c><c r="B2" t="s"><v>3</v></c><c r="D2" t="s"><v>4</v></c>`,
			],
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			["## Data", "", "| H1 | H2 |  |  |", "| --- | --- | --- | --- |", "| v1 | v2 |  | extra |"].join("\n"),
		);
	});

	it("keeps a merged cell's value only at its first cell", async () => {
		const vertical = await workbook(
			["Item", "Amount", "Jan", "Feb", "Mar"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="s"><v>2</v></c><c r="B2"><v>1200</v></c>`,
				`<c r="A3" t="s"><v>3</v></c>`,
				`<c r="A4" t="s"><v>4</v></c>`,
			],
			{ mergeCellsXml: `<mergeCells count="1"><mergeCell ref="B2:B4"/></mergeCells>` },
		);

		const verticalRes = await new XlsxConverter().convert(vertical, { extension: ".xlsx" });

		expect(verticalRes.markdown).toBe(
			["## Data", "", "| Item | Amount |", "| --- | --- |", "| Jan | 1200 |", "| Feb |  |", "| Mar |  |"].join("\n"),
		);

		const horizontal = await workbook(
			["Group", "Total", "a", "b"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c>`,
				`<c r="A2" t="s"><v>2</v></c><c r="B2" t="s"><v>3</v></c><c r="C2"><v>10</v></c>`,
			],
			{ mergeCellsXml: `<mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells>` },
		);

		const horizontalRes = await new XlsxConverter().convert(horizontal, { extension: ".xlsx" });

		expect(horizontalRes.markdown).toBe(
			["## Data", "", "| Group |  | Total |", "| --- | --- | --- |", "| a | b | 10 |"].join("\n"),
		);
	});

	it("handles huge and malformed cell references without allocating millions of columns", async () => {
		const input = await workbook(
			["Name", "Val", "Tea"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="s"><v>2</v></c><c r="XFD1048576"><v>far</v></c><c r="B2"><v>3</v></c><c r="ZZZZ9999999"><v>broken</v></c><c r="BAD"><v>bad</v></c>`,
			],
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });
		const lines = markdown.split("\n").filter(line => line.startsWith("|"));
		const colCount = lines[0]!.split("|").length - 2;

		expect(markdown.length).toBeLessThan(1000);
		expect(colCount).toBeLessThanOrEqual(5);
		expect(markdown).toContain("| Name | Val |");
		expect(markdown).toContain("| Tea | 3 |");
		expect(markdown).toContain("far");

		const solo = await workbook([], [`<c r="XFD1048576" t="inlineStr"><is><t>solo</t></is></c>`]);
		const soloResult = await new XlsxConverter().convert(solo, { extension: ".xlsx" });
		expect(soloResult.markdown).toBe(["## Data", "", "| solo |", "| --- |"].join("\n"));
	});

	it("ignores quoted and escaped format tokens when classifying custom number formats", async () => {
		const literalStyles = `<styleSheet xmlns="${NS}">
<numFmts count="9">
	<numFmt numFmtId="164" formatCode="0 &quot;[h]&quot;"/>
	<numFmt numFmtId="165" formatCode="0 &quot;[m]&quot;"/>
	<numFmt numFmtId="166" formatCode="0 &quot;[s]&quot;"/>
	<numFmt numFmtId="167" formatCode="0 \\[\\h\\]"/>
	<numFmt numFmtId="168" formatCode="0 &quot;[$-f800]&quot;"/>
	<numFmt numFmtId="169" formatCode="0 &quot;[$-f400]&quot;"/>
	<numFmt numFmtId="170" formatCode="0 &quot;[&gt;40000]&quot;;yyyy-mm-dd"/>
	<numFmt numFmtId="171" formatCode="[h]:mm:ss"/>
	<numFmt numFmtId="172" formatCode="[$-F800]yyyy"/>
</numFmts>
<cellXfs count="9">
	<xf numFmtId="164"/>
	<xf numFmtId="165"/>
	<xf numFmtId="166"/>
	<xf numFmtId="167"/>
	<xf numFmtId="168"/>
	<xf numFmtId="169"/>
	<xf numFmtId="170"/>
	<xf numFmtId="171"/>
	<xf numFmtId="172"/>
</cellXfs>
</styleSheet>`;
		const input = await workbook(
			["Case", "Value"],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				`<c r="A2" t="inlineStr"><is><t>quoted-h</t></is></c><c r="B2" s="0"><v>2</v></c>`,
				`<c r="A3" t="inlineStr"><is><t>quoted-m</t></is></c><c r="B3" s="1"><v>2</v></c>`,
				`<c r="A4" t="inlineStr"><is><t>quoted-s</t></is></c><c r="B4" s="2"><v>2</v></c>`,
				`<c r="A5" t="inlineStr"><is><t>escaped-h</t></is></c><c r="B5" s="3"><v>2</v></c>`,
				`<c r="A6" t="inlineStr"><is><t>quoted-f800</t></is></c><c r="B6" s="4"><v>46361</v></c>`,
				`<c r="A7" t="inlineStr"><is><t>quoted-f400</t></is></c><c r="B7" s="5"><v>0.5</v></c>`,
				`<c r="A8" t="inlineStr"><is><t>quoted-cond</t></is></c><c r="B8" s="6"><v>2</v></c>`,
				`<c r="A9" t="inlineStr"><is><t>real-elapsed</t></is></c><c r="B9" s="7"><v>2</v></c>`,
				`<c r="A10" t="inlineStr"><is><t>real-f800</t></is></c><c r="B10" s="8"><v>46361</v></c>`,
			],
			{ stylesXml: literalStyles },
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Case | Value |",
				"| --- | --- |",
				"| quoted-h | 2 |",
				"| quoted-m | 2 |",
				"| quoted-s | 2 |",
				"| escaped-h | 2 |",
				"| quoted-f800 | 46361 |",
				"| quoted-f400 | 0.5 |",
				"| quoted-cond | 2 |",
				"| real-elapsed | 48:00:00 |",
				"| real-f800 | 2026-12-05 |",
			].join("\n"),
		);
	});

	it("escapes backslashes before pipes without adding noise to plain Windows paths", async () => {
		const samples = ["a\\|b", "a\\\\|b", "C:\\Users\\alice\\docs", "C:\\dir\\"];
		const input = await workbook(
			["Sample", "Ok", ...samples],
			[
				`<c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c>`,
				...samples.map(
					(_, i) =>
						`<c r="A${i + 2}" t="s"><v>${i + 2}</v></c><c r="B${i + 2}" t="inlineStr"><is><t>ok</t></is></c>`,
				),
			],
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Sample | Ok |",
				"| --- | --- |",
				"| a\\\\\\|b | ok |",
				"| a\\\\\\\\\\|b | ok |",
				"| C:\\Users\\alice\\docs | ok |",
				"| C:\\dir\\ | ok |",
			].join("\n"),
		);
		const html = Bun.markdown.html(markdown);
		expect(html.match(/<td>/g)).toHaveLength(samples.length * 2);
		for (const sample of samples) expect(html).toContain(`<td>${sample}</td>`);
	});

	it("resolves locale-dependent built-in date/time ids 34, 35, 52, 53, 55, and 56 from the value", async () => {
		const ids = [34, 35, 52, 53, 55, 56];
		const localeStyles = `<styleSheet xmlns="${NS}"><cellXfs count="${ids.length}">${ids
			.map(id => `<xf numFmtId="${id}"/>`)
			.join("")}</cellXfs></styleSheet>`;
		const rows = [
			`<c r="A1" t="inlineStr"><is><t>Id</t></is></c><c r="B1" t="inlineStr"><is><t>Time</t></is></c><c r="C1" t="inlineStr"><is><t>Date</t></is></c><c r="D1" t="inlineStr"><is><t>DateTime</t></is></c><c r="E1" t="inlineStr"><is><t>Neg</t></is></c>`,
			...ids.map(
				(id, i) =>
					`<c r="A${i + 2}" t="inlineStr"><is><t>${id}</t></is></c><c r="B${i + 2}" s="${i}"><v>0.5</v></c><c r="C${i + 2}" s="${i}"><v>46361</v></c><c r="D${i + 2}" s="${i}"><v>46361.5</v></c><c r="E${i + 2}" s="${i}"><v>-5</v></c>`,
			),
		];
		const input = await workbook([], rows, { stylesXml: localeStyles });

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			[
				"## Data",
				"",
				"| Id | Time | Date | DateTime | Neg |",
				"| --- | --- | --- | --- | --- |",
				...ids.map(id => `| ${id} | 12:00:00 | 2026-12-05 | 2026-12-05 12:00:00 | -5 (serial number) |`),
			].join("\n"),
		);
	});

	it("keeps the fractional seconds that a time format shows and labels negative clock times", async () => {
		const fractionStyles = `<styleSheet xmlns="${NS}">
<numFmts count="4">
	<numFmt numFmtId="164" formatCode="[h]:mm:ss.000"/>
	<numFmt numFmtId="165" formatCode="yyyy-mm-dd hh:mm:ss.00"/>
	<numFmt numFmtId="166" formatCode="hh:mm:ss"/>
	<numFmt numFmtId="167" formatCode="hh:mm:ss&quot;.000&quot;"/>
</numFmts>
<cellXfs count="5"><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="166"/><xf numFmtId="47"/><xf numFmtId="167"/></cellXfs>
</styleSheet>`;
		const cases: Array<[style: number, serial: number, shown: string]> = [
			[0, 0.123 / 86_400, "00:00:00.123"],
			[0, 90_000.5 / 86_400, "25:00:00.500"],
			[0, -1.25 / 86_400, "-00:00:01.250"],
			[1, 46361 + 45_296.78 / 86_400, "2026-12-05 12:34:56.78"],
			[1, 46361 + 86_399.999 / 86_400, "2026-12-06 00:00:00.00"],
			[2, 1.4 / 86_400, "00:00:01"],
			[3, 61.5 / 86_400, "00:01:01.5"],
			[4, 1.4 / 86_400, "00:00:01"],
			[2, -0.25, "-0.25 (serial number)"],
			[2, -1, "-1 (serial number)"],
		];
		const input = await workbook(
			[],
			[
				`<c r="A1" t="inlineStr"><is><t>Value</t></is></c>`,
				...cases.map(([style, serial], i) => `<c r="A${i + 2}" s="${style}"><v>${serial}</v></c>`),
			],
			{ stylesXml: fractionStyles },
		);

		const { markdown } = await new XlsxConverter().convert(input, { extension: ".xlsx" });

		expect(markdown).toBe(
			["## Data", "", "| Value |", "| --- |", ...cases.map(([, , shown]) => `| ${shown} |`)].join("\n"),
		);
	});
});
