import * as assert from "node:assert/strict";
import * as http from "node:http";
import type { AddressInfo } from "node:net";
import { after, before, describe, it } from "node:test";
import { type APIRequestContext, request as playwrightRequest } from "playwright-core";
import { request } from "../src/http.ts";

const SESSION = "session-value-8f3a";
const ISSUED = "issued-value-51c9";

interface Hit {
  path: string;
  cookie: string | undefined;
}

function serve(handler: (req: http.IncomingMessage, res: http.ServerResponse) => void, hits: Hit[]): Promise<http.Server> {
  const server = http.createServer((req, res) => {
    hits.push({ path: req.url!, cookie: req.headers.cookie });
    handler(req, res);
  });
  return new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(server)));
}
const origin = (server: http.Server, host: string) => `http://${host}:${(server.address() as AddressInfo).port}`;

describe("profile HTTP", () => {
  const hitsA: Hit[] = [];
  const hitsB: Hit[] = [];
  let a: http.Server;
  let b: http.Server;
  let context: APIRequestContext;
  const cookies = async () => (await context.storageState()).cookies;

  before(async () => {
    b = await serve((_req, res) => res.writeHead(200, { "content-type": "text/plain" }).end("other site"), hitsB);
    a = await serve((req, res) => {
      const url = new URL(req.url!, "http://x");
      if (url.pathname === "/who") return void res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ cookie: req.headers.cookie ?? null }));
      if (url.pathname === "/issue") return void res.writeHead(200, { "set-cookie": `issued=${ISSUED}; Path=/`, "content-type": "text/plain" }).end("issued");
      if (url.pathname === "/same") return void res.writeHead(302, { location: "/method", "set-cookie": `issued=${ISSUED}; Path=/` }).end();
      if (url.pathname === "/post-same") return void res.writeHead(303, { location: "/method" }).end();
      if (url.pathname === "/method") return void res.writeHead(200).end(`${req.method}`);
      if (url.pathname === "/echo") {
        const chunks: Buffer[] = [];
        return void req.on("data", (c: Buffer) => chunks.push(c)).on("end", () => res.writeHead(200).end(`${req.method} ${Buffer.concat(chunks).toString()}`));
      }
      if (url.pathname === "/r301") return void res.writeHead(301, { location: "/echo" }).end();
      if (url.pathname === "/r307") return void res.writeHead(307, { location: "/echo" }).end();
      if (url.pathname === "/multiple") return void res.writeHead(300, { location: "/method" }).end("many choices");
      if (url.pathname === "/leave") return void res.writeHead(302, { location: `${origin(b, "localhost")}/landing`, "set-cookie": `issued=${ISSUED}; Path=/` }).end();
      if (url.pathname === "/loop") return void res.writeHead(302, { location: "/loop" }).end();
      if (url.pathname === "/file") return void res.writeHead(302, { location: "file:///etc/hostname" }).end();
      res.writeHead(404).end();
    }, hitsA);
    context = await playwrightRequest.newContext({
      storageState: { cookies: [{ name: "sid", value: SESSION, domain: "127.0.0.1", path: "/", expires: -1, httpOnly: true, secure: false, sameSite: "Lax" }], origins: [] },
    });
  });
  after(async () => {
    await context.dispose();
    a.close();
    b.close();
  });

  it("sends the context's cookie and shows the model only status, url, content type and body", async () => {
    const result = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}/who` });
    assert.deepEqual(Object.keys(result).sort(), ["body", "contentType", "status", "url"]);
    assert.equal(hitsA.at(-1)!.cookie, `sid=${SESSION}`);
    assert.equal(result.body, '{"cookie":"sid=[cookie]"}');
  });
  it("never shows a Set-Cookie header or the cookie it set", async () => {
    for (const path of ["/issue", "/same"]) {
      const result = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}${path}` });
      const shown = JSON.stringify(result);
      assert.ok(!/set-cookie/i.test(shown), shown);
      assert.ok(!shown.includes(ISSUED), shown);
    }
  });
  it("follows a same-origin redirect, as a GET after a 303", async () => {
    const result = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}/post-same`, method: "POST", body: { x: 1 } });
    assert.equal(result.body, "GET");
    assert.equal(result.url, `${origin(a, "127.0.0.1")}/method`);
  });
  it("keeps the method and body of a 307 and of a PUT after a 301, and does not follow a 300", async () => {
    const put = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}/r301`, method: "PUT", body: { x: 1 } });
    assert.equal(put.body, 'PUT {"x":1}');
    const post = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}/r307`, method: "POST", body: { x: 2 } });
    assert.equal(post.body, 'POST {"x":2}');
    const multiple = await request(context, cookies, { url: `${origin(a, "127.0.0.1")}/multiple` });
    assert.deepEqual([multiple.status, multiple.body], [300, "many choices"]);
  });
  it("refuses a cross-origin redirect before a second request is sent", async () => {
    const before = hitsB.length;
    await assert.rejects(request(context, cookies, { url: `${origin(a, "127.0.0.1")}/leave` }), /refused: .* redirects to another origin/);
    assert.equal(hitsB.length, before);
  });
  it("stops after five redirects and refuses non-web URLs", async () => {
    await assert.rejects(request(context, cookies, { url: `${origin(a, "127.0.0.1")}/loop` }), /too many redirects/);
    await assert.rejects(request(context, cookies, { url: "file:///etc/hostname" }), /refused/);
    await assert.rejects(request(context, cookies, { url: `${origin(a, "127.0.0.1")}/file` }), /refused/);
  });
});
