/** Escape a Markdown table cell so pipes (even after backslashes) and line breaks keep the row whole. */
export function escapeMarkdownCell(value: string): string {
	return value.replace(/\r\n|\r|\n/g, " ").replace(/(\\*)\|/g, "$1$1\\|");
}

/** Render a non-empty rectangular grid as a GitHub-Flavored Markdown table. */
export function formatMarkdownTable(rows: readonly (readonly string[])[]): string {
	const [header, ...body] = rows;
	if (!header) return "";
	const lines: string[] = [];
	lines.push(`| ${header.map(escapeMarkdownCell).join(" | ")} |`);
	lines.push(`| ${header.map(() => "---").join(" | ")} |`);
	for (const row of body) {
		lines.push(`| ${row.map(escapeMarkdownCell).join(" | ")} |`);
	}
	return lines.join("\n");
}
