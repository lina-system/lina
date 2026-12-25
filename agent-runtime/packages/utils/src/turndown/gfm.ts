import type { TurndownNode, TurndownPlugin, TurndownServiceLike } from "./types";

/** Elements named `name` below `node` in document order, not descending into nested tables. */
function descendantElements(node: TurndownNode, name: string, limit = Number.POSITIVE_INFINITY): TurndownNode[] {
	const matches: TurndownNode[] = [];
	const stack: TurndownNode[] = [];
	const pushChildren = (parent: TurndownNode): void => {
		for (let i = parent.children.length - 1; i >= 0; i--) stack.push(parent.children[i]!);
	};
	pushChildren(node);
	while (stack.length > 0 && matches.length < limit) {
		const child = stack.pop()!;
		if (child.nodeName === name) matches.push(child);
		if (child.nodeName !== "TABLE") pushChildren(child);
	}
	return matches;
}

const ALIGN_MARKERS: Record<string, string> = Object.assign(Object.create(null), {
	left: ":--",
	center: ":-:",
	right: "--:",
});

function alignmentMarker(cell: TurndownNode): string {
	const marker = (value: string | null | undefined): string | undefined => ALIGN_MARKERS[value?.toLowerCase() ?? ""];
	const style = cell.getAttribute("style") ?? "";
	return (
		marker(cell.getAttribute("align")) ??
		marker(/(?:^|;)\s*text-align\s*:\s*(left|center|right)\s*(?:;|$)/i.exec(style)?.[1]) ??
		"---"
	);
}

function renderTable(service: TurndownServiceLike, table: TurndownNode): string {
	const rendered: string[] = [];
	for (const [rowIndex, row] of descendantElements(table, "TR").entries()) {
		const cells = Array.from(row.children).filter(c => c.nodeName === "TH" || c.nodeName === "TD");
		rendered.push(`| ${cells.map(c => service.convertChildren(c).trim()).join(" | ")} |`);
		if (rowIndex === 0) rendered.push(`| ${cells.map(alignmentMarker).join(" | ")} |`);
	}
	return `\n\n${rendered.join("\n")}\n\n`;
}

export const strikethrough: TurndownPlugin = service => {
	service.addRule("strikethrough", {
		filter: ["del", "s", "strike"],
		replacement: content => `~${content}~`,
	});
};

export const tables: TurndownPlugin = service => {
	service.addRule("table", {
		skipContent: true,
		filter(node) {
			if (node.nodeName !== "TABLE") return false;
			const firstRow = descendantElements(node, "TR", 1)[0];
			const cells = firstRow ? Array.from(firstRow.children) : [];
			return cells.length > 0 && cells.every(cell => cell.nodeName === "TH");
		},
		replacement: (_content, node) => renderTable(service, node),
	});
};

/** Install every GFM rule used by the coding agent. */
export const gfm: TurndownPlugin = service => {
	service.addRule("highlightedCodeBlock", {
		skipContent: true,
		filter: node =>
			node.nodeName === "DIV" && /(?:^|\s)highlight-source-([^\s]+)/.test(node.getAttribute("class") ?? ""),
		replacement(_content, node, options) {
			const lang = /(?:^|\s)highlight-source-([^\s]+)/.exec(node.getAttribute("class") ?? "")?.[1] ?? "";
			const text = descendantElements(node, "PRE", 1)[0]?.textContent ?? "";
			return `\n\n${options.fence}${lang}\n${text}\n${options.fence}\n\n`;
		},
	});
	strikethrough(service);
	tables(service);
	service.addRule("taskListItems", {
		skipContent: true,
		filter: node =>
			node.nodeName === "INPUT" &&
			node.parentNode?.nodeName === "LI" &&
			(node.getAttribute("type") ?? "").toLowerCase() === "checkbox",
		replacement: (_content, node) => (node.hasAttribute("checked") ? "[x] " : "[ ] "),
	});
};
