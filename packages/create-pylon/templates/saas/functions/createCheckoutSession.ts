// The billing plugin's Checkout action (lib/billing), with a check that the
// workspace still exists after Stripe creates the Checkout page. See
// expireIfWorkspaceDeleted in lib/workspace-billing.ts.
import { createCheckoutSession } from "../lib/billing";
import { expireIfWorkspaceDeleted } from "../lib/workspace-billing";

export default expireIfWorkspaceDeleted(createCheckoutSession);
