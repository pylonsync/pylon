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

const CONFIG = {
  count: { label: "New subscribers", color: "var(--chart-1)" },
} satisfies ChartConfig;

/** New subscribers per day for the last 30 days. */
export function TrendChart({ daily }: { daily: Array<{ date: string; count: number }> }) {
  const total = daily.reduce((sum, day) => sum + day.count, 0);
  const peak = Math.max(0, ...daily.map((day) => day.count));
  return (
    <Card>
      <CardHeader>
        <CardTitle>
          <h2>Last 30 days</h2>
        </CardTitle>
        <CardAction className="text-xs text-muted-foreground tabular-nums">
          {total.toLocaleString("en-US")} new · peak {peak} a day
        </CardAction>
      </CardHeader>
      <CardContent>
        <ChartContainer config={CONFIG} className="aspect-auto h-40 w-full">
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
              content={<ChartTooltipContent labelFormatter={(value) => formatDay(String(value))} />}
            />
            <Bar dataKey="count" fill="var(--color-count)" radius={3} />
          </BarChart>
        </ChartContainer>
      </CardContent>
    </Card>
  );
}
