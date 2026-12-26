import type { ImageContent } from "@lina-agent-runtime/ai";
import {
	type ImageSize,
	type ImageTokenization,
	imageTokens,
	resolveImageTokenization,
} from "@lina-agent-runtime/catalog/compat/image-tokenization";
import { parseImageMetadata } from "@lina-agent-runtime/utils";

export type ImageDetail = ImageContent["detail"];
export type { ImageSize };

const UNKNOWN_SIZE: ImageSize = { width: 65_535, height: 65_535 };
// Reaches JPEG SOF behind EXIF/ICC while decoding cleanly on a 4-char boundary.
const HEADER_BASE64_CHARS = 4 * Math.ceil((64 * 1024) / 3);
let wireRule: ImageTokenization | undefined;

export function estimateImageTokens(
	size: ImageSize | null | undefined,
	detail?: ImageDetail,
	rule?: ImageTokenization,
): number {
	if (!rule) {
		wireRule ??= resolveImageTokenization({ api: "openai-responses" });
		if (!wireRule) throw new Error("The catalog has no image-tokenization rule for the openai-responses wire");
		rule = wireRule;
	}
	return imageTokens(rule, size && size.width > 0 && size.height > 0 ? size : UNKNOWN_SIZE, detail);
}

export function base64ImageSize(base64: string): ImageSize | null {
	if (!base64) return null;
	const meta = parseImageMetadata(Buffer.from(base64.slice(0, HEADER_BASE64_CHARS), "base64"));
	return meta?.width && meta.height ? { width: meta.width, height: meta.height } : null;
}

export function dataUrlImageSize(url: string): ImageSize | null {
	if (!url.startsWith("data:")) return null;
	const comma = url.indexOf(",");
	return comma < 0 || !url.slice(0, comma).endsWith(";base64") ? null : base64ImageSize(url.slice(comma + 1));
}
