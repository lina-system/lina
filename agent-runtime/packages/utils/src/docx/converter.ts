import * as fs from "node:fs/promises";
import * as path from "node:path";
import { ZipPackage } from "../ar";
import { attribute, childElements, descendants, firstChild, localName, parseXml, type XmlElement } from "./xml";

export interface DocxMessage {
	readonly type: "warning" | "error";
	readonly message: string;
}

export interface DocxResult {
	readonly value: string;
	readonly messages: DocxMessage[];
}

export type DocxInput =
	| { readonly buffer: Uint8Array; readonly path?: never }
	| { readonly path: string; readonly buffer?: never };

export interface DocxImage {
	readonly contentType: string;
	readonly altText: string;
	read(encoding: "base64"): Promise<string>;
	readBytes(): Promise<Uint8Array>;
}

export type ImageAttributes = Readonly<Record<string, string>>;
export type ImageAttributeConverter = (image: DocxImage) => ImageAttributes | Promise<ImageAttributes>;
export interface ImageConverter {
	readonly convert: ImageAttributeConverter;
}

export interface ConvertToHtmlOptions {
	readonly convertImage?: ImageConverter;
	readonly styleMap?: string | readonly string[];
	readonly includeDefaultStyleMap?: boolean;
}

export const images = {
	imgElement(convert: ImageAttributeConverter): ImageConverter {
		return { convert };
	},
};

interface Relationship {
	readonly target: string;
	readonly external: boolean;
}

interface Formatting {
	readonly bold?: boolean;
	readonly italic?: boolean;
	readonly strike?: boolean;
	readonly vertical?: "subscript" | "superscript";
}

interface NumberingReference {
	readonly id: string;
	readonly level: number;
}

interface Style {
	readonly id: string;
	readonly type: "paragraph" | "character";
	readonly name: string;
	readonly basedOn?: string;
	readonly formatting: Formatting;
	readonly numbering?: NumberingReference;
	readonly isDefault: boolean;
}

interface CustomStyle {
	readonly kind: "paragraph" | "character";
	readonly styleName: string;
	readonly tag: string;
}

interface ParagraphBlock {
	readonly kind: "paragraph";
	readonly html: string;
	readonly tag: string;
	readonly list?: { readonly level: number; readonly ordered: boolean };
}

type Block = ParagraphBlock | { readonly kind: "html"; readonly html: string };

interface ConversionContext {
	/** Lazily inflated DOCX members, capped on total inflated bytes. */
	readonly package: ZipPackage;
	readonly relationships: ReadonlyMap<string, Relationship>;
	readonly contentTypes: ReadonlyMap<string, string>;
	readonly styles: ReadonlyMap<string, Style>;
	readonly numbering: ReadonlyMap<string, ReadonlyMap<number, boolean>>;
	readonly messages: DocxMessage[];
	readonly warnedStyles: Set<string>;
	readonly customStyles: readonly CustomStyle[];
	readonly includeDefaultStyleMap: boolean;
	readonly convertImage: ImageConverter;
	readonly footnotes: ReadonlyMap<string, XmlElement>;
	readonly usedFootnotes: string[];
	readonly footnoteOrdinals: Map<string, number>;
}

const escapeText = (value: string): string =>
	value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

const escapeAttr = (value: string): string => escapeText(value).replaceAll('"', "&quot;");

function enabled(property: XmlElement | undefined): boolean | undefined {
	if (!property) return undefined;
	const value = attribute(property, "w:val")?.toLowerCase();
	return value !== "0" && value !== "false" && value !== "off" && value !== "none";
}

function formattingFromProperties(properties: XmlElement | undefined): Formatting {
	if (!properties) return {};
	const vertical = attribute(firstChild(properties, "vertAlign"), "w:val");
	return {
		bold: enabled(firstChild(properties, "b")),
		italic: enabled(firstChild(properties, "i")),
		strike: enabled(firstChild(properties, "strike")) ?? enabled(firstChild(properties, "dstrike")),
		vertical: vertical === "subscript" || vertical === "superscript" ? vertical : undefined,
	};
}

