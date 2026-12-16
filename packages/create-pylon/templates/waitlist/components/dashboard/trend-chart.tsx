"use client";

import { Bar, BarChart, CartesianGrid, XAxis } from "recharts";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from "@/components/ui/chart";
import { formatDay } from "@/lib/format";

const CHART_CONFIG = {
  count: { label: "Signups", color: "var(--chart-1)" },
} satisfies ChartConfig;

/** Signups per day for the last 30 days, one bar a day. */
export function TrendChart({ daily }: { daily: Array<{ date: string; count: number }> }) {
  const peak = Math.max(0, ...daily.map((day) => day.count));
  const total = daily.reduce((sum, day) => sum + day.count, 0);

  return (
    <Card>
      <CardHeader>
        <CardTitle className="font-display text-[17px]">Last 30 days</CardTitle>
        <CardAction className="font-mono-ui text-xs text-muted-foreground">
          {total.toLocaleString("en-US")} signups · peak {peak} a day
        </CardAction>
      </CardHeader>
      <CardContent>
        <ChartContainer config={CHART_CONFIG} className="aspect-auto h-44 w-full">
          <BarChart accessibilityLayer data={daily} margin={{ top: 4, left: 0, right: 0 }}>
            <CartesianGrid vertical={false} />
            <XAxis
              dataKey="date"
              tickLine={false}
              axisLine={false}
              tickMargin={8}
              minTickGap={24}
              tickFormatter={(value: string) => formatDay(value)}
            />
            <ChartTooltip
              cursor={false}
              content={
                <ChartTooltipContent labelFormatter={(value) => formatDay(String(value))} />
              }
            />
            <Bar dataKey="count" fill="var(--color-count)" radius={3} />
          </BarChart>
        </ChartContainer>
      </CardContent>
    </Card>
  );
}
