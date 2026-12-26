/**
 * Session-scoped spill storage for truncated tool outputs and shaped originals.
 *
 * Spill `N` is the file `<N>.log` at the session's `local://` root, read back as
 * `local://<N>.log` (see `spillUrl` in `@lina-agent-runtime/utils`).
 */
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { isEexist, logger, spillFileName, spillIdOfFileName, toError } from "@lina-agent-runtime/utils";
import { replaceFileAtomically } from "../utils/atomic-file";

/**
 * Persist an artifact only when the filesystem confirms the complete payload is
 * readable, then swap it into place atomically.
 *
 * Content is staged to a temporary sibling and verified (byte count, on-disk
 * size, readability) before an atomic `rename` publishes it. `agent://<id>`
 * discovers `${id}.md` by scanning the artifacts directory rather than reading
 * `result.outputPath`, so a direct in-place write that fell short would leave a
 * truncated file resolvable as incomplete output and a failed follow-up write
 * would destroy the prior valid artifact. Staging keeps both hazards out: on
 * any failure the temp file is removed and the existing artifact at `path` is
 * untouched.
 *
 * Returns the verified UTF-8 byte count.
 */
export async function writeArtifact(path: string, content: string): Promise<number> {
	const expectedBytes = Buffer.byteLength(content);
	const tempPath = `${path}.tmp-${crypto.randomUUID()}`;
	try {
		const writtenBytes = await Bun.write(tempPath, content);
		if (writtenBytes !== expectedBytes) {
			throw new Error(`Artifact write incomplete: wrote ${writtenBytes} of ${expectedBytes} bytes`);
		}
		const file = Bun.file(tempPath);
		if (file.size !== expectedBytes) {
			throw new Error(`Artifact size mismatch: found ${file.size} of ${expectedBytes} bytes`);
		}
		await file.slice(0, Math.min(expectedBytes, 1)).arrayBuffer();
		await replaceFileAtomically(tempPath, path);
	} catch (error) {
		// Best-effort cleanup: the write or publication error is the one to report.
		await fs.rm(tempPath, { force: true }).catch(cleanupError => {
			logger.warn("Failed to remove staged artifact", { tempPath, error: toError(cleanupError).message });
		});
		throw error;
	}
	return expectedBytes;
}

/**
 * How a host keeps a session's texts on disk: for each the text to write in its place (masked), or undefined when none
 * may be written at all. A rejection counts as undefined. Each text stands alone: what one holds says nothing about the
 * next. `files` names the files they come from, by absolute path: a host can recognise a line of theirs that shows
 * nothing by itself.
 */
export type KeepText = (texts: readonly string[], files?: readonly string[]) => Promise<string[] | undefined>;

/** Runs an engine write into the session folder while the host temporarily unlocks it against external commands. */
export type WriteLock = <T>(fn: () => Promise<T>) => Promise<T>;

export const MEDIA_ATTACHMENT_PREFIX = "attachment://media/";
const MEDIA_ITEM_BYTES = 16 << 20;
const MEDIA_TOTAL_BYTES = 64 << 20;
const PENDING_WRITE_TARGET_KEY = Symbol.for("lina.sessionGuard.pendingWriteTarget");

interface PendingWriteTarget {
	readonly dir: string;
	readonly created: Set<string>;
	lockFile?: (filePath: string) => Promise<void>;
}

class SessionMedia {
	readonly #items = new Map<string, { content: Buffer; contentType: string }>();
	#remaining = MEDIA_TOTAL_BYTES;