function mergeFormatting(base: Formatting, override: Formatting): Formatting {
	return {
		bold: override.bold ?? base.bold,
		italic: override.italic ?? base.italic,
		strike: override.strike ?? base.strike,
		vertical: override.vertical ?? base.vertical,
	};
}

function parseNumberingReference(properties: XmlElement | undefined): NumberingReference | undefined {
	const numPr = firstChild(properties, "numPr");
	const id = attribute(firstChild(numPr, "numId"), "w:val");
	if (!id || id === "0") return undefined;
	return { id, level: Number.parseInt(attribute(firstChild(numPr, "ilvl"), "w:val") ?? "0", 10) || 0 };
}

function parseXmlRoot(xml: string | undefined, childName?: string): XmlElement[] {
	return xml ? childElements(parseXml(xml), childName) : [];
}

function parseStyles(xml: string | undefined): Map<string, Style> {
	const styles = new Map<string, Style>();
	for (const element of parseXmlRoot(xml, "style")) {
		const id = attribute(element, "w:styleId");
		const type = attribute(element, "w:type");
		if (!id || (type !== "paragraph" && type !== "character")) continue;
		const defAttr = attribute(element, "w:default");
		styles.set(id, {
			id,
			type,
			name: attribute(firstChild(element, "name"), "w:val") ?? id,
			basedOn: attribute(firstChild(element, "basedOn"), "w:val"),
			formatting: formattingFromProperties(firstChild(element, "rPr")),
			numbering: parseNumberingReference(firstChild(element, "pPr")),
			isDefault: defAttr === "1" || defAttr === "true",
		});
	}
	return styles;
}

function walkStyleChain(style: Style | undefined, styles: ReadonlyMap<string, Style>): Style[] {
	const chain: Style[] = [];
	const visited = new Set<string>();
	for (
		let current = style;
		current && !visited.has(current.id);
		current = current.basedOn ? styles.get(current.basedOn) : undefined
	) {
		visited.add(current.id);
		chain.push(current);
	}
	return chain;
}

function parseRelationships(xml: string | undefined): Map<string, Relationship> {
	const relationships = new Map<string, Relationship>();
	for (const element of parseXmlRoot(xml, "Relationship")) {
		const id = attribute(element, "Id");
		const target = attribute(element, "Target");
		if (id && target) relationships.set(id, { target, external: attribute(element, "TargetMode") === "External" });
	}
	return relationships;
}

function parseContentTypes(xml: string | undefined): Map<string, string> {
	const types = new Map<string, string>();
	for (const element of parseXmlRoot(xml)) {
		const contentType = attribute(element, "ContentType");
		if (!contentType) continue;
		const name = localName(element.name);
		if (name === "Default") {
			const ext = attribute(element, "Extension")?.toLowerCase();
			if (ext) types.set(`.${ext}`, contentType);
		} else if (name === "Override") {
			const part = attribute(element, "PartName");
			if (part) types.set(part.startsWith("/") ? part.slice(1) : part, contentType);
		}
	}
	return types;
}

function parseNumbering(xml: string | undefined): Map<string, ReadonlyMap<number, boolean>> {
	const result = new Map<string, ReadonlyMap<number, boolean>>();
	if (!xml) return result;
	const root = parseXml(xml);
	const abstractLevels = new Map<string, Map<number, boolean>>();
	for (const abstract of childElements(root, "abstractNum")) {
		const id = attribute(abstract, "w:abstractNumId");
		if (!id) continue;
		const levels = new Map<number, boolean>();
		for (const level of childElements(abstract, "lvl")) {
			levels.set(
				Number.parseInt(attribute(level, "w:ilvl") ?? "0", 10) || 0,
				attribute(firstChild(level, "numFmt"), "w:val") !== "bullet",
			);
		}
		abstractLevels.set(id, levels);
	}
	for (const number of childElements(root, "num")) {
		const id = attribute(number, "w:numId");
		const abstractId = attribute(firstChild(number, "abstractNumId"), "w:val");
		if (id && abstractId) result.set(id, abstractLevels.get(abstractId) ?? new Map());
	}
	return result;
}

