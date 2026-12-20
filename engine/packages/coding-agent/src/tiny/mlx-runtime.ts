import * as path from "node:path";
import { getTinyModelsCacheDir, type RuntimeInstallPhase } from "@lina-agent-runtime/utils";

/** Pinned mlx-lm release; its venv directory is versioned for clean upgrades. */
export const MLX_LM_VERSION = "0.31.3";

/** Directory of the private mlx-lm runtime for the current pinned release. */
export function getTinyMlxRuntimeDir(): string {
	return path.join(path.dirname(getTinyModelsCacheDir()), "tiny-mlx-runtime", `mlx-lm-${MLX_LM_VERSION}`);
}

/** Local weights directory for an MLX Hub repository (`org/name` → `mlx/org--name`). */
export function getTinyMlxModelDir(repo: string): string {
	return path.join(getTinyModelsCacheDir(), "mlx", repo.replace("/", "--"));
}

/** Ensure the private mlx-lm venv exists, preferring uv over a compatible system Python. */
export function ensureTinyMlxRuntime(_onPhase?: (phase: RuntimeInstallPhase) => void): Promise<string> {
	return Promise.reject(new Error("tiny MLX runtime requires Python venv support (disabled in this build)"));
}
