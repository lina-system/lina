import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

/** `0.0.1-alpha.N` closes milestone N; `0.0.1-alpha.N.K` is the K-th release after it (docs/development/versioning.md). */
export const VERSION_PATTERN = /^0\.0\.1-alpha\.[1-9]\d*(?:\.[1-9]\d*)?$/;

const APP = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");

/** The `version` of `[workspace.package]` in a Cargo.toml's text. */
export function cargoVersion(toml: string): string | undefined {
  const section = toml.split(/^\[/m).find((part) => part.startsWith("workspace.package]"));
  return section?.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
}

/** The release version: package.json's, which must have the release form and equal the Rust workspace's. */
export function readVersion(): string {
  const version = JSON.parse(readFileSync(path.join(APP, "package.json"), "utf8")).version as unknown;
  if (typeof version !== "string" || !VERSION_PATTERN.test(version)) {
    throw new Error(`App version must be 0.0.1-alpha.N or 0.0.1-alpha.N.K, got ${String(version)}`);
  }
  const cargo = cargoVersion(readFileSync(path.join(APP, "..", "Cargo.toml"), "utf8"));
  if (cargo !== version) {
    throw new Error(`app/package.json says ${version} but Cargo.toml says ${String(cargo)}: one version for both`);
  }
  return version;
}

/**
 * The version a build reports, by the core's rule (crates/lina-core/build.rs): the release on its own tag's commit,
 * else the last release tag with `+dev.<commits since it>.<commit>`. `described` is
 * `git describe --tags --long --match 'v[0-9]*'` (`v0.0.1-alpha.1-3-g<commit>`), or undefined with no tag.
 */
export function buildVersion(release: string, commit: string, described?: string): string {
  const found = described?.match(/^v(.+)-(\d+)-g[0-9a-f]+$/);
  if (!found) return `${release}+dev.${commit}`;
  const [, tag, since] = found;
  return since === "0" && tag === release ? release : `${tag}+dev.${since}.${commit}`;
}

function git(args: string[]): string | undefined {
  try {
    return execFileSync("git", args, { cwd: APP, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim() || undefined;
  } catch {
    return undefined;
  }
}

/** This checkout's build version; `<release>+dev` outside a Git checkout of this repository. */
export function readBuildVersion(): string {
  const release = readVersion();
  const commit = existsSync(path.join(APP, "..", ".git")) ? git(["rev-parse", "--short=10", "HEAD"]) : undefined;
  if (!commit) return `${release}+dev`;
  return buildVersion(release, commit, git(["describe", "--tags", "--long", "--match", "v[0-9]*"]));
}

/** The commit this build is made from: a build's own id, which the release version alone is not (lina-app#420). */
export function readCommit(): string {
  return execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim();
}
