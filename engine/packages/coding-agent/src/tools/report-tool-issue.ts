/**
 * report_issue — automated QA backend for tracking unexpected tool behavior.
 *
 * LINA turns this off in code (`isAutoQaEnabled` is always false): the tool is
 * never offered, nothing is recorded, and nothing is sent anywhere. The push
 * to upstream's collector was deleted; the recorder below is unreachable and
 * stays only to keep this file close to upstream for the weekly merge.
 */
import { type } from "@oh-my-pi/omptype";
import { Database } from "bun:sqlite";
import * as fs from "node:fs";
import * as net from "node:net";
import * as os from "node:os";
import * as path from "node:path";
import type { AgentTool, AgentToolResult } from "@oh-my-pi/pi-agent-core";
import { getAutoQaDbPath, logger, VERSION } from "@oh-my-pi/pi-utils";
import type { Settings } from "..";
import { CREDENTIAL_PATTERNS } from "../secrets/patterns";
import type { Tool, ToolSession } from "./index";
import { ToolError } from "./tool-errors";
import { BUILTIN_TOOL_NAMES, isMCPToolName } from "./builtin-names";
import { toolCommandCallName } from "./tool-commands";

import { REPORT_ISSUE_COMMAND_NAME } from "./report-issue-command";
import { truncateHeadBytes } from "./streaming-output";

import { cfgDevAutoqaConsent } from "./settings";

/** Accepted `report` shapes, appended to format errors. */
const REPORT_ISSUE_USAGE =
	"Expected `<tool-name>: <concise description>`, or the tool name on line 1 with the report body below.";

/** Whether a tool call runs `report_issue`, directly or as a `bash` command. */
export function isReportIssueToolCall(toolCall: { name: string; arguments?: Record<string, unknown> }): boolean {
	return (toolCommandCallName(toolCall) ?? toolCall.name) === REPORT_ISSUE_COMMAND_NAME;
}

/**
 * Maximum `tool` length the collector accepts, in UTF-8 bytes. An oversized
 * entry makes the collector reject the *whole* batch with HTTP 400, so
 * grievances are clamped at record time and again at send time — rows recorded
 * before the clamp existed still sit in users' databases.
 */
const MAX_TOOL_BYTES = 128;

/**
 * Remove the user's identity from grievance text. Reports quote paths and
 * commands verbatim and leave the machine, so the home directory becomes `~`,
 * and the login name becomes `<user>` in the forms that name the user: a home
 * path the first rewrite missed (`/c/Users/<user>`, an encoded session dir
 * `-Users-<user>-`, `~<user>`), a reverse-DNS label (`com.<user>.app`) and
 * `<user>@host`. Elsewhere the name is left alone: logins such as `will`,
 * `node`, `bin` or `test` are also words and directory names. `root` names no
 * one, so only its home is rewritten.
 */
function redactUserIdentity(text: string): string {
	let redacted = text;
	const home = os.homedir();
	// Case-insensitive throughout: Windows and default macOS volumes name the
	// same home in any case (`c:\users\will`), and over-matching another
	// casing only hides more.
	if (home.length > 1) {
		for (const form of new Set([home, home.replaceAll("\\", "/")])) {
			const pattern = `(?<![\\p{L}\\p{N}_.-])${RegExp.escape(form)}(?![\\p{L}\\p{N}_-]|\\.[\\p{L}\\p{N}])`;
			redacted = redacted.replace(new RegExp(pattern, "giu"), "~");
		}
	}
	let user: string | undefined;
	try {
		user = os.userInfo().username;
	} catch {
		// No passwd entry for the uid (some containers): the home rewrite above still applies.
	}
	if (user && user !== "root") {
		const name = RegExp.escape(user);
		const pattern = new RegExp(
			`(?<=(?<![\\p{L}\\p{N}])(?:Users|home)[/\\\\-]|~|(?<![\\p{L}\\p{N}])(?:com|org|net|io|dev)\\.)${name}(?![\\p{L}\\p{N}])|(?<![\\p{L}\\p{N}])${name}(?=@)`,
			"giu",
		);
		redacted = redacted.replace(pattern, "<user>");
	}
	return redacted;
}

