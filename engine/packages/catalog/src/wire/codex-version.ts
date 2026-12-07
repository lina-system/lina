/**
 * OpenAI Codex client version presented on the wire and used to key the model cache.
 *
 * LINA's engine sends nothing before a model call, so the version is the pinned
 * {@link CODEX_CLIENT_VERSION}. Upstream follows the `latest` npm dist-tag of
 * `@openai/codex` with a background registry read; that read is gone, and with it the
 * disk record it wrote. `PI_AI_CODEX_CLIENT_VERSION` still pins another version.
 */
import { CODEX_CLIENT_VERSION } from "./codex";

export function getCodexClientVersion(): string {
	return process.env.PI_AI_CODEX_CLIENT_VERSION || CODEX_CLIENT_VERSION;
}
