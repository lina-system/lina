import { describe, expect, test } from "vitest";
import { buildVersion, cargoVersion, PRERELEASE_PATTERN, readVersion, VERSION_PATTERN } from "./version";

const AT = { tagged: false, count: "4310", commit: "abc1234567" };

describe("the version a build reports (docs/development/versioning.md)", () => {
  test("the app and the Rust workspace carry one version, in the release form", () => {
    expect(readVersion()).toMatch(VERSION_PATTERN);
  });

  test("during the alpha a build reports the last alpha with .dev, never the next one", () => {
    expect(buildVersion("0.1.0-alpha.3", { ...AT, tagged: true })).toBe("0.1.0-alpha.3");
    expect(buildVersion("0.1.0-alpha.3", AT)).toBe("0.1.0-alpha.3.dev.4310+abc1234567");
    expect(buildVersion("0.1.0-alpha.0", { tagged: false, commit: "abc1234567" })).toBe("0.1.0-alpha.0.dev+abc1234567");
    expect(buildVersion("0.1.0-alpha.3")).toBe("0.1.0-alpha.3.dev");
    expect(buildVersion("0.1.0-alpha.3", AT, "nightly.20261220")).toBe("0.1.0-alpha.3.nightly.20261220");
    expect(() => buildVersion("0.1.0-alpha.3", AT, "rc.1")).toThrow(/no candidates/);
  });

  test("after the alpha a build reports the release it leads to with -dev, -rc or -nightly", () => {
    expect(buildVersion("0.2.0", { ...AT, tagged: true })).toBe("0.2.0");
    expect(buildVersion("0.2.0", AT)).toBe("0.2.0-dev.4310+abc1234567");
    expect(buildVersion("0.2.0", { tagged: false, commit: "abc1234567" })).toBe("0.2.0-dev+abc1234567");
    expect(buildVersion("0.2.0")).toBe("0.2.0-dev");
    expect(buildVersion("0.2.0", AT, "rc.1")).toBe("0.2.0-rc.1");
    expect(buildVersion("0.2.0", { ...AT, tagged: true }, "nightly.20261220")).toBe("0.2.0-nightly.20261220");
    for (const bad of ["rc.0", "beta.1", "nightly.2026122", "dev.1"]) expect(() => buildVersion("0.2.0", undefined, bad)).toThrow(/LINA_PRERELEASE/);
  });

  test("the release forms are 0.1.0-alpha.N and 0.M.P, nothing else", () => {
    for (const good of ["0.1.0-alpha.0", "0.1.0-alpha.1", "0.1.0-alpha.12", "0.1.0", "0.1.1", "0.2.0", "0.10.12"]) expect(good).toMatch(VERSION_PATTERN);
    for (const bad of ["0.0.1-alpha.1", "0.0.1-alpha.1.1", "0.0.3", "0.1.0-alpha.01", "0.1.0-alpha.1.1", "0.2.0-alpha.1", "0.1.0-rc.1", "0.1.0-alpha.3.dev.5+abc", "1.0.0", "0.01.0", "0.1.01", "0.0"]) expect(bad).not.toMatch(VERSION_PATTERN);
    for (const good of ["rc.1", "rc.12", "nightly.20261220"]) expect(good).toMatch(PRERELEASE_PATTERN);
  });

  test("the workspace version is read from [workspace.package] only", () => {
    expect(cargoVersion('[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.1.0-alpha.0"\n\n[x]\nversion = "9"\n')).toBe("0.1.0-alpha.0");
    expect(cargoVersion('[package]\nversion = "0.1.0-alpha.0"\n')).toBeUndefined();
  });
});