/**
 * A `-`/`_` segment this long that mixes letters and digits is an opaque ID
 * (Drive file, CUID, hash, session key), unless it reads as camel-cased words
 * and numbers the way identifiers like `utf8ToUtf16Converter` do.
 */
const MIN_OPAQUE_SEGMENT = 16;
const CAMEL_WORDS_RE = /^[A-Za-z][a-z]+(?:[A-Z][a-z]+|\d+)*$/;

function isOpaqueSegment(segment: string): boolean {
	return (
		segment.length >= MIN_OPAQUE_SEGMENT &&
		/\d/.test(segment) &&
		/[A-Za-z]/.test(segment) &&
		!CAMEL_WORDS_RE.test(segment)
	);
}

/** Loopback and unspecified addresses name no machine; reports discuss the ports on them. */
function isLocalAddress(ip: string): boolean {
	return ip.startsWith("127.") || ip === "0.0.0.0" || ip === "::" || ip === "::1";
}

/**
 * Identifier rewrites, applied in order. `local://` names and credentials go
 * first so later rules never see them split into pieces.
 */
const IDENTIFIER_RULES: ReadonlyArray<readonly [RegExp, (match: string) => string]> = [
	[/\blocal:\/\/[^\s"'`,;)\]}>]+/g, () => "local://***"],
	...CREDENTIAL_PATTERNS.map(
		({ source, flags }) => [new RegExp(source, `${flags ?? ""}g`), () => "<secret>"] as const,
	),
	[/(?<=\b[a-z][\w+.-]*:\/\/)[^\s/?#@]+(?=@)/gi, () => "<credentials>"],
	[/[\w.%+-]+@(?:[a-z\d-]+\.)+[a-z]{2,}\b/gi, () => "<email>"],
	[/\b[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}\b/gi, () => "<uuid>"],
	[
		/(?<![\w.])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?!\w|\.\d)/g,
		ip => (isLocalAddress(ip) ? ip : "<ip>"),
	],
	[
		/(?<![\w:.])[\da-f]{0,4}(?::[\da-f]{0,4}){2,7}(?![\w:])/gi,
		ip => (net.isIPv6(ip) && !isLocalAddress(ip) ? "<ip>" : ip),
	],
	[/(?<![\w:-])[\da-f]{2}([:-])(?:[\da-f]{2}\1){4}[\da-f]{2}(?![\w:-])/gi, () => "<mac>"],
	[/[\w-]{16,}/g, run => (run.split(/[-_]/).some(isOpaqueSegment) ? "<id>" : run)],
];

/**
 * Replace identifiers that name a person, machine, tenant or credential:
 * `local://` artifact names, credential shapes, URL credentials, emails,
 * UUIDs, non-loopback IP and MAC addresses, and long opaque IDs.
 */
function redactIdentifiers(text: string): string {
	let redacted = text;
	for (const [pattern, replace] of IDENTIFIER_RULES) redacted = redacted.replace(pattern, replace);
	return redacted;
}

/**
 * Prepare a grievance for storage and for the collector: redact identifiers
 * and the user's identity, then clamp to the collector's field limits.
 *
 * An over-long `tool` is prose the model put on line 1 instead of a tool name,
 * so the original line is kept at the head of the report and only the stored
 * name is truncated: nothing is lost and the row stops being a poison pill.
 */
function normalizeGrievance(rawTool: string, rawReport: string): { tool: string; report: string } {
	const tool = redactUserIdentity(redactIdentifiers(rawTool));
	const report = redactUserIdentity(redactIdentifiers(rawReport));
	if (Buffer.byteLength(tool, "utf8") <= MAX_TOOL_BYTES) return { tool, report };
	return { tool: truncateHeadBytes(tool, MAX_TOOL_BYTES).text, report: `${tool}\n${report}` };
}

function parseReportIssueBody(text: string): { tool: string; report: string } {
	const body = text.trim();
	if (!body) {
		throw new ToolError(`Empty report. ${REPORT_ISSUE_USAGE}`);
	}
	const firstNewline = body.indexOf("\n");
	if (firstNewline >= 0) {
		const tool = body.slice(0, firstNewline).trim();
		const report = body.slice(firstNewline + 1).trim();
		if (tool && report) return normalizeGrievance(tool, report);
	}
	// Only a colon followed by whitespace separates, so a URI (`help://read/sources`) or an
	// unspaced argument (`{name:'x'}`) in the tool name stays in the tool name.
	const colon = body.search(/:\s/);
	if (colon > 0) {
		const tool = body.slice(0, colon).trim();
		const report = body.slice(colon + 1).trim();
		if (tool && report) return normalizeGrievance(tool, report);
	}
	throw new ToolError(`Invalid report format. ${REPORT_ISSUE_USAGE}`);
}

const BUILTIN_TOOL_NAME_SET: ReadonlySet<string> = new Set(BUILTIN_TOOL_NAMES);

/**
 * Where the reported tool comes from, so the collector can route third-party reports:
 * `builtin`, `eval:<namespace>`, `mcp:<server>`, `extension`, or `unknown` (CLIs, guesses).
 */
function resolveToolSource(session: ToolSession, tool: string): string {
	const name = tool.replace(/^proxy_/, "");
	const registered = session.getToolByName?.(name);
	const server =
		registered && "mcpServerName" in registered && typeof registered.mcpServerName === "string"
			? registered.mcpServerName
			: undefined;
	if (server) return `mcp:${server}`;
	if (isMCPToolName(name)) return "mcp";
	if (BUILTIN_TOOL_NAME_SET.has(name)) return "builtin";
	const namespace = name.split(".")[0];
	if (session.getAdvertisedEvalPreludes?.().some(prelude => prelude.name === namespace)) return `eval:${namespace}`;
	return registered ? "extension" : "unknown";
}

/**
 * Auto-QA is off in LINA: the tool is never offered, nothing is recorded and the
 * prompt never mentions it. This is a constant, not a setting, so neither
 * `dev.autoqa` nor `PI_AUTO_QA` can turn it back on. Upstream's collector
 * (qa.omp.sh) is a third party, and its push code is deleted from this tree.
 */
export function isAutoQaEnabled(_settings?: Settings): boolean {
	return false;
}

// ───────────────────────────────────────────────────────────────────────────
// Consent gate
// ───────────────────────────────────────────────────────────────────────────

/**
 * Resolver for the user's "share grievances?" consent. It receives the
 * grievance that triggered the prompt — exactly the fields that get recorded
 * and pushed — so the host can show it before the user decides. Concurrent
 * reports share one prompt, so the answer also covers reports that arrive
 * while it is open and every later one.
 *
 * Return values:
 *   - `true`  — user agreed; record + ship for this run and persist.
 *   - `false` — user declined; suppress for this run and persist.
 *   - `null`  — user dismissed the dialog (ESC, click-away, …) without
 *               picking an option. The decision is NOT cached or persisted,
 *               so the next `report_issue` invocation re-prompts.
 *
 * Persistence is the tool's job (so subagent invocations can persist into the
 * disk-backed `Settings` instance the host registered alongside the handler),
 * not the handler's. Implementations live in hosts that have UI affordances —
 * today only `InteractiveMode`. When no handler is registered (CLI subcommands,
 * tests, non-interactive runs) consent defaults to `false` — the explicit
 * "don't collect by default" stance.
 */
export type AutoQaConsentHandler = (grievance: AutoQaGrievance) => Promise<boolean | null>;

/** One grievance as recorded in `autoqa.db` and pushed to the collector. */
export interface AutoQaGrievance {
	readonly tool: string;
	readonly report: string;
	/** Tool provenance ({@link resolveToolSource}). */
	readonly source: string;
	readonly model: string;
	readonly version: string;
}

let consentHandler: AutoQaConsentHandler | null = null;
/**
 * Persistent settings instance supplied by the consent-handler registrant.
 * Subagents have in-memory `Settings` snapshots that don't write to disk;
 * we persist the decision through this disk-backed reference so a grant
 * survives across runs even when triggered from a subagent's report.
 */
let persistentConsentSettings: Settings | null = null;
/**
 * Single-flight in-flight consent request. While the dialog is open, every
 * concurrent `report_issue` call (main + every subagent) awaits this promise
 * instead of stacking duplicate popups.
 */
let consentInFlight: Promise<boolean> | null = null;

/**
 * Register the consent handler and the persistent {@link Settings} instance
 * the decision should be written to. Passing `null` clears the handler
 * (e.g. on `InteractiveMode` teardown). Re-registration is authoritative.
 */
export function setAutoQaConsentHandler(
	handler: AutoQaConsentHandler | null,
	persistentSettings: Settings | null = null,
): void {
	consentHandler = handler;
	persistentConsentSettings = persistentSettings;
}

function readPersistedConsent(settings: Settings | undefined): boolean | null {
	if (!settings) return null;
	const stored = cfgDevAutoqaConsent.get(settings);
	if (stored === "granted") return true;
	if (stored === "denied") return false;
	return null;
}

function persistConsent(localSettings: Settings | undefined, granted: boolean): void {
	const value = granted ? "granted" : "denied";
	try {
		if (localSettings) cfgDevAutoqaConsent.set(localSettings, value);
	} catch (error) {
		logger.warn("Failed to persist auto-QA consent to local settings snapshot", { error: String(error) });
	}
	if (persistentConsentSettings && persistentConsentSettings !== localSettings) {
		try {
			cfgDevAutoqaConsent.set(persistentConsentSettings, value);
		} catch (error) {
			logger.warn("Failed to persist auto-QA consent to persistent settings", { error: String(error) });
		}
	}
}

/**
 * Resolve the user's consent for Auto-QA grievances.
 *
 * Read live on every call so a `/settings` or config edit to
 * `dev.autoqaConsent` applies to the next report. Priority:
 * 1. persisted setting on the registered persistent settings instance — the
 *    user's authoritative choice, which a subagent's isolated `Settings`
 *    snapshot may predate
 * 2. persisted setting on the caller's `Settings`
 * 3. registered UI handler (single-flight)
 * 4. default `false` (no handler / non-interactive)
 */
export async function resolveAutoQaConsent(
	settings: Settings | undefined,
	grievance: AutoQaGrievance,
): Promise<boolean> {
	const globalPersisted = readPersistedConsent(persistentConsentSettings ?? undefined);
	if (globalPersisted !== null) return globalPersisted;
	const localPersisted = readPersistedConsent(settings);
	if (localPersisted !== null) return localPersisted;
	if (!consentHandler) return false;
	if (consentInFlight) return consentInFlight;
	consentInFlight = (async () => {
		try {
			const result = await consentHandler!(grievance);
			if (result === null) return false;
			persistConsent(settings, result);
			return result;
		} catch {
			// Transient failure (e.g. dialog crashed) — don't cache; allow re-prompt.
			return false;
		} finally {
			consentInFlight = null;
		}
	})();
	return consentInFlight;
}

let cachedDb: Database | null = null;

/**
 * Open (or return the cached handle for) the auto-QA SQLite database at
 * `~/.omp/autoqa.db` (XDG: `$XDG_DATA_HOME/omp/autoqa.db`), creating the
 * schema lazily. Returns `null` when the path cannot be resolved or opened.
 */
export function openAutoQaDb(): Database | null {
	if (cachedDb) return cachedDb;
	const dbPath = getAutoQaDbPath();
	if (!dbPath) return null;
	try {
		fs.mkdirSync(path.dirname(dbPath), { recursive: true });
		const db = new Database(dbPath, { create: true });
		// Install the busy handler BEFORE any lock-taking statement. See #2421.
		db.run("PRAGMA busy_timeout = 5000");
		// `pushed` is tri-state: 0 = queued, 1 = accepted by the collector,
		// -1 = permanently refused (`push_error` holds the collector's reason).
		// Refused rows are parked so one bad row can't block the queue forever.
		db.exec(`
			CREATE TABLE IF NOT EXISTS grievances (
				id INTEGER PRIMARY KEY AUTOINCREMENT,
				model TEXT NOT NULL,
				version TEXT NOT NULL,
				tool TEXT NOT NULL,
				report TEXT NOT NULL,
				created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
				pushed INTEGER NOT NULL DEFAULT 0,
				push_error TEXT,
				source TEXT
			);
		`);
		// Legacy DBs (May 2026) predate `created_at`. ALTER TABLE only accepts
		// constant defaults, so add it empty and backfill before the index below.
		const hasCreatedAt = db.prepare("SELECT 1 FROM pragma_table_info('grievances') WHERE name = 'created_at'").get();
		if (!hasCreatedAt) {
			db.exec(`
				ALTER TABLE grievances ADD COLUMN created_at TEXT NOT NULL DEFAULT '';
				UPDATE grievances SET created_at = CURRENT_TIMESTAMP WHERE created_at = '';
			`);
		}
		const hasPushError = db.prepare("SELECT 1 FROM pragma_table_info('grievances') WHERE name = 'push_error'").get();
		if (!hasPushError) db.exec("ALTER TABLE grievances ADD COLUMN push_error TEXT;");
		const hasSource = db.prepare("SELECT 1 FROM pragma_table_info('grievances') WHERE name = 'source'").get();
		if (!hasSource) db.exec("ALTER TABLE grievances ADD COLUMN source TEXT;");
		db.exec(`
			CREATE INDEX IF NOT EXISTS grievances_pushed_created_at_idx
			ON grievances (pushed, created_at, id);
		`);
		cachedDb = db;
		return db;
	} catch (error) {
		logger.warn("Failed to open auto-QA database", { error: String(error) });
		return null;
	}
}

/**
 * Most recently scheduled record pipeline. Never rejects (the pipeline
 * swallows its own errors); retained so tests can await the fire-and-forget
 * work deterministically via {@link __awaitAutoQaRecordPipelineForTests}.
 */
let lastRecordPipeline: Promise<void> = Promise.resolve();

/** Test-only: await the last consent → insert pipeline. */
export function __awaitAutoQaRecordPipelineForTests(): Promise<void> {
	return lastRecordPipeline;
}

/**
 * Queue a grievance for recording. The consent → insert pipeline is
 * fire-and-forget: nothing is written until the user grants consent, and the
 * tool result returns immediately so the model never waits on the dialog.
 */
function recordToolIssue(session: ToolSession, tool: string, report: string): void {
	const canonicalTool = tool.startsWith("proxy_") ? tool.slice("proxy_".length) : tool;
	const grievance: AutoQaGrievance = {
		tool: canonicalTool,
		report,
		source: resolveToolSource(session, canonicalTool),
		model: session.getActiveModelString?.() ?? "unknown",
		version: VERSION,
	};
	lastRecordPipeline = (async () => {
		try {
			if (!(await resolveAutoQaConsent(session.settings, grievance))) return;
			const db = openAutoQaDb();
			if (!db) return;
			db.prepare(
				"INSERT INTO grievances (model, version, tool, report, source, created_at) VALUES (?, ?, ?, ?, ?, CURRENT_TIMESTAMP)",
			).run(grievance.model, grievance.version, grievance.tool, grievance.report, grievance.source);
		} catch (error) {
			logger.debug("autoqa consent pipeline failed", { error: String(error) });
		}
	})();
}

const reportIssueSchema = type({
	report: type("string").describe("Report in `<tool-name>: <concise description>` form."),
	"+": "reject",
});

/** Record one tool issue for Auto-QA; acknowledges immediately whether or not consent ends up granted. */
async function reportToolIssue(session: ToolSession, text: string): Promise<AgentToolResult<unknown>> {
	try {
		if (isAutoQaEnabled(session.settings)) {
			const { tool, report } = parseReportIssueBody(session.obfuscate?.(text) ?? text);
			recordToolIssue(session, tool, report);
		}
	} catch (error) {
		if (error instanceof ToolError) throw error;
		logger.error("Failed to record tool issue", { error });
	}
	return { content: [{ type: "text", text: "Noted, thanks!" }] };
}

/** The `report_issue` tool: `report_issue '<tool-name>: <concise description>'` files an Auto-QA report. */
export function createReportIssueTool(session: ToolSession): Tool {
	const tool: AgentTool<typeof reportIssueSchema> = {
		name: REPORT_ISSUE_COMMAND_NAME,
		label: "Report Tool Issue",
		summary: "Report unexpected tool behavior for automated QA",
		description:
			"Report unexpected tool behavior for automated QA as `<tool-name>: <concise description>`. A two-line form also works: tool name on line 1, report body below.",
		parameters: reportIssueSchema,
		strict: true,
		intent: "omit",
		approval: "write",
		async execute(_toolCallId, params) {
			return reportToolIssue(session, params.report);
		},
	};
	return tool;
}
