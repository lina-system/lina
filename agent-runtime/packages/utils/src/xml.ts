/** Behavior-compatible reimplementation of fast-xml-parser's used surface. */

type XMLArraySelector = (tagName: string, jPath: string, isLeafNode: boolean, isAttribute: boolean | null) => boolean;

interface XMLParserOptions {
	ignoreAttributes?: boolean;
	attributeNamePrefix?: string;
	textNodeName?: string;
	trimValues?: boolean;
	parseTagValue?: boolean;
	parseAttributeValue?: boolean;
	processEntities?: boolean | { maxTotalExpansions?: number };
	isArray?: XMLArraySelector;
}

type XmlObject = Record<string, unknown>;
type ParsedElement = { name: string; value: unknown; leaf: boolean };

interface ParserSettings {
	ignoreAttributes: boolean;
	attributeNamePrefix: string;
	textNodeName: string;
	trimValues: boolean;
	parseTagValue: boolean;
	parseAttributeValue: boolean;
	processEntities: boolean;
	maxTotalExpansions: number;
	isArray?: XMLArraySelector;
}

const STANDARD_ENTITIES: Record<string, string> = Object.assign(Object.create(null), {
	amp: "&",
	apos: "'",
	gt: ">",
	lt: "<",
	quot: '"',
});

/** Parses XML into the object shape used by the document converters. */
export class XMLParser {
	readonly #settings: ParserSettings;

	constructor(options: XMLParserOptions = {}) {
		this.#settings = {
			ignoreAttributes: options.ignoreAttributes ?? true,
			attributeNamePrefix: options.attributeNamePrefix ?? "@_",
			textNodeName: options.textNodeName ?? "#text",
			trimValues: options.trimValues ?? true,
			parseTagValue: options.parseTagValue ?? true,
			parseAttributeValue: options.parseAttributeValue ?? false,
			processEntities: options.processEntities !== false,
			maxTotalExpansions:
				typeof options.processEntities === "object"
					? (options.processEntities.maxTotalExpansions ?? 100_000)
					: 100_000,
			isArray: options.isArray,
		};
	}

	parse(xml: string): unknown {
		return new XmlReader(xml, this.#settings).parseDocument();
	}
}

class XmlReader {
	readonly #xml: string;
	readonly #settings: ParserSettings;
	readonly #entities = new Map<string, string>();
	#position = 0;
	#expansions = 0;

	constructor(xml: string, settings: ParserSettings) {
		this.#xml = xml.charCodeAt(0) === 0xfeff ? xml.slice(1) : xml;
		this.#settings = settings;
	}

