import React from "react";
import { type Metadata, type PageProps } from "@pylonsync/react";
import { isoDay } from "@/lib/tasks";
import { isDataset } from "@/lib/stress-data";
import { StressView, isStressView } from "./stress-client";

export const metadata: Metadata = {
  title: "Stress test",
  robots: "noindex, nofollow",
};

// `/internal/stress` renders the dashboard from the fixtures in
// lib/stress-data.ts: demo data, the realistic worst case, an empty
// workspace, one of everything, and 1,000 tasks. Use it to check a change to
// the dashboard against bad data before you ship it.
//
// It renders only for a loopback host. The runtime reports a loopback host
// only in dev mode (`pylon dev`); in production `host` is never loopback, so
// a deployed app returns 404 here. The fixtures render inside <StaticRows>,
// which turns off the session controls and server reads.
const LOOPBACK = /^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?$/;

export default function StressPage({ host, searchParams, response }: PageProps) {
  if (!LOOPBACK.test(host)) {
    response.notFound();
    return null;
  }
  const dataset = isDataset(searchParams.data) ? searchParams.data : "demo";
  const view = isStressView(searchParams.view) ? searchParams.view : "overview";
  return <StressView dataset={dataset} view={view} today={isoDay(new Date())} />;
}
