import { describe, expect, test } from "vitest";
import { buildVersion, cargoVersion, PRERELEASE_PATTERN, readVersion, VERSION_PATTERN } from "./version";

const AT = { tagged: false, count: "4310", commit: "abc1234567" };

describe("the version a build reports (docs/development/versioning.md)", () => {
  test("the app and the Rust workspace carry one version, in the release form", () => {
    expect(readVersion()).toMatch(VERSION_PATTERN);
  });

  test.each(["0.0.1", "0.2.0", "1.0.0"])("builds lead to %s until its own tag", (release) => {
    const tagged = { ...AT, tagged: true };
    expect(buildVersion(release, tagged)).toBe(release);
    expect(buildVersion(release, AT)).toBe(`${release}-dev.4310+abc1234567`);
    expect(buildVersion(release, { tagged: false, commit: AT.commit })).toBe(`${release}-dev+abc1234567`);
    expect(buildVersion(release)).toBe(`${release}-dev`);
    expect(buildVersion(release, AT, "rc.1")).toBe(`${release}-rc.1`);
    expect(buildVersion(release, AT, "nightly.20261220")).toBe(`${release}-nightly.20261220`);
    expect(buildVersion(release, tagged, "nightly.20261220")).toBe(`${release}-nightly.20261220`);
    expect(buildVersion(release, undefined, "rc.12")).toBe(`${release}-rc.12`);
  });

  test("only candidates and nightlies can override a build", () => {
    for (const bad of ["rc.0", "rc.01", "beta.1", "nightly.2026122", "nightly.00261220", "daily.20261220", "dev.1"]) {
      expect(() => buildVersion("0.0.1", undefined, bad)).toThrow(/LINA_PRERELEASE/);
    }
    expect(() => buildVersion("0.1.0-alpha.3", AT, "rc.1")).toThrow(/release/);
    expect(() => buildVersion("0.0.1", { ...AT, count: "01" })).toThrow(/development/);
    expect(() => buildVersion("0.0.1", { ...AT, commit: "bad+hash" })).toThrow(/development/);
  });

  test("a release has three canonical numbers starting at 0.0.1", () => {
    for (const good of ["0.0.1", "0.0.3", "0.1.0", "0.1.1", "0.2.0", "0.10.12", "1.0.0", "12.3.4"]) expect(good).toMatch(VERSION_PATTERN);
    for (const bad of ["0.0.0", "0.0.1-alpha.1", "0.0.1-alpha.1.1", "0.1.0-alpha.2", "0.1.0-alpha.01", "0.1.0-alpha.1.1", "0.2.0-alpha.1", "0.1.0-rc.1", "0.1.0-alpha.3.dev.5+abc", "01.0.0", "0.01.0", "0.1.01", "0.0", "v0.0.1", "0.0.1+abc"]) {
      expect(bad).not.toMatch(VERSION_PATTERN);
      expect(() => buildVersion(bad, { ...AT, tagged: true })).toThrow(/release/);
    }
    for (const good of ["rc.1", "rc.12", "nightly.20261220"]) expect(good).toMatch(PRERELEASE_PATTERN);
  });

  test("the workspace version is read from [workspace.package] only", () => {
    expect(cargoVersion('[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.0.1"\n\n[x]\nversion = "9"\n')).toBe("0.0.1");
    expect(cargoVersion('[package]\nversion = "0.0.1"\n')).toBeUndefined();
  });
});
