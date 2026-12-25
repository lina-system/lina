/** Behavior-compatible reimplementation of linkedom's used surface. */

import { parseFragment, parseInto } from "./parser";
import { closestMatching, hasClassToken, matchesSelector, querySelectorAllFrom, querySelectorFrom } from "./selector";

export const enum NodeType {
	ELEMENT = 1,
	ATTRIBUTE = 2,
	TEXT = 3,
	COMMENT = 8,
	DOCUMENT = 9,
	DOCUMENT_FRAGMENT = 11,
}

interface ElementCreationOptions {
	is?: string;
}

let indexInParent: (node: Node) => number;

export class Node {
	static readonly ELEMENT_NODE = NodeType.ELEMENT;
	static readonly ATTRIBUTE_NODE = NodeType.ATTRIBUTE;
	static readonly TEXT_NODE = NodeType.TEXT;
	static readonly COMMENT_NODE = NodeType.COMMENT;
	static readonly DOCUMENT_NODE = NodeType.DOCUMENT;
	static readonly DOCUMENT_FRAGMENT_NODE = NodeType.DOCUMENT_FRAGMENT;
	parentNode: Node | null = null;
	/** Allocated on first access or insertion, so leaf nodes (text, comments, attributes) usually never allocate. */
	#childNodes: Node[] | undefined;
	/** Last known index in the parent's `childNodes`; always verified before use, so a stale value only costs a rescan. */
	#index = 0;

	static {
		indexInParent = node => {
			const siblings = node.#siblings();
			return siblings ? node.#indexIn(siblings) : -1;
		};
	}

	constructor(
		readonly nodeType: number,
		readonly nodeName: string,
		public ownerDocument: Document | null = null,
	) {}

	get childNodes(): Node[] {
		this.#childNodes ??= [];
		return this.#childNodes;
	}

	set childNodes(value: Node[]) {
		this.#childNodes = value;
	}

	hasChildNodes(): boolean {
		return this.#childNodes !== undefined && this.#childNodes.length > 0;
	}

	get firstChild(): Node | null {
		return this.#childNodes?.[0] ?? null;
	}

	get lastChild(): Node | null {
		const children = this.#childNodes;
		return children ? (children[children.length - 1] ?? null) : null;
	}

	get previousSibling(): Node | null {
		const siblings = this.#siblings();
		if (!siblings) return null;
		const index = this.#indexIn(siblings);
		return index > 0 ? siblings[index - 1] : null;
	}

	get nextSibling(): Node | null {
		const siblings = this.#siblings();
		if (!siblings) return null;
		const index = this.#indexIn(siblings);
		return index >= 0 ? (siblings[index + 1] ?? null) : null;
	}

