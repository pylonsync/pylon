# Pylon app

- `apps/api/app.ts` holds the data model, policies, and manifest. Server functions are in `apps/api/functions/`. Native apps are in `apps/expo/` and `apps/ios/` when you scaffolded them.
- The API reference is the TypeScript source in `node_modules/@pylonsync/*`. Read it before you use a name you are not sure of.
- Before you finish, run the type check and tests of each app you changed, and `npx pylon verify` in `apps/api`.
