import { MEDIA_ATTACHMENT_PREFIX } from "../session/artifacts";
import { ToolError } from "../tools/tool-errors";
import type { InternalResource, InternalUrl, ProtocolHandler, ResolveContext, SchemeSpec } from "./types";

/** Questions and fragments are not part of the attachment address. */
function attachmentUri(url: InternalUrl): string {
	return `attachment://${url.rawHost}${url.rawPathname ?? ""}`;
}

/** An attachment can have a local file or exist only in the session message. */
export class AttachmentProtocolHandler implements ProtocolHandler {
	readonly scheme = "attachment";
	readonly spec: SchemeSpec = {
		backing: "file",
		selectors: "none",
		immutable: true,
		imageQuestion: true,
	};

	async resolve(url: InternalUrl, context?: ResolveContext): Promise<InternalResource<string | Buffer>> {
		const uri = attachmentUri(url);
		if (uri.startsWith(MEDIA_ATTACHMENT_PREFIX)) {
			const item = context?.session?.getArtifactManager?.()?.media?.get(uri);
			if (!item) throw new ToolError(`The media at ${uri} is no longer held.`);
			return { url: uri, ...item, size: item.content.length };
		}
		const attachments = context?.session?.getImageAttachments?.() ?? [];
		const attachment = attachments.find(entry => entry.uri === uri);
		if (!attachment) {
			const availableUris = attachments.map(entry => entry.uri).join(", ") || "none";
			throw new ToolError(
				`Could not resolve image attachment '${uri}'. Available attachment URIs: ${availableUris}. Use one of the listed attachment URIs, or attach an image first when none are available.`,
			);
		}
		if (!attachment.sourcePath) {
			const content = Buffer.from(attachment.image.data, "base64");
			return { url: uri, content, contentType: attachment.image.mimeType, size: content.length };
		}
		const content = `${attachment.label}: ${attachment.image.mimeType} image attachment stored at ${attachment.sourcePath}`;
		return {
			url: uri,
			content,
			contentType: "text/plain",
			size: Buffer.byteLength(content, "utf-8"),
			sourcePath: attachment.sourcePath,
		};
	}

	async locate(url: InternalUrl, context?: ResolveContext): Promise<string | null> {
		const uri = attachmentUri(url);
		if (uri.startsWith(MEDIA_ATTACHMENT_PREFIX)) return null;
		const attachments = context?.session?.getImageAttachments?.() ?? [];
		return attachments.find(entry => entry.uri === uri)?.sourcePath ?? null;
	}
}
