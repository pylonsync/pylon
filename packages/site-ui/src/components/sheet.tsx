"use client";

import { Link } from "@pylonsync/react";
import { type ReactNode, useState } from "react";
import type { LucideIcon } from "lucide-react";
import { PylonMark } from "./brand";
import { SiteFooter } from "./site-footer";
import { COMPARISONS_ENABLED } from "../lib/comparison-content";
import { accountUrl } from "../lib/account-urls";
import { useCopy } from "../lib/use-copy";

// The page frame and the parts every page is built from. The look matches
// rift.stack0.app: one dark theme, mono text, hairline rules, and a heading
// column beside a content column. The classes live in apps/site/web/app/globals.css.

const TOP_LINKS: { href: string; label: string; external?: boolean }[] = [
	{ href: "/product", label: "product" },
	{ href: "/solutions", label: "solutions" },
	{ href: "/developers/examples", label: "templates" },
	{ href: "/developers", label: "developers" },
	...(COMPARISONS_ENABLED ? [{ href: "/vs", label: "compare" }] : []),
	{ href: "https://docs.pylonsync.com", label: "docs", external: true },
	{ href: "https://github.com/pylonsync/pylon", label: "github", external: true },
];

/** A link to another site, with the ↗ mark. */
export function Out({
	href,
	className,
	children,
}: {
	href: string;
	className?: string;
	children: ReactNode;
}) {
	return (
		<a href={href} className={className}>
			{children}
			<span className="arrow">↗</span>
		</a>
	);
}

function TopBar({ signedIn, current }: { signedIn: boolean; current?: string }) {
	return (
		<header className="topbar">
			<Link href="/" className="topbar-brand" aria-label="Pylon home">
				<PylonMark size={14} />
				<span>pylon</span>
			</Link>
			<nav aria-label="Main">
				{TOP_LINKS.map((l) =>
					l.external ? (
						<Out key={l.href} href={l.href}>
							{l.label}
						</Out>
					) : (
						<Link
							key={l.href}
							href={l.href}
							aria-current={current === l.href ? "page" : undefined}
						>
							{l.label}
						</Link>
					),
				)}
				<a
					className="topbar-cta"
					href={accountUrl(signedIn ? "/dashboard" : "/login")}
				>
					{signedIn ? "dashboard" : "sign in"}
				</a>
			</nav>
		</header>
	);
}

/**
 * The page frame: grain, top bar, the content column, and the footer.
 *
 * The <main> landmark is required. Pylon's markdown view of a page (Accept:
 * text/markdown, or /index.md) reads this element. Without it the converter
 * reads <body> and an agent gets the navigation and footer with the page.
 */
export function Sheet({
	signedIn = false,
	current,
	children,
}: {
	signedIn?: boolean;
	/** The top-bar path to mark as the current page. */
	current?: string;
	children: ReactNode;
}) {
	return (
		<div className="sheet">
			<svg className="svg-defs" aria-hidden="true">
				<filter id="rough">
					<feTurbulence
						type="fractalNoise"
						baseFrequency="0.7"
						numOctaves="2"
						seed="3"
						result="noise"
					/>
					<feDisplacementMap
						in="SourceGraphic"
						in2="noise"
						scale="2.2"
						xChannelSelector="R"
						yChannelSelector="G"
					/>
				</filter>
			</svg>
			<div className="grain" aria-hidden="true" />
			<TopBar signedIn={signedIn} current={current} />
			<main className="sheet-main">{children}</main>
			<SiteFooter />
		</div>
	);
}

/** A section: the heading and caption on the left, the content on the right. */
export function Section({
	id,
	title,
	caption,
	children,
}: {
	id: string;
	title: string;
	caption?: ReactNode;
	children: ReactNode;
}) {
	return (
		<section id={id} className="section prose-code" aria-labelledby={`${id}-title`}>
			<div className="section-side">
				<h2 id={`${id}-title`}>{title}</h2>
				{caption ? <p>{caption}</p> : null}
			</div>
			<div className="section-body">{children}</div>
		</section>
	);
}

/** The top of an inner page: a breadcrumb trail, the title, and the lede. */
export function PageHead({
	crumbs,
	title,
	lede,
	children,
}: {
	crumbs?: { href?: string; label: string }[];
	title: ReactNode;
	lede?: ReactNode;
	children?: ReactNode;
}) {
	return (
		<section className="hero prose-code">
			{crumbs && crumbs.length > 0 ? (
				<nav className="crumbs" aria-label="Breadcrumb">
					{crumbs.map((c) =>
						c.href ? (
							<Link key={c.label} href={c.href}>
								{c.label.toLowerCase()}
							</Link>
						) : (
							<span key={c.label} aria-current="page">
								{c.label.toLowerCase()}
							</span>
						),
					)}
				</nav>
			) : null}
			<h1 className="page-title">{title}</h1>
			{lede ? <p className="lede">{lede}</p> : null}
			{children}
		</section>
	);
}

export function CopyButton({ text, label = "copy" }: { text: string; label?: string }) {
	const { copied, copy } = useCopy();
	return (
		<button
			type="button"
			className="copy"
			data-copied={copied}
			onClick={() => copy(text)}
			aria-label={`Copy: ${text.split("\n")[0]}`}
		>
			{copied ? "copied" : label}
		</button>
	);
}

export type InstallMethod = { id: string; label: string; command: string };

/** A command line with a tab per variant and a copy control. */
export function InstallBar({ methods }: { methods: InstallMethod[] }) {
	const [selected, setSelected] = useState(methods[0]?.id);
	const current = methods.find((m) => m.id === selected) ?? methods[0];
	if (!current) return null;

	return (
		<div className="install">
			{methods.length > 1 ? (
				<div className="install-tabs" role="group" aria-label="Command">
					{methods.map((m) => (
						<button
							key={m.id}
							type="button"
							aria-pressed={m.id === current.id}
							onClick={() => setSelected(m.id)}
						>
							{m.label}
						</button>
					))}
				</div>
			) : null}
			<div className="install-line">
				<span className="prompt">$</span>
				<code>{current.command}</code>
				<CopyButton key={current.id} text={current.command} />
			</div>
		</div>
	);
}

export type Tile = {
	icon?: LucideIcon;
	title: string;
	text?: string;
	href?: string;
	/** A link to another site: a plain <a> with the ↗ mark. */
	external?: boolean;
};

/** A grid of tiles. Each tile has an icon, a name, and one line of text. */
export function Tiles({ items, cols = 3 }: { items: Tile[]; cols?: 3 | 4 }) {
	return (
		<div className={cols === 4 ? "tiles four" : "tiles"}>
			{items.map((t) => {
				const body = (
					<>
						{t.icon ? <t.icon size={18} strokeWidth={1.6} aria-hidden="true" /> : null}
						<strong>
							{t.title}
							{t.external ? <span className="arrow">↗</span> : null}
						</strong>
						{t.text ? <span>{t.text}</span> : null}
					</>
				);
				if (!t.href) {
					return (
						<div key={t.title} className="tile">
							{body}
						</div>
					);
				}
				return t.external ? (
					<a key={t.title} href={t.href} className="tile">
						{body}
					</a>
				) : (
					<Link key={t.title} href={t.href} className="tile">
						{body}
					</Link>
				);
			})}
		</div>
	);
}
