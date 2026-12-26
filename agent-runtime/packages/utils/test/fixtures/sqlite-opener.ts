import { openSqliteDatabase } from "../../src/sqlite";

const mode = Bun.argv[2];
const dbPath = Bun.argv[3];
if (!mode || !dbPath) throw new Error("usage: sqlite-opener.ts <creator|opener> <dbPath> [ready] [release]");

if (mode === "creator") {
	const readyPath = Bun.argv[4];
	const releasePath = Bun.argv[5];
	if (!readyPath || !releasePath) throw new Error("creator requires ready and release paths");
	const db = await openSqliteDatabase(dbPath, async handle => {
		handle.run("PRAGMA journal_mode=WAL");
		handle.run("BEGIN IMMEDIATE");
		try {
			handle.run("CREATE TABLE IF NOT EXISTS entries (id INTEGER PRIMARY KEY, value TEXT NOT NULL)");
			handle.run("INSERT INTO entries (value) VALUES ('creator')");
			await Bun.write(readyPath, "ready");
			const deadline = Date.now() + 30_000;
			while (!(await Bun.file(releasePath).exists())) {
				if (Date.now() >= deadline) throw new Error("timed out waiting for release signal");
				await Bun.sleep(25);
			}
			handle.run("COMMIT");
		} catch (error) {
			if (handle.inTransaction) handle.run("ROLLBACK");
			throw error;
		}
		return handle;
	});
	const count = db.query<{ count: number }, []>("SELECT count(*) AS count FROM entries").get()?.count ?? 0;
	db.close();
	process.stdout.write(`${JSON.stringify({ ok: true, count })}\n`);
} else if (mode === "opener") {
	const value = Bun.argv[4] ?? "opener";
	const db = await openSqliteDatabase(dbPath, handle => {
		handle.run("PRAGMA journal_mode=WAL");
		handle.run("CREATE TABLE IF NOT EXISTS entries (id INTEGER PRIMARY KEY, value TEXT NOT NULL)");
		handle.run("INSERT INTO entries (value) VALUES (?)", [value]);
		return handle;
	});
	const count = db.query<{ count: number }, []>("SELECT count(*) AS count FROM entries").get()?.count ?? 0;
	db.close();
	process.stdout.write(`${JSON.stringify({ ok: true, count })}\n`);
} else {
	throw new Error(`unknown mode: ${mode}`);
}
