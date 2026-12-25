import { expect, it } from "bun:test";
import { compileNotifyPattern, type NotifyBatch, OutputNotifier } from "../src/async/notify";
import { NOT_SHOWN } from "../src/tools/streaming-output";

const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";

/** The batches of `lines` sent one by one, each once the one before is out. */
async function notices(
	lines: readonly string[],
	mask?: (lines: string[]) => Promise<string[]>,
): Promise<NotifyBatch[]> {
	let text = "";
	const batches: NotifyBatch[] = [];
	let sent = Promise.withResolvers<void>();
	const notifier = new OutputNotifier(
		compileNotifyPattern("key"),
		{ read: cursor => ({ start: cursor, end: text.length, text: text.slice(cursor), open: true }) },
		batch => {
			batches.push(batch);
			sent.resolve();
		},
		{ mask },
	);
	for (const line of lines) {
		sent = Promise.withResolvers<void>();
		text += `${line}\n`;
		notifier.poll();
		await sent.promise;
	}
	notifier.stop();
	return batches;
}

it("masks a matching line before it shortens it", async () => {
	const lines = Array.from({ length: 30 }, (_, n) => `key ${"x".repeat(372 + n)}${SECRET} end`);
	const [batch] = await notices([lines.join("\n")], async all => all.map(line => line.replaceAll(SECRET, "#")));
	expect(batch!.lines).toHaveLength(30);
	expect(batch!.lines[0]).toEndWith("x# end");
	for (const line of batch!.lines) {
		expect(line.length).toBeLessThanOrEqual(400);
		expect(line).not.toContain(SECRET.slice(0, 4));
	}
	const plain = [`key ${"y".repeat(500)}`, "key short"];
	expect(await notices(plain, async all => all)).toEqual(await notices(plain));
	expect((await notices(plain))[0]!.lines).toEqual([`${plain[0]!.slice(0, 399)}…`]);
});

it("does not show a line the core did not answer for, and drops what waits when the job ends", async () => {
	const failed = await notices([`key ${SECRET}`], async all => all.map(() => NOT_SHOWN));
	expect(failed[0]!.lines).toEqual([NOT_SHOWN]);
	const asked = Promise.withResolvers<void>();
	const answer = Promise.withResolvers<string[]>();
	const batches: NotifyBatch[] = [];
	const text = `key ${SECRET}\n`;
	const notifier = new OutputNotifier(
		compileNotifyPattern("key"),
		{ read: cursor => ({ start: cursor, end: text.length, text: text.slice(cursor), open: true }) },
		batch => batches.push(batch),
		{
			mask: lines => {
				asked.resolve();
				return answer.promise.then(() => lines);
			},
		},
	);
	notifier.poll();
	await asked.promise;
	notifier.stop();
	answer.resolve([]);
	await answer.promise.then(() => {});
	await Bun.sleep(0);
	expect(batches).toEqual([]);
});

it("keeps the visible start of an unfinished line that is long only through its colour codes", async () => {
	const reads = [`${"\x1b[0m".repeat(2044)}key ${SECRET}`, " end\n"];
	let text = "";
	const sent = Promise.withResolvers<NotifyBatch>();
	const notifier = new OutputNotifier(
		compileNotifyPattern("key"),
		{ read: cursor => ({ start: cursor, end: text.length, text: text.slice(cursor), open: true }) },
		sent.resolve,
		{ mask: async lines => lines.map(line => line.replaceAll(SECRET, "#")) },
	);
	for (const read of reads) {
		text += read;
		notifier.poll();
	}
	expect((await sent.promise).lines).toEqual(["key # end"]);
	notifier.stop();
});
