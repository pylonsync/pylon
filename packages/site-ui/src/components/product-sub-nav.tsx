"use client";

import { Link } from "@pylonsync/react";
import { PRODUCT_GROUPS } from "../lib/site-nav";

// Links to every /product/* page, so a reader can move from one part of the
// framework to another without a return to the index. The current page is
// marked with aria-current.
export function ProductSubNav({ slug }: { slug?: string }) {
	const links = PRODUCT_GROUPS.flatMap((g) => g.links);
	return (
		<nav aria-label="Product" className="product-nav">
			{links.map((l) => (
				<Link
					key={l.href}
					href={l.href}
					aria-current={l.href === `/product/${slug}` ? "page" : undefined}
				>
					{l.label.toLowerCase()}
				</Link>
			))}
		</nav>
	);
}
