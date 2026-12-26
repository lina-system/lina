/**
 * Lossless packer for {@link CompiledCascade} written into `rules.json`.
 * Interns axis keys, repeated selector strings, provider/api/upstream lists,
 * axis `[keyIdx, value]` pairs, axis-object pair lists, and model-selector
 * lists, and stores rules as trailing-null-trimmed positional tuples referencing
 * `files` by index. Unpacked lazily by `src/compat/cascade.ts`.
 */
import type { CompiledCascade, PackedCascade } from "../../src/compat/types";

function intern<T>(map: Map<T, number>, table: T[], value: T): number {
	let idx = map.get(value);
	if (idx === undefined) {
		idx = table.length;
		table.push(value);
		map.set(value, idx);
	}
	return idx;
}

export function packCascade(cascade: CompiledCascade, files: readonly string[]): PackedCascade {
	const fileIdx = new Map(files.map((file, idx) => [file, idx]));
	const d: string[] = [];
	const dm = new Map<string, number>();
	const p: (number | number[])[] = [];
	const pm = new Map<string, number>();
	const w: string[] = [];
	const wm = new Map<string, number>();
	const t: string[] = [];
	const tm = new Map<string, number>();
	const c: string[] = [];
	const cm = new Map<string, number>();
	const a: [number, unknown][] = [];
	const am = new Map<string, number>();
	const o: (number | number[])[] = [];
	const om = new Map<string, number>();
	const m: (string | string[])[] = [];
	const mm = new Map<string, number>();

	const internStr = (value: string | undefined): number | null => (value === undefined ? null : intern(dm, d, value));

	const internStrList = (values: readonly string[] | undefined): number | null => {
		if (!values) return null;
		const ids = values.map(value => intern(dm, d, value));
		const key = ids.join(",");
		let idx = pm.get(key);
		if (idx === undefined) {
			idx = p.length;
			p.push(ids.length === 1 ? ids[0] : ids);
			pm.set(key, idx);
		}
		return idx;
	};

	const internAxis = (
		record: Record<string, unknown> | undefined,
		keys: string[],
		keyMap: Map<string, number>,
	): number | null => {
		if (!record) return null;
		const pairIds: number[] = [];
		for (const key in record) {
			const value = record[key];
			const ki = intern(keyMap, keys, key);
			const pairKey = `${ki}:${JSON.stringify(value)}`;
			let pi = am.get(pairKey);
			if (pi === undefined) {
				pi = a.length;
				a.push([ki, value]);
				am.set(pairKey, pi);
			}
			pairIds.push(pi);
		}
		const objKey = pairIds.join(",");
		let oi = om.get(objKey);
		if (oi === undefined) {
			oi = o.length;
			o.push(pairIds.length === 1 ? pairIds[0] : pairIds);
			om.set(objKey, oi);
		}
		return oi;
	};

	const internModels = (models: CompiledCascade["rules"][number]["models"]): number | null => {
		if (!models) return null;
		const encoded = models.map(sel =>
			sel.kind === "token" ? `~${sel.value}` : sel.value.startsWith("~") ? `~~${sel.value}` : sel.value,
		);
		const key = JSON.stringify(encoded);
		let idx = mm.get(key);
		if (idx === undefined) {
			idx = m.length;
			m.push(encoded.length === 1 ? encoded[0] : encoded);
			mm.set(key, idx);
		}
		return idx;
	};

	const r: unknown[][] = [];
	const g: number[] = [];
	const bc: Record<string, number[]> = {};
	const bp: Record<string, number[]> = {};
	const bcp: Record<string, Record<string, number[]>> = {};
	for (let order = 0; order < cascade.rules.length; order++) {
		const rule = cascade.rules[order];
		const colon = rule.source.lastIndexOf(":");
		const file = rule.source.slice(0, colon);
		const fi = fileIdx.get(file);
		if (fi === undefined) throw new Error(`cascade rule source not in compiled files list: ${rule.source}`);
		const line = Number(rule.source.slice(colon + 1));
		const rev = rule.revision ? rule.revision.map(term => `${term.op}${term.revision}`) : null;
		const clsIdx = internStr(rule.class);
		const provIdx = internStrList(rule.providers);
		const tuple: unknown[] = [
			fi,
			line,
			clsIdx,
			provIdx,
			internStrList(rule.apis),
			internStrList(rule.upstreams),
			internStr(rule.family),
			rev,
			internModels(rule.models),
			rule.priority ?? null,
			internAxis(rule.wire, w, wm),
			internAxis(rule.thinking, t, tm),
			internAxis(rule.catalog, c, cm),
		];
		while (tuple.length > 0 && tuple[tuple.length - 1] === null) tuple.pop();
		r.push(tuple);

		// Pre-bucket rule order indices at compile time so runtime init is O(dict) instead of scanning every rule.
		if (clsIdx === null) {
			if (provIdx === null) {
				g.push(order);
			} else {
				const entry = p[provIdx];
				if (typeof entry === "number") (bp[entry] ??= []).push(order);
				else for (const pi of new Set(entry)) (bp[pi] ??= []).push(order);
			}
		} else if (provIdx === null) {
			(bc[clsIdx] ??= []).push(order);
		} else {
			const bucket = (bcp[clsIdx] ??= {});
			const entry = p[provIdx];
			if (typeof entry === "number") (bucket[entry] ??= []).push(order);
			else for (const pi of new Set(entry)) (bucket[pi] ??= []).push(order);
		}
	}

	return { w, t, c, d, p, a, o, m, r, g, bc, bp, bcp };
}
