"use client";

import { Badge } from "@/components/ui/badge";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Code, CopyLine, Step } from "@/components/setup-parts";
import type { SetupStatus } from "@/lib/setup";

/**
 * How to connect each transport, one tab each. The tab for the transport in
 * use opens first.
 */
export function ConnectGuides({ status }: { status: SetupStatus | null }) {
  const active = status?.transport ?? null;
  return (
    <Card>
      <CardHeader>
        <CardTitle>Connect iMessage</CardTitle>
        <CardDescription>
          Pick one transport and set <Code>IMESSAGE_TRANSPORT</Code> to its name.
        </CardDescription>
      </CardHeader>
      <CardContent>
        <Tabs defaultValue={active ?? "sendblue"} key={active ?? "none"}>
          <TabsList>
            <TabsTrigger value="sendblue">
              Sendblue
              {active === "sendblue" ? <Badge variant="secondary">In use</Badge> : null}
            </TabsTrigger>
            <TabsTrigger value="relay">
              Mac relay
              {active === "relay" ? <Badge variant="secondary">In use</Badge> : null}
            </TabsTrigger>
          </TabsList>
          <TabsContent value="sendblue" className="pt-3">
            <p className="text-[13px] text-muted-foreground">A hosted iMessage API. You do not need a Mac.</p>
            <ol className="mt-4 flex flex-col gap-3">
              <Step n={1}>Create a Sendblue account and a number at dashboard.sendblue.com.</Step>
              <Step n={2}>
                Set <Code>SENDBLUE_API_KEY</Code>, <Code>SENDBLUE_API_SECRET</Code>, <Code>SENDBLUE_FROM_NUMBER</Code>, and a
                random <Code>SENDBLUE_WEBHOOK_SECRET</Code> (<Code>openssl rand -hex 32</Code>).
              </Step>
              <Step n={3}>
                In Sendblue, set the receive webhook to this URL, with the same secret:
                <CopyLine value={status?.webhookUrl ?? "https://<your app>/api/webhooks/sendblueWebhook"} />
              </Step>
              <Step n={4}>Text your Sendblue number from a phone on the allowlist.</Step>
            </ol>
          </TabsContent>
          <TabsContent value="relay" className="pt-3">
            <p className="text-[13px] text-muted-foreground">Your own Mac and Apple ID. It runs relay/ with Bun.</p>
            <ol className="mt-4 flex flex-col gap-3">
              <Step n={1}>
                Set <Code>RELAY_TOKEN</Code> on the server (<Code>openssl rand -hex 32</Code>).
              </Step>
              <Step n={2}>
                On a Mac that stays on and is signed in to Messages, copy the project. Then create{" "}
                <Code>relay/.env</Code> with <Code>PYLON_URL={status?.relayUrl ?? "https://<your app>"}</Code> and the same{" "}
                <Code>RELAY_TOKEN</Code>.
              </Step>
              <Step n={3}>
                In System Settings → Privacy &amp; Security → Full Disk Access, add the terminal app (or <Code>bun</Code>) that
                runs the relay. It reads <Code>~/Library/Messages/chat.db</Code> and does not write to it.
              </Step>
              <Step n={4}>
                Run <Code>bun run relay</Code>. On the first reply, macOS asks to let it control Messages. Allow it (Privacy
                &amp; Security → Automation).
              </Step>
            </ol>
          </TabsContent>
        </Tabs>
      </CardContent>
    </Card>
  );
}
