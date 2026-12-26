import type { AsyncJobType } from "./job-manager";

const MAX_TOKENS = 2;
const MAX_TOKEN_CHARS = 14;
const MAX_UNWRAP_DEPTH = 2;

const SHELL_PREAMBLE = new Set([
	"cd",
	"pushd",
	"popd",
	"export",
	"unset",
	"set",
	"shopt",
	"ulimit",
	"umask",
	"source",
	".",
	"true",
	":",
]);
const SHELL_KEYWORDS = new Set(["for", "while", "until", "if", "case", "select", "function", "{", "[", "[["]);
const SHELL_INTERPRETERS = new Set(["sh", "bash", "zsh", "dash", "ksh"]);
const RUN_SUBCOMMAND_SKIP = new Set([
	"bun",
	"npm",
	"pnpm",
	"yarn",
	"uv",
	"deno",
	"just",
	"mise",
	"pixi",
	"poetry",
	"pdm",
	"rye",
]);
const TRANSPARENT_WRAPPERS = new Set(["nohup", "time", "command", "exec", "unbuffer", "caffeinate"]);

/** Common pre-subcommand flags whose next token is a flag value, not the subcommand. */
const VALUE_FLAGS = new Set([
	"-C",
	"-f",
	"-F",
	"-p",
	"-P",
	"-d",
	"-c",
	"-H",
	"-n",
	"-w",
	"-r",
	"-o",
	"-i",
	"-e",
	"--cwd",
	"--dir",
	"--directory",
	"--prefix",
	"--manifest-path",
	"--project",
	"--file",
	"--config",
	"--namespace",
	"--context",
	"--profile",
	"--package",
	"--filter",
	"--workspace-dir",
]);

const WRAPPER_VALUE_FLAGS: Record<string, ReadonlySet<string>> = {
	env: new Set(["-u", "-C", "-S"]),
	timeout: new Set(["-k", "-s"]),
	nice: new Set(["-n"]),
	ionice: new Set(["-c", "-n"]),
	stdbuf: new Set(["-i", "-o", "-e"]),
	sudo: new Set(["-u", "-g", "-C", "-p", "-h", "-r", "-t"]),
};

const TITLE_STOP_WORDS = new Set([
	"a",
	"an",
	"the",
	"of",
	"in",
	"on",
	"to",
	"for",
	"and",
	"or",
	"with",
	"from",
	"by",
	"at",
	"is",
	"be",
]);

const SCRIPT_EXTENSIONS =
	/\.(?:(?:test|spec)\.(?:[cm]?[jt]sx?)|[cm]?[jt]sx?|py|rs|go|sh|bash|zsh|rb|pl|exe|cmd|bat|c|cc|cpp|h|json|ya?ml|toml|md|txt|log|sql|html|css)$/i;