	#siblings(): Node[] | undefined {
		const parent = this.parentNode;
		return parent ? parent.#childNodes : undefined;
	}

	#indexIn(siblings: Node[]): number {
		const hint = this.#index;
		if (siblings[hint] === this) return hint;
		if (siblings[hint + 1] === this) return ++this.#index;
		if (hint > 0 && siblings[hint - 1] === this) return --this.#index;
		let found = -1;
		for (let index = 0; index < siblings.length; index++) {
			const sibling = siblings[index];
			sibling.#index = index;
			if (found < 0 && sibling === this) found = index;
		}
		if (found >= 0) this.#index = found;
		return found;
	}

	#childIndex(child: Node): number {
		const children = this.#childNodes;
		if (!children) return -1;
		return child?.parentNode === this ? child.#indexIn(children) : children.indexOf(child);
	}

	#adoptChildren(fragment: DocumentFragment, index: number | null): void {
		const moved = fragment.#childNodes;
		if (!moved?.length) return;
		if (moved.some(nested => nested.parentNode !== fragment || nested instanceof DocumentFragment)) {
			// Inconsistent fragment state: keep the one-at-a-time semantics.
			const reference = index === null ? null : (this.#childNodes?.[index] ?? null);
			for (const nested of Array.from(moved)) {
				if (reference === null) this.appendChild(nested);
				else this.insertBefore(nested, reference);
			}
			return;
		}
		const document = this.documentForCreation();
		const nodes = moved.slice();
		moved.length = 0;
		const children = (this.#childNodes ??= []);
		const tail = index === null ? [] : children.splice(index);
		for (const node of nodes) {
			node.parentNode = this;
			node.setOwnerDocument(document);
			node.#index = children.length;
			children.push(node);
		}
		for (const node of tail) {
			node.#index = children.length;
			children.push(node);
		}
	}

	get nodeValue(): string | null {
		return null;
	}

	set nodeValue(_value: string | null) {}

	get textContent(): string | null {
		const children = this.#childNodes;
		if (!children?.length) return "";
		const only = children[0];
		if (children.length === 1 && only instanceof Text) return only.data;
		return collectText(children);
	}

	set textContent(value: string | null) {
		this.replaceChildren();
		if (value) this.appendChild(this.documentForCreation().createTextNode(value));
	}

	get parentElement(): Element | null {
		return this.parentNode instanceof Element ? this.parentNode : null;
	}

	#attachChild<T extends Node>(child: T, index: number | null): T {
		if (child instanceof DocumentFragment) {
			this.#adoptChildren(child, index);
			return child;
		}
		child.parentNode?.removeChild(child);
		child.parentNode = this;
		child.setOwnerDocument(this.documentForCreation());
		const children = (this.#childNodes ??= []);
		const node: Node = child;
		if (index === null) {
			node.#index = children.length;
			children.push(child);
		} else {
			node.#index = index;
			children.splice(index, 0, child);
		}
		return child;
	}

	appendChild<T extends Node>(child: T): T {
		const node: Node = child;
		if (node === this || node.contains(this)) throw new Error("The new child is an ancestor of this node");
		return this.#attachChild(child, null);
	}

	insertBefore<T extends Node>(child: T, reference: Node | null): T {
		if (reference === null) return this.appendChild(child);
		const index = this.#childIndex(reference);
		if (index < 0) throw new Error("The reference node is not a child of this node");
		return this.#attachChild(child, index);
	}

	replaceChild<T extends Node>(child: Node, previous: T): T {
		const index = this.#childIndex(previous);
		if (index < 0) throw new Error("The node to replace is not a child of this node");
		this.removeChild(previous);
		this.insertBefore(child, this.#childNodes?.[index] ?? null);
		return previous;
	}

	removeChild<T extends Node>(child: T): T {
		const index = this.#childIndex(child);
		if (index < 0) throw new Error("The node to remove is not a child of this node");
		this.childNodes.splice(index, 1);
		child.parentNode = null;
		return child;
	}

	replaceChildren(...children: Array<Node | string>): void {
		const previous = this.#childNodes;
		if (previous) for (const child of previous) child.parentNode = null;
		this.#childNodes = undefined;
		this.append(...children);
	}

	append(...children: Array<Node | string>): void {
		for (const child of children) {
			this.appendChild(typeof child === "string" ? this.documentForCreation().createTextNode(child) : child);
		}
	}

	remove(): void {
		this.parentNode?.removeChild(this);
	}

	contains(other: Node | null): boolean {
		for (let node = other; node; node = node.parentNode) if (node === this) return true;
		return false;
	}

	cloneNode(deep = false): Node {
		const clone = new Node(this.nodeType, this.nodeName, this.ownerDocument);
		if (deep && this.#childNodes) for (const child of this.#childNodes) clone.appendChild(child.cloneNode(true));
		return clone;
	}

	setOwnerDocument(document: Document): void {
		if (this.nodeType !== NodeType.DOCUMENT) this.ownerDocument = document;
		const children = this.#childNodes;
		if (children) for (const child of children) child.setOwnerDocument(document);
	}

	documentForCreation(): Document {
		if (this instanceof Document) return this;
		if (!this.ownerDocument) throw new Error("This node has no owner document");
		return this.ownerDocument;
	}
}

export class Text extends Node {
	constructor(
		public data: string,
		ownerDocument: Document | null = null,
		public serializeRaw = false,
	) {
		super(NodeType.TEXT, "#text", ownerDocument);
	}

	get length(): number {
		return this.data.length;
	}

	override get nodeValue(): string {
		return this.data;
	}

	override set nodeValue(value: string | null) {
		this.data = value ?? "";
	}

	override get textContent(): string {
		return this.data;
	}

	override set textContent(value: string | null) {
		this.data = value ?? "";
	}

	override cloneNode(): Text {
		return new Text(this.data, this.ownerDocument, this.serializeRaw);
	}
}

export class Comment extends Text {
	constructor(data: string, ownerDocument: Document | null = null) {
		super(data, ownerDocument);
		Object.defineProperty(this, "nodeType", { value: NodeType.COMMENT });
		Object.defineProperty(this, "nodeName", { value: "#comment" });
	}

	override cloneNode(): Comment {
		return new Comment(this.data, this.ownerDocument);
	}
}

export class Attr extends Node {
	constructor(
		readonly name: string,
		public value: string,
		ownerDocument: Document | null = null,
		readonly namespaceURI: string | null = null,
	) {
		super(NodeType.ATTRIBUTE, name, ownerDocument);
	}

	override get nodeValue(): string {
		return this.value;
	}

	override set nodeValue(value: string | null) {
		this.value = value ?? "";
	}

	override get textContent(): string {
		return this.value;
	}

	override set textContent(value: string | null) {
		this.value = value ?? "";
	}

	override cloneNode(): Attr {
		return new Attr(this.name, this.value, this.ownerDocument, this.namespaceURI);
	}
}

export class NamedNodeMap extends Array<Attr> {
	getNamedItem(name: string): Attr | null {
		const normalized = name.toLowerCase();
		for (let index = 0; index < this.length; index++) {
			const attr = this[index];
			if (attr.name === normalized || attr.name.toLowerCase() === normalized) return attr;
		}
		return null;
	}

	setNamedItem(attr: Attr): Attr | null {
		const previous = this.getNamedItem(attr.name);
		if (previous) this.splice(this.indexOf(previous), 1, attr);
		else this.push(attr);
		return previous;
	}
}

/** Token-list view over an element class attribute. */
export class DOMTokenList implements Iterable<string> {
	#element: Element;

	constructor(element: Element) {
		this.#element = element;
	}

	#tokens(): string[] {
		const trimmed = this.#element.className.trim();
		return trimmed ? trimmed.split(/\s+/) : [];
	}

	#write(tokens: string[]): void {
		this.#element.className = [...new Set(tokens)].join(" ");
	}

	/** Token count. */
	get length(): number {
		return this.#tokens().length;
	}

	/** String representation. */
	get value(): string {
		return this.#element.className;
	}

	set value(value: string) {
		this.#element.className = value;
	}

	/** Add class tokens. */
	add(...tokens: string[]): void {
		this.#write([...this.#tokens(), ...tokens]);
	}

	/** Remove class tokens. */
	remove(...tokens: string[]): void {
		const removed = new Set(tokens);
		this.#write(this.#tokens().filter(token => !removed.has(token)));
	}

	/** Whether a class token exists. */
	contains(token: string): boolean {
		return hasClassToken(this.#element.className, token);
	}

	/** Toggle a class token. */
	toggle(token: string, force?: boolean): boolean {
		const present = this.contains(token);
		const enabled = force ?? !present;
		if (enabled && !present) this.add(token);
		else if (!enabled && present) this.remove(token);
		return enabled;
	}

	/** Replace one class token with another. */
	replace(previous: string, next: string): boolean {
		const tokens = this.#tokens();
		const index = tokens.indexOf(previous);
		if (index < 0) return false;
		tokens[index] = next;
		this.#write(tokens);
		return true;
	}

	/** Token at an index. */
	item(index: number): string | null {
		return this.#tokens()[index] ?? null;
	}

	[Symbol.iterator](): Iterator<string> {
		return this.#tokens()[Symbol.iterator]();
	}

	toString(): string {
		return this.value;
	}
}

const HTML_NAMESPACE = "http://www.w3.org/1999/xhtml";

export class Element extends Node {
	readonly localName: string;
	readonly tagName: string;
	readonly namespaceURI: string | null;
	readonly qualifiedName: string;
	/** Attribute and class-list objects are created on first use. */
	#attributes: NamedNodeMap | undefined;
	#classList: DOMTokenList | undefined;

	constructor(tagName: string, ownerDocument: Document | null = null, namespaceURI: string | null = HTML_NAMESPACE) {
		const localName = tagName.toLowerCase();
		const qualified = namespaceURI === HTML_NAMESPACE ? localName.toUpperCase() : tagName;
		super(NodeType.ELEMENT, qualified, ownerDocument);
		this.localName = localName;
		this.tagName = qualified;
		this.qualifiedName = tagName;
		this.namespaceURI = namespaceURI;
	}

	get attributes(): NamedNodeMap {
		this.#attributes ??= new NamedNodeMap();
		return this.#attributes;
	}

	/** Class token list over the `class` attribute. */
	get classList(): DOMTokenList {
		this.#classList ??= new DOMTokenList(this);
		return this.#classList;
	}

	hasAttributes(): boolean {
		return this.#attributes !== undefined && this.#attributes.length > 0;
	}

	get children(): Element[] {
		return childElements(this);
	}

	get firstElementChild(): Element | null {
		return edgeElement(this, false);
	}

	get lastElementChild(): Element | null {
		return edgeElement(this, true);
	}

	get previousElementSibling(): Element | null {
		return siblingElement(this, -1);
	}

	get nextElementSibling(): Element | null {
		return siblingElement(this, 1);
	}

	get id(): string {
		return this.getAttribute("id") ?? "";
	}

	set id(value: string) {
		this.setAttribute("id", value);
	}

	get className(): string {
		return this.getAttribute("class") ?? "";
	}

	set className(value: string) {
		this.setAttribute("class", value);
	}

	get innerHTML(): string {
		return serializeChildren(this);
	}

	set innerHTML(value: string) {
		this.replaceChildren();
		parseInto(value, this.documentForCreation(), this);
	}

	get outerHTML(): string {
		return serializeNode(this);
	}

	set outerHTML(value: string) {
		const parent = this.parentNode;
		if (!parent) return;
		parent.insertBefore(parseFragment(value, this.documentForCreation()), this);
		parent.removeChild(this);
	}

	getAttribute(name: string): string | null {
		return this.#attributes?.getNamedItem(name)?.value ?? null;
	}

	hasAttribute(name: string): boolean {
		return (this.#attributes?.getNamedItem(name) ?? null) !== null;
	}

	setAttribute(name: string, value: string): void {
		const normalized = name.toLowerCase();
		const attributes = this.attributes;
		const existing = attributes.getNamedItem(normalized);
		if (existing) existing.value = String(value);
		else attributes.unshift(new Attr(name, String(value), this.ownerDocument));
	}

	removeAttribute(name: string): void {
		const attributes = this.#attributes;
		const existing = attributes?.getNamedItem(name);
		if (attributes && existing) attributes.splice(attributes.indexOf(existing), 1);
	}

	querySelector(selector: string): Element | null {
		return querySelectorFrom(this, selector);
	}

	querySelectorAll(selector: string): Element[] {
		return querySelectorAllFrom(this, selector, false);
	}

	matches(selector: string): boolean {
		return matchesSelector(this, selector);
	}

	closest(selector: string): Element | null {
		return closestMatching(this, selector);
	}

	getElementsByTagName(tagName: string): Element[] {
		return this.querySelectorAll(tagName === "*" ? "*" : tagName);
	}

	override cloneNode(deep = false): Element {
		const clone =
			this.ownerDocument?.createElementNS(this.namespaceURI, this.qualifiedName) ??
			new Element(this.qualifiedName, null, this.namespaceURI);
		const attributes = this.#attributes;
		if (attributes) {
			for (let index = attributes.length - 1; index >= 0; index--) {
				const attr = attributes[index];
				clone.setAttribute(attr.name, attr.value);
			}
		}
		if (deep && this.hasChildNodes()) for (const child of this.childNodes) clone.appendChild(child.cloneNode(true));
		return clone;
	}
}

export class HTMLElement extends Element {
	value = "";

	get title(): string {
		return this.getAttribute("title") ?? "";
	}

	set title(value: string) {
		this.setAttribute("title", value);
	}

	get href(): string {
		const value = this.getAttribute("href") ?? "";
		try {
			return new URL(value, this.ownerDocument?.URL || "about:blank").href;
		} catch {
			return value;
		}
	}

	set href(value: string) {
		this.setAttribute("href", value);
	}

	get type(): string {
		return this.getAttribute("type") ?? "";
	}

	set type(value: string) {
		this.setAttribute("type", value);
	}

	get name(): string {
		return this.getAttribute("name") ?? "";
	}

	set name(value: string) {
		this.setAttribute("name", value);
	}
}

export class DocumentFragment extends Node {
	constructor(ownerDocument: Document | null = null) {
		super(NodeType.DOCUMENT_FRAGMENT, "#document-fragment", ownerDocument);
	}

	get children(): Element[] {
		return childElements(this);
	}

	get firstElementChild(): Element | null {
		return edgeElement(this, false);
	}

	get lastElementChild(): Element | null {
		return edgeElement(this, true);
	}

	querySelector(selector: string): Element | null {
		return querySelectorFrom(this, selector);
	}

	querySelectorAll(selector: string): Element[] {
		return querySelectorAllFrom(this, selector, false);
	}

	override cloneNode(deep = false): DocumentFragment {
		const clone = new DocumentFragment(this.ownerDocument);
		if (deep) for (const child of this.childNodes) clone.appendChild(child.cloneNode(true));
		return clone;
	}
}

/** HTML template whose parsed descendants live in a document fragment, out of reach of queries on the document. */
export class HTMLTemplateElement extends HTMLElement {
	readonly content: DocumentFragment;

	constructor(tagName: string, ownerDocument: Document | null = null, namespaceURI: string | null = HTML_NAMESPACE) {
		super(tagName, ownerDocument, namespaceURI);
		this.content = new DocumentFragment(ownerDocument);
	}

	override get innerHTML(): string {
		return serializeChildren(this.content);
	}

	override set innerHTML(value: string) {
		this.content.replaceChildren();
		parseInto(value, this.documentForCreation(), this.content);
	}

	override get textContent(): string {
		return this.content.textContent ?? "";
	}

	override set textContent(value: string | null) {
		this.content.textContent = value;
	}

	override appendChild<T extends Node>(child: T): T {
		return this.content.appendChild(child);
	}

	override insertBefore<T extends Node>(child: T, reference: Node | null): T {
		return this.content.insertBefore(child, reference);
	}

	override replaceChild<T extends Node>(child: Node, previous: T): T {
		return this.content.replaceChild(child, previous);
	}

	override removeChild<T extends Node>(child: T): T {
		return this.content.removeChild(child);
	}

	override cloneNode(deep = false): HTMLTemplateElement {
		const clone = new HTMLTemplateElement(this.qualifiedName, this.ownerDocument, this.namespaceURI);
		for (let index = this.attributes.length - 1; index >= 0; index--) {
			const attr = this.attributes[index];
			clone.setAttribute(attr.name, attr.value);
		}
		if (deep) for (const child of this.content.childNodes) clone.content.appendChild(child.cloneNode(true));
		return clone;
	}
}

export class Document extends Node {
	defaultView: DOMWindow | null = null;
	URL = "about:blank";

	constructor() {
		super(NodeType.DOCUMENT, "#document", null);
		this.ownerDocument = null;
	}

	get documentElement(): Element | null {
		return edgeElement(this, false);
	}

	get children(): Element[] {
		return childElements(this);
	}

	get body(): HTMLElement {
		return this.#sectionElement("body");
	}

	get head(): HTMLElement {
		return this.#sectionElement("head");
	}

	#sectionElement(tag: string): HTMLElement {
		const found = querySelectorFrom(this, tag);
		return found instanceof HTMLElement ? found : this.createElement(tag);
	}

	get title(): string {
		return querySelectorFrom(this, "title")?.textContent ?? "";
	}

	set title(value: string) {
		let title = querySelectorFrom(this, "title");
		if (!title) {
			title = this.createElement("title");
			this.head.appendChild(title);
		}
		title.textContent = value;
	}

	override get textContent(): null {
		return null;
	}

	override set textContent(_value: string | null) {}

	createElement(tagName: string, _options?: ElementCreationOptions): HTMLElement {
		const type = tagName.toLowerCase() === "template" ? HTMLTemplateElement : HTMLElement;
		return new type(tagName, this, HTML_NAMESPACE);
	}

	createElementNS(namespace: string | null, tagName: string): Element {
		if (namespace === null || namespace === HTML_NAMESPACE) return this.createElement(tagName);
		return new Element(tagName, this, namespace);
	}

	createTextNode(data: string): Text {
		return new Text(data, this);
	}

	createComment(data: string): Comment {
		return new Comment(data, this);
	}

	createDocumentFragment(): DocumentFragment {
		return new DocumentFragment(this);
	}

	getElementById(id: string): HTMLElement | null {
		const element = SELECTOR_SAFE_ID.test(id)
			? findElementById(this, id)
			: querySelectorFrom(this, `#${cssEscapeIdentifier(id)}`);
		return element instanceof HTMLElement ? element : null;
	}

	querySelector(selector: string): Element | null {
		return querySelectorFrom(this, selector);
	}

	querySelectorAll(selector: string): Element[] {
		return querySelectorAllFrom(this, selector, true);
	}

	getElementsByTagName(tagName: string): Element[] {
		return this.querySelectorAll(tagName === "*" ? "*" : tagName);
	}

	override cloneNode(deep = false): Document {
		const clone = new Document();
		if (deep) for (const child of this.childNodes) clone.appendChild(child.cloneNode(true));
		return clone;
	}
}

export class DOMWindow {
	readonly Node = Node;
	readonly Element = Element;
	readonly HTMLElement = HTMLElement;
	readonly Text = Text;
	readonly Comment = Comment;
	readonly Document = Document;
	readonly DocumentFragment = DocumentFragment;
	readonly location = { href: "about:blank" };
	readonly window: DOMWindow = this;
	readonly self: DOMWindow = this;
	readonly top: DOMWindow = this;
	readonly parent: DOMWindow = this;

	constructor(readonly document: Document) {
		document.defaultView = this;
	}
}

export const VOID_ELEMENTS = new Set("area base br col embed hr img input link meta param source track wbr".split(" "));

const BOOLEAN_ATTRIBUTES = new Set(
	"allowfullscreen async autofocus autoplay checked controls default defer disabled formnovalidate hidden inert ismap itemscope loop multiple muted nomodule novalidate open playsinline readonly required reversed selected".split(
		" ",
	),
);

const TEXT_ESCAPE_PATTERN = /[&\u00a0<>]/;
/** Ids whose escaped `#id` selector parses as one plain id compound (no combinators, lists, quotes or groups). */
const SELECTOR_SAFE_ID = /^[^\s,>+~"'[\]()\\]+$/;

function escapeText(value: string): string {
	return TEXT_ESCAPE_PATTERN.test(value)
		? value
				.replace(/&/g, "&amp;")
				.replace(/\u00a0/g, "&#160;")
				.replace(/</g, "&lt;")
				.replace(/>/g, "&gt;")
		: value;
}

function escapeAttribute(value: string): string {
	return value.includes('"') ? value.replace(/"/g, "&quot;") : value;
}

function serializeChildren(parent: Node, raw = false): string {
	if (!parent.hasChildNodes()) return "";
	let html = "";
	for (const child of parent.childNodes) html += raw && child instanceof Text ? child.data : serializeNode(child);
	return html;
}

export function serializeNode(node: Node): string {
	if (node instanceof Comment) return `<!--${node.data}-->`;
	if (node instanceof Text) return node.serializeRaw ? node.data : escapeText(node.data);
	if (node instanceof Document || node instanceof DocumentFragment) return serializeChildren(node);
	if (!(node instanceof Element)) return "";
	let opening = `<${node.qualifiedName}`;
	if (node.hasAttributes()) {
		for (const attr of node.attributes) {
			opening +=
				attr.value === "" && BOOLEAN_ATTRIBUTES.has(attr.name.toLowerCase())
					? ` ${attr.name}`
					: ` ${attr.name}="${escapeAttribute(attr.value)}"`;
		}
	}
	opening += ">";
	if (VOID_ELEMENTS.has(node.localName)) return opening;
	const raw = node.localName === "script" || node.localName === "style";
	const content = serializeChildren(node instanceof HTMLTemplateElement ? node.content : node, raw);
	return `${opening}${content}</${node.qualifiedName}>`;
}

function childElements(parent: Node): Element[] {
	return parent.hasChildNodes() ? parent.childNodes.filter((child): child is Element => child instanceof Element) : [];
}

function edgeElement(parent: Node, fromEnd: boolean): Element | null {
	if (!parent.hasChildNodes()) return null;
	const children = parent.childNodes;
	const step = fromEnd ? -1 : 1;
	for (let index = fromEnd ? children.length - 1 : 0; index >= 0 && index < children.length; index += step) {
		const child = children[index];
		if (child instanceof Element) return child;
	}
	return null;
}

function siblingElement(node: Element, step: -1 | 1): Element | null {
	const index = indexInParent(node);
	if (index < 0) return null;
	const siblings = (node.parentNode as Node).childNodes;
	for (let position = index + step; position >= 0 && position < siblings.length; position += step) {
		const sibling = siblings[position];
		if (sibling instanceof Element) return sibling;
	}
	return null;
}

function findElementById(parent: Node, id: string): Element | null {
	if (!parent.hasChildNodes()) return null;
	for (const child of parent.childNodes) {
		if (child instanceof Element && child.id === id) return child;
		const found = findElementById(child, id);
		if (found) return found;
	}
	return null;
}

function collectText(children: Node[]): string {
	let text = "";
	const pending: Node[] = [];
	for (let index = children.length - 1; index >= 0; index--) pending.push(children[index]);
	while (pending.length > 0) {
		const node = pending.pop() as Node;
		if (node instanceof Text) {
			text += node.data;
			continue;
		}
		if (node instanceof Attr) {
			text += node.value;
			continue;
		}
		if (node instanceof Document) continue;
		const owner = node instanceof HTMLTemplateElement ? node.content : node;
		if (!owner.hasChildNodes()) continue;
		const nested = owner.childNodes;
		for (let index = nested.length - 1; index >= 0; index--) pending.push(nested[index]);
	}
	return text;
}

function cssEscapeIdentifier(value: string): string {
	return value.replace(/([^a-zA-Z0-9_-])/g, "\\$1");
}
