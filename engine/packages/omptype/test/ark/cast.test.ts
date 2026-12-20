import { expect, it } from "bun:test";
import { type } from "@lina-agent-runtime/schema/ark";

it("as and readonly are type-only casts returning the same instance", () => {
	const Pattern = type("/^foo.*$/");
	expect(Pattern.as<`foo${string}`>()).toBe(Pattern);
	const Obj = type({ foo: "string", bar: "number" });
	expect(Obj.readonly()).toBe(Obj);
	const Arr = type("string").array();
	expect(Arr.readonly()).toBe(Arr);
});
