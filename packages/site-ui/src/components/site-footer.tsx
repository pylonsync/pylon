import { Link } from "@pylonsync/react";
import { PylonMark } from "./brand";
import { UpdatesSignup } from "./updates-signup";
import { COMPARISONS_ENABLED } from "../lib/comparison-content";
import {
	COMPARISONS,
	DEVELOPERS,
	PRODUCT_GROUPS,
	SOLUTIONS,
	type NavLink,
} from "../lib/site-nav";

// The footer on every page. It reads the same link lists as the index pages,
// so the two stay in step.

function FooterLink({ link }: { link: NavLink }) {
	const label = link.label.toLowerCase();
	return link.external ? (
		<a href={link.href}>
			{label}
			<span className="arrow">↗</span>
		</a>
	) : (
		<Link href={link.href}>{label}</Link>
	);
}

function FooterCol({ title, links }: { title: string; links: NavLink[] }) {
	return (
		<div>
			<h2>{title}</h2>
			<ul>
				{links.map((l) => (
					<li key={l.href}>
						<FooterLink link={l} />
					</li>
				))}
			</ul>
		</div>
	);
}

export function SiteFooter() {
	const productLinks = PRODUCT_GROUPS.flatMap((g) => g.links);

	return (
		<footer className="site-foot">
			<div className="site-foot-cols">
				<FooterCol title="product" links={productLinks} />
				<FooterCol title="solutions" links={SOLUTIONS} />
				<FooterCol title="developers" links={DEVELOPERS} />
				{COMPARISONS_ENABLED ? (
					<FooterCol title="compare" links={COMPARISONS} />
				) : null}
				<div>
					<h2>updates</h2>
					<UpdatesSignup />
				</div>
			</div>

			<div className="site-foot-sign">
				<PylonMark size={16} aria-hidden="true" />
				<nav aria-label="Footer">
					<Link href="/about">about</Link>
					<Link href="/contact">contact</Link>
					<Link href="/privacy">privacy</Link>
					<Link href="/terms">terms</Link>
					<a href="https://x.com/pylonsync">x</a>
					<a href="https://cloud.stack0.dev/status">status</a>
				</nav>
				<span>pylon · stack0 · built in dallas</span>
			</div>
		</footer>
	);
}
