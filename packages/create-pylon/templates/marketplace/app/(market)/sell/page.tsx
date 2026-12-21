import { type Metadata } from "@pylonsync/react";
import { SellButton } from "../../../client/SellSheet";

export const metadata: Metadata = {
  title: "Sell an item | Reprise",
  description: "List a pre-owned item and receive buyer offers in real time.",
};

// `/sell` opens the sell form on load. The same form opens from the Sell
// button in the header and on the dashboard.
export default function SellPage() {
  return (
    <div className="mx-auto max-w-5xl pt-8 pb-6 sm:pt-10">
      <h1 className="font-display text-[44px] leading-none sm:text-[52px]">Sell an item</h1>
      <p className="mt-3 max-w-xl text-sm leading-6 text-muted-foreground">
        The listing shows on every open browse page when you post it. Offers go to your dashboard.
      </p>
      <SellButton defaultOpen className="mt-6 h-11 rounded-full px-6">
        Open the sell form
      </SellButton>
    </div>
  );
}
