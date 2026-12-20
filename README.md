# pylon

A self-hostable, full-stack framework for web, mobile, and real-time apps.

Pylon is an application framework from [Stack0](https://stack0.dev).

[![CI](https://github.com/pylonsync/pylon/actions/workflows/ci.yml/badge.svg)](https://github.com/pylonsync/pylon/actions/workflows/ci.yml)
[![Server license](https://img.shields.io/badge/server-FSL--1.1--ALv2-blue.svg)](LICENSE.md)
[![Library license](https://img.shields.io/badge/libraries-MIT-blue.svg)](LICENSE-MIT)
[![skills.sh](https://skills.sh/b/pylonsync/pylon-skills)](https://skills.sh/pylonsync/pylon-skills)

Like Convex, Firebase, and Supabase, pylon gives you declarative schema,
real-time sync, server functions, auth, and file storage. It packages them in a
Rust server you can self-host on a small VPS with SQLite or Postgres.

```sh
# Create a private live list with guest sign-in and server-rendered React.
npm create @pylonsync/pylon@latest my-app
cd my-app
npm run dev
```

Open `http://localhost:4321` in two tabs. Add an item in one tab.
Check that it appears in the other tab.

For an app with accounts, an organization dashboard, and billing, use
`npm create @pylonsync/pylon@latest my-app -- --template saas` in the first step.

The Pylon CLI ships as a dependency, so `npm run
dev` runs it. You only need [Bun](https://bun.sh) ≥ 1.0 on your PATH (Pylon runs
your TypeScript and SSR on it).

Want `pylon` on your PATH (for `pylon deploy` from anywhere)?
`curl -fsSL https://www.pylonsync.com/install.sh | bash`, or on Windows
`powershell -c "irm https://www.pylonsync.com/install.ps1 | iex"`.
`http://localhost:4321/studio` is the inspector. Every app with a frontend also
serves `/internal/design` (its design tokens) and `/internal/components` (its
component gallery).

## Use with your coding agent

Pylon includes a [skill](skills/pylon/SKILL.md) with guidance for Claude Code,
Codex, and Cursor on schema, policies, server functions, SSR, and common
gotchas. Add it to your agent with one command:

```sh
npx skills add pylonsync/pylon-skills
```

`npm create @pylonsync/pylon@latest my-app -- --skill` also installs it into a new app, together with Emil Kowalski's design skills ([emilkowalski/skills](https://github.com/emilkowalski/skills), MIT): `break-ui`, `fix-layout-shift`, `mobile-native`, `review-animations`, `emil-design-eng`, and the rest of that repo.

## What you get

- **Declarative schema** in JSON or DSL → tables, types, OpenAPI, client types
- **Real-time sync** over WebSocket and SSE
- **TypeScript functions**: `query`/`mutation`/`action` with a typed `ctx`
  - The mutation handler IS the transaction (atomic by default)
  - Streaming responses for AI chat / live data
- **Auth**: sessions, passwords, magic codes, OAuth (25 providers), passkeys,
  TOTP, RBAC, organizations
- **SSR**: file-based React routes, `<Link>` with instant client nav, `<Image>`
  with a built-in Rust optimizer (AVIF/WebP/JPEG), and first-class Tailwind v4;
  full-stack apps without Next.js. See [examples/ssr-hello](examples/ssr-hello/)
  and the [SSR docs](https://docs.pylonsync.com/ssr/overview).
- **Background jobs** + cron scheduler
- **File storage**, **email**, **rate limiting**, **policies**, **plugins**

## How does it compare?

|  | pylon | Convex | Supabase | Firebase |
|---|---|---|---|---|
| Self-host | ✅ binary + Bun | ✅ docker-compose | ✅ multi-service | ❌ |
| Deploy targets | managed cloud, self-host, AWS, Workers (experimental) | their cloud or self-host | their cloud, self-host, k8s | their cloud only |
| Real-time sync | ✅ | ✅ reactive | ✅ Realtime | ✅ |
| Server functions | ✅ TypeScript | ✅ TypeScript | ✅ Edge Functions (Deno) | ✅ Cloud Functions |
| Native SSR | ✅ file-based React, one port | ❌ | ❌ | ❌ |
| Built on | Rust + Bun + SQLite | Rust + custom db | PG + Go + Deno | proprietary |
| One service, one port | ✅ | ❌ | ❌ | n/a |

## Quickstart

`npm create @pylonsync/pylon@latest` is the fastest way to start a full-stack
app, with no global install. To build a **backend by hand**, install the `pylon`
binary. Bun ≥ 1.0 is also required at runtime for TypeScript and SSR:

```sh
curl -fsSL https://www.pylonsync.com/install.sh | bash
# or: docker pull ghcr.io/pylonsync/pylon:latest
```

On Windows, use the PowerShell installer instead:

```powershell
powershell -c "irm https://www.pylonsync.com/install.ps1 | iex"
```

Prebuilt binaries: macOS arm64, Linux x64, Windows x64. Other platforms build
from source with `cargo install`, which needs libxmlsec1 and libxml2 — see
[CONTRIBUTING.md](CONTRIBUTING.md#set-up).

The schema and policies for this backend fit in one `app.ts`:

```ts
import { entity, field, policy, buildManifest } from "@pylonsync/sdk";

const Todo = entity("Todo", {
  title: field.string(),
  done: field.boolean().default(false),
  authorId: field.string(),
});

const todoPolicy = policy({
  name: "todo_owner",
  entity: "Todo",
  allowRead: "true",
  allowInsert: "auth.userId == data.authorId",
  allowUpdate: "auth.userId == data.authorId",
  allowDelete: "auth.userId == data.authorId",
});

const manifest = buildManifest({
  name: "todos",
  version: "0.1.0",
  entities: [Todo],
  policies: [todoPolicy],
});

console.log(JSON.stringify(manifest, null, 2)); // pylon dev reads stdout as the manifest
export default manifest;
```

Add a server function under `functions/createTodo.ts`:

```ts
import { mutation, v } from "@pylonsync/functions";

export default mutation({
  args: { title: v.string() },
  async handler(ctx, args) {
    return {
      id: await ctx.db.insert("Todo", {
        title: args.title,
        done: false,
        authorId: ctx.auth.userId,
      }),
    };
  },
});
```

`pylon dev` serves it on `http://localhost:4321`. Read it from React with the typed client:

```tsx
import { db, callFn } from "@pylonsync/react";

function TodoList() {
  const { data: todos } = db.useQuery("Todo"); // updates live as rows change
  return (
    <>
      {todos.map((t) => <li key={t.id}>{t.title}</li>)}
      <button onClick={() => callFn("createTodo", { title: "New todo" })}>Add</button>
    </>
  );
}
```

The [Quickstart docs](https://docs.pylonsync.com/quickstart) cover auth, live
sync, and deployment.

## Project layout

```
pylon/
├── crates/
│   ├── core/            Shared types, error codes, utilities
│   ├── http/            Platform-agnostic HTTP types + DataStore trait
│   ├── runtime/         SQLite-backed dev/prod server
│   ├── router/          HTTP routing logic, reused across platforms
│   ├── workers/         Cloudflare Workers adapter (experimental)
│   ├── functions/       Rust side of the TypeScript function runtime
│   ├── realtime/        Sharded game/collab server primitives
│   ├── auth/            Sessions, magic codes, OAuth, RBAC
│   ├── policy/          Access control rules engine
│   ├── sync/            Change log + push/pull
│   ├── storage/         SQLite + Postgres backends, file storage
│   ├── plugin/          Built-in plugins (cache, rate limit, CSRF, tenant scoping, ...)
│   ├── migrate/         Schema migration diff engine
│   ├── cli/             The `pylon` binary
│   └── ...
└── packages/
    ├── sdk/             Schema DSL + manifest builder
    ├── react/           React hooks + typed client
    ├── react-native/    RN hooks + offline storage
    ├── next/            Next.js integration
    ├── swift/           Swift SDK (iOS, macOS, Linux): sync, realtime, SwiftUI
    ├── functions/       Function definitions + Bun runtime
    ├── sync/            Sync engine (optimistic + offline-capable)
    ├── workflows/       Durable workflow runner
    └── create-pylon/  Project scaffolder
```

## Configuration

All configuration is via environment variables. See `crates/runtime/src/config.rs`.

Common settings:

```sh
PYLON_PORT=4321
PYLON_DB_PATH=/var/lib/pylon/pylon.db
PYLON_FILES_DIR=/var/lib/pylon/uploads
PYLON_SESSION_DB=/var/lib/pylon/sessions.db
PYLON_ADMIN_TOKEN=<long random>             # operator-role bearer
PYLON_ADMIN_EMAILS=ops@your-domain.com      # human admins (verified email allowlist)
PYLON_CORS_ORIGIN=https://your-app.com
PYLON_DEV_MODE=false
```

## Deployment

- **Managed cloud**: [pylonsync.com](https://www.pylonsync.com) hosts the same
  binary; sign up and run `pylon deploy`
- **Self-host**: use `curl … | bash` or `docker run`; see
  [the deploy guide](https://docs.pylonsync.com/operations/deploy)
- **Horizontal scaling**: use Postgres and a cluster bus; see
  [apps/docs/operations/scaling.mdx](apps/docs/operations/scaling.mdx)
- **AWS ECS**: see `deploy/terraform/` and `deploy/sst/`
- **Cloudflare Workers**: see `crates/workers/README.md` (experimental)

Architecture docs:
- [Sync](https://docs.pylonsync.com/clients/sync): sync semantics, CRDT-backed rows, and offline behavior

Operational docs:
- [Deploy](https://docs.pylonsync.com/operations/deploy): env vars, reverse proxy, and health checks
- [Sizing](https://docs.pylonsync.com/operations/sizing): measured throughput and capacity planning
- [Token rotation](https://docs.pylonsync.com/operations/token-rotation): admin token rotation
- [Incident response](https://docs.pylonsync.com/operations/incident): incident response playbook
- [Workers costs](https://docs.pylonsync.com/operations/workers-costs): cost patterns on Cloudflare

## Project status

**Pre-1.0.** API is stable enough to build with but may evolve. SQLite is
the default single-machine backend. Postgres supports shared application,
auth, job, workflow, and sync state across replicas. Cloudflare Workers / D1
is experimental. See `SECURITY.md` for a list of pre-1.0 hardening gaps.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Bug reports and PRs welcome.

## Security

See [SECURITY.md](SECURITY.md) for vulnerability reporting and hardening
notes. **Do not file security issues publicly.** Email security@pylonsync.com.

## License

Pylon's server and CLI are licensed under the
[Functional Source License 1.1, Apache 2.0 Future License](LICENSE.md)
from version 0.22.35. You may use them for anything except a product or
service that competes with Pylon or with a product Campbell Venture
Studio, LLC offers using Pylon. Each version becomes available under
Apache 2.0 two years after its release.

The libraries apps import are MIT ([LICENSE-MIT](LICENSE-MIT)): the npm
packages under `packages/` other than the CLI, the Swift and C# SDKs,
`pylon-replication` and `pylon-shard-guest`.

Versions up to 0.22.34 were released under MIT or Apache-2.0, and stay
under those terms.
