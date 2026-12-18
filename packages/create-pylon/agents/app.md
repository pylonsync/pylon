# Pylon app

- `app.ts` holds the data model, policies, and manifest. Server functions are in `functions/`. Pages are in `app/` (file-based SSR routes).
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run `{{PM}} run check`, `{{PM}} run test`, and `npx pylon verify`.
- For UI work, build reusable, composable components on `components/ui/` and `@ui-sdk/react` (no second component library; use the `render` prop, not `asChild`) and style with semantic tokens from `app/globals.css`. Maintain `/internal/design` (`app/internal/design/page.tsx`) for every design token and `/internal/components` (`app/internal/components/page.tsx` and `app/internal/sections.ts`) showing every component, variant, and state in the same change.
- For UI work, when `.agents/skills` has them, run `break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, then `emil-design-eng`. Apply each one's fixes before you start the next.
