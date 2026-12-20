import type { Robots } from "@pylonsync/react";

// app/robots.ts → served at /robots.txt.
export default function robots(): Robots {
  return {
    rules: { userAgent: "*", allow: "/", disallow: ["/api/", "/internal/"] },
  };
}
