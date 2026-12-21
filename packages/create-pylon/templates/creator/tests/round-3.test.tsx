import { afterEach, describe, expect, test } from "bun:test";
import { cleanup, render, screen } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { TrendChart } from "../components/dashboard/trend-chart";
import { SubscriberTable } from "../components/dashboard/subscriber-table";
import { callOptional } from "../lib/optional-call";

afterEach(cleanup);

describe("dashboard headings", () => {
  test("the chart and the list are headings", () => {
    render(
      <>
        <TrendChart daily={[{ date: "2026-12-01", count: 2 }]} />
        <SubscriberTable subscribers={[]} onExport={() => {}} />
      </>,
    );
    expect(screen.getByRole("heading", { level: 2, name: "Last 30 days" })).toBeTruthy();
    expect(screen.getByRole("heading", { level: 2, name: /All subscribers/ })).toBeTruthy();
  });
});

describe("the landing page", () => {
  test("the server HTML shows the headshot", async () => {
    const { default: LandingPage } = await import("../app/(marketing)/page");
    const html = renderToStaticMarkup(<LandingPage />);
    const doc = new DOMParser().parseFromString(html, "text/html");
    const image = [...doc.querySelectorAll("img")].find((img) => /headshot/.test(img.getAttribute("src") ?? ""));
    expect(image).toBeDefined();
    expect(image!.getAttribute("aria-hidden")).not.toBe("true");
    expect(image!.style.opacity === "" || Number(image!.style.opacity) > 0).toBe(true);
    expect(image!.style.visibility).not.toBe("hidden");
  });
});

describe("callOptional", () => {
  test("a deleted function is not an error", async () => {
    const missing = Object.assign(new Error("not found"), { code: "FN_NOT_FOUND" });
    await expect(callOptional(() => Promise.reject(missing))).resolves.toBeUndefined();
  });

  test("other failures throw", async () => {
    const denied = Object.assign(new Error("denied"), { code: "POLICY_DENIED" });
    await expect(callOptional(() => Promise.reject(denied))).rejects.toThrow("denied");
  });
});
