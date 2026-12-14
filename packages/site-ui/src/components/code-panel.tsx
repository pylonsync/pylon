"use client";

import type { ReactNode } from "react";
import { CopyButton } from "./sheet";

// Shared code surface for the marketing site, so every page shows code the
// same way. The highlighter colors strings, keywords, identifiers, and
// punctuation only: the samples are short and hand-written, and a real grammar
// would add more bundle than it is worth. The t-* classes live in globals.css.

const CODE_KEYWORDS = new Set([
	"const",
	"let",
	"entity",
	"policy",
	"field",
	"true",
	"false",
	"null",
	"import",
	"export",
	"from",
	"default",
	"async",
	"await",
	"function",
	"return",
	"new",
	"if",
	"else",
]);

export function highlightLine(line: string): React.ReactNode {
	if (line === "") return " ";
	const trimmed = line.trimStart();
	if (trimmed.startsWith("//") || trimmed.startsWith("#")) {
		return <span className="t-comment">{line}</span>;
	}
	const parts = line.match(
		/("[^"]*"|'[^']*'|`[^`]*`)|(\d+(?:\.\d+)?)|([A-Za-z_$][\w$]*)|([^A-Za-z_$"'`\d]+)/g,
	) ?? [line];
	return parts.map((tok, i) => {
		const key = `${i}:${tok}`;
		if (/^["'`]/.test(tok)) return <span key={key} className="t-str">{tok}</span>;
		if (/^\d/.test(tok)) return <span key={key} className="t-num">{tok}</span>;
		if (CODE_KEYWORDS.has(tok)) return <span key={key} className="t-kw">{tok}</span>;
		if (/^[A-Za-z_$]/.test(tok)) return <span key={key} className="t-id">{tok}</span>;
		return <span key={key} className="t-punct">{tok}</span>;
	});
}

// Shell samples: a `$` line is a command, every other line is output. The
// TypeScript pass would color ordinary words in a command line as keywords.
function renderShellLine(line: string): React.ReactNode {
	const trimmed = line.trimStart();
	if (!trimmed.startsWith("$")) {
		const tone = trimmed.startsWith("✓") ? "ok" : trimmed.startsWith("✗") ? "err" : "out";
		return <span className={tone}>{line || " "}</span>;
	}
	return <span className="cmd">{trimmed.replace(/^\$\s?/, "")}</span>;
}

export function CodePanel({
	filename,
	code,
	shell = false,
	status,
	className,
}: {
	filename: string;
	code: string;
	shell?: boolean;
	/** Text at the right of the title bar, e.g. "ready". Without it the bar shows a copy control. */
	status?: ReactNode;
	className?: string;
}) {
	const lines = code.replace(/\n$/, "").split("\n");
	return (
		<figure className={`screen w-full min-w-0 max-w-full ${className ?? ""}`}>
			<figcaption className="screen-head">
				<span className="truncate">{filename}</span>
				{status ?? <CopyButton text={code} />}
			</figcaption>
			<pre>
				{shell ? (
					<code>
						{lines.map((line, i) => (
							// biome-ignore lint/suspicious/noArrayIndexKey: static lines
							<span key={i} className="block">
								{renderShellLine(line)}
							</span>
						))}
					</code>
				) : (
					<code className="code-lines">
						{lines.map((line, i) => (
							// biome-ignore lint/suspicious/noArrayIndexKey: static lines
							<span key={i}>{highlightLine(line)}</span>
						))}
					</code>
				)}
			</pre>
		</figure>
	);
}
