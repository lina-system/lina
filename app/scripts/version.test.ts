import { describe, expect, test } from "vitest";
import { buildVersion, cargoVersion, PRERELEASE_PATTERN, readVersion, VERSION_PATTERN } from "./version";

describe("the version a build reports (docs/development/versioning.md)", () => {
  test("the app and the Rust workspace carry one version, in the release form", () => {
    expect(readVersion()).toMatch(VERSION_PATTERN);
  });

  test("a tag's own commit reports the release; any other build the release it leads to with -dev, never the release", () => {
    expect(buildVersion("0.0.3", { tagged: true, count: "4310", commit: "abc1234567" })).toBe("0.0.3");
    expect(buildVersion("0.0.3", { tagged: false, count: "4310", commit: "abc1234567" })).toBe("0.0.3-dev.4310+abc1234567");
    expect(buildVersion("0.0.3", { tagged: false, commit: "abc1234567" })).toBe("0.0.3-dev+abc1234567");
    expect(buildVersion("0.0.3")).toBe("0.0.3-dev");
  });

  test("a candidate or a nightly names itself, even on a tagged commit", () => {
    expect(buildVersion("0.0.4", { tagged: false, count: "5000", commit: "abc1234567" }, "rc.1")).toBe("0.0.4-rc.1");
    expect(buildVersion("0.0.4", { tagged: true, count: "5000", commit: "abc1234567" }, "nightly.20261220")).toBe("0.0.4-nightly.20261220");
    expect(buildVersion("0.0.4", undefined, "nightly.20261220")).toBe("0.0.4-nightly.20261220");
    for (const bad of ["rc.0", "beta.1", "nightly.2026122", "dev.1"]) expect(() => buildVersion("0.0.4", undefined, bad)).toThrow(/LINA_PRERELEASE/);
  });

  test("the release forms are 0.0.N and 0.M.P, nothing else", () => {
    for (const good of ["0.0.3", "0.0.4", "0.1.0", "0.1.1", "0.2.0", "0.10.12"]) expect(good).toMatch(VERSION_PATTERN);
    for (const bad of ["0.0.1-alpha.1", "0.0.1-alpha.1.1", "0.0.4-rc.1", "0.0.4-dev.5+abc", "0.0.3.1", "1.0.0", "0.0.03", "0.01.0", "0.1.01", "0.0"]) expect(bad).not.toMatch(VERSION_PATTERN);
    for (const good of ["rc.1", "rc.12", "nightly.20261220"]) expect(good).toMatch(PRERELEASE_PATTERN);
  });

  test("the workspace version is read from [workspace.package] only", () => {
    expect(cargoVersion('[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.0.3"\n\n[x]\nversion = "9"\n')).toBe("0.0.3");
    expect(cargoVersion('[package]\nversion = "0.0.3"\n')).toBeUndefined();
  });
});
