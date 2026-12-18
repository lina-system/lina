import { execFile } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { promisify } from "node:util";
import { test, expect } from "@playwright/test";

export type Fixture = { origin: string; owner: string; token: string };

export async function ownerCore(name: string, portVariable: string, drive: (fixture: Fixture) => Promise<void>) {
  // The first project builds the core. Other projects can wait on Cargo's build lock.
  test.setTimeout(15 * 60_000);
  let completed = false;
  let browserError: unknown;
  const server = createServer(async (request, response) => {
    try {
      let body = "";
      for await (const chunk of request) body += chunk;
      const fixture: Fixture = JSON.parse(body);
      expect(new URL(fixture.origin).hostname).toBe("127.0.0.1");
      await drive(fixture);
      completed = true;
      response.writeHead(204).end();
    } catch (error) {
      browserError = error;
      response.writeHead(500).end();
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const address = server.address();
    if (!address || typeof address === "string") throw new Error("missing test port");
    await promisify(execFile)("cargo", ["test", "--locked", "-q", "-p", "lina-core", "--test", "goals_suite", "--", name, "--exact"], {
      env: { ...process.env, [portVariable]: String(address.port) },
      timeout: 14 * 60_000,
    });
    expect(completed).toBe(true);
  } catch (error) {
    throw browserError ?? error;
  } finally {
    server.close();
    server.closeAllConnections();
  }
}
