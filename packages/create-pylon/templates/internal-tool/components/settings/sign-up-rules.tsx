import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";

/**
 * Who may sign up without an invite. The lists are in lib/team.ts and the
 * server reads them when it starts, so this card shows them and does not
 * change them.
 */
export function SignUpRules({ owners, domains }: { owners: string[]; domains: string[] }) {
  return (
    <section aria-labelledby="sign-up-heading">
      <Card>
        <CardHeader>
          <CardTitle id="sign-up-heading">Who can sign up</CardTitle>
          <CardDescription>
            People with an invite from the Team page can sign up. The people and domains below can
            sign up without one.
          </CardDescription>
        </CardHeader>
        <CardContent className="grid gap-5 text-sm">
          <RuleList
            label="Allowed email domains"
            items={domains}
            empty="None. Only invited people and owners can sign up."
          />
          {owners.length > 0 ? <RuleList label="Owners (join as admins)" items={owners} empty="" /> : null}
          <p className="text-muted-foreground">
            To change these lists, edit <code className="font-mono text-xs">TEAM_DOMAINS</code> and{" "}
            <code className="font-mono text-xs">OWNERS</code> in{" "}
            <code className="font-mono text-xs">lib/team.ts</code>, then run{" "}
            <code className="font-mono text-xs">pylon deploy</code>. The server checks every
            sign-up against them.
          </p>
        </CardContent>
      </Card>
    </section>
  );
}

function RuleList({ label, items, empty }: { label: string; items: string[]; empty: string }) {
  return (
    <div className="grid gap-1.5">
      <h3 className="text-xs font-medium text-muted-foreground">{label}</h3>
      {items.length === 0 ? (
        <p>{empty}</p>
      ) : (
        <ul className="grid gap-1">
          {items.map((item) => (
            <li key={item} className="font-mono text-xs [overflow-wrap:anywhere]">
              {item}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
