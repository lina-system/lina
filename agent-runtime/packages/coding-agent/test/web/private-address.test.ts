import { describe, expect, test } from "bun:test";
import { isPrivateIp } from "../../src/web/private-address";

describe("isPrivateIp", () => {
	// The core's `private_ip` judges the same addresses the same way (core/src/permissions/policy.rs).
	test.each([
		["64:ff9b::a00:1", true],
		["64:ff9b::a9fe:a9fe", true],
		["64:ff9b::127.0.0.1", true],
		["64:ff9b::5db8:d70e", false],
		["64:ff9b:1::5db8:d70e", true],
		["64:ff9b:1:ffff::1", true],
		["64:ff9b:2::1", false],
		["2002:a00:1::", true],
		["2002:c0a8:101::1", true],
		["2002:5db8:d70e::1", false],
		["2001:4860:4860::8888", false],
		["0.0.0.127", true],
		["::", true],
		["::1", true],
		["::5db8:d70e", true],
		["fe80::1", true],
		["fec0::1", true],
		["feff::1", true],
		["::ffff:0:7f00:1", true],
		["2001::80ff:fffe", true],
		["2606:4700:4700::1111", false],
	])("%s is private: %p", (ip, expected) => {
		expect(isPrivateIp(ip)).toBe(expected);
	});
});
