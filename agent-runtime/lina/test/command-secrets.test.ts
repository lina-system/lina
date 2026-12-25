/** No piece of a secret handed to the commands of a run is shown or kept, whatever limit cuts the output (docs/core/engine.md). */
import { expect, test } from "bun:test";
import * as fs from "node:fs/promises";
import * as path from "node:path";
import { call, makeLayout, say, useHarness } from "./engine-process";

const h = useHarness();
const SECRET = "Qz7vKx2WmR9tLp4Yc8Hd";
/** Longer than a line may be. */
const LONG = "Jw3nBf6Gs1".repeat(120);
/** A value of several lines; the long one is wider than a line may be. */
const KEYFILE = `{\n  "data": "${"Hs5Dv8Np2Z".repeat(90)}"\n}`;
/** Whether any five characters of a secret are there. */
const leaks = (text: string): boolean =>
	[SECRET, LONG.slice(0, 14), KEYFILE.slice(13, 27)].some(secret =>
		Array.from({ length: secret.length - 4 }, (_, at) => secret.slice(at, at + 5)).some(piece =>
			text.includes(piece),
		),
	);

const DONE = { text: "Done." };
test.each([
	// Each line has the secret at another place across the width a line is cut at.
	[
		"a line is cut at",
		{ command: `for n in $(seq 740 775); do printf "%\${n}s%s\\n" "" "$DEPLOY_TOKEN"; done; echo "$DEPLOY_KEY"` },
	],
	// More than the model gets and more than the saved file keeps.
	[
		"a long output and its file are cut at",
		{
			command: `awk 'BEGIN { for (n = 0; n < 700000; n++) printf "%s%d%s", ENVIRON["DEPLOY_TOKEN"], n, n % 20 ? " " : "\\n"; }'`,
		},
	],
	// The runtime sums up what a program of this name prints, and cuts its lines at 250 characters.
	["a summary cuts a line at", { command: "./rsync" }],
	// The secret comes in two pieces; the time limit stops the command with half of it written once more.
	[
		"two pieces and a stop meet at",
		{
			command: `printf %s "\${DEPLOY_TOKEN:0:9}"; sleep 0.3; printf '%s\\n' "\${DEPLOY_TOKEN:9}"; printf %s "\${DEPLOY_TOKEN:0:12}"; sleep 30`,
			timeout: 1,
		},
	],
	["one line of a longer value is cut at", { command: `echo "$DEPLOY_FILE" | grep data` }],
	[
		"a colour code in two pieces stands at",
		{
			command: `printf '%s\\033[01;3' "\${DEPLOY_TOKEN:0:8}"; sleep 0.3; printf '1m%s\\n' "\${DEPLOY_TOKEN:8}"; echo "$DEPLOY_TOKEN"`,
		},
	],
	[
		"an unfinished control sequence ends at",
		{ command: `for open in '[31' '[' ']0;t' 'Pq' '('; do printf 'a\\033%s\\n%s\\n' "$open" "$DEPLOY_TOKEN"; done` },
	],
	["a background command's output is cut at", { command: `printf '%750s%s\\n' "" "$DEPLOY_TOKEN"`, async: true }],
])(
	"a secret at the point %s leaves no piece",
	async (_point, args) => {
		const layout = await makeLayout();
		const lines = `for n in $(seq 230 270); do printf "%\${n}s%s\\n" "" "$DEPLOY_TOKEN" | tr ' ' x; done`;
		await Bun.write(path.join(layout.project, "rsync"), `#!/bin/sh\n${lines}\n`);
		await fs.chmod(path.join(layout.project, "rsync"), 0o755);
		const engine = await h.open(layout, {
			async_jobs: true,
			env: { DEPLOY_TOKEN: SECRET, DEPLOY_KEY: LONG, DEPLOY_FILE: KEYFILE },
		});
		h.recorder.script(call("bash", args), DONE, DONE);
		engine.send(say("Run."));
		await engine.driveTurn();
		const seen = [JSON.stringify(h.recorder.chatBodies), JSON.stringify(engine.seen)];
		const sessions = path.join(layout.engineHome, "sessions");
		for (const name of await fs.readdir(sessions, { recursive: true })) {
			const file = path.join(sessions, name);
			if ((await fs.stat(file)).isFile()) seen.push(await fs.readFile(file, "utf8"));
		}
		// What a line keeps of the mask at its width.
		expect(seen[0]).toContain("«redacted-");
		expect(seen.map(leaks)).toEqual(seen.map(() => false));
	},
	60_000,
);

/** A token the engine is not handed: only the core recognises it, and only whole. */
const TOKEN = `tok_${SECRET}`;
test.each([
	// The runtime sums up what a program of this name prints, and cuts its lines at 250 characters.
	["the summary of a program's output", { command: "./rsync" }, 230],
	["the summary of a background command's output", { command: "./rsync", async: true }, 230],
	// A notice shows 400 characters of a matching line.
	["a notice about a background command", { command: "./rsync; sleep 8", async: true, notify: "key" }, 370],
])(
	"%s shows no piece of a token that only the core recognises",
	async (_place, args, from) => {
		const layout = await makeLayout();
		await Bun.write(path.join(layout.project, "token"), TOKEN);
		const lines = `for n in $(seq ${from} ${from + 40}); do printf "key %\${n}s%s\\n" "" "$(cat token)" | tr ' ' x; done`;
		// Its mask shortens this line so much that the place where a line is no longer read would be shown.
		const long = `printf 'key %s.%s\\n' "$(printf '%4080s' '' | tr ' ' L)" "$(cat token)"`;
		await Bun.write(path.join(layout.project, "rsync"), `#!/bin/sh\n${lines}\n${long}\n`);
		await fs.chmod(path.join(layout.project, "rsync"), 0o755);
		const engine = await h.open(layout, { async_jobs: true });
		engine.masks = texts => texts.map(text => text.replaceAll(TOKEN, "«redacted-token»").replaceAll(/L{100,}/g, "«redacted-long»"));
		h.recorder.script(call("bash", args), call("bash", { command: "sleep 2" }), DONE, DONE);
		engine.send(say("Run."));
		await engine.driveTurn();
		const seen = JSON.stringify(h.recorder.chatBodies);
		expect(seen).toContain("xxx«redacted-token»");
		if (args.notify) expect(seen).toContain("matched");
		expect(leaks(seen)).toBe(false);
	},
	60_000,
);
