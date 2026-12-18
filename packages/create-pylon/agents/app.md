# Pylon app

- `app.ts` holds the data model, policies, and manifest. Server functions are in `functions/`. Pages are in `app/` (file-based SSR routes).
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run `{{PM}} run check`, `{{PM}} run test`, and `npx pylon verify`.
- **UI kit and `/internal/*` galleries:** Build all UI with reusable, composable components on `components/ui/` (shadcn style) and `@ui-sdk/react` (no second component library; use the `render` prop, not `asChild`), styled with semantic tokens from `app/globals.css`. Maintain `/internal/design` (`app/internal/design/page.tsx`) for every design token and `/internal/components` (`app/internal/components/page.tsx` and `app/internal/sections.ts`) showing every component, variant, and state in the same change.
- **Dashboard and form patterns:** Use the shadcn inset sidebar layout for dashboards. Do not put inline creation/editing forms into lists or dashboards — use dialogs, drawers on mobile, and sheets where appropriate. Use tabs for settings pages instead of dumping every setting onto one page.
- **Routing, caching, and zero page flashes:** Use proper file-based pages and layouts in `app/`, configure SSR/ISR caching where appropriate, and load initial data on the server (`serverData`) so hydrated trees match SSR without flashing empty or shifting layout — except on offline routes, which must use `db.useQuery` so their offline shells can open.
- **UI review skills:** For UI work, run the Emil design skills (`break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, then `emil-design-eng`) when `.agents/skills` has them, applying each one's fixes before starting the next.
