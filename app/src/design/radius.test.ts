// @vitest-environment node
import { readFileSync } from "node:fs";
import { expect, test } from "vitest";

// One set of radius tokens: every border-radius in the app's CSS is 0 or a list of var(--r-*) tokens.
const sheets = ["src/app.css", "src/design/tokens.css"];
const tokens = readFileSync("src/design/tokens.css", "utf8");

test("every border-radius is 0 or a radius token", () => {
  const bad: string[] = [];
  for (const file of sheets) {
    for (const match of readFileSync(file, "utf8").matchAll(/border-(?:[a-z]+-){0,2}radius:\s*([^;]+);/g)) {
      const value = match[1].trim();
      if (!/^(?:0|var\(--r-(?:row|ctl|box|bubble|round)\))(?:\s+(?:0|var\(--r-(?:row|ctl|box|bubble|round)\)))*$/.test(value)) bad.push(`${file}: ${match[0]}`);
    }
  }
  expect(bad).toEqual([]);
});

test("the radius tokens are defined once", () => {
  for (const name of ["r-row", "r-ctl", "r-box", "r-bubble", "r-round"]) {
    expect(tokens.match(new RegExp(`--${name}:`, "g"))).toHaveLength(1);
  }
  expect(tokens).not.toContain("--radius:");
});
