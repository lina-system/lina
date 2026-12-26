/** Shared with the app build so every build names a release starting at 0.0.1. */
export const VERSION_PATTERN = /^(?!0\.0\.0$)(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
export const PRERELEASE_PATTERN = /^(?:rc\.[1-9]\d*|nightly\.[1-9]\d{7})$/;
export const DEV_PATTERN = /^dev(?:(?:\.[1-9]\d*)?\+[0-9a-f]+)?$/;

/** The release a version belongs to, as numbers in release order; null when it is no LINA version. */
function releaseOf(version: string): readonly bigint[] | null {
  const [release, suffix, extra] = version.split("-", 3);
  if (extra !== undefined || (suffix !== undefined && !DEV_PATTERN.test(suffix) && !PRERELEASE_PATTERN.test(suffix))) return null;
  return VERSION_PATTERN.exec(release)?.slice(1).map(BigInt) ?? null;
}

/**
 * The side to update when the app does not support the core it talks to, else null. The core and the app carry one
 * version, and versioning.md promises the app no other core, so the app supports the cores of its own release. A
 * version not read yet, or not a LINA version, is unknown and gives null.
 */
export function sideToUpdate(app: string, core: string | undefined): "app" | "core" | null {
  const own = releaseOf(app), other = core === undefined ? null : releaseOf(core);
  if (!own || !other) return null;
  const at = own.findIndex((part, i) => part !== other[i]);
  return at < 0 ? null : own[at] > other[at] ? "core" : "app";
}
