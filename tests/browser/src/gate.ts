// Stands in for the node's outbound gate where the suite runs without a node. It speaks the gate's SOCKS5 to a browser
// host and is stricter than the real rule: it lets through the named fixture origins and nothing else, so it needs no
// list of private ranges. It is part of the test harness only. The host has no setting for exceptions.
import * as net from "node:net";

export interface Gate {
  /** What the host reads from `HTTP_PROXY`. */
  url: string;
  stop(): Promise<void>;
}

const NOT_ALLOWED = 2;

export async function startGate(origins: string[]): Promise<Gate> {
  const allowed = new Set(origins.map((origin) => new URL(origin).host));
  const sockets = new Set<net.Socket>();
  const track = (socket: net.Socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
    // Either side may reset a connection; its close ends the other side.
    socket.on("error", () => {});
  };
  const server = net.createServer(async (client) => {
    track(client);
    const to = await destination(client).catch(() => null);
    if (to === null) return client.destroy();
    const answer = (code: number) => Buffer.from([5, code, 0, 1, 0, 0, 0, 0, 0, 0]);
    if (!allowed.has(`${to.host}:${to.port}`)) return client.end(answer(NOT_ALLOWED));
    client.write(answer(0));
    const site = net.connect(to.port, "127.0.0.1");
    track(site);
    client.on("close", () => site.destroy());
    site.on("close", () => client.destroySoon());
    client.pipe(site).pipe(client);
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    url: `http://127.0.0.1:${(server.address() as net.AddressInfo).port}`,
    stop: async () => {
      for (const socket of sockets) socket.destroy();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

/** Reads a SOCKS5 greeting and CONNECT request (RFC 1928). */
async function destination(client: net.Socket): Promise<{ host: string; port: number }> {
  const [, methods] = await take(client, 2);
  await take(client, methods!);
  client.write(Buffer.from([5, 0]));
  const [, , , type] = await take(client, 4);
  let host: string;
  if (type === 1) host = [...(await take(client, 4))].join(".");
  else if (type === 3) host = (await take(client, (await take(client, 1))[0]!)).toString("latin1");
  else host = `[${(await take(client, 16)).toString("hex")}]`;
  return { host, port: (await take(client, 2)).readUInt16BE() };
}

async function take(socket: net.Socket, size: number): Promise<Buffer> {
  for (;;) {
    const chunk = socket.read(size) as Buffer | null;
    if (chunk !== null) return chunk;
    if (socket.readableEnded || socket.destroyed) throw new Error("the client left");
    await new Promise<void>((resolve) => {
      const done = () => {
        for (const event of ["readable", "end", "close"]) socket.off(event, done);
        resolve();
      };
      for (const event of ["readable", "end", "close"]) socket.on(event, done);
    });
  }
}
