import { pathToFileURL } from "node:url";
import type { ToolSession } from "../sdk";
import { ToolError } from "./tool-errors";

export interface ScreenshotResult {
	dest: string;
	mimeType: string;
	bytes: number;
	width: number;
	height: number;
}

const PDF_IMAGE_MEMBER_RE = /^(.*\.pdf):(.*)$/i;
const PDF_PAGE_MEMBER_RE = /^(?:p|page[-_]?)(\d+)(?:[-_].*)?\.png$/i;
const PDF_RENDER_TIMEOUT_MS = 30_000;
// The viewer fits the page into the tab (`view=Fit`); a square viewport gives portrait and landscape pages
// the same long side. In the default 1024x576 tab a letter page came back 441x568, too small for 8 pt print.
const PDF_VIEWPORT = { width: 874, height: 874, deviceScaleFactor: 1 };

// Chromium's PDF plugin paints in an out-of-process frame after navigation completes: wait for document
// dimensions, then cross compositor boundaries, or the screenshot can hold only the viewer shell. Capture the
// viewport: a full-page capture often comes back without the plugin's frame.
const PDF_SCREENSHOT_CODE = `
const viewerFrame = await wait(async () => {
	for (const frame of page.frames()) {
		try {
			const loaded = await frame.evaluate(() => {
				const viewer = document.querySelector("pdf-viewer");
				const toolbar = viewer?.shadowRoot?.querySelector("viewer-toolbar");
				const pageLength = toolbar
					?.shadowRoot?.querySelector("viewer-page-selector")
					?.shadowRoot?.querySelector("#pagelength")
					?.textContent;
				if (Number(pageLength) > 0 && !toolbar?.hasAttribute("loading_")) return true;

				const plugin = document.querySelector('embed[type="application/x-google-chrome-pdf"]');
				const sizer = document.querySelector("#sizer");
				return plugin !== null && sizer !== null && sizer.clientWidth > 0 && sizer.clientHeight > 0;
			});
			if (loaded) return frame;
		} catch {}
	}
	return false;
});
await page.screenshot({ type: "png" });
await viewerFrame.evaluate(async () => {
	for (let frame = 0; frame < 4; frame++) await new Promise(requestAnimationFrame);
});
return await tab.screenshot({ silent: true });
`;

/** A legacy PDF image-member path interpreted as a page screenshot request. */
export interface PdfImageReadTarget {
	pdfPath: string;
	member: string;
	/** One-indexed page inferred from names such as `p2-img0.png`; defaults to page 1. */
	page: number;
}

/** A page read's physical PDF input, separate from its public read identity. */
export interface PdfPageReadOptions {
	readPath: string;
	absolutePdfPath: string;
	page: number;
	pdfFileSize: number;
	question?: string;
	suffixResolution?: { from: string; to: string };
	signal?: AbortSignal;
}

/** Parse a former PDF image-member path as a Chromium page screenshot request. */
export function splitPdfImageReadPath(readPath: string): PdfImageReadTarget | null {
	const match = PDF_IMAGE_MEMBER_RE.exec(readPath);
	if (!match) return null;
	const member = match[2]!;
	const page = Number(PDF_PAGE_MEMBER_RE.exec(member)?.[1] ?? 1);
	return { pdfPath: match[1]!, member, page: Number.isSafeInteger(page) && page > 0 ? page : 1 };
}

/** Render one PDF page when headless Chromium is available (disabled in this build). */
export async function renderPdfPageScreenshot(
	_session: ToolSession,
	_absolutePdfPath: string,
	page: number,
	_signal?: AbortSignal,
): Promise<ScreenshotResult> {
	throw new ToolError(`Cannot render PDF page ${page}: browser screenshot support is disabled.`);
}
