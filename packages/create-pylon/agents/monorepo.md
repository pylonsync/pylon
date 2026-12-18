# Pylon app

- `apps/api/app.ts` holds the data model, policies, and manifest. Server functions are in `apps/api/functions/`. Native apps are in `apps/expo/` and `apps/ios/` when you scaffolded them.
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run the type check and tests of each app you changed, and `npx pylon verify` in `apps/api`.
- For web UI in `apps/api/app/`, build reusable, composable components on `components/ui/` and `@ui-sdk/react` (no second component library; use the `render` prop, not `asChild`), style with semantic tokens from `apps/api/app/globals.css`, and maintain `/internal/design` and `/internal/components` showing every design token, component, variant, and state.
- For UI work in `apps/api/app/`, when `.agents/skills` has them, run `break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, then `emil-design-eng`. Apply each one's fixes before you start the next. For motion in `apps/expo/`, use `animate-expo`. For `apps/ios/`, use `write-swift` and `apple-design`.
