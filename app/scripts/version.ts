import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

/** A release: `0.1.0-alpha.N` (`alpha.0` before the first), then `0.M.P` (docs/development/versioning.md). */
export const VERSION_PATTERN = /^0\.(?:1\.0-alpha\.(?:0|[1-9]\d*)|[1-9]\d*\.(?:0|[1-9]\d*))$/;

/** `LINA_PRERELEASE` of a candidate (`rc.K`) or a nightly (`nightly.YYYYMMDD`) build. */
export const PRERELEASE_PATTERN = /^(?:rc\.[1-9]\d*|nightly\.\d{8})$/;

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
    throw new Error(`App version must be a release 0.1.0-alpha.N or 0.M.P, got ${String(version)}`);
  }
  const cargo = cargoVersion(readFileSync(path.join(APP, "..", "Cargo.toml"), "utf8"));
  if (cargo !== version) {
    throw new Error(`app/package.json says ${version} but Cargo.toml says ${String(cargo)}: one version for both`);
  }
  return version;
}

/** What Git says about the commit a build is made from. */
export interface Checkout {
  /** The tag `v<release>` points at it. */
  tagged: boolean;
  /** `git rev-list --count HEAD`; undefined in a shallow clone, whose count would be wrong. */
  count?: string;
  /** `git rev-parse --short=10 HEAD`. */
  commit: string;
}

/** `release` and `word` joined so the build sorts after an alpha release (`0.1.0-alpha.3.dev.…`) or before any other (`0.2.0-dev.…`). */
function buildOf(release: string, word: string): string {
  return `${release}${release.includes("-") ? "." : "-"}${word}`;
}

/**
 * The version a build reports, by the core's rule (crates/lina-core/build.rs): the candidate or nightly `prerelease`
 * names, the release on its own tag's commit, else `dev.<commit count>+<commit>` after the release.
 * `checkout` is undefined outside a Git checkout.
 */
export function buildVersion(release: string, checkout?: Checkout, prerelease?: string): string {
  if (prerelease) {
    if (!PRERELEASE_PATTERN.test(prerelease)) throw new Error(`LINA_PRERELEASE must be rc.K or nightly.YYYYMMDD, got ${prerelease}`);
    if (release.includes("-") && prerelease.startsWith("rc.")) throw new Error(`an alpha has no candidates: ${release} cannot build ${prerelease}`);
    return buildOf(release, prerelease);
  }
  if (!checkout) return buildOf(release, "dev");
  if (checkout.tagged) return release;
  return buildOf(release, checkout.count ? `dev.${checkout.count}+${checkout.commit}` : `dev+${checkout.commit}`);
}

function git(args: string[]): string | undefined {
  try {
    return execFileSync("git", args, { cwd: APP, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim() || undefined;
  } catch {
    return undefined;
  }
}

/** This checkout's build version; `<release>-dev` outside a Git checkout of this repository. */
export function readBuildVersion(): string {
  const release = readVersion();
  const prerelease = process.env.LINA_PRERELEASE || undefined;
  const commit = existsSync(path.join(APP, "..", ".git")) ? git(["rev-parse", "--short=10", "HEAD"]) : undefined;
  if (!commit) return buildVersion(release, undefined, prerelease);
  const tagged = git(["tag", "--points-at", "HEAD", "--list", `v${release}`]) !== undefined;
  const count = git(["rev-parse", "--is-shallow-repository"]) === "true" ? undefined : git(["rev-list", "--count", "HEAD"]);
  return buildVersion(release, { tagged, count, commit }, prerelease);
}

/** The commit this build is made from: a build's own id, which the release version alone is not (lina-app#420). */
export function readCommit(): string {
  return execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim();
}