function parseFootnotes(xml: string | undefined): Map<string, XmlElement> {
	const notes = new Map<string, XmlElement>();
	for (const element of parseXmlRoot(xml, "footnote")) {
		const id = attribute(element, "w:id");
		if (id && !id.startsWith("-")) notes.set(id, element);
	}
	return notes;
}

function parseCustomStyles(styleMap: string | readonly string[] | undefined): CustomStyle[] {
	const lines = typeof styleMap === "string" ? styleMap.split("\n") : (styleMap ?? []);
	const mappings: CustomStyle[] = [];
	for (const line of lines) {
		const match = /^\s*(p|r)\s*\[style-name\s*=\s*['"]([^'"]+)['"]\]\s*=>\s*([\w-]+)/i.exec(line);
		if (match)
			mappings.push({
				kind: match[1].toLowerCase() === "p" ? "paragraph" : "character",
				styleName: match[2],
				tag: match[3],
			});
	}
	return mappings;
}

const IMAGE_MIME: Readonly<Record<string, string>> = Object.assign(Object.create(null), {
	bmp: "image/bmp",
	gif: "image/gif",
	jpeg: "image/jpeg",
	jpg: "image/jpeg",
	png: "image/png",
	svg: "image/svg+xml",
	tif: "image/tiff",
	tiff: "image/tiff",
	webp: "image/webp",
});

function styleMapping(
	context: ConversionContext,
	style: Style | undefined,
	kind: "paragraph" | "character",
): CustomStyle | undefined {
	return style ? context.customStyles.find(m => m.kind === kind && m.styleName === style.name) : undefined;
}

function warnUnrecognisedStyle(
	context: ConversionContext,
	styleId: string,
	style: Style | undefined,
	kind: "paragraph" | "run",
): void {
	const key = `${kind}:${styleId}`;
	if (context.warnedStyles.has(key)) return;
	context.warnedStyles.add(key);
	context.messages.push({
		type: "warning",
		message: `Unrecognised ${kind} style: '${style?.name ?? styleId}' (Style ID: ${styleId})`,
	});
}

function paragraphTag(context: ConversionContext, styleId: string | undefined): string {
	if (!styleId) return "p";
	const style = context.styles.get(styleId);
	const custom = styleMapping(context, style, "paragraph");
	if (custom) return custom.tag;
	const heading = context.includeDefaultStyleMap
		? /^(?:heading\s*|heading)([1-6])$/i.exec(style?.name ?? styleId)
		: null;
	if (heading) return `h${heading[1]}`;
	if (!style?.isDefault && (style?.name ?? styleId).toLowerCase() !== "normal") {
		warnUnrecognisedStyle(context, styleId, style, "paragraph");
	}
	return "p";
}

function renderFormatting(value: string, formatting: Formatting): string {
	let html = value;
	if (formatting.strike) html = `<s>${html}</s>`;
	if (formatting.vertical === "subscript") html = `<sub>${html}</sub>`;
	else if (formatting.vertical === "superscript") html = `<sup>${html}</sup>`;
	if (formatting.italic) html = `<em>${html}</em>`;
	return formatting.bold ? `<strong>${html}</strong>` : html;
}

