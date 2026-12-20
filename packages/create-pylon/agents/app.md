# Pylon app

- `app.ts` holds the data model, policies, and manifest. Server functions are in `functions/`. Pages are in `app/` (file-based SSR routes).
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run `{{PM}} run check`, `{{PM}} run test`, and `npx pylon verify`.
- **UI kit:** `components/ui` is shadcn on the ui-sdk base (`components.json`). Add a component with `npx shadcn add <name>`; do not edit or hand-write one, and do not add a second component library. Use the `render` prop, not `asChild`. Style with the semantic tokens in `app/globals.css`.
- **`/internal/*` galleries:** keep `/internal/design` (`app/internal/design/page.tsx`) showing every design token and `/internal/components` (`app/internal/components/page.tsx` and `app/internal/sections.ts`) showing every component, variant, and state. Update them in the same change.
- **Components and forms:** build screens from small components in `components/` that take props. A create or edit form is its own component in a `Dialog` or `Sheet` (a drawer on mobile), never inline in a list or dashboard. Confirm a delete with `AlertDialog`, put row actions in a `DropdownMenu`, and switch views with `Tabs`. Dashboards use the shadcn inset sidebar layout; settings pages use tabs.
- **Routing, caching, and zero page flashes:** Use proper file-based pages and layouts in `app/`, configure SSR/ISR caching where appropriate, and load initial data on the server (`serverData`) so hydrated trees match SSR without flashing empty or shifting layout — except on offline routes, which must use `db.useQuery` so their offline shells can open.
- **UI review skills:** For UI work, when `.agents/skills` has them, run `break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, then `emil-design-eng`. Apply each one's fixes before you start the next.
