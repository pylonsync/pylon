import { parseLineItems, type ClientRow, type InvoiceRow } from "@/lib/agency";
import { siteConfig } from "@/lib/site.config";

/**
 * Build the invoice PDF and download it. The renderer loads on first use, so
 * it is not in the server render or the first bundle.
 */
export async function downloadInvoicePdf(invoice: InvoiceRow, client?: ClientRow): Promise<void> {
  const { buildInvoiceBlob } = await import("@/lib/invoice-pdf");
  const blob = await buildInvoiceBlob({
    number: invoice.number,
    status: invoice.status,
    issuedAt: invoice.issuedAt,
    dueAt: invoice.dueAt,
    notes: invoice.notes,
    projectTitle: invoice.projectTitle,
    items: parseLineItems(invoice.lineItems),
    amountCents: invoice.amountCents,
    billTo: { name: invoice.clientName, company: client?.company, email: client?.email },
    studio: {
      name: siteConfig.brand.name,
      addressLines: siteConfig.billing.addressLines,
      paymentTerms: siteConfig.billing.paymentTerms,
      footerNote: siteConfig.billing.footerNote,
      brandColor: siteConfig.colors.brand,
    },
  });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `${invoice.number}.pdf`;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 2000);
}