const ENV_ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*=/;
const PURE_NUMBER_OR_DURATION = /^\d+(?:\.\d+)?(?:ms|[smhd])?$/i;
const REDIR_OPERATOR = /^(?:\d*&?>{1,2}|\d*<{1,3})$/;
const INLINE_REDIR = /^(?:\d*&?>{1,2}|\d*<{1,3})\S/;
const UNSAFE_ARG_CHARS = /[\s${}[\]()*?|;&<>`'"\\^]/;

interface ShellToken {
	readonly value: string;
	readonly quoted: boolean;
}

/** Split a shell string into simple-command token arrays on unquoted control operators. */
function splitShellSegments(command: string): ShellToken[][] {
	const segments: ShellToken[][] = [];
	let current: ShellToken[] = [];
	let buf = "";
	let hasToken = false;
	let quoted = false;
	let quote: "'" | '"' | null = null;

	const flushToken = () => {
		if (!hasToken) return;
		current.push({ value: buf, quoted });
		buf = "";
		hasToken = false;
		quoted = false;
	};
	const flushSegment = () => {
		flushToken();
		if (current.length > 0) {
			segments.push(current);
			current = [];
		}
	};

	for (let i = 0; i < command.length; i++) {
		const ch = command[i]!;
		const next = command[i + 1];
		if (quote === "'") {
			if (ch === "'") quote = null;
			else buf += ch;
		} else if (quote === '"') {
			if (ch === "\\" && next !== undefined) {
				buf += next;
				i++;
			} else if (ch === '"') quote = null;
			else buf += ch;
		} else if (ch === "\\" && next === "\n") {
			i++;
			flushToken();
		} else if (ch === "\\" && next !== undefined) {
			buf += next;
			hasToken = true;
			i++;
		} else if (ch === "'" || ch === '"') {
			quote = ch;
			hasToken = true;
			quoted = true;
		} else if (ch === "#" && !hasToken) {
			while (i < command.length && command[i] !== "\n") i++;
			flushSegment();
		} else if (ch === "\n" || ch === ";") {
			flushSegment();
		} else if (ch === "&" || ch === "|") {
			if (ch === "&" && (buf.endsWith(">") || buf.endsWith("<") || next === ">")) {
				buf += ch;
				hasToken = true;
			} else {
				flushSegment();
				if (next === ch) i++;
			}
		} else if ((ch === "(" || ch === ")") && !hasToken) {
			continue;
		} else if (/\s/.test(ch)) {
			flushToken();
		} else {
			buf += ch;
			hasToken = true;
		}
	}
	flushSegment();
	return segments;
}

/** Drop redirection operators and their target filenames from a simple command. */
function stripRedirections(tokens: readonly ShellToken[]): ShellToken[] {
	const result: ShellToken[] = [];
	for (let i = 0; i < tokens.length; i++) {
		const token = tokens[i]!;
		if (!token.quoted && REDIR_OPERATOR.test(token.value)) {
			i++;
			continue;
		}
		if (!token.quoted && INLINE_REDIR.test(token.value)) continue;
		result.push(token);
	}
	return result;
}

function splitSlugTokens(text: string): string[] {
	return text
		.toLowerCase()
		.split(/[^a-z0-9]+/)
		.filter(part => part.length > 0)
		.map(part => part.slice(0, MAX_TOKEN_CHARS));
}

function basenameStem(raw: string): string {
	const trimmed = raw.replace(/\/+$/, "");
	const slash = trimmed.lastIndexOf("/");
	return (slash >= 0 ? trimmed.slice(slash + 1) : trimmed).replace(SCRIPT_EXTENSIONS, "");
}

function isSimplePreamble(tokens: readonly ShellToken[]): boolean {
	let i = 0;
	while (i < tokens.length && !tokens[i]!.quoted && ENV_ASSIGNMENT.test(tokens[i]!.value)) i++;
	return i >= tokens.length || SHELL_PREAMBLE.has(tokens[i]!.value);
}

function skipWrapperFlags(
	tokens: readonly ShellToken[],
	start: number,
	valueFlags?: ReadonlySet<string>,
	skipEnv = false,
): number {
	let i = start;
	while (i < tokens.length) {
		const arg = tokens[i]!;
		if (skipEnv && !arg.quoted && ENV_ASSIGNMENT.test(arg.value)) i++;
		else if (valueFlags?.has(arg.value)) i += 2;
		else if (arg.value.startsWith("-")) i++;
		else break;
	}
	return i;
}

/** Unwrap leading env assignments and transparent command wrappers (`env`, `timeout`, `sudo`, `bash -c`, ...). */
function unwrapCommand(tokens: readonly ShellToken[], depth: number): ShellToken[] {
	let i = 0;
	while (i < tokens.length) {
		const tok = tokens[i]!;
		if (!tok.quoted && (ENV_ASSIGNMENT.test(tok.value) || tok.value === "!")) {
			i++;
			continue;
		}
		const name = basenameStem(tok.value);
		if (Object.hasOwn(WRAPPER_VALUE_FLAGS, name)) {
			i = skipWrapperFlags(tokens, i + 1, WRAPPER_VALUE_FLAGS[name], name === "env");
			if (name === "timeout" && i < tokens.length) i++;
			continue;
		}
		if (TRANSPARENT_WRAPPERS.has(name)) {
			i = skipWrapperFlags(tokens, i + 1);
			continue;
		}
		if (depth < MAX_UNWRAP_DEPTH && SHELL_INTERPRETERS.has(name)) {
			let j = i + 1;
			let inlineScript: string | undefined;
			while (j < tokens.length && tokens[j]!.value.startsWith("-")) {
				if (/^-[a-zA-Z]*c$/.test(tokens[j]!.value)) {
					inlineScript = tokens[j + 1]?.value;
					break;
				}
				j++;
			}
			if (inlineScript !== undefined) {
				const inner = firstCommandTokens(inlineScript, depth + 1);
				if (inner.length > 0) return inner;
			}
		}
		break;
	}
	return tokens.slice(i);
}

function firstCommandTokens(command: string, depth: number): ShellToken[] {
	for (const segment of splitShellSegments(command).map(stripRedirections)) {
		if (segment.length === 0 || isSimplePreamble(segment)) continue;
		const unwrapped = unwrapCommand(segment, depth);
		if (unwrapped.length > 0) return unwrapped;
	}
	return [];
}

function extractSecondaryToken(cmd: string, args: readonly ShellToken[], primary: string): string | undefined {
	let skippedRun = false;
	for (let i = 0; i < args.length; i++) {
		const token = args[i]!;
		const raw = token.value;
		if (raw === "--" || (!token.quoted && raw.startsWith("+") && raw.length > 1)) continue;
		if (raw.startsWith("-")) {
			if (VALUE_FLAGS.has(raw)) i++;
			continue;
		}
		if (!skippedRun && raw === "run" && RUN_SUBCOMMAND_SKIP.has(cmd) && i + 1 < args.length) {
			skippedRun = true;
			continue;
		}
		if (
			raw.length === 0 ||
			raw.includes("://") ||
			raw.includes("=") ||
			UNSAFE_ARG_CHARS.test(raw) ||
			PURE_NUMBER_OR_DURATION.test(raw) ||
			/^s\/.+\//.test(raw)
		) {
			return undefined;
		}
		const source = raw.includes("/") || SCRIPT_EXTENSIONS.test(raw) ? basenameStem(raw) : raw;
		const candidate = splitSlugTokens(source)[0];
		return !candidate || PURE_NUMBER_OR_DURATION.test(candidate) || candidate === primary ? undefined : candidate;
	}
	return undefined;
}

/**
 * Derive a 1-to-2 token lowercase kebab slug from a shell command (e.g. `cargo-build`, `bun-test`, `sleep`).
 * Falls back to `"sh"` for shell control constructs and `"bash"` when no command tokens survive.
 */
export function deriveBashJobSlug(command: string): string {
	const tokens = firstCommandTokens(command, 0);
	if (tokens.length === 0) return "bash";
	const rawCmd = tokens[0]!.value;
	if (!tokens[0]!.quoted && SHELL_KEYWORDS.has(rawCmd)) return "sh";
	const primaryParts = splitSlugTokens(basenameStem(rawCmd));
	if (primaryParts.length === 0) return "sh";
	if (primaryParts.length >= MAX_TOKENS) return primaryParts.slice(0, MAX_TOKENS).join("-");
	const primary = primaryParts[0]!;
	const secondary = extractSecondaryToken(primary, tokens.slice(1), primary);
	return secondary ? `${primary}-${secondary}` : primary;
}

/** Derive a 1-to-2 token lowercase kebab slug from a short human title or label. */
export function deriveTextSlug(text: string): string {
	const raw = splitSlugTokens(text);
	const filtered = raw.filter(word => !TITLE_STOP_WORDS.has(word));
	const chosen: string[] = [];
	for (const word of filtered.length > 0 ? filtered : raw) {
		if (!chosen.includes(word)) chosen.push(word);
		if (chosen.length === MAX_TOKENS) break;
	}
	return chosen.join("-");
}

/** Normalize a caller-supplied slug hint to a URL-safe, widget-safe 1-to-2 token identifier. */
export function sanitizeJobSlug(slug: string | undefined): string | undefined {
	if (!slug) return undefined;
	const parts = splitSlugTokens(slug).slice(0, MAX_TOKENS);
	return parts.length > 0 ? parts.join("-") : undefined;
}

/** Derive the default base slug for an auto-named managed job. */
export function deriveJobSlug(type: AsyncJobType, label: string, command?: string): string {
	if (type === "bash") return deriveBashJobSlug(command ?? label);
	return deriveTextSlug(label) || (type === "eval" ? "eval" : "task");
}
