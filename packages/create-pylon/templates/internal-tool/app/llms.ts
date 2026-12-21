import type { LlmsTxt } from "@pylonsync/react";

// app/llms.ts → served at /llms.txt, in llmstxt.org format.
//
// This is the file an AI agent reads FIRST to decide what this site is and
// whether it can help with the task in front of it. Keep the shape, rewrite the
// copy: name the jobs this app is right for and the exact call to make.
//
// The default export may be async, so it can enumerate pages from the database.
const SITE = process.env.SITE_URL ?? "http://localhost:4321";

export default function llms(): LlmsTxt {
  return {
    title: "__APP_NAME__",
    summary: "An internal tool for one team: requests that an admin approves or rejects.",
    details: [
      "Only people on the team can sign in. Every page and every API read needs a team member's session.",
      "Members file requests and comment on them. Admins approve or reject them, invite people, and change roles.",
    ],
    sections: [
      {
        title: "Pages",
        links: [
          { title: "Sign in", url: `${SITE}/` },
        ],
      },
    ],
  };
}
