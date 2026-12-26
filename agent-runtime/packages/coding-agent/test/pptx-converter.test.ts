import { describe, expect, it } from "bun:test";
import { encodeArchive } from "@lina-agent-runtime/utils/ar";
import { PptxConverter } from "../src/markit/converters/pptx";

async function deck(slideXml: string): Promise<Buffer> {
	const bytes = await encodeArchive("zip", [
		[
			"ppt/presentation.xml",
			`<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>`,
		],
		[
			"ppt/_rels/presentation.xml.rels",
			`<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>`,
		],
		["ppt/slides/slide1.xml", slideXml],
	]);
	return Buffer.from(bytes);
}

describe("PptxConverter", () => {
	it("escapes pipes and backslashes before pipes in table cells without altering plain paths", async () => {
		const cell = (text: string) => `<a:tc><a:txBody><a:p><a:r><a:t>${text}</a:t></a:r></a:p></a:txBody></a:tc>`;
		const input = await deck(
			`<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:graphicFrame><a:graphic><a:graphicData><a:tbl><a:tr>${cell("Value")}${cell("Path")}</a:tr><a:tr>${cell("a\\|b")}${cell("C:\\Users\\alice\\docs")}</a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame></p:spTree></p:cSld></p:sld>`,
		);

		const { markdown } = await new PptxConverter().convert(input, { extension: ".pptx" });

		expect(markdown).toBe(
			["<!-- Slide 1 -->", "| Value | Path |", "| --- | --- |", "| a\\\\\\|b | C:\\Users\\alice\\docs |"].join("\n"),
		);
		const html = Bun.markdown.html(markdown);
		expect(html.match(/<td>/g)).toHaveLength(2);
		expect(html).toContain("<td>a\\|b</td>");
		expect(html).toContain("<td>C:\\Users\\alice\\docs</td>");
	});
});