	parseDocument(): XmlObject {
		const document: XmlObject = {};
		while (this.#position < this.#xml.length) {
			if (this.#xml.startsWith("<!--", this.#position)) this.#skipThrough("-->");
			else if (this.#xml.startsWith("<!DOCTYPE", this.#position)) this.#readDoctype();
			else if (this.#xml.startsWith("<?", this.#position)) this.#readProcessingInstruction(document);
			else if (this.#xml.startsWith("</", this.#position)) {
				// Stray end tag with no open element: skip past `>` so #readElement never stalls on `/`.
				this.#skipThrough(">");
			} else if (this.#xml[this.#position] === "<") {
				const element = this.#readElement("");
				this.#addValue(document, element.name, element.name, element.value, element.leaf, null);
			} else this.#position++;
		}
		return document;
	}

	#readElement(parentPath: string): ParsedElement {
		this.#position++;
		const name = this.#readName();
		const path = parentPath ? `${parentPath}.${name}` : name;
		const attributes: [string, string][] = [];
		let selfClosing = false;
		while (this.#position < this.#xml.length) {
			this.#skipWhitespace();
			if (this.#xml.startsWith("/>", this.#position)) {
				this.#position += 2;
				selfClosing = true;
				break;
			}
			if (this.#xml[this.#position] === ">") {
				this.#position++;
				break;
			}
			const attributeName = this.#readName();
			this.#skipWhitespace();
			let value = "true";
			if (this.#xml[this.#position] === "=") {
				this.#position++;
				this.#skipWhitespace();
				value = this.#readAttributeValue();
			} else if (attributeName === "") {
				// Unconsumable stray markup (e.g. `/` in `<a / >`): advance one char so the loop always progresses.
				this.#position++;
				continue;
			}
			attributes.push([attributeName, value]);
		}

		const children: XmlObject = {};
		let text = "";
		let hasChildren = false;
		if (!selfClosing) {
			while (this.#position < this.#xml.length) {
				if (this.#xml.startsWith(`</${name}`, this.#position)) {
					this.#position += name.length + 2;
					const close = this.#xml.indexOf(">", this.#position);
					this.#position = close < 0 ? this.#xml.length : close + 1;
					break;
				}
				// End tag for an ancestor (unclosed `<br>` or mismatched markup): close implicitly for its owner.
				if (this.#xml.startsWith("</", this.#position)) break;
				if (this.#xml.startsWith("<![CDATA[", this.#position)) {
					const end = this.#xml.indexOf("]]>", this.#position + 9);
					const raw = this.#xml.slice(this.#position + 9, end < 0 ? this.#xml.length : end);
					text += this.#settings.parseTagValue ? String(coerceValue(raw)) : raw;
					this.#position = end < 0 ? this.#xml.length : end + 3;
				} else if (this.#xml.startsWith("<!--", this.#position)) this.#skipThrough("-->");
				else if (this.#xml.startsWith("<?", this.#position)) this.#skipThrough("?>");
				else if (this.#xml[this.#position] === "<") {
					const child = this.#readElement(path);
					hasChildren = true;
					this.#addValue(children, child.name, `${path}.${child.name}`, child.value, child.leaf, null);
				} else {
					const next = this.#xml.indexOf("<", this.#position);
					const end = next < 0 ? this.#xml.length : next;
					const normalized = this.#normalizeText(this.#xml.slice(this.#position, end));
					text += this.#settings.parseTagValue ? String(coerceValue(normalized)) : normalized;
					this.#position = end;
				}
			}
		}

		const hasAttributes = !this.#settings.ignoreAttributes && attributes.length > 0;
		const parsedText = this.#settings.parseTagValue ? coerceValue(text) : text;
		if (!hasChildren && !hasAttributes) return { name, value: parsedText, leaf: true };
		if (text !== "") children[this.#settings.textNodeName] = parsedText;
		if (hasAttributes) {
			for (const [attributeName, raw] of attributes) {
				const key = `${this.#settings.attributeNamePrefix}${attributeName}`;
				const value = this.#settings.parseAttributeValue ? coerceValue(raw) : raw;
				this.#addValue(children, key, `${path}.${attributeName}`, value, true, true);
			}
		}
		return { name, value: children, leaf: !hasChildren };
	}

	#readAttributeValue(): string {
		const quote = this.#xml[this.#position];
		if (quote === '"' || quote === "'") {
			const start = ++this.#position;
			const end = this.#xml.indexOf(quote, start);
			this.#position = end < 0 ? this.#xml.length : end + 1;
			return this.#normalizeText(this.#xml.slice(start, end < 0 ? this.#xml.length : end));
		}
		const start = this.#position;
		while (this.#position < this.#xml.length && !/[\s>]/.test(this.#xml[this.#position])) this.#position++;
		return this.#normalizeText(this.#xml.slice(start, this.#position));
	}

	#readProcessingInstruction(target: XmlObject): void {
		this.#position += 2;
		const name = this.#readName();
		const end = this.#xml.indexOf("?>", this.#position);
		const body = this.#xml.slice(this.#position, end < 0 ? this.#xml.length : end);
		this.#position = end < 0 ? this.#xml.length : end + 2;
		const value: XmlObject = {};
		let hasAttribute = false;
		if (!this.#settings.ignoreAttributes) {
			for (const match of body.matchAll(/([^\s=]+)\s*=\s*(["'])(.*?)\2/g)) {
				value[`${this.#settings.attributeNamePrefix}${match[1]}`] = this.#normalizeText(match[3]!);
				hasAttribute = true;
			}
		}
		target[`?${name}`] = hasAttribute ? value : "";
	}

	#readDoctype(): void {
		const start = this.#position;
		let depth = 0;
		let quote = "";
		while (this.#position < this.#xml.length) {
			const char = this.#xml[this.#position++];
			if (quote) {
				if (char === quote) quote = "";
			} else if (char === '"' || char === "'") quote = char;
			else if (char === "[") depth++;
			else if (char === "]") depth--;
			else if (char === ">" && depth === 0) break;
		}
		for (const match of this.#xml
			.slice(start, this.#position)
			.matchAll(/<!ENTITY\s+([^\s]+)\s+(["'])(.*?)\2\s*>/gs)) {
			this.#entities.set(match[1]!, match[3]!);
		}
	}

	#normalizeText(value: string): string {
		let normalized = this.#settings.trimValues ? value.trim() : value;
		if (this.#settings.processEntities && normalized.includes("&")) normalized = this.#expandEntities(normalized);
		return normalized;
	}

	#expandEntities(value: string, stack?: ReadonlySet<string>): string {
		return value.replace(/&([A-Za-z_:][\w.:-]*);/g, (whole, name: string) => {
			if (STANDARD_ENTITIES[name] !== undefined) return STANDARD_ENTITIES[name];
			const replacement = this.#entities.get(name);
			if (replacement === undefined || stack?.has(name)) return whole;
			if (++this.#expansions > this.#settings.maxTotalExpansions) throw new Error("Entity expansion limit exceeded");
			return this.#expandEntities(replacement, new Set(stack).add(name));
		});
	}

	#addValue(
		target: XmlObject,
		name: string,
		path: string,
		value: unknown,
		leaf: boolean,
		attribute: boolean | null,
	): void {
		if (Object.hasOwn(target, name)) {
			const current = target[name];
			if (Array.isArray(current)) current.push(value);
			else target[name] = [current, value];
			return;
		}
		target[name] = this.#settings.isArray?.(name, path, leaf, attribute) ? [value] : value;
	}

	#readName(): string {
		const start = this.#position;
		while (this.#position < this.#xml.length && !/[\s/>=]/.test(this.#xml[this.#position])) this.#position++;
		return this.#xml.slice(start, this.#position);
	}

	#skipWhitespace(): void {
		while (this.#position < this.#xml.length && /\s/.test(this.#xml[this.#position])) this.#position++;
	}

	#skipThrough(marker: string): void {
		const end = this.#xml.indexOf(marker, this.#position + marker.length);
		this.#position = end < 0 ? this.#xml.length : end + marker.length;
	}
}

function coerceValue(value: string): unknown {
	if (value === "true") return true;
	if (value === "false") return false;
	if (value !== "" && /^[+-]?(?:0[xX][\da-fA-F]+|(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)$/.test(value)) {
		return Number(value);
	}
	return value;
}
