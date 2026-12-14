import { ImageResponse } from "@pylonsync/react";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

export const size = { width: 1200, height: 630 };

// The same colors as globals.css.
const BG = "#0a0a0a";
const RULE = "#1d1d1d";
const INK = "#f2f2f2";
const INK_2 = "#d0d0d0";
const INK_3 = "#9a9a9a";
const INK_4 = "#6e6e6e";
const SIGNAL = "#9b7dff";

const SANS = "Geist";
const MONO = "Geist Mono";

const font = (file: string) =>
	readFileSync(fileURLToPath(new URL(`./_og-fonts/${file}`, import.meta.url)));

function PylonMark({ size: markSize }: { size: number }) {
	return (
		<svg width={markSize} height={(markSize * 4) / 3} viewBox="0 0 48 64" fill={SIGNAL}>
			<path d="M24 2 L10 20 L24 32 Z" />
			<path d="M24 2 L38 20 L24 32 Z" />
			<path d="M24 32 L18 48 L24 62 L30 48 Z" />
			<path d="M6 30 Q3 46 16 56 L18 50 Q10 44 11 32 Z" />
			<path d="M42 30 Q45 46 32 56 L30 50 Q38 44 37 32 Z" />
		</svg>
	);
}

function Mark({ children }: { children: string }) {
	return (
		<span
			style={{
				background: SIGNAL,
				color: BG,
				padding: "0 8px",
				margin: "0 2px 0 14px",
				fontSize: 22,
				letterSpacing: 1,
			}}
		>
			{children}
		</span>
	);
}

export default function OpengraphImage() {
	return new ImageResponse(
		<div
			style={{
				width: "100%",
				height: "100%",
				display: "flex",
				flexDirection: "column",
				padding: "72px 88px",
				background: BG,
				color: INK,
				fontFamily: MONO,
			}}
		>
			<div style={{ display: "flex", alignItems: "center", gap: 26 }}>
				<PylonMark size={62} />
				<div
					style={{
						fontFamily: SANS,
						fontWeight: 700,
						fontSize: 104,
						letterSpacing: -4,
						lineHeight: 1,
					}}
				>
					PYLON
				</div>
			</div>

			<div style={{ marginTop: 52, display: "flex", flexWrap: "wrap", alignItems: "center", fontSize: 27, lineHeight: 1.7, color: INK, maxWidth: 960 }}>
				<span>A full-stack framework with live sync and a Rust core. Write the</span>
				<Mark>SCHEMA</Mark>
				<span>,</span>
				<Mark>ACCESS RULES</Mark>
				<span>, and</span>
				<Mark>SERVER FUNCTIONS</Mark>
				<span style={{ marginLeft: 14 }}>in TypeScript.</span>
			</div>

			<div
				style={{
					marginTop: "auto",
					display: "flex",
					alignItems: "center",
					justifyContent: "space-between",
					borderTop: `1px solid ${RULE}`,
					paddingTop: 26,
					fontSize: 22,
				}}
			>
				<div style={{ display: "flex", color: INK_2 }}>
					<span style={{ color: SIGNAL, marginRight: 16 }}>$</span>
					<span>npm create @pylonsync/pylon@latest</span>
				</div>
				<div style={{ display: "flex", color: INK_4 }}>
					<span style={{ color: INK_3 }}>pylonsync.com</span>
				</div>
			</div>
		</div>,
		{
			...size,
			fonts: [
				{ name: SANS, data: font("Geist-700.ttf"), weight: 700, style: "normal" },
				{ name: MONO, data: font("GeistMono-400.ttf"), weight: 400, style: "normal" },
			],
		},
	);
}
