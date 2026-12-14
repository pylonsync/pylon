"use client";

import { Fragment } from "react";
import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { InstallBar, Out, PageHead, Section } from "./sheet";
import { getSolution } from "../lib/solutions-content";
import { getProduct } from "../lib/product-content";
import { ctaUrl } from "../lib/account-urls";

// Detail view for a single /solutions/<slug> page: the problem, the
// capabilities that solve it, and the primitives behind each one.
export function SolutionView({
	slug,
	signedIn = false,
}: {
	slug: string;
	signedIn?: boolean;
}) {
	const s = getSolution(slug);
	if (!s) {
		return (
			<MarketingShell signedIn={signedIn} current="/solutions">
				<PageHead
					crumbs={[{ href: "/solutions", label: "Solutions" }, { label: "Not found" }]}
					title="Not found"
					lede="This solution page does not exist."
				>
					<div className="hero-links">
						<Link href="/solutions" className="primary">
							all solutions<span className="arrow">→</span>
						</Link>
					</div>
				</PageHead>
			</MarketingShell>
		);
	}

	const builtWith = s.primitives.map(getProduct).filter((p) => p !== undefined);

	return (
		<MarketingShell signedIn={signedIn} current="/solutions">
			<PageHead
				crumbs={[{ href: "/solutions", label: "Solutions" }, { label: s.navLabel }]}
				title={s.title}
				lede={s.tagline}
			>
				<div className="hero-links">
					<a href={ctaUrl(signedIn)} className="primary">
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href="https://docs.pylonsync.com">docs</Out>
				</div>
			</PageHead>

			<Section id="problem" title="The problem">
				<p>{s.problem}</p>
			</Section>

			<Section
				id="capabilities"
				title="How Pylon solves it"
				caption="Each row names the Pylon parts that do the work."
			>
				<div className="rows spec">
					{s.capabilities.map((c, i) => (
						<div className="row" key={c.title}>
							<span>
								<span className="n">{String(i + 1).padStart(2, "0")}</span>
								{c.title}
							</span>
							<p>{c.body}</p>
							<span className="dim">
								{c.primitives.map((slug, j) => {
									const p = getProduct(slug);
									if (!p) return null;
									return (
										<Fragment key={slug}>
											{j > 0 ? " · " : null}
											<Link href={`/product/${slug}`} className="link">
												{p.navLabel.toLowerCase()}
											</Link>
										</Fragment>
									);
								})}
							</span>
						</div>
					))}
				</div>
			</Section>

			{builtWith.length > 0 && (
				<Section id="built-with" title="Built with">
					<div className="links three">
						{builtWith.map((p) => (
							<Link key={p.slug} className="row-link" href={`/product/${p.slug}`}>
								<strong>{p.navLabel}</strong>
								<span className="arrow">→</span>
								<span>{p.title}</span>
							</Link>
						))}
					</div>
				</Section>
			)}

			<Section
				id="start"
				title="Ship it on Pylon"
				caption="Create an app with one command. Deploy it on the Stack0 Cloud free tier."
			>
				<InstallBar
					methods={[{ id: "new", label: "", command: "npm create @pylonsync/pylon@latest" }]}
				/>
				<p className="foot">
					<Link href="/product">see the product</Link>
					<Out href={ctaUrl(signedIn)} className="hot">
						{signedIn ? "open the dashboard" : "create an account"}
					</Out>
				</p>
			</Section>
		</MarketingShell>
	);
}
