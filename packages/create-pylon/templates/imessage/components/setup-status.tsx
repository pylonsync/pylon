import type { ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Code, StatusDot } from "@/components/setup-parts";
import { ago } from "@/lib/format";
import { relayOnline, type SetupStatus, type TransportStateView } from "@/lib/setup";

/** Four cards: the transport, the model, the owner, and the server. */
export function SetupStatusGrid({ status, transport }: { status: SetupStatus; transport: TransportStateView | null }) {
  const online = relayOnline(transport?.relayLastSeenAt ?? null);
  const transportOk = status.transport !== null && status.checklist.every((c) => c.ok);
  const needsProdConfig = !status.devMode && !status.appUrlSet;
  return (
    <div className="grid gap-3 sm:grid-cols-2">
      <StatusCard
        ok={transportOk && (status.transport !== "relay" || online)}
        title={status.transport === "sendblue" ? "Sendblue" : status.transport === "relay" ? "Mac relay" : "No transport"}
        lines={[
          status.transport === null
            ? "Set IMESSAGE_TRANSPORT to sendblue or relay."
            : status.transport === "relay"
              ? online
                ? `Relay online on ${transport?.relayHost ?? "your Mac"} (v${transport?.relayVersion ?? "?"})`
                : `Relay last seen ${ago(transport?.relayLastSeenAt ?? null)}`
              : "Webhook ready",
          `Last text in ${ago(transport?.lastInboundAt ?? null)} · last reply out ${ago(transport?.lastOutboundAt ?? null)}`,
          ...(status.dryRun
            ? [
                status.devMode
                  ? "Development server: replies are recorded, not sent. Set IMESSAGE_ALLOW_DEV_SENDS=1 to send."
                  : "IMESSAGE_DRY_RUN is on: replies are recorded, not sent.",
              ]
            : []),
          ...(transport?.lastError ? [`Last error ${ago(transport.lastErrorAt)}: ${transport.lastError}`] : []),
        ]}
      >
        {status.checklist.length > 0 ? (
          <ul className="mt-3 flex flex-col gap-1.5">
            {status.checklist.map((c) => (
              <li key={c.key} className="flex gap-2 text-[12px] leading-snug">
                <StatusDot ok={c.ok} />
                <span>
                  <Code>{c.key}</Code>
                  {c.ok ? null : <span className="block text-muted-foreground">{c.hint}</span>}
                </span>
              </li>
            ))}
          </ul>
        ) : null}
      </StatusCard>
      <StatusCard
        ok={status.provider.configured}
        title="Model"
        lines={[
          status.provider.configured
            ? `${status.provider.provider === "openai" ? "OpenAI" : "Anthropic"} key set`
            : "No model key. Texts are stored and wait for an answer until you add ANTHROPIC_API_KEY (or OPENAI_API_KEY with PYLON_LLM_PROVIDER=openai).",
        ]}
      />
      <StatusCard
        ok={status.ownerConfigured}
        title="Owner"
        lines={[
          status.ownerConfigured
            ? "Signed in with a verified email from PYLON_ADMIN_EMAILS. Replies run under this account."
            : "Sign in at /login with an email listed in PYLON_ADMIN_EMAILS.",
        ]}
      />
      <StatusCard
        ok={!needsProdConfig}
        title="Server"
        lines={[
          `Public URL ${status.baseUrl}`,
          ...(needsProdConfig ? ["Set APP_URL to the public https origin of this app, so the webhook and relay URLs are correct."] : []),
        ]}
      />
    </div>
  );
}

function StatusCard({ ok, title, lines, children }: { ok: boolean; title: string; lines: string[]; children?: ReactNode }) {
  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle className="flex items-center gap-2 text-[15px] font-semibold">
          <StatusDot ok={ok} />
          {title}
        </CardTitle>
        <CardAction>
          <Badge variant="outline" className="text-muted-foreground">
            <span aria-hidden className={ok ? "size-1.5 rounded-full bg-ok" : "size-1.5 rounded-full bg-warn"} />
            {ok ? "Ready" : "Needs setup"}
          </Badge>
        </CardAction>
      </CardHeader>
      <CardContent>
        {lines.map((line) => (
          <p key={line} className="mt-1 text-[13px] leading-snug text-muted-foreground first:mt-0">
            {line}
          </p>
        ))}
        {children}
      </CardContent>
    </Card>
  );
}
