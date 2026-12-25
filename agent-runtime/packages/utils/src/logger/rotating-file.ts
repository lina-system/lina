/** Process-local rotating file sink: local-day and size rotation with bounded retention. */
import * as fs from "node:fs";
import * as path from "node:path";

export function pad2(value: number): string {
	return value < 10 ? `0${value}` : `${value}`;
}

/** Local calendar day key matching `dirs.localDay`. Inlined here so logger imports never drag in `dirs.ts`/natives. */
export function localDay(date: Date): string {
	return `${date.getFullYear()}-${pad2(date.getMonth() + 1)}-${pad2(date.getDate())}`;
}

let cachedDaySec = -1;
let cachedDayTz: string | undefined;
let cachedDayValue = "";

function cachedLocalDay(): string {
	const ms = Date.now();
	const sec = Math.floor(ms / 1000);
	const tz = process.env.TZ;
	if (sec !== cachedDaySec || tz !== cachedDayTz) {
		cachedDaySec = sec;
		cachedDayTz = tz;
		cachedDayValue = localDay(new Date(ms));
	}
	return cachedDayValue;
}

const EOL = process.platform === "win32" ? "\r\n" : "\n";
const EOL_BYTES = EOL.length;
const MIN_BUF_BYTES = 64 * 1024;
const MAX_BUF_BYTES = 256 * 1024;

export interface RotatingFileBatchOptions {
	readonly intervalMs: number;
	readonly maxBytes: number;
}

export interface RotatingFileOptions {
	readonly directory: string;
	readonly filenamePrefix: string;
	readonly filenameSuffix: string;
	readonly maxBytes: number;
	readonly maxFiles: number;
	readonly batch?: RotatingFileBatchOptions;
	readonly onRotate?: (filePath: string) => void;
}

/**
 * Synchronous append sink with lazy file open, local-day/size rotation, and bounded retention.
 * Encodes UTF-8 records straight into a reusable Buffer (no per-line regex, rope, or Buffer.from).
 */
export class RotatingFileSink {
	readonly #directory: string;
	readonly #filenamePrefix: string;
	readonly #filenameSuffix: string;
	readonly #maxBytes: number;
	readonly #maxFiles: number;
	readonly #batch: RotatingFileBatchOptions | undefined;
	readonly #onRotate: ((filePath: string) => void) | undefined;
	readonly #bufCap: number;
	readonly #files: string[] = [];
	#activeDay: string | undefined;
	#activeIndex = 0;
	#activePath: string | undefined;
	#activeBytes = 0;
	#closed = false;
	#fd: number | undefined;
	#buf: Buffer | undefined;
	#pos = 0;
	#flushTimer: NodeJS.Timeout | undefined;

	constructor(options: RotatingFileOptions) {
		this.#directory = options.directory;
		this.#filenamePrefix = options.filenamePrefix;
		this.#filenameSuffix = options.filenameSuffix;
		this.#maxBytes = options.maxBytes;
		this.#maxFiles = options.maxFiles;
		this.#batch = options.batch;
		this.#onRotate = options.onRotate;
		this.#bufCap = Math.min(Math.max(options.batch?.maxBytes ?? MIN_BUF_BYTES, MIN_BUF_BYTES), MAX_BUF_BYTES);
	}

	get currentPath(): string | undefined {
		return this.#fd === undefined ? undefined : this.#activePath;
	}

