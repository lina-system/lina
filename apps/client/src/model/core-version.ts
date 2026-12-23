/** The forms a LINA version takes (docs/development/versioning.md): a release, and a build named after the release it carries. */
const ALPHA = /^0\.1\.0-alpha\.(\d+)(?:\.dev(?:\.\d+)?|\.nightly\.\d{8})?(?:\+[0-9a-z]+)?$/;
const LATER = /^(0(?=\.[1-9])|[1-9]\d*)\.(0|[1-9]\d*)\.(\d+)(?:-dev(?:\.\d+)?|-nightly\.\d{8}|-rc\.\d+)?(?:\+[0-9a-z]+)?$/;
/** The first alpha, whose development builds still had their count and commit after `+dev`. */
const FIRST = /^0\.0\.1-alpha\.1(?:\.1)?(?:\+dev(?:\.[0-9a-z]+){0,2})?$/;

/** The release a version belongs to, as numbers in release order; null when it is no LINA version. */
function releaseOf(version: string): readonly number[] | null {
  const alpha = ALPHA.exec(version), later = LATER.exec(version);
  if (alpha) return [0, 1, 0, 0, Number(alpha[1])];
  if (later) return [Number(later[1]), Number(later[2]), Number(later[3]), 1, 0];
  return FIRST.test(version) ? [0, 0, 0, 0, 0] : null;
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
