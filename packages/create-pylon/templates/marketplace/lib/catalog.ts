import type { Listing, Offer } from "../client/market";

export type CatalogSort = "latest" | "price-low" | "price-high";

export interface Category {
  id: string;
  label: string;
}

// Browse + sell categories. The id is what a Listing stores; the label is
// what the UI shows.
export const CATEGORIES: Category[] = [
  { id: "furniture", label: "Furniture" },
  { id: "lighting", label: "Lighting" },
  { id: "audio", label: "Audio" },
  { id: "cameras", label: "Cameras" },
  { id: "watches", label: "Watches" },
  { id: "clothing", label: "Clothing" },
  { id: "shoes", label: "Shoes" },
  { id: "bags", label: "Bags" },
  { id: "bikes", label: "Bikes" },
  { id: "instruments", label: "Instruments" },
  { id: "kitchen", label: "Kitchen" },
  { id: "other", label: "Other" },
];

export const CONDITIONS = ["new", "like-new", "good", "fair"] as const;

export function categoryLabel(id: string): string {
  return CATEGORIES.find((c) => c.id === id)?.label ?? id;
}

export function isCategory(id: string): boolean {
  return CATEGORIES.some((c) => c.id === id);
}

export function browseListings(
  listings: Listing[],
  options: { category?: string; query?: string; sort?: string },
): Listing[] {
  const category = options.category || "all";
  const query = options.query?.trim().toLocaleLowerCase() ?? "";
  const sort: CatalogSort =
    options.sort === "price-low" || options.sort === "price-high"
      ? options.sort
      : "latest";

  const filtered = listings.filter((listing) => {
    if (category !== "all" && listing.category !== category) return false;
    if (!query) return true;
    return [
      listing.title,
      listing.description,
      listing.category,
      listing.sellerName,
      listing.location ?? "",
    ].some((value) => value.toLocaleLowerCase().includes(query));
  });

  return [...filtered].sort((a, b) => {
    if (sort === "price-low") return a.price - b.price;
    if (sort === "price-high") return b.price - a.price;
    return b.createdAt.localeCompare(a.createdAt);
  });
}

/** Pending offers per listing id. */
export function pendingOfferCounts(offers: Offer[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const offer of offers) {
    if (offer.status !== "pending") continue;
    counts.set(offer.listingId, (counts.get(offer.listingId) ?? 0) + 1);
  }
  return counts;
}

/** An offer as a whole-number percentage of the asking price. */
export function percentOfAsk(amount: number, price: number): number {
  if (!(price > 0)) return 0;
  return Math.round((amount / price) * 100);
}

/**
 * Suggested offer amounts: 95%, 90%, and 85% of the asking price, rounded to
 * a clean step, deduplicated, and always below the asking price.
 */
export function suggestedOffers(price: number): number[] {
  if (!(price > 0)) return [];
  const step = price >= 500 ? 10 : price >= 100 ? 5 : 1;
  const amounts = [0.95, 0.9, 0.85].map((ratio) =>
    Math.max(step, Math.round((price * ratio) / step) * step),
  );
  return Array.from(new Set(amounts)).filter((amount) => amount < price);
}

const BUNDLED_PHOTO = /^(\/images\/listings\/[a-z0-9-]+)\.webp$/;

/** Responsive `srcset` for a bundled listing photo; undefined for others. */
export function listingSrcSet(imageUrl: string | undefined): string | undefined {
  const match = imageUrl?.match(BUNDLED_PHOTO);
  if (!match) return undefined;
  return `${match[1]}-640.webp 640w, ${imageUrl} 1120w`;
}

/** True for an uploaded photo's same-origin path or an http(s) link. */
export function isPhotoUrl(value: string): boolean {
  if (value.startsWith("/")) return true;
  try {
    return ["http:", "https:"].includes(new URL(value).protocol);
  } catch {
    return false;
  }
}

export interface ListingDraft {
  title: string;
  description: string;
  imageUrl: string;
  price: string;
  category: string;
  condition: string;
  location: string;
}

/** Checks a sell-form draft. Returns the first problem, or null when it can be posted. */
export function draftProblem(draft: ListingDraft): string | null {
  if (!draft.title.trim()) return "Give your item a title.";
  if (!isPhotoUrl(draft.imageUrl)) return "Upload a photo or add a photo link.";
  if (!draft.price.trim()) return "Set a price.";
  if (parsePrice(draft.price) === null) return "Enter the price in dollars, for example 45 or 1,200.50.";
  return null;
}

export const SORTS = [
  { id: "latest", label: "Newest" },
  { id: "price-low", label: "Price: low" },
  { id: "price-high", label: "Price: high" },
] as const;

/** The browse URL for a category, search, and sort. Defaults are left out. */
export function browseHref(category: string, query: string, sort: string): string {
  const params = new URLSearchParams();
  if (category !== "all") params.set("category", category);
  if (query) params.set("q", query);
  if (sort !== "latest") params.set("sort", sort);
  const suffix = params.toString();
  return suffix ? `/?${suffix}` : "/";
}

export interface CategoryFilter {
  id: string;
  label: string;
  count: number;
  href: string;
  current: boolean;
}

/**
 * Read a typed price in dollars: "1240", "1,240", "1240.5" or "$1,240.50".
 * Returns null for anything else. "1,5" or "12a" is refused, so a typo
 * cannot become a different price.
 */
export function parsePrice(input: string): number | null {
  let text = input.trim();
  if (text.startsWith("$")) text = text.slice(1).trimStart();
  if (!/^(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d{1,2})?$/.test(text)) return null;
  const value = Number(text.replaceAll(",", ""));
  return Number.isFinite(value) ? value : null;
}