	hold(data: string, contentType: string): string | undefined {
		const size = Buffer.byteLength(data, "base64");
		// Charge even empty items for their map entry. Never evict an address a result still names.
		const cost = Math.max(1024, size + Buffer.byteLength(contentType));
		if (size > MEDIA_ITEM_BYTES || cost > this.#remaining) return undefined;
		// A later process can replay the old address, so a counter starting at zero would alias a new item.
		const uri = `${MEDIA_ATTACHMENT_PREFIX}${crypto.randomUUID()}`;
		this.#items.set(uri, { content: Buffer.from(data, "base64"), contentType });
		this.#remaining -= cost;
		return uri;
	}

	get(uri: string): { content: Buffer; contentType: string } | undefined {
		return this.#items.get(uri);
	}
}

/**
 * Spill surface shared by a session and the subagents that adopt its manager.
 * {@link ArtifactManager} implements it on the owning thread; a subagent worker
 * holds a remote implementation whose ids come from the owner
 * (`thread/services/runtime-remote.ts`), so ids stay unique across the tree.
 */
export interface ArtifactManagerApi {
	/** The `local://` root spills live in; may not exist until the first spill is saved. */
	readonly dir: string;
	/**
	 * The owning session's directory (`<session>` beside `<session>.jsonl`), which
	 * `getArtifactsDir()` and `resolveLocalRoot` key off; null without a session file.
	 */
	readonly sessionDir: string | null;
	/**
	 * False when the host keeps the session's text through a {@link KeepText}: text then reaches the folder only
	 * whole and as the host answers it, through {@link save} or {@link keep}, and never streams into a claimed file.
	 */
	readonly streams: boolean;
	readonly media?: SessionMedia;
	/** Check the input before a member or row changes. The returned callback sees the encoded output. */
	beforeContainerWrite?: (
		agent: string,
		call: string,
		file: string,
	) => Promise<((output: string) => Promise<void>) | undefined>;
	/** Claim the next spill id and its file without writing content. Refused when the folder does not stream. */
	allocatePath(): Promise<{ id: string; path: string }>;
	/** Save `content` as a new spill, as {@link keep} answers it; its id, or undefined when it is not kept. */
	save(content: string): Promise<string | undefined>;
	/** The text to write anywhere in the session's folder for `text`, or undefined when it must not be written. */
	keep(text: string, files?: readonly string[]): Promise<string | undefined>;
	/** Each of `texts` as {@link keep} answers it alone, or undefined when one must not be written. */
	keepEach(texts: readonly string[], files?: readonly string[]): Promise<readonly string[] | undefined>;
	/** Runs an engine write into the session folder under the host's write lock, if any. */
	withWrite<T>(fn: () => Promise<T>): Promise<T>;
	exists(id: string): Promise<boolean>;
	/** Full path of a spill file, or null when it does not exist. */
	getPath(id: string): Promise<string | null>;
}

/**
 * Manages spill storage for a session.
 *
 * Spills get sequential ids at the session's `local://` root. That root is
 * shared with the agent's own `local://` writes, so each id's file is claimed
 * exclusively before content lands: a model-written `7.log` is skipped, never
 * clobbered. The directory is created lazily on first write.
 *
 * Subagents do not own their own `ArtifactManager`. The parent's instance is
 * adopted via `SessionManager.adoptArtifactManager`, so the whole parent +
 * subagent tree shares one id space, one root and one {@link KeepText}.
 */
export class ArtifactManager implements ArtifactManagerApi {
	readonly media?: SessionMedia;
	#nextId = 0;
	readonly #dir: string;
	readonly #sessionDir: string | null;
	#dirCreated = false;
	#initPromise: Promise<void> | null = null;
	readonly #ready: Promise<void> | undefined;
	readonly #keepText: KeepText | undefined;
	readonly #writeLock: WriteLock | undefined;

	/**
	 * @param dir The `local://` root that holds spill files. Created lazily on first save.
	 * @param sessionDir The owning session's directory, carried for adopting subagents.
	 * @param ready Settles once `dir` is seeded (a session move copying the previous
	 *   session's files in the background). Id scans and lookups wait for it,
	 *   so new ids never collide with copied ones. Must not reject.
	 * @param keepText The host's way to keep text in the folder; without one text is written as it is.
	 * @param writeLock Serializes engine writes into the session folder against external commands.
	 */
	constructor(
		dir: string,
		sessionDir: string | null,
		ready?: Promise<void>,
		keepText?: KeepText,
		writeLock?: WriteLock,
	) {
		this.#dir = dir;
		this.#sessionDir = sessionDir;
		this.#ready = ready;
		this.#keepText = keepText;
		this.#writeLock = writeLock;
		if (keepText) this.media = new SessionMedia();
	}

