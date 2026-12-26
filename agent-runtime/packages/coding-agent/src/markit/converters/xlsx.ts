// Adapted from markit-ai (MIT). See ../NOTICE.

import { type ConversionResult, type Converter, type StreamInfo, streamMatches } from "../types";
import { formatMarkdownTable } from "./table";
import { createConverterXmlParser } from "./xml";
import { ZipPackage } from "@lina-agent-runtime/utils/ar";

const EXTENSIONS = [".xlsx"];
const MIMETYPES = ["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"];

const MAX_XLSX_COL = 16_383; // XFD (0-based)
const MAX_XLSX_ROW = 1_048_576;
const MAX_EMPTY_COL_GAP = 16;
const MAX_EMPTY_COL_GAP_TOTAL = 64;
const SECONDS_PER_DAY = 86_400;
const MS_PER_DAY = 86_400_000;
const MAX_1900_SERIAL = 2_958_465; // 9999-12-31
const MIN_1904_SERIAL = -693_594; // 0001-01-01 relative to 1904-01-01
const MAX_1904_SERIAL = 2_957_003; // 9999-12-31 relative to 1904-01-01

const CELL_REF_RE = /^([A-Z]{1,3})([1-9]\d*)$/;
const NON_NEG_INT_RE = /^\d+$/;
const FORMAT_CONDITION_RE = /\[\s*(?:<>|<=|>=|<|>|=)\s*-?\d/;

const BUILTIN_NUMBER_FORMATS = new Set([
	0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 37, 38, 39, 40, 41, 42, 43, 44, 48, 49,
]);
const BUILTIN_DATE_FORMATS = new Set([14, 15, 16, 17, 27, 28, 29, 30, 31, 36, 50, 51, 54, 57, 58]);
const BUILTIN_TIME_FORMATS = new Set([18, 19, 20, 21, 32, 33, 45, 47]);
// ECMA-376 Part 1, 18.8.30: these ids are dates in some CJK locales (e.g. ja-JP, ko-KR, zh-CN for 52/53)
// and times in others (zh-TW/zh-CN for 34/35/55/56, zh-TW for 52/53).
const BUILTIN_LOCALE_DATE_OR_TIME_FORMATS = new Set([34, 35, 52, 53, 55, 56]);
const BUILTIN_DATETIME_FORMAT = 22;
const BUILTIN_ELAPSED_TIME_FORMAT = 46;
const BUILTIN_TENTHS_FORMAT = 47;

type ValueKind = "number" | "date" | "datetime" | "time" | "elapsed_time" | "date_or_time" | "ambiguous_date";

/** A text value: bare string, or a `{ "#text" }` node when the element carries attributes. */
type XmlText = string | { "#text"?: string };

interface RichTextRun {
	t?: XmlText;
}
interface StringItem {
	t?: XmlText;
	r?: RichTextRun | RichTextRun[];
}
interface Cell {
	"@_r"?: string;
	"@_s"?: string;
	"@_t"?: string;
	v?: string;
	is?: StringItem;
}
interface Row {
	c?: Cell | Cell[];
}
interface WorksheetDoc {
	worksheet?: {
		sheetData?: { row?: Row | Row[] };
	};
}
interface Sheet {
	"@_name": string;
	"@_r:id": string;
}
interface WorkbookDoc {
	workbook?: {
		workbookPr?: { "@_date1904"?: string };
		sheets?: { sheet?: Sheet | Sheet[] };
	};
}
interface SharedStringsDoc {
	sst?: { si?: StringItem | StringItem[] };
}
interface NumFmt {
	"@_numFmtId"?: string;
	"@_formatCode"?: string;
}
interface Xf {
	"@_numFmtId"?: string;
}
interface StyleSheetDoc {
	styleSheet?: {
		numFmts?: { numFmt?: NumFmt | NumFmt[] };
		cellXfs?: { xf?: Xf | Xf[] };
	};
}
interface StyleInfo {
	hasStyles: boolean;
	cellXfs: Array<number | null>;
	customNumFmts: Map<number, string>;
}
interface Relationship {
	"@_Id": string;
	"@_Target": string;
}
interface RelationshipsDoc {
	Relationships?: { Relationship?: Relationship | Relationship[] };
}

export class XlsxConverter implements Converter {
	name = "xlsx";

	accepts(streamInfo: StreamInfo): boolean {
		return streamMatches(streamInfo, EXTENSIONS, MIMETYPES);
	}

	async convert(input: Buffer, _streamInfo: StreamInfo): Promise<ConversionResult> {
		const zip = await ZipPackage.open(input);
		// Cell text must survive verbatim: numeric coercion would round long digit
		// strings and strip leading zeros from shared/inline strings.
		const parser = createConverterXmlParser({ parseTagValue: false });
		// Parse shared strings
		const ssXml = await zip.readText("xl/sharedStrings.xml");
		const ss = ssXml ? (parser.parse(ssXml) as SharedStringsDoc) : null;
		const siList = ss?.sst?.si;
		const shared = toArray(siList);
		// Parse styles for date/number format classification
		const stylesXml = await zip.readText("xl/styles.xml");
		const styles = parseStyles(stylesXml, parser);
		// Parse workbook for sheet names and date system
		const wbXml = await zip.readText("xl/workbook.xml");
		if (!wbXml) throw new Error("Invalid XLSX: missing workbook.xml");
		const wb = parser.parse(wbXml) as WorkbookDoc;
		const date1904 = isTruthyXmlBool(wb.workbook?.workbookPr?.["@_date1904"]);
		const sheets = toArray(wb.workbook?.sheets?.sheet);
		// Parse workbook rels to map rIds to sheet files
		const relsXml = await zip.readText("xl/_rels/workbook.xml.rels");
		const rels = relsXml ? (parser.parse(relsXml) as RelationshipsDoc) : null;
		const relList = toArray(rels?.Relationships?.Relationship);
		const relMap = new Map<string, string>();
		for (const r of relList) {
			relMap.set(r["@_Id"], r["@_Target"]);
		}
		const sections: string[] = [];
		for (const sheet of sheets) {
			const sheetName = sheet["@_name"];
			const rId = sheet["@_r:id"];
			const target = relMap.get(rId);
			if (!target) continue;
			const sheetPath = target.startsWith("/") ? target.slice(1) : `xl/${target}`;
			const sheetXml = await zip.readText(sheetPath);
			if (!sheetXml) continue;
			const parsed = parser.parse(sheetXml) as WorksheetDoc;
			const rows = toArray(parsed.worksheet?.sheetData?.row);
			if (rows.length === 0) continue;
			const parsedRows: Array<Map<number, string>> = [];
			const usedColSet = new Set<number>();
			for (const row of rows) {
				const cells = toArray(row.c);
				const cellMap = new Map<number, string>();
				let nextCol = 0;
				for (const cell of cells) {
					const rawRef = cell["@_r"];
					let col: number;
					if (rawRef !== undefined) {
						const ref = parseCellRef(rawRef);
						if (ref) {
							col = ref.col;
							nextCol = col + 1;
						} else {
							col = nextCol++;
						}
					} else {
						col = nextCol++;
					}
					const value = this.getCellValue(cell, shared, styles, date1904);
					cellMap.set(col, value);
					// Blank cells without references still hold a column position in legacy rows;
					// stray blank referenced cells must not widen the table.
					if (value !== "" || rawRef === undefined) usedColSet.add(col);
				}
				parsedRows.push(cellMap);
			}
			const columns = projectColumns(usedColSet);
			if (columns.length === 0) continue;
			const tableRows = parsedRows.map(row => columns.map(col => row.get(col) ?? ""));
			sections.push(`## ${sheetName}`);
			sections.push(formatMarkdownTable(tableRows));
		}
		return { markdown: sections.join("\n\n") };
	}

	getCellValue(cell: Cell, shared: StringItem[], styles: StyleInfo, date1904: boolean): string {
		// Shared string
		if (cell["@_t"] === "s") {
			return this.getSharedString(shared, Number(cell.v));
		}
		// Inline string
		if (cell["@_t"] === "inlineStr") {
			const is = cell.is;
			if (!is) return "";
			if (is.t != null) return textValue(is.t);
			if (is.r)
				return toArray(is.r)
					.map(r => textValue(r.t))
					.join("");
			return "";
		}
		// Boolean
		if (cell["@_t"] === "b") {
			return cell.v === "1" ? "TRUE" : "FALSE";
		}
		// ISO date cell
		if (cell["@_t"] === "d") {
			return cell.v ?? "";
		}
		// Number or formula result
		if (cell.v != null) {
			if (cell["@_t"] === undefined || cell["@_t"] === "n") {
				const kind = classifyCellStyle(cell["@_s"], styles, cell.v);
				if (kind !== "number")
					return formatExcelSerial(cell.v, kind, date1904, secondDecimals(cell["@_s"], styles));
			}
			return cell.v;
		}
		return "";
	}

	getSharedString(shared: StringItem[], idx: number): string {
		const si = shared[idx];
		if (!si) return "";
		// Simple text
		if (si.t != null) return textValue(si.t);
		// Rich text runs
		if (si.r) {
			return toArray(si.r)
				.map(r => textValue(r.t))
				.join("");
		}
		return "";
	}
}

function parseStyles(stylesXml: string | undefined, parser: { parse(xml: string): unknown }): StyleInfo {
	if (!stylesXml) return { hasStyles: false, cellXfs: [], customNumFmts: new Map() };
	const doc = parser.parse(stylesXml) as StyleSheetDoc;
	const customNumFmts = new Map<number, string>();
	for (const nf of toArray(doc.styleSheet?.numFmts?.numFmt)) {
		const idRaw = nf["@_numFmtId"];
		const code = nf["@_formatCode"];
		if (idRaw !== undefined && NON_NEG_INT_RE.test(idRaw) && code !== undefined) {
			customNumFmts.set(Number(idRaw), code);
		}
	}
	const cellXfs: Array<number | null> = [];
	for (const xf of toArray(doc.styleSheet?.cellXfs?.xf)) {
		const idRaw = xf["@_numFmtId"];
		// OOXML defaults an omitted numFmtId on <xf> to 0 (General).
		if (idRaw === undefined) cellXfs.push(0);
		else if (NON_NEG_INT_RE.test(idRaw)) cellXfs.push(Number(idRaw));
		else cellXfs.push(null);
	}
	return { hasStyles: true, cellXfs, customNumFmts };
}

function classifyCellStyle(styleAttr: string | undefined, styles: StyleInfo, rawValue: string): ValueKind {
	if (styleAttr === undefined || !styles.hasStyles || !NON_NEG_INT_RE.test(styleAttr)) return "number";
	const styleIdx = Number(styleAttr);
	if (styleIdx >= styles.cellXfs.length) return "number";
	const numFmtId = styles.cellXfs[styleIdx];
	if (numFmtId === null || numFmtId === undefined) return "number";
	const customCode = styles.customNumFmts.get(numFmtId);
	if (customCode !== undefined) return classifyFormatCode(customCode, rawValue);
	if (BUILTIN_NUMBER_FORMATS.has(numFmtId)) return "number";
	if (BUILTIN_DATE_FORMATS.has(numFmtId)) return "date";
	if (numFmtId === BUILTIN_DATETIME_FORMAT) return "datetime";
	if (BUILTIN_TIME_FORMATS.has(numFmtId)) return "time";
	if (BUILTIN_LOCALE_DATE_OR_TIME_FORMATS.has(numFmtId)) return "date_or_time";
	if (numFmtId === BUILTIN_ELAPSED_TIME_FORMAT) return "elapsed_time";
	return "number";
}

/** How many decimals of a second the cell's format shows; Excel allows up to three. */
function secondDecimals(styleAttr: string | undefined, styles: StyleInfo): number {
	const numFmtId = styles.cellXfs[Number(styleAttr)];
	if (numFmtId === null || numFmtId === undefined) return 0;
	const customCode = styles.customNumFmts.get(numFmtId);
	if (customCode === undefined) return numFmtId === BUILTIN_TENTHS_FORMAT ? 1 : 0;
	return /s\]?\.(0{1,3})/i.exec(stripFormatLiterals(customCode))?.[1]?.length ?? 0;
}