	#openFd(filePath: string): void {
		this.#closeFd();
		this.#fd = fs.openSync(filePath, fs.constants.O_WRONLY | fs.constants.O_CREAT | fs.constants.O_APPEND);
		try {
			this.#onRotate?.(filePath);
		} catch {}
	}

	#closeFd(): void {
		if (this.#fd !== undefined) {
			try {
				fs.closeSync(this.#fd);
			} catch {}
			this.#fd = undefined;
		}
	}

	#writeAll(buf: Buffer, count: number): void {
		const activePath = this.#activePath;
		if (count === 0 || !activePath) return;
		if (this.#fd === undefined) {
			this.#registerFile(activePath);
			this.#openFd(activePath);
		}
		let off = 0;
		while (off < count) {
			const written = fs.writeSync(this.#fd!, buf, off, count - off);
			if (written <= 0) break;
			off += written;
		}
	}

	write(line: string, flushNow = false, day = cachedLocalDay()): void {
		if (this.#closed) return;
		if (day !== this.#activeDay || this.#activeBytes > this.#maxBytes) {
			this.#selectFile(day);
		}
		// Each UTF-16 code unit encodes to at most 3 UTF-8 bytes (surrogate pairs: 2 units -> 4 bytes <= 6).
		const maxBytes = line.length * 3 + EOL_BYTES;
		let buf = this.#buf;
		if (!buf) {
			buf = Buffer.allocUnsafe(this.#bufCap);
			this.#buf = buf;
		}
		if (maxBytes > buf.length) {
			if (this.#pos > 0) this.flush();
			const big = Buffer.from(line + EOL, "utf8");
			this.#activeBytes += big.length;
			this.#writeAll(big, big.length);
			return;
		}
		if (this.#pos > 0 && this.#pos + maxBytes > buf.length) this.flush();
		let pos = this.#pos;
		const written = buf.write(line, pos, "utf8");
		pos += written;
		if (EOL_BYTES === 1) buf[pos++] = 0x0a;
		else {
			buf[pos++] = 0x0d;
			buf[pos++] = 0x0a;
		}
		this.#pos = pos;
		this.#activeBytes += written + EOL_BYTES;
		const batch = this.#batch;
		if (flushNow || !batch || pos >= batch.maxBytes) {
			this.flush();
		} else if (this.#flushTimer === undefined) {
			this.#flushTimer = setTimeout(this.#flushFromTimer, batch.intervalMs);
			this.#flushTimer.unref();
		}
	}

	flush(): void {
		if (this.#flushTimer !== undefined) {
			clearTimeout(this.#flushTimer);
			this.#flushTimer = undefined;
		}
		const count = this.#pos;
		if (count === 0 || !this.#activePath) return;
		// Clear before write so a failing file never grows the buffer unbounded.
		this.#pos = 0;
		this.#writeAll(this.#buf!, count);
	}

	#flushFromTimer = (): void => {
		this.#flushTimer = undefined;
		try {
			this.flush();
		} catch {}
	};

	close(): void {
		if (this.#closed) return;
		try {
			this.flush();
		} catch {}
		this.#closed = true;
		this.#closeFd();
	}

	#selectFile(day: string): void {
		const dayChanged = day !== this.#activeDay;
		// Flush and close BEFORE registering/pruning (Windows cannot delete an open fd).
		this.flush();
		this.#closeFd();
		if (dayChanged) {
			this.#activeDay = day;
			this.#activeIndex = 0;
			this.#setActivePath(day, 0);
		}
		while (this.#activeBytes > this.#maxBytes) {
			this.#activeIndex++;
			this.#setActivePath(day, this.#activeIndex);
		}
	}

	#setActivePath(day: string, index: number): void {
		const suffix = index === 0 ? "" : `.${index}`;
		this.#activePath = path.join(
			this.#directory,
			`${this.#filenamePrefix}.${day}.${this.#filenameSuffix}.log${suffix}`,
		);
		try {
			this.#activeBytes = fs.statSync(this.#activePath).size;
		} catch {
			this.#activeBytes = 0;
		}
	}

	#registerFile(filePath: string): void {
		if (this.#files.includes(filePath)) return;
		this.#files.push(filePath);
		while (this.#files.length > this.#maxFiles) {
			const removed = this.#files.shift();
			if (!removed) break;
			try {
				fs.rmSync(removed, { force: true });
			} catch {}
		}
	}
}