async function renderImage(element: XmlElement, context: ConversionContext): Promise<string> {
	const relationship = context.relationships.get(attribute(descendants(element, "blip")[0], "r:embed") ?? "");
	if (!relationship || relationship.external) return "";
	const memberPath = relationship.target.startsWith("/")
		? relationship.target.slice(1)
		: path.posix.normalize(path.posix.join("word", relationship.target));
	const docx = context.package;
	if (!docx.members.has(memberPath)) {
		context.messages.push({ type: "warning", message: `Could not find image ${memberPath}` });
		return "";
	}
	const docPr = descendants(element, "docPr")[0];
	const extension = path.posix.extname(memberPath).toLowerCase();
	const readBytes = async (): Promise<Uint8Array> => {
		const bytes = await docx.readBytes(memberPath);
		if (!bytes) throw new Error(`Could not find image ${memberPath}`);
		return bytes;
	};
	const image: DocxImage = {
		contentType:
			context.contentTypes.get(memberPath) ??
			context.contentTypes.get(extension) ??
			IMAGE_MIME[extension.slice(1)] ??
			"application/octet-stream",
		altText: attribute(docPr, "descr") ?? attribute(docPr, "title") ?? "",
		async read(encoding: "base64"): Promise<string> {
			if (encoding !== "base64") throw new Error(`Unsupported image encoding: ${encoding}`);
			const bytes = await readBytes();
			return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
		},
		readBytes,
	};
	const attrs = Object.entries(await context.convertImage.convert(image))
		.filter((entry): entry is [string, string] => typeof entry[1] === "string")
		.sort(([left], [right]) => left.localeCompare(right))
		.map(([name, value]) => `${name}="${escapeAttr(value)}"`)
		.join(" ");
	return attrs ? `<img ${attrs} />` : "<img />";
}

function renderFootnoteReference(element: XmlElement, context: ConversionContext): string {
	const id = attribute(element, "w:id");
	if (!id || !context.footnotes.has(id)) return "";
	let ordinal = context.footnoteOrdinals.get(id);
	if (ordinal === undefined) {
		ordinal = context.usedFootnotes.length + 1;
		context.footnoteOrdinals.set(id, ordinal);
		context.usedFootnotes.push(id);
	}
	const safe = escapeAttr(id);
	return `<sup><a href="#footnote-${safe}" id="footnote-ref-${safe}">[${ordinal}]</a></sup>`;
}

async function renderInlineChildren(element: XmlElement, context: ConversionContext): Promise<string> {
	let html = "";
	for (const child of element.children) {
		if (child.kind === "text") continue;
		const name = localName(child.name);
		if (name === "r") {
			html += await renderRun(child, context);
		} else if (name === "hyperlink") {
			const contents = await renderInlineChildren(child, context);
			const relationshipId = attribute(child, "r:id");
			const anchor = attribute(child, "w:anchor");
			const target = relationshipId
				? context.relationships.get(relationshipId)?.target
				: anchor
					? `#${anchor}`
					: undefined;
			html += target ? `<a href="${escapeAttr(target)}">${contents}</a>` : contents;
		} else if (name !== "del") {
			html += await renderInlineChildren(child, context);
		}
	}
	return html;
}

async function renderRun(run: XmlElement, context: ConversionContext): Promise<string> {
	const properties = firstChild(run, "rPr");
	const styleId = attribute(firstChild(properties, "rStyle"), "w:val");
	const style = styleId ? context.styles.get(styleId) : undefined;
	const custom = styleMapping(context, style, "character");
	const baseFmt = walkStyleChain(style, context.styles).reduceRight<Formatting>(
		(acc, item) => mergeFormatting(acc, item.formatting),
		{},
	);
	let formatting = mergeFormatting(baseFmt, formattingFromProperties(properties));
	if (styleId && !custom) {
		if (context.includeDefaultStyleMap && (style?.name ?? styleId).toLowerCase() === "strong") {
			formatting = { ...formatting, bold: true };
		} else {
			warnUnrecognisedStyle(context, styleId, style, "run");
		}
	}
	let value = "";
	for (const child of childElements(run)) {
		const name = localName(child.name);
		if (name === "t" || name === "instrText") {
			for (const node of child.children) if (node.kind === "text") value += escapeText(node.value);
		} else if (name === "tab") value += "\t";
		else if (name === "br") {
			if (attribute(child, "w:type") !== "page") value += "<br />";
		} else if (name === "noBreakHyphen") value += "‑";
		else if (name === "softHyphen") value += "­";
		else if (name === "drawing" || name === "pict") value += await renderImage(child, context);
		else if (name === "footnoteReference") value += renderFootnoteReference(child, context);
	}
	const html = renderFormatting(value, formatting);
	return custom ? `<${custom.tag}>${html}</${custom.tag}>` : html;
}