function classifyFormatCode(code: string, rawValue: string): ValueKind {
	const sections = splitFormatSections(code).slice(0, 3);
	const nonEmpty = sections.filter(section => section.trim() !== "");
	if (nonEmpty.length === 0) return "number";
	const kinds = new Set<ValueKind>(nonEmpty.map(classifyFormatSection));
	if (kinds.size === 1) return kinds.values().next().value ?? "number";
	if (![...kinds].some(kind => kind !== "number")) return "number";
	if (nonEmpty.some(section => FORMAT_CONDITION_RE.test(stripFormatLiterals(section)))) return "ambiguous_date";
	const num = Number(rawValue);
	if (!Number.isFinite(num)) return "number";
	const chosen =
		sections.length === 2
			? num >= 0
				? sections[0]!
				: sections[1]!
			: num > 0
				? sections[0]!
				: num < 0
					? sections[1]!
					: sections[2]!;
	if (chosen.trim() === "") return "number";
	return classifyFormatSection(chosen);
}

function splitFormatSections(code: string): string[] {
	const sections: string[] = [];
	let start = 0;
	let inQuote = false;
	let inBracket = false;
	for (let i = 0; i < code.length; i++) {
		const ch = code[i]!;
		if (inQuote) {
			if (ch === '"') inQuote = false;
			continue;
		}
		if (ch === "\\" || ch === "_" || ch === "*") {
			i++;
			continue;
		}
		if (ch === '"') {
			inQuote = true;
			continue;
		}
		if (inBracket) {
			if (ch === "]") inBracket = false;
			continue;
		}
		if (ch === "[") {
			inBracket = true;
			continue;
		}
		if (ch === ";") {
			sections.push(code.slice(start, i));
			start = i + 1;
		}
	}
	sections.push(code.slice(start));
	return sections;
}

