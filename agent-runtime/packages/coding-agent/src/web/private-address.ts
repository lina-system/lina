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

/**
 * Whether an IP address is loopback, private, shared, link-local, unspecified or reserved. An IPv6 address that carries an
 * IPv4 address (NAT64, 6to4) is also judged by the one it carries, where a gateway would take it.
 */
export function isPrivateIp(ip: string): boolean {
	const v4 = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(ip);
	if (v4) {
		const a = Number(v4[1]);
		const b = Number(v4[2]);
		return a >= 224 || PRIVATE_IPV4.some(([first, low, high]) => a === first && b >= low && b <= high);
	}
	// The URL parser writes an IPv6 address in its one compressed form.
	const canonical = bareHost(new URL(`http://[${ip}]`).hostname);
	if (canonical.startsWith("::ffff:")) return true;
	const [head = [], tail = []] = canonical
		.split("::")
		.map(part => part.split(":").flatMap(group => (group ? [Number.parseInt(group, 16)] : [])));
	const groups = [...head, ...Array.from({ length: 8 - head.length - tail.length }, () => 0), ...tail];
	const carries = (at: number): boolean =>
		isPrivateIp([groups[at]!, groups[at + 1]!].flatMap(group => [group >> 8, group & 0xff]).join("."));
	const first = groups[0]!;
	// A Teredo address leads to an IPv4 host by way of a tunnel.
	if (first === 0x2001 && groups[1] === 0) return true;
	if (first === 0x2002) return carries(1);
	if (first === 0x64 && groups[1] === 0xff9b) {
		// The NAT64 prefix for use inside one network (RFC 8215).
		if (groups[2] === 1) return true;
		if (groups.slice(2, 6).every(group => group === 0)) return carries(6);
	}
	// `::`, `::1` and the deprecated IPv4-compatible addresses.
	if (groups.slice(0, 6).every(group => group === 0)) return true;
	// fe80::/9 is link-local and the deprecated site-local fec0::/10.
	return (first & 0xfe00) === 0xfc00 || (first & 0xff80) === 0xfe80;
}

/** Whether a bare host as written is on this machine or its private network, without asking DNS. */
export function isPrivateHostName(host: string): boolean {
	if (net.isIP(host)) return isPrivateIp(host);
	// Intranet names: a single label, or a reserved local suffix.
	return !host.includes(".") || /\.(local|localhost|internal|home\.arpa)$/.test(host);
}