async function parseParagraph(element: XmlElement, context: ConversionContext): Promise<ParagraphBlock | undefined> {
	const properties = firstChild(element, "pPr");
	const styleId = attribute(firstChild(properties, "pStyle"), "w:val");
	const style = styleId ? context.styles.get(styleId) : undefined;
	const tag = paragraphTag(context, styleId);
	const numRef =
		parseNumberingReference(properties) ?? walkStyleChain(style, context.styles).find(s => s.numbering)?.numbering;
	const html = await renderInlineChildren(element, context);
	if (!html && !numRef) return undefined;
	const ordered = numRef ? (context.numbering.get(numRef.id)?.get(numRef.level) ?? true) : true;
	return { kind: "paragraph", html, tag, list: numRef ? { level: numRef.level, ordered } : undefined };
}

function renderList(
	items: readonly ParagraphBlock[],
	start: number,
	level: number,
): { readonly html: string; readonly next: number } {
	const ordered = items[start].list?.ordered ?? true;
	const tag = ordered ? "ol" : "ul";
	let html = `<${tag}>`;
	let index = start;
	while (index < items.length) {
		const item = items[index];
		const list = item.list;
		if (!list || list.level !== level || list.ordered !== ordered) break;
		html += `<li>${item.html}`;
		index++;
		while (index < items.length && (items[index].list?.level ?? -1) > level) {
			const nested = renderList(items, index, items[index].list?.level ?? level + 1);
			html += nested.html;
			index = nested.next;
		}
		html += "</li>";
	}
	return { html: `${html}</${tag}>`, next: index };
}

function renderBlocks(blocks: readonly Block[]): string {
	let html = "";
	for (let index = 0; index < blocks.length;) {
		const block = blocks[index];
		if (block.kind === "html") {
			html += block.html;
			index++;
			continue;
		}
		if (!block.list) {
			html += `<${block.tag}>${block.html}</${block.tag}>`;
			index++;
			continue;
		}
		const listItems: ParagraphBlock[] = [];
		while (index < blocks.length) {
			const candidate = blocks[index];
			if (candidate.kind !== "paragraph" || !candidate.list) break;
			listItems.push(candidate);
			index++;
		}
		for (let itemIndex = 0; itemIndex < listItems.length;) {
			const rendered = renderList(listItems, itemIndex, listItems[itemIndex].list?.level ?? 0);
			html += rendered.html;
			itemIndex = rendered.next;
		}
	}
	return html;
}

async function renderTable(element: XmlElement, context: ConversionContext): Promise<string> {
	type Cell = { html: string; columnSpan: number; rowSpan: number };
	const rows: Cell[][] = [];
	let active = new Map<number, Cell>();
	for (const rowElement of childElements(element, "tr")) {
		const row: Cell[] = [];
		const nextActive = new Map<number, Cell>();
		let column = 0;
		const extended = new Set<Cell>();
		for (const cellElement of childElements(rowElement, "tc")) {
			const properties = firstChild(cellElement, "tcPr");
			const columnSpan = Number.parseInt(attribute(firstChild(properties, "gridSpan"), "w:val") ?? "1", 10) || 1;
			const vMerge = firstChild(properties, "vMerge");
			const merge = vMerge ? (attribute(vMerge, "w:val") === "restart" ? "restart" : "continue") : undefined;
			const cellHtml = renderBlocks(await parseBlocks(childElements(cellElement), context));
			const origin = merge === "continue" ? active.get(column) : undefined;
			if (origin) {
				if (!extended.has(origin)) {
					origin.rowSpan++;
					extended.add(origin);
				}
				for (let offset = 0; offset < columnSpan; offset++) nextActive.set(column + offset, origin);
			} else {
				const cell: Cell = { html: cellHtml, columnSpan, rowSpan: 1 };
				row.push(cell);
				if (merge === "restart") {
					for (let offset = 0; offset < columnSpan; offset++) nextActive.set(column + offset, cell);
				}
			}
			column += columnSpan;
		}
		rows.push(row);
		active = nextActive;
	}
	let html = "<table>";
	for (const row of rows) {
		html += "<tr>";
		for (const cell of row) {
			const col = cell.columnSpan > 1 ? ` colspan="${cell.columnSpan}"` : "";
			const span = cell.rowSpan > 1 ? ` rowspan="${cell.rowSpan}"` : "";
			html += `<td${col}${span}>${cell.html}</td>`;
		}
		html += "</tr>";
	}
	return `${html}</table>`;
}