function stripFormatLiterals(section: string): string {
	let out = "";
	let inQuote = false;
	for (let i = 0; i < section.length; i++) {
		const ch = section[i]!;
		if (inQuote) {
			if (ch === '"') inQuote = false;
			continue;
		}
		if (ch === '"') {
			inQuote = true;
			continue;
		}
		if (ch === "\\" || ch === "_" || ch === "*") {
			i++;
			continue;
		}
		out += ch;
	}
	return out;
}

function classifyFormatSection(section: string): ValueKind {
	const clean = stripFormatLiterals(section);
	const trimmed = clean.trim();
	if (/^general$/i.test(trimmed)) return "number";
	if (/\[\$-f800\]/i.test(clean)) return "date";
	if (/\[\$-f400\]/i.test(clean)) return "time";
	const hasElapsed = /\[(?:h+|m+|s+)\]/i.test(clean);
	// Strip bracket tokens and scientific exponents after literal text has already been removed.
	const withoutBrackets = clean.replace(/\[[^\]]*\]/g, "").replace(/e[+-]/gi, "");
	const hasAmPm = /am\/pm|a\/p/i.test(withoutBrackets);
	const tokens = withoutBrackets.replace(/am\/pm|a\/p/gi, "").toLowerCase();
	const hasTime = hasAmPm || hasElapsed || /[hs]/.test(tokens);
	const hasDate = /[yd]/.test(tokens) || /e{2,}/.test(tokens) || (!hasTime && /m/.test(tokens));
	if (hasElapsed && !hasDate) return "elapsed_time";
	if (hasDate && hasTime) return "datetime";
	if (hasDate) return "date";
	if (hasTime) return "time";
	return "number";
}

