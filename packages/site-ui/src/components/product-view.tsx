"use client";

import { Link } from "@pylonsync/react";
import { MarketingShell } from "./marketing-shell";
import { CodePanel } from "./code-panel";
import { Out, PageHead, Section } from "./sheet";
import { ProductSubNav } from "./product-sub-nav";
import { examplesFor, templateRepoUrl } from "../lib/examples-content";
import { getProduct } from "../lib/product-content";
import { ctaUrl } from "../lib/account-urls";

const DOCS = "https://docs.pylonsync.com";

// One /product/<slug> page. The content is in lib/product-content.ts. The
// component looks the product up by slug from the bundled map, so the page
// payload carries only the slug. The route sends a 404 for an unknown slug,
// and this view shows a not-found body for that case.
export function ProductView({
	slug,
	signedIn = false,
}: {
	slug: string;
	signedIn?: boolean;
}) {
	const p = getProduct(slug);
	if (!p) {
		return (
			<MarketingShell signedIn={signedIn} current="/product">
				<PageHead
					crumbs={[{ href: "/product", label: "product" }, { label: "not found" }]}
					title="Not found"
					lede="This product page does not exist."
				>
					<div className="hero-links">
						<Link className="primary" href="/product">
							all of the product<span className="arrow">→</span>
						</Link>
					</div>
				</PageHead>
			</MarketingShell>
		);
	}

	const related = p.related.map(getProduct).filter((r) => r !== undefined);
	const examples = examplesFor(p.slug);

	return (
		<MarketingShell signedIn={signedIn} current="/product">
			<PageHead
				crumbs={[{ href: "/product", label: "product" }, { label: p.navLabel }]}
				title={p.title}
				lede={p.tagline}
			>
				<div className="hero-links">
					<a className="primary" href={ctaUrl(signedIn)}>
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href={DOCS}>docs</Out>
				</div>
				<ProductSubNav slug={p.slug} />
			</PageHead>

			{p.code ? (
				<Section id="example" title="Example">
					<CodePanel
						filename={p.code.label}
						code={p.code.code}
						shell={p.code.code.trimStart().startsWith("$")}
					/>
				</Section>
			) : null}

			<Section id="highlights" title="Highlights">
				<ul className="ruled">
					{p.highlights.map((h) => (
						<li key={h}>
							<span className="n">+</span>
							{h}
						</li>
					))}
				</ul>
			</Section>

			<Section id="how" title="How it works">
				<ol className="ruled">
					{p.sections.map((s, i) => (
						<li key={s.title}>
							<strong>
								<span className="n">{String(i + 1).padStart(2, "0")}</span>
								{s.title}
							</strong>
							<p>{s.body}</p>
						</li>
					))}
				</ol>
			</Section>

			<Section
				id="replaces"
				title="What it replaces"
				caption="Each line is a part that teams usually build for this one capability. In Pylon it is part of the runtime."
			>
				<ul className="ruled two">
					{p.replaces.map((r) => (
						<li key={r}>
							<span className="n">−</span>
							{r}
						</li>
					))}
				</ul>
			</Section>

			{examples.length > 0 ? (
				<Section
					id="examples"
					title="Apps built with it"
					caption={
						<>
							Make any of these with <code>npm create @pylonsync/pylon</code>.
						</>
					}
				>
					<div className="links">
						{examples.map((ex) => {
							const href = ex.live ?? (ex.template ? templateRepoUrl(ex.template) : undefined);
							const body = (
								<>
									<strong>{ex.name.toLowerCase()}</strong>
									{href ? <span className="arrow">↗</span> : null}
									<span>{ex.blurb}</span>
									<span className="tag">
										{ex.live ? "live demo" : null}
										{ex.live && ex.template ? " · " : null}
										{ex.template ? `--template ${ex.template}` : null}
										{" · "}
										{ex.shows.join(", ")}
									</span>
								</>
							);
							return href ? (
								<a key={ex.name} className="row-link" href={href}>
									{body}
								</a>
							) : (
								<div key={ex.name} className="row-link">
									{body}
								</div>
							);
						})}
					</div>
					<p className="foot">
						<span>a live demo opens the running app. a template opens its source.</span>
						<Link href="/developers/examples">all examples</Link>
					</p>
				</Section>
			) : null}

			{related.length > 0 ? (
				<Section id="related" title="Related">
					<div className="links three">
						{related.map((r) => (
							<Link key={r.slug} href={`/product/${r.slug}`} className="row-link">
								<strong>{r.navLabel.toLowerCase()}</strong>
								<span className="arrow">→</span>
								<span>{r.title}</span>
							</Link>
						))}
					</div>
				</Section>
			) : null}

			<Section
				id="start"
				title="Build it on Pylon"
				caption="One framework for your schema, sync, auth, functions, realtime, and SSR. You can start for free."
			>
				<div className="hero-links mt-0">
					<a className="primary" href={ctaUrl(signedIn)}>
						{signedIn ? "open the dashboard" : "create an account"}
						<span className="arrow">→</span>
					</a>
					<Out href={DOCS}>read the docs</Out>
				</div>
			</Section>
		</MarketingShell>
	);
}
