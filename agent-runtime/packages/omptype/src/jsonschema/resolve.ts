/**
 * Schema resource registry: base URIs, `$id`/`$anchor`/`$dynamicAnchor`,
 * dialects, vocabularies, and `$ref` resolution across documents.
 */
import { OmpTypeError } from "../errors";
import { parseLocalRefPointer } from "../local-ref";
import { subschemaKind } from "./subschema-keywords";

export type Draft = "2020-12" | "2019-09" | "7";

export const VOCAB_APPLICATOR = 1;
export const VOCAB_VALIDATION = 2;
export const VOCAB_UNEVALUATED = 4;
const VOCAB_ALL = VOCAB_APPLICATOR | VOCAB_VALIDATION | VOCAB_UNEVALUATED;

export interface Resource {
	readonly uri: string;
	readonly root: object;
	readonly draft: Draft;
	readonly vocab: number;
	readonly dynamicAnchors: Map<string, object>;
}
export interface Location {
	readonly base: string;
	readonly resource: Resource;
}
export interface Target {
	readonly schema: unknown;
	readonly location: Location;
}

const DEFAULT_BASE = "omptype:/schema.json";
const VOCABULARIES: Record<string, number> = {
	applicator: VOCAB_APPLICATOR,
	validation: VOCAB_VALIDATION,
	unevaluated: VOCAB_UNEVALUATED,
};

export class Registry {
	readonly #resources = new Map<string, Resource>();
	readonly #anchors = new Map<string, Target>();
	readonly #locations = new Map<object, Location>();
	readonly #pending = new Map<string, unknown>();
	readonly #draft: Draft;

	constructor(draft: Draft, documents: Readonly<Record<string, unknown>> | undefined) {
		this.#draft = draft;
		if (documents !== undefined)
			for (const key in documents) this.#pending.set(stripFragment(parseUri(key) ?? key), documents[key]);
	}

