import { WRAP } from "@/components/marketing";

/** The public footer: the blurb, social links, email and copyright. */
export function SiteFooter({
  blurb,
  socials,
  email,
  copyrightName,
}: {
  blurb: string;
  socials: Array<{ label: string; href: string }>;
  email: string;
  copyrightName: string;
}) {
  return (
    <footer className="border-t bg-background">
      <div
        className={`${WRAP} flex flex-col gap-3 py-8 text-sm text-muted-foreground sm:flex-row sm:items-center sm:justify-between`}
      >
        <p className="max-w-md">{blurb}</p>
        <div className="flex flex-wrap items-center gap-4">
          {socials.map((social) => (
            <a key={social.label} href={social.href} className="hover:text-foreground">
              {social.label}
            </a>
          ))}
          <a href={`mailto:${email}`} className="hover:text-foreground">
            Email
          </a>
          <span className="font-mono text-xs">
            © {new Date().getFullYear()} {copyrightName}
          </span>
        </div>
      </div>
    </footer>
  );
}