function formatExcelSerial(
	raw: string,
	kind: Exclude<ValueKind, "number">,
	date1904: boolean,
	decimals: number,
): string {
	const serial = Number(raw);
	const ticksPerDay = SECONDS_PER_DAY * 10 ** decimals;
	if (!Number.isFinite(serial)) return raw;
	if (kind === "ambiguous_date") return `${raw} (serial number)`;
	if (kind === "date_or_time") {
		if (serial >= 0 && serial < 1) return formatHms(Math.round(serial * ticksPerDay) % ticksPerDay, decimals);
		const inBounds = date1904
			? serial >= MIN_1904_SERIAL && serial <= MAX_1904_SERIAL
			: serial >= 1 && serial <= MAX_1900_SERIAL;
		if (!inBounds) return `${raw} (serial number)`;
		if (Number.isInteger(serial)) return formatExcelDay(serial, date1904);
		return formatExcelDateTime(serial, date1904, decimals);
	}
	if (kind === "elapsed_time") {
		if (Math.abs(serial) > MAX_1900_SERIAL) return `${raw} (serial number)`;
		const sign = serial < 0 ? "-" : "";
		return `${sign}${formatHms(Math.round(Math.abs(serial) * ticksPerDay), decimals)}`;
	}
	if (kind === "time") {
		if (serial < 0) return `${raw} (serial number)`;
		return formatHms(Math.round((serial % 1) * ticksPerDay) % ticksPerDay, decimals);
	}
	if (date1904) {
		if (serial < MIN_1904_SERIAL || serial > MAX_1904_SERIAL) return `${raw} (serial number)`;
	} else {
		const minSerial = kind === "date" ? 1 : 0;
		if (serial < minSerial || serial > MAX_1900_SERIAL) return `${raw} (serial number)`;
	}
	if (kind === "date") return formatExcelDay(Math.floor(serial), date1904);
	return formatExcelDateTime(serial, date1904, decimals);
}

