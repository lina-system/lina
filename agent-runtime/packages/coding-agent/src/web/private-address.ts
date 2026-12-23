/** Which web hosts are on this machine or its private network; the core's policy judges a written host the same way. */
import * as dns from "node:dns";
import * as net from "node:net";

/** Private IPv4 ranges as `[first octet, second octet low, high]`; 224+ (multicast, reserved) is private too. */
const PRIVATE_IPV4: readonly (readonly [number, number, number])[] = [
	[0, 0, 255],
	[10, 0, 255],
	[127, 0, 255],
	[192, 168, 168],
	[172, 16, 31],
	[169, 254, 254],
	[100, 64, 127],
];

/** The addresses a host name resolves to. */
export type Resolve = (host: string) => Promise<string[]>;

export const systemResolve: Resolve = async host =>
	(await dns.promises.lookup(host, { all: true, verbatim: true })).map(({ address }) => address);

/** A URL hostname as a bare lowercase host: no IPv6 brackets, no trailing dot (`localhost.` names the same host). */
export function bareHost(hostname: string): string {
	return hostname
		.toLowerCase()
		.replace(/^\[(.*)\]$/, "$1")
		.replace(/\.+$/, "");
}

/** The eight groups of an IPv6 address as the URL parser writes it. */
function ipv6Groups(canonical: string): number[] {
	const [head = "", tail] = canonical.split("::");
	const groups = (part: string) => (part === "" ? [] : part.split(":").map(group => Number.parseInt(group, 16)));
	const [before, after] = [groups(head), groups(tail ?? "")];
	return [...before, ...Array<number>(8 - before.length - after.length).fill(0), ...after];
}

/**
 * Whether an IP address is loopback, private, shared, link-local, unspecified or reserved. A NAT64 or 6to4 address
 * leads to the IPv4 address it carries and is judged by it, like in the core's `private_ip`.
 */
export function isPrivateIp(ip: string): boolean {
	const v4 = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(ip);
	if (v4) {
		const a = Number(v4[1]);
		const b = Number(v4[2]);
		return a >= 224 || PRIVATE_IPV4.some(([first, low, high]) => a === first && b >= low && b <= high);
	}
	// The URL parser writes an IPv6 address in its one compressed form, so the first group is read off its text.
	const canonical = bareHost(new URL(`http://[${ip}]`).hostname);
	const groups = ipv6Groups(canonical);
	const zero = (from: number, to: number) => groups.slice(from, to).every(group => group === 0);
	// `::`, `::1`, the deprecated IPv4-compatible addresses, the mapped ones and the IPv4-translated ones.
	if (zero(0, 6) || canonical.startsWith("::ffff:")) return true;
	const [first = 0, second = 0, third = 0] = groups;
	const carried = (high = 0, low = 0) => isPrivateIp(`${high >> 8}.${high & 255}.${low >> 8}.${low & 255}`);
	// A Teredo address leads to an IPv4 host by way of a tunnel.
	if (first === 0x2001 && second === 0) return true;
	if (first === 0x2002) return carried(second, third);
	if (first === 0x64 && second === 0xff9b) {
		// The local-use NAT64 prefix (RFC 8215) leads into the operator's own network.
		if (third === 1) return true;
		if (zero(2, 6)) return carried(groups[6], groups[7]);
	}
	// fe80::/9 is link-local and the deprecated site-local fec0::/10.
	return (first & 0xfe00) === 0xfc00 || (first & 0xff80) === 0xfe80;
}

/** Whether a bare host as written is on this machine or its private network, without asking DNS. */
export function isPrivateHostName(host: string): boolean {
	if (net.isIP(host)) return isPrivateIp(host);
	// Intranet names: a single label, or a reserved local suffix.
	return !host.includes(".") || /\.(local|localhost|internal|home\.arpa)$/.test(host);
}
