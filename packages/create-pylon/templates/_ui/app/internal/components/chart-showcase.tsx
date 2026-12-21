"use client";

import { Bar, BarChart, CartesianGrid, XAxis } from "recharts";
import {
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type ChartConfig,
} from "@/components/ui/chart";
import { Showcase } from "../showcase";

const DEALS_BY_STAGE = [
  { stage: "lead", deals: 24, fill: "var(--color-lead)" },
  { stage: "qualified", deals: 16, fill: "var(--color-qualified)" },
  { stage: "proposal", deals: 11, fill: "var(--color-proposal)" },
  { stage: "negotiation", deals: 7, fill: "var(--color-negotiation)" },
  { stage: "won", deals: 5, fill: "var(--color-won)" },
];

// Each key sets a `--color-<key>` variable on the chart from a theme token.
const CHART_CONFIG = {
  deals: { label: "Deals" },
  lead: { label: "Lead", color: "var(--chart-1)" },
  qualified: { label: "Qualified", color: "var(--chart-2)" },
  proposal: { label: "Proposal", color: "var(--chart-3)" },
  negotiation: { label: "Negotiation", color: "var(--chart-4)" },
  won: { label: "Won", color: "var(--chart-5)" },
} satisfies ChartConfig;

/** A bar chart that reads its colors from `--chart-1` to `--chart-5`. */
export function ChartShowcase() {
  return (
    <Showcase
      id="chart"
      title="Chart"
      source="components/ui/chart.tsx"
      description="Use a chart to compare numbers. Take the colors from the chart tokens, not from fixed values."
    >
      <ChartContainer config={CHART_CONFIG} className="h-56 w-full">
        <BarChart accessibilityLayer data={DEALS_BY_STAGE} margin={{ top: 8 }}>
          <CartesianGrid vertical={false} />
          <XAxis
            dataKey="stage"
            tickLine={false}
            axisLine={false}
            tickMargin={8}
            interval={0}
            tickFormatter={(value: string) =>
              CHART_CONFIG[value as keyof typeof CHART_CONFIG]?.label ?? value
            }
          />
          <ChartTooltip cursor={false} content={<ChartTooltipContent hideLabel nameKey="stage" />} />
          <Bar dataKey="deals" radius={6} />
        </BarChart>
      </ChartContainer>
    </Showcase>
  );
}
