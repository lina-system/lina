import { describe, expect, test } from "vitest";
import { buildVersion, cargoVersion, readVersion, VERSION_PATTERN } from "./version";

describe("the version a build reports (docs/development/versioning.md)", () => {
  test("the app and the Rust workspace carry one version, in the release form", () => {
    expect(readVersion()).toMatch(VERSION_PATTERN);
  });

  test("a tag's own commit reports the release; any other build the last tag with +dev, never a release", () => {
    expect(buildVersion("0.0.1-alpha.1", "abc1234567", "v0.0.1-alpha.1-0-gabc1234567")).toBe("0.0.1-alpha.1");
    expect(buildVersion("0.0.1-alpha.1", "abc1234567", "v0.0.1-alpha.1-3-gabc1234567")).toBe("0.0.1-alpha.1+dev.3.abc1234567");
    // The release pull request moved the version on, its tag is not made yet: the build is still the last tag's.
    expect(buildVersion("0.0.1-alpha.1.1", "abc1234567", "v0.0.1-alpha.1-5-gabc1234567")).toBe("0.0.1-alpha.1+dev.5.abc1234567");
    expect(buildVersion("0.0.1-alpha.1", "abc1234567", undefined)).toBe("0.0.1-alpha.1+dev.abc1234567");
  });

  test("the release forms are alpha.N and alpha.N.K, nothing else", () => {
    for (const good of ["0.0.1-alpha.1", "0.0.1-alpha.2", "0.0.1-alpha.1.1", "0.0.1-alpha.12.3"]) expect(good).toMatch(VERSION_PATTERN);
    for (const bad of ["0.1.0", "0.0.1-alpha.20261102.1.1", "0.0.1-alpha.1-hotfix.1", "0.0.1-alpha.0", "0.0.1-alpha.1+dev.3.abc"]) expect(bad).not.toMatch(VERSION_PATTERN);
  });

  test("the workspace version is read from [workspace.package] only", () => {
    expect(cargoVersion('[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.0.1-alpha.2"\n\n[x]\nversion = "9"\n')).toBe("0.0.1-alpha.2");
    expect(cargoVersion('[package]\nversion = "0.0.1-alpha.2"\n')).toBeUndefined();
  });
});
