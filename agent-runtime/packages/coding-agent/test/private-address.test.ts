import { expect, test } from "bun:test";
import { isPrivateIp } from "../src/web/private-address";

test("an IPv6 address that carries an IPv4 address is judged by the one it carries", () => {
	const carrying = (ip: string): string[] => {
		const [a, b, c, d] = ip.split(".").map(Number);
		const pair = `${((a! << 8) | b!).toString(16)}:${((c! << 8) | d!).toString(16)}`;
		return [`64:ff9b::${pair}`, `2002:${pair}::1`];
	};
	for (const ip of ["127.0.0.1", "10.0.0.1", "192.168.1.1", "169.254.169.254"])
		for (const address of [...carrying(ip), `::${ip}`, `::ffff:${ip}`])
			expect([address, isPrivateIp(address)]).toEqual([address, true]);
	for (const address of [...carrying("8.8.8.8"), "2001:4860:4860::8888"])
		expect([address, isPrivateIp(address)]).toEqual([address, false]);
	// The NAT64 prefix for use inside one network (RFC 8215).
	expect(isPrivateIp("64:ff9b:1::808:808")).toBe(true);
});
