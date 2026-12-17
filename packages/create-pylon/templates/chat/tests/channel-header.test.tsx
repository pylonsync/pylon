import { afterEach, expect, test } from "bun:test";
import { cleanup, render, screen } from "@testing-library/react";
import { SidebarProvider } from "../components/ui/sidebar";
import { ChannelHeader } from "../components/chat/channel-header";

afterEach(cleanup);

const header = <ChannelHeader name="general" topic="Team chat" reconnecting={false} online={[]} hasUnread={false} />;

// Cmd+B collapses the desktop sidebar. The header trigger must then show at
// every width, or nothing reopens the channel list.
test("the channel-list button hides at md and up only while the sidebar is open", () => {
  render(<SidebarProvider defaultOpen>{header}</SidebarProvider>);
  expect(screen.getByRole("button", { name: "Open channels" }).parentElement?.className).toContain("md:hidden");
});

test("the channel-list button shows at every width while the sidebar is collapsed", () => {
  render(<SidebarProvider defaultOpen={false}>{header}</SidebarProvider>);
  expect(screen.getByRole("button", { name: "Open channels" }).parentElement?.className).not.toContain("md:hidden");
});