async function parseBlocks(elements: readonly XmlElement[], context: ConversionContext): Promise<Block[]> {
	const blocks: Block[] = [];
	for (const element of elements) {
		const name = localName(element.name);
		if (name === "p") {
			const paragraph = await parseParagraph(element, context);
			if (paragraph) blocks.push(paragraph);
		} else if (name === "tbl") {
			blocks.push({ kind: "html", html: await renderTable(element, context) });
		} else if (name === "sdt" || name === "customXml") {
			blocks.push(...(await parseBlocks(childElements(element), context)));
		}
	}
	return blocks;
}

async function renderFootnotes(context: ConversionContext): Promise<string> {
	if (context.usedFootnotes.length === 0) return "";
	let html = "<ol>";
	for (const id of context.usedFootnotes) {
		const element = context.footnotes.get(id);
		if (!element) continue;
		let contents = renderBlocks(await parseBlocks(childElements(element), context));
		const safe = escapeAttr(id);
		const backlink = `<a href="#footnote-ref-${safe}">↑</a>`;
		const lastP = contents.lastIndexOf("</p>");
		contents = lastP === -1 ? contents + backlink : `${contents.slice(0, lastP)} ${backlink}${contents.slice(lastP)}`;
		html += `<li id="footnote-${safe}">${contents}</li>`;
	}
	return `${html}</ol>`;
}

/** Convert a DOCX buffer or path to mammoth-compatible HTML. */
export async function convertToHtml(input: DocxInput, options: ConvertToHtmlOptions = {}): Promise<DocxResult> {
	const bytes = "buffer" in input && input.buffer ? input.buffer : await fs.readFile(input.path);
	const docx = await ZipPackage.open(bytes);
	const documentXml = await docx.readText("word/document.xml");
	if (!documentXml) throw new Error("Invalid DOCX: missing word/document.xml");
	const defaultImage = images.imgElement(async image => ({
		alt: image.altText,
		src: `data:${image.contentType};base64,${await image.read("base64")}`,
	}));
	const context: ConversionContext = {
		package: docx,
		relationships: parseRelationships(await docx.readText("word/_rels/document.xml.rels")),
		contentTypes: parseContentTypes(await docx.readText("[Content_Types].xml")),
		styles: parseStyles(await docx.readText("word/styles.xml")),
		numbering: parseNumbering(await docx.readText("word/numbering.xml")),
		messages: [],
		warnedStyles: new Set(),
		customStyles: parseCustomStyles(options.styleMap),
		includeDefaultStyleMap: options.includeDefaultStyleMap !== false,
		convertImage: options.convertImage ?? defaultImage,
		footnotes: parseFootnotes(await docx.readText("word/footnotes.xml")),
		usedFootnotes: [],
		footnoteOrdinals: new Map(),
	};
	const body = firstChild(parseXml(documentXml), "body");
	if (!body) throw new Error("Invalid DOCX: missing document body");
	const value = renderBlocks(await parseBlocks(childElements(body), context)) + (await renderFootnotes(context));
	return { value, messages: context.messages };
}
