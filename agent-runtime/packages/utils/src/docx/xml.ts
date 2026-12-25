const ENTITY_PATTERN = /&(?:#x[\da-fA-F]+|#\d+|amp|apos|gt|lt|quot);/g;

function decodeEntities(value: string): string {
	return value.replace(ENTITY_PATTERN, entity => {
		switch (entity) {
			case "&amp;":
				return "&";
			case "&apos;":
				return "'";
			case "&gt;":
				return ">";
			case "&lt;":
				return "<";
			case "&quot;":
				return '"';
			default: {
				const hexadecimal = entity[2] === "x";
				const digits = entity.slice(hexadecimal ? 3 : 2, -1);
				const codePoint = Number.parseInt(digits, hexadecimal ? 16 : 10);
				return Number.isFinite(codePoint) ? String.fromCodePoint(codePoint) : entity;
			}
		}
	});
}

interface XmlText {
	readonly kind: "text";
	readonly value: string;
}

/** A minimal XML element used by the DOCX reader. */
export interface XmlElement {
	readonly kind: "element";
	readonly name: string;
	readonly attributes: ReadonlyMap<string, string>;
	readonly children: readonly XmlNode[];
}

export type XmlNode = XmlElement | XmlText;

const ATTRIBUTE_PATTERN = /([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
const SKIP_MARKERS: readonly [string, string, string][] = [
	["<!--", "-->", "comment"],
	["<?", "?>", "processing instruction"],
	["<!", ">", "declaration"],
];

export function localName(name: string): string {
	const colon = name.indexOf(":");
	return colon === -1 ? name : name.slice(colon + 1);
}

/** Parse XML into a small namespace-tolerant element tree. */
export function parseXml(source: string): XmlElement {
	const synthetic: { name: string; attributes: Map<string, string>; children: XmlNode[] } = {
		name: "#document",
		attributes: new Map(),
		children: [],
	};
	const stack = [synthetic];
	let offset = 0;
	while (offset < source.length) {
		const lt = source.indexOf("<", offset);
		const textEnd = lt === -1 ? source.length : lt;
		if (textEnd > offset) {
			const value = decodeEntities(source.slice(offset, textEnd));
			if (value) stack[stack.length - 1].children.push({ kind: "text", value });
		}
		if (lt === -1) break;
		if (source.startsWith("<![CDATA[", lt)) {
			const end = source.indexOf("]]>", lt + 9);
			if (end === -1) throw new Error("Invalid XML: unterminated CDATA section");
			stack[stack.length - 1].children.push({ kind: "text", value: source.slice(lt + 9, end) });
			offset = end + 3;
			continue;
		}
		let skipped = false;
		for (const [open, close, label] of SKIP_MARKERS) {
			if (!source.startsWith(open, lt)) continue;
			const end = source.indexOf(close, lt + open.length);
			if (end === -1) throw new Error(`Invalid XML: unterminated ${label}`);
			offset = end + close.length;
			skipped = true;
			break;
		}
		if (skipped) continue;
		const end = source.indexOf(">", lt + 1);
		if (end === -1) throw new Error("Invalid XML: unterminated tag");
		const raw = source.slice(lt + 1, end).trim();
		if (raw.startsWith("/")) {
			if (stack.length === 1) throw new Error("Invalid XML: unexpected closing tag");
			const closingName = raw.slice(1).trim();
			const completed = stack.pop();
			if (!completed || completed.name !== closingName) {
				throw new Error(`Invalid XML: mismatched closing tag ${closingName}`);
			}
			stack[stack.length - 1].children.push({ kind: "element", ...completed });
		} else {
			const selfClosing = raw.endsWith("/");
			const tag = selfClosing ? raw.slice(0, -1).trim() : raw;
			const ws = tag.search(/\s/);
			const name = ws === -1 ? tag : tag.slice(0, ws);
			const attributes = new Map<string, string>();
			ATTRIBUTE_PATTERN.lastIndex = ws === -1 ? tag.length : ws;
			for (let m = ATTRIBUTE_PATTERN.exec(tag); m; m = ATTRIBUTE_PATTERN.exec(tag)) {
				attributes.set(m[1], decodeEntities(m[2] ?? m[3] ?? ""));
			}
			const pending = { name, attributes, children: [] as XmlNode[] };
			if (selfClosing) stack[stack.length - 1].children.push({ kind: "element", ...pending });
			else stack.push(pending);
		}
		offset = end + 1;
	}
	if (stack.length !== 1) throw new Error(`Invalid XML: unclosed tag ${stack[stack.length - 1].name}`);
	const roots = synthetic.children.filter((n): n is XmlElement => n.kind === "element");
	if (roots.length !== 1) throw new Error("Invalid XML: expected one root element");
	return roots[0];
}

export function childElements(element: XmlElement, name?: string): XmlElement[] {
	return element.children.filter(
		(n): n is XmlElement => n.kind === "element" && (name === undefined || localName(n.name) === name),
	);
}

export function firstChild(element: XmlElement | undefined, name: string): XmlElement | undefined {
	return element?.children.find((n): n is XmlElement => n.kind === "element" && localName(n.name) === name);
}

export function attribute(element: XmlElement | undefined, name: string): string | undefined {
	if (!element) return undefined;
	const exact = element.attributes.get(name);
	if (exact !== undefined) return exact;
	const target = localName(name);
	for (const [attrName, value] of element.attributes) {
		if (localName(attrName) === target) return value;
	}
	return undefined;
}

export function descendants(element: XmlElement, name: string): XmlElement[] {
	const matches: XmlElement[] = [];
	for (const child of childElements(element)) {
		if (localName(child.name) === name) matches.push(child);
		matches.push(...descendants(child, name));
	}
	return matches;
}
