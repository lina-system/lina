/** The text a read held of each file or page. A symbol key, so no session line and no model request carries it. */
export const kReadOriginals = Symbol("read.originals");

export interface ReadOriginal {
	kind: "file" | "web_page";
	/** The absolute path or the address. */
	source: string;
	text: string;
}

export interface WithReadOriginals {
	[kReadOriginals]?: ReadOriginal[];
}