	addRoot(schema: unknown): Target {
		if (typeof schema !== "object" || schema === null)
			return {
				schema,
				location: { base: DEFAULT_BASE, resource: this.#newResource(DEFAULT_BASE, {}, this.#draft) },
			};
		return this.#addDocument(DEFAULT_BASE, schema);
	}

	location(schema: object): Location | undefined {
		return this.#locations.get(schema);
	}

	resolve(ref: string, base: string): Target {
		let uri: string;
		let fragment: string;
		if (ref.charCodeAt(0) === 35) {
			uri = base;
			fragment = ref.slice(1);
		} else {
			const abs = parseUri(ref, base);
			if (abs === undefined) throw new OmpTypeError(`invalid $ref: ${ref}`);
			const hash = abs.indexOf("#");
			uri = hash < 0 ? abs : abs.slice(0, hash);
			fragment = hash < 0 ? "" : abs.slice(hash + 1);
		}
		const resource = this.#resource(uri);
		if (resource === undefined) throw new OmpTypeError(`unresolved $ref: ${ref}`);
		if (fragment === "") return { schema: resource.root, location: this.#locations.get(resource.root)! };
		if (fragment.charCodeAt(0) === 47) return this.#pointer(resource, fragment, ref);
		let name: string;
		try {
			name = decodeURIComponent(fragment);
		} catch {
			throw new OmpTypeError(`invalid $ref: ${ref}`);
		}
		const key = `${uri}#${name}`;
		let anchor = this.#anchors.get(key);
		if (anchor === undefined && this.#pending.size > 0) {
			this.#indexPending();
			anchor = this.#anchors.get(key);
		}
		if (anchor === undefined) throw new OmpTypeError(`unresolved $ref: ${ref}`);
		return anchor;
	}

	#pointer(resource: Resource, fragment: string, ref: string): Target {
		const tokens = parseLocalRefPointer(`#${fragment}`);
		if (tokens === undefined) throw new OmpTypeError(`invalid $ref: ${ref}`);
		let node: unknown = resource.root;
		let location = this.#locations.get(resource.root)!;
		for (const token of tokens) {
			if (Array.isArray(node)) {
				if (!/^(?:0|[1-9]\d*)$/.test(token) || Number(token) >= node.length)
					throw new OmpTypeError(`unresolved $ref: ${ref}`);
				node = node[Number(token)];
			} else if (typeof node === "object" && node !== null && Object.hasOwn(node, token))
				node = (node as Record<string, unknown>)[token];
			else throw new OmpTypeError(`unresolved $ref: ${ref}`);
			if (typeof node === "object" && node !== null) location = this.#locations.get(node) ?? location;
		}
		return { schema: node, location };
	}

	#resource(uri: string): Resource | undefined {
		const known = this.#resources.get(uri);
		if (known !== undefined) return known;
		const doc = this.#pending.get(uri);
		if (doc !== undefined) {
			this.#pending.delete(uri);
			if (typeof doc === "object" && doc !== null) this.#addDocument(uri, doc);
			return this.#resources.get(uri);
		}
		if (this.#pending.size === 0) return undefined;
		this.#indexPending();
		return this.#resources.get(uri);
	}

	#indexPending(): void {
		for (const [uri, doc] of this.#pending) {
			this.#pending.delete(uri);
			if (typeof doc === "object" && doc !== null && !this.#resources.has(uri)) this.#addDocument(uri, doc);
		}
	}

	#addDocument(retrieval: string, root: object): Target {
		const location: Location = { base: retrieval, resource: this.#newResource(retrieval, root, this.#draft) };
		this.#index(root, location);
		return { schema: root, location: this.#locations.get(root) ?? location };
	}

	#newResource(uri: string, root: object, inherited: Draft): Resource {
		const dialect = (root as Record<string, unknown>).$schema;
		const resolved =
			typeof dialect === "string" ? this.#dialect(stripFragment(parseUri(dialect) ?? dialect), 0) : undefined;
		const resource: Resource = {
			uri,
			root,
			draft: resolved?.draft ?? inherited,
			vocab: resolved?.vocab ?? VOCAB_ALL,
			dynamicAnchors: new Map(),
		};
		if (!this.#resources.has(uri)) this.#resources.set(uri, resource);
		return resource;
	}

	#dialect(uri: string, depth: number): { draft?: Draft; vocab: number } | undefined {
		if (/^https?:\/\/json-schema\.org\/draft-0[3-7]\/schema$/.test(uri)) return { draft: "7", vocab: VOCAB_ALL };
		if (/^https?:\/\/json-schema\.org\/draft\/2020-12\/schema$/.test(uri))
			return { draft: "2020-12", vocab: VOCAB_ALL };
		if (/^https?:\/\/json-schema\.org\/draft\/2019-09\/schema$/.test(uri))
			return { draft: "2019-09", vocab: VOCAB_ALL };
		if (depth > 8) return undefined;
		const meta = this.#resources.get(uri)?.root ?? this.#pending.get(uri);
		if (typeof meta !== "object" || meta === null) return undefined;
		const m = meta as Record<string, unknown>;
		const parent =
			typeof m.$schema === "string" && stripFragment(m.$schema) !== uri
				? this.#dialect(stripFragment(parseUri(m.$schema) ?? m.$schema), depth + 1)
				: undefined;
		if (typeof m.$vocabulary !== "object" || m.$vocabulary === null) return parent;
		let vocab = 0;
		for (const v in m.$vocabulary as Record<string, unknown>) {
			const name = v.slice(v.lastIndexOf("/") + 1);
			vocab |= VOCABULARIES[name] ?? 0;
			if (name === "applicator" && v.includes("/2019-09/")) vocab |= VOCAB_UNEVALUATED;
		}
		return { draft: parent?.draft ?? "2020-12", vocab };
	}

	#index(node: unknown, parent: Location): void {
		if (typeof node !== "object" || node === null || Array.isArray(node) || this.#locations.has(node)) return;
		const schema = node as Record<string, unknown>;
		let location = parent;
		const id = schema.$id;
		let idAnchor: string | undefined;
		if (typeof id === "string" && !(parent.resource.draft === "7" && typeof schema.$ref === "string")) {
			if (id.charCodeAt(0) === 35) idAnchor = id.slice(1);
			else {
				const abs = parseUri(id, parent.base);
				if (abs !== undefined) {
					const hash = abs.indexOf("#");
					const uri = hash < 0 ? abs : abs.slice(0, hash);
					if (hash >= 0 && hash < abs.length - 1) idAnchor = abs.slice(hash + 1);
					const resource =
						node === parent.resource.root && parent.base === parent.resource.uri
							? this.#adoptRoot(parent.resource, uri)
							: this.#newResource(uri, schema, parent.resource.draft);
					location = { base: uri, resource };
				}
			}
		}
		this.#locations.set(schema, location);
		const anchor = schema.$anchor;
		const dyn = schema.$dynamicAnchor;
		if (idAnchor !== undefined || typeof anchor === "string" || typeof dyn === "string") {
			const target: Target = { schema, location };
			if (idAnchor !== undefined) this.#anchors.set(`${location.base}#${idAnchor}`, target);
			if (typeof anchor === "string") this.#anchors.set(`${location.base}#${anchor}`, target);
			if (typeof dyn === "string") {
				this.#anchors.set(`${location.base}#${dyn}`, target);
				location.resource.dynamicAnchors.set(dyn, schema);
			}
		}
		for (const kw in schema) {
			const kind = subschemaKind(kw);
			if (kind === undefined) continue;
			const value = schema[kw];
			if (kind === "schemas") {
				if (Array.isArray(value)) for (const item of value) this.#index(item, location);
				else this.#index(value, location);
			} else if (typeof value === "object" && value !== null && !Array.isArray(value))
				for (const key in value) this.#index((value as Record<string, unknown>)[key], location);
		}
	}

	#adoptRoot(resource: Resource, uri: string): Resource {
		if (uri === resource.uri) return resource;
		const adopted: Resource = { ...resource, uri };
		if (!this.#resources.has(uri)) this.#resources.set(uri, adopted);
		this.#resources.set(resource.uri, adopted);
		return adopted;
	}
}

function parseUri(reference: string, base?: string): string | undefined {
	try {
		return new URL(reference, base).href;
	} catch {
		return undefined;
	}
}

const stripFragment = (uri: string): string => {
	const hash = uri.indexOf("#");
	return hash < 0 ? uri : uri.slice(0, hash);
};
