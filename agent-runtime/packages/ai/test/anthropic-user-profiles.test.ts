import { expect, it } from "bun:test";
import { AnthropicApiError } from "@lina-agent-runtime/ai/providers/anthropic-client";
import {
	AnthropicUserProfilesClient,
	type UserProfile,
} from "@lina-agent-runtime/ai/providers/anthropic-user-profiles";
import { captureRequests } from "./helpers/uai7";

const profile: UserProfile = {
	type: "user_profile",
	id: "uprof_123",
	created_at: "2026-09-04T00:00:00Z",
	updated_at: "2026-09-04T00:00:00Z",
	metadata: { tier: "pro" },
	trust_grants: { inference: { status: "active" } },
	external_user_details: {
		account_status: "active",
		country: "US",
		email_hash: null,
		entity_type: "individual",
		name_hash: null,
		onboarded_at: null,
		reference_id: "customer-123",
	},
};

const baseURL = "https://api.anthropic.com";
const route = "/v1/user_profiles";
const apiKey = "sk-test";
const enrollment = {
	type: "enrollment_url",
	expires_at: "2026-09-05T00:00:00Z",
	url: "https://example.com/enroll",
} as const;

it("creates an Anthropic profile using workspace, beta, version and API-key headers", async () => {
	const { fetch, requests } = captureRequests(() => Response.json(profile));
	const client = new AnthropicUserProfilesClient({ apiKey, baseURL, fetch });
	const params = { name: "Alice", external_user_details: { reference_id: "customer-123" } };
	expect(await client.createUserProfile(params, { workspaceId: "wrkspc_test" })).toEqual(profile);
	const [request] = requests;
	expect(request).toMatchObject({ method: "POST", url: `${baseURL}${route}` });
	expect(Object.fromEntries(request!.headers)).toMatchObject({
		"anthropic-beta": "user-profiles-2026-09-04",
		"anthropic-version": "2023-06-01",
		"anthropic-workspace-id": "wrkspc_test",
		"x-api-key": apiKey,
	});
	expect(JSON.parse(String(request!.body))).toEqual(params);
});

it("follows pagination cursors and supports retrieve, update and enrollment URL", async () => {
	const { fetch, requests } = captureRequests(({ url }) => {
		const { pathname, searchParams } = new URL(url);
		if (pathname.endsWith("/enrollment_url")) return Response.json(enrollment);
		if (pathname !== route) return Response.json(profile);
		const next = searchParams.has("page");
		return Response.json({ data: next ? [] : [profile], next_page: next ? null : "next cursor" });
	});
	const client = new AnthropicUserProfilesClient({ authToken: "bearer", baseURL, fetch });
	const pages = [];
	for await (const page of client.iterateUserProfilePages({ limit: 3, order: "asc", order_by: "name" }))
		pages.push(page);
	expect(pages).toEqual([
		{ data: [profile], next_page: "next cursor" },
		{ data: [], next_page: null },
	]);
	const list = `${baseURL}${route}?limit=3&order=asc&order_by=name`;
	expect(requests.map(request => request.url)).toEqual([list, `${list}&page=next+cursor`]);
	expect(await client.getUserProfile(profile.id)).toEqual(profile);
	const update = { metadata: { tier: "" } };
	expect(await client.updateUserProfile(profile.id, update)).toEqual(profile);
	expect(JSON.parse(String(requests[3]?.body))).toEqual(update);
	expect(await client.createEnrollmentUrl(profile.id)).toEqual(enrollment);
	expect(requests[4]).toMatchObject({ method: "POST", url: `${baseURL}${route}/${profile.id}/enrollment_url` });
	expect(requests[4]?.body ?? "").toBe("");
});

it("maps a profile API rejection to AnthropicApiError with its status and message", async () => {
	const client = new AnthropicUserProfilesClient({
		apiKey,
		baseURL,
		fetch: async () =>
			Response.json(
				{ type: "error", error: { type: "not_found_error", message: "Unknown user profile" } },
				{ status: 404 },
			),
	});
	const error = await client.getUserProfile("uprof_missing").catch(error => error);
	expect(error).toBeInstanceOf(AnthropicApiError);
	expect(error).toMatchObject({ status: 404, message: expect.stringContaining("Unknown user profile") });
});