function formatExcelDateTime(serial: number, date1904: boolean, decimals: number): string {
	const ticksPerDay = SECONDS_PER_DAY * 10 ** decimals;
	const ticks = Math.round(serial * ticksPerDay);
	const day = Math.floor(ticks / ticksPerDay);
	return `${formatExcelDay(day, date1904)} ${formatHms(ticks - day * ticksPerDay, decimals)}`;
}

function formatExcelDay(day: number, date1904: boolean): string {
	if (!date1904 && day === 60) return "1900-02-29";
	const epoch = date1904 ? Date.UTC(1904, 0, 1) : day < 60 ? Date.UTC(1899, 11, 31) : Date.UTC(1899, 11, 30);
	const date = new Date(epoch + day * MS_PER_DAY);
	return `${String(date.getUTCFullYear()).padStart(4, "0")}-${pad2(date.getUTCMonth() + 1)}-${pad2(date.getUTCDate())}`;
}

/** Clock text of a count of ticks, where one second is `10 ** decimals` ticks. */
function formatHms(ticks: number, decimals: number): string {
	const ticksPerSecond = 10 ** decimals;
	const totalSeconds = Math.floor(ticks / ticksPerSecond);
	const hours = Math.floor(totalSeconds / 3600);
	const minutes = Math.floor((totalSeconds % 3600) / 60);
	const seconds = totalSeconds % 60;
	const fraction = decimals > 0 ? `.${String(ticks % ticksPerSecond).padStart(decimals, "0")}` : "";
	return `${pad2(hours)}:${pad2(minutes)}:${pad2(seconds)}${fraction}`;
}

function pad2(n: number): string {
	return String(n).padStart(2, "0");
}

function parseCellRef(ref: string | undefined): { col: number; row: number } | null {
	if (!ref) return null;
	const match = CELL_REF_RE.exec(ref);
	if (!match) return null;
	const letters = match[1]!;
	const row = Number(match[2]!);
	if (!Number.isSafeInteger(row) || row < 1 || row > MAX_XLSX_ROW) return null;
	let col = 0;
	for (let i = 0; i < letters.length; i++) {
		col = col * 26 + (letters.charCodeAt(i) - 64);
	}
	col -= 1;
	if (col < 0 || col > MAX_XLSX_COL) return null;
	return { col, row };
}

function projectColumns(usedColSet: Set<number>): number[] {
	const sorted = [...usedColSet].sort((a, b) => a - b);
	const columns: number[] = [];
	let addedGaps = 0;
	let prev: number | undefined;
	for (const col of sorted) {
		if (prev !== undefined) {
			const gap = col - prev - 1;
			// Keep small interior gaps aligned without letting a stray far-right cell blow up row width.
			if (gap > 0 && gap <= MAX_EMPTY_COL_GAP && addedGaps + gap <= MAX_EMPTY_COL_GAP_TOTAL) {
				for (let mid = prev + 1; mid < col; mid++) columns.push(mid);
				addedGaps += gap;
			}
		}
		columns.push(col);
		prev = col;
	}
	return columns;
}

function isTruthyXmlBool(val: string | undefined): boolean {
	if (!val) return false;
	return val === "1" || val.toLowerCase() === "true";
}

function textValue(t: XmlText | undefined): string {
	if (t == null) return "";
	if (typeof t === "object") return t["#text"] || "";
	return t;
}

function toArray<T>(val: T | T[] | undefined): T[] {
	if (!val) return [];
	return Array.isArray(val) ? val : [val];
}
