/** An end of the text this long that is the start of a value is taken for one; a shorter one is ordinary text. */
const SURE_CHARS = 4;

/**
 * Masks values in a text that comes in pieces, before anything cuts it. A value over the edge of two pieces is found
 * too: an end that could be the start of one is held back until the next piece decides.
 */
export class StreamMask {
	readonly #values: readonly string[];
	readonly #mask: string;
	/** Whether a value found stays, behind the mask. */
	readonly #keeps: boolean;
	/** The undecided end: the start of a value, and not all of the longest one it can be. */
	#held = "";
	/** Characters of the held end that {@link pause} has given out. */
	#told = 0;
	#masked = false;
	#raw: StreamMask | undefined;

	constructor(values: Iterable<string>, mask: string, keeps = false) {
		// The longest first: a value can start another.
		this.#values = [...new Set(values)].filter(value => value.length > 0).sort((a, b) => b.length - a.length);
		this.#mask = mask;
		this.#keeps = keeps;
	}

	/** Whether the text so far held a value, or ends in what looks like the start of one. */
	get masked(): boolean {
		return this.#masked || this.#held.length >= SURE_CHARS || this.#raw?.masked === true;
	}

	/**
	 * Finds the same values in the stream before control characters are stripped: an unfinished control sequence takes text
	 * behind it along, also the start of a value. It puts a CAN character before each, which ends such a sequence. The value
	 * stays, because only the stripped text can show all of one that line ends or colour codes part.
	 */
	get raw(): StreamMask {
		this.#raw ??= new StreamMask(this.#values, "\x18", true);
		return this.#raw;
	}

	/** Does only the work of {@link raw}: for a reader that looks for its own marks in the stripped text and masks it then. */
	get unmasked(): StreamMask {
		const mask = new StreamMask([], this.#mask);
		mask.#raw = this.raw;
		return mask;
	}

	/** Whether a whole text holds a value, or ends in what looks like the start of one. */
	finds(text: string): boolean {
		const whole = new StreamMask(this.#values, this.#mask);
		whole.push(text);
		return whole.masked;
	}

	/** Where a cut of the masked `text` at `at` ends: behind the mask, when it would fall within one. */
	cutEnd(text: string, at: number): number {
		const start = at > 0 ? text.lastIndexOf(this.#mask, at - 1) : -1;
		return start < 0 ? at : Math.max(at, start + this.#mask.length);
	}

	/** Forgets the held end, because the text it belongs to is replaced. */
	drop(): void {
		this.#held = "";
		this.#told = 0;
		this.#raw?.drop();
	}

	push(piece: string): string {
		const text = this.#held + piece;
		// Where each value comes next; looked up again only once the text before it is done.
		const next = this.#values.map(value => text.indexOf(value));
		let masked = "";
		let end = 0;
		let open = this.#openEnd(text, 0);
		for (;;) {
			let at = open;
			let found: string | undefined;
			for (const [index, value] of this.#values.entries()) {
				if (next[index]! >= 0 && next[index]! < end) next[index] = text.indexOf(value, end);
				const start = next[index]!;
				if (start >= 0 && start < at) {
					at = start;
					found = value;
				}
			}
			masked += text.slice(Math.max(end, this.#told), Math.max(at, this.#told));
			end = at;
			if (found === undefined) break;
			this.#masked = true;
			masked += this.#keeps ? this.#mask + found.slice(Math.max(0, this.#told - at)) : this.#mask;
			end += found.length;
			if (end > open) open = this.#openEnd(text, end);
		}
		this.#held = text.slice(end);
		this.#told = Math.max(0, this.#told - end);
		return masked;
	}

	/** Gives out the held end because its reader waits no longer. If the text goes on and completes a value, the rest is masked. */
	pause(): string {
		const rest = this.#held.slice(this.#told);
		this.#told = this.#held.length;
		if (rest === "") return "";
		if (this.#held.length < SURE_CHARS && !this.#values.some(value => this.#held.includes(value))) return rest;
		this.#masked = true;
		return this.#keeps ? this.#mask + rest : this.#mask;
	}

	/** Where, from `from` on, the longest end of `text` begins that is the start of a value but not all of it. */
	#openEnd(text: string, from: number): number {
		let open = text.length;
		for (const value of this.#values) {
			let at = text.indexOf(value[0]!, Math.max(from, text.length - value.length + 1));
			while (at >= 0 && at < open && !value.startsWith(text.slice(at))) at = text.indexOf(value[0]!, at + 1);
			if (at >= 0 && at < open) open = at;
		}
		return open;
	}
}
