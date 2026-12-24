/** A time after which work on a page is neither started nor waited for. A page decides how fast it answers, and one whose
 * scripts are only slow answers every call late, so a limit on each call would not limit the whole. */
export class Deadline {
  readonly #at: number;
  readonly #timer: NodeJS.Timeout;
  readonly #late: Promise<never>;
  #reject!: (error: Error) => void;
  #over = false;

  /** Ends after `ms`, and with `outer` at the latest. */
  constructor(ms: number, outer?: Deadline) {
    this.#at = Math.min(performance.now() + ms, outer ? outer.#at : Infinity);
    this.#late = new Promise((_, reject) => (this.#reject = reject));
    this.#late.catch(() => {});
    this.#timer = setTimeout(() => this.stop(), Math.max(0, this.#at - performance.now()));
    if (outer) outer.#late.catch(() => this.stop());
  }

  /** The time left as a timeout for Playwright, where 0 would mean none. */
  get left(): number {
    return Math.max(1, Math.ceil(this.#at - performance.now()));
  }

  /** Starts the work unless the time is over, and fails when it is over before the work is done. */
  async race<T>(work: () => Promise<T>): Promise<T> {
    if (this.#over || performance.now() >= this.#at) throw new Error("the page did not answer in time");
    return Promise.race([work(), this.#late]);
  }

  /** Ends it now: what still waits fails, and nothing more is started. */
  stop(): void {
    this.#over = true;
    clearTimeout(this.#timer);
    this.#reject(new Error("the page did not answer in time"));
  }
}