	get streams(): boolean {
		return this.#keepText === undefined;
	}

	async keep(text: string, files?: readonly string[]): Promise<string | undefined> {
		return (await this.keepEach([text], files))?.[0];
	}

	async keepEach(texts: readonly string[], files?: readonly string[]): Promise<readonly string[] | undefined> {
		if (!this.#keepText || texts.length === 0) return texts;
		const kept = await this.#keepText(texts, files).catch(() => undefined);
		return kept?.length === texts.length ? kept : undefined;
	}

	withWrite<T>(fn: () => Promise<T>): Promise<T> {
		return this.#writeLock ? this.#writeLock(fn) : fn();
	}

	get dir(): string {
		return this.#dir;
	}

	get sessionDir(): string | null {
		return this.#sessionDir;
	}

	async #ensureDir(): Promise<void> {
		await this.#ready;
		if (!this.#dirCreated) {
			await fs.mkdir(this.#dir, { recursive: true });
			this.#dirCreated = true;
		}
		// Memoize the first-use scan so it runs exactly once. Concurrent callers
		// share the in-flight promise instead of each re-seeding #nextId across
		// the readdir yield in #scanExistingIds (which would hand duplicate ids).
		this.#initPromise ??= this.#scanExistingIds();
		await this.#initPromise;
	}

	/** Start ids past every `<N>.log` already at the root, so a resumed session never reuses one. */
	async #scanExistingIds(): Promise<void> {
		let maxId = -1;
		for (const file of await this.#listFiles()) {
			const id = spillIdOfFileName(file);
			if (id !== undefined && id > maxId) maxId = id;
		}
		this.#nextId = maxId + 1;
	}

	/**
	 * Claim the next free spill id: create its file exclusively (`wx`), bumping
	 * past any `<N>.log` that appeared since the scan. The empty placeholder is
	 * replaced atomically by {@link writeArtifact}.
	 */
	async allocatePath(): Promise<{ id: string; path: string }> {
		if (this.#keepText) throw new Error("this session keeps text only through save or keep");
		return this.#claim();
	}

	async #claim(created?: Set<string>): Promise<{ id: string; path: string }> {
		await this.#ensureDir();
		for (;;) {
			const id = String(this.#nextId++);
			const filePath = path.join(this.#dir, spillFileName(id));
			try {
				const handle = await fs.open(filePath, "wx");
				created?.add(filePath);
				await handle.close();
				return { id, path: filePath };
			} catch (err) {
				if (!isEexist(err)) throw err;
			}
		}
	}

	/** Save content, as {@link keep} answers it, as a new spill and return its id; undefined when it is not kept. */
	async save(content: string): Promise<string | undefined> {
		const kept = await this.keep(content);
		if (kept === undefined) return undefined;
		const target: PendingWriteTarget = { dir: this.#dir, created: new Set<string>() };
		const slot = globalThis as Record<symbol, PendingWriteTarget | undefined>;
		const previous = slot[PENDING_WRITE_TARGET_KEY];
		slot[PENDING_WRITE_TARGET_KEY] = target;
		let result: Promise<string>;
		try {
			result = this.withWrite(async () => {
				const { id, path: filePath } = await this.#claim(target.created);
				await writeArtifact(filePath, kept);
				if (target.lockFile) await target.lockFile(filePath);
				return id;
			});
		} finally {
			// Restored synchronously so unconsumed hints never leak to unrelated writeLock calls.
			slot[PENDING_WRITE_TARGET_KEY] = previous;
		}
		return result;
	}

	async exists(id: string): Promise<boolean> {
		return (await this.getPath(id)) !== null;
	}

	async #listFiles(): Promise<string[]> {
		await this.#ready;
		try {
			return await fs.readdir(this.#dir);
		} catch {
			return [];
		}
	}

	/** Full path of spill `id`, or null when its file does not exist. */
	async getPath(id: string): Promise<string | null> {
		await this.#ready;
		const filePath = path.join(this.#dir, spillFileName(id));
		try {
			return (await fs.stat(filePath)).isFile() ? filePath : null;
		} catch {
			return null;
		}
	}
}
