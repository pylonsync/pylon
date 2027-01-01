# Changelog

## Unreleased

### Stack0 Analytics relay

The relay that `pylon add analytics` writes now sends the address and the location of each visitor in the `x-stack0-visitor-*` headers. Cloudflare, in front of Analytics, replaces the headers that the old relay sent, so the visits had the country of the server of the app.

If your app has an older `functions/ingestEvent.ts` from this command, update it:

1. Make sure that the app uses Pylon 0.22.4 or later.
2. If you changed the file, copy your changes.
3. Delete `functions/ingestEvent.ts`.
4. Run `pylon add analytics --site-key <KEY>`. The command does not change a relay that exists, but it tells you when the relay is an old one.
5. Deploy the app.

If you host the app on Fly with Cloudflare in front, set `PYLON_CLIENT_IP_HEADER=CF-Connecting-IP,Fly-Client-IP`. Behind another proxy, set `PYLON_TRUST_PROXY_HOPS` to the number of proxies. Without this, Pylon does not know the address of the visitor.

`ctx.request.headers` in an action now has header values in UTF-8, such as the city name that Cloudflare sends.

### Security and limits

Before you update:

* If you use the built-in Stripe checkout route, set `PYLON_STRIPE_CHECKOUT_PRICES` to the price ids that it can sell. Without it, checkout answers 503.
* If you use CAPTCHA, send a token with the password reset request: `requestPasswordReset(email, captchaToken)`. Without it, the request answers 400 `CAPTCHA_FAILED`.
* A CAPTCHA that is set only in part stops the server at start. Set both `PYLON_CAPTCHA_*` values, or none.
* If you use SCIM, add a `scimActive` field to the User entity. Pylon stores the deactivation there.
* Give the cache and the Redis-compatible server a password of 16 or more characters when they listen on a public address.
* Set `PYLON_PUBLIC_URL`. Without it, `ctx.request.url` in a function is a path without a host.
* If you use the sync relay, deploy its worker before the servers.
* When all servers run this release, send `POST /api/admin/encryption/rotate` once if you use encrypted fields. Purge users only after that point.
* While an old and a new server run together, a first sync or a wallet sign-in can start again.

#### Accounts, organizations and sign-in

* A user deactivated through SCIM is signed out everywhere and cannot sign in, or use API keys, JWTs or OIDC tokens, until they are active again.
* SCIM: PATCH without a path works, DELETE reports a failure, and GET /Users pages in the database.
* SCIM: provisioned email addresses are stored in lower case; existing ones are changed at start.
* An API key or a JWT can no longer end all sessions, or read and accept invites.
* OIDC: token exchange refuses a user who must still verify their email.
* An API key expiry that cannot be applied is an error (INVALID_EXPIRES_AT), also in ctx.apiKeys.create.
* Signing out everywhere, a password change and an email change void sign-in codes on their way to a tenant domain.
* Orgs: opening an invite link shows a confirmation page; the invite is accepted by its button.
* A failed API key revoke is reported (503), and a key that could not be checked is 503, not 401.
* Key files (file URLs, OIDC) are created with their final permissions, and a failure is reported.
* Outgoing requests to all reserved address ranges are refused.
* Sync relay: signing out, a password change or a SCIM deactivation closes the relay sockets of the user, and a relay token does not outlive its session.
* SSO: a SAML response with a DTD is refused before its declarations are read.
* SSO: a config that was not stored is reported, and two orgs cannot claim one domain at the same time.
* Orgs: deleting an org removes its members, invites and SSO config, and reports a failure.
* SSO: a config can list 20 domains, and the DNS check ends after 10 seconds.
* SSO: discovery answers only for domains that are still proven.
* SSO: an org can claim a domain whose earlier holder is gone or no longer proves it.
* Orgs: limits on pending invites and on invites to one address; guests cannot create orgs or send invites.
* Audit: sign-ups, sign-outs, passkeys, backup codes, API keys, linked accounts and org changes are recorded.
* Audit: a sign-in event no longer carries the org of the session that the browser had before.
* OIDC: limits on the values stored with an authorization code and on unused codes per user.
* Wrong passwords from other people no longer block the owner of an account; Studio sign-in has its own counters.
* OAuth: expired sign-in states are deleted, and a start that was not stored is an error.
* A guess at a mailed or texted code is counted before the compare, so parallel guesses cannot pass the limit.
* A TOTP code works once, on every server and after a restart.
* A password change voids unused reset links, sign-in links and sign-in codes.
* The OIDC provider gives no token for a deleted user, and keeps the grant when the user cannot be read.
* A mailed code or link gives no session once the account has another address.
* Phone and wallet sign-in check the number or address of the account again when they make the session.
* An email or phone proof verifies only the address or number it was made for.
* Replacing or disabling TOTP ends the user's trusted devices.
* Expired sign-in codes are removed from the database.
* `ctx.db.delete` of a user in an app function ends the user's sessions and credentials.
* Passkey answers say whether the device checked the user, and PYLON_PASSKEY_REQUIRE_USER_VERIFICATION requires it.
* Passkey registrations cannot use up the challenges that sign-ins need.
* A user can have up to 100 passkeys, and a passkey name is up to 200 bytes.
* A session that an operator made for a user is in the audit log and ends when the operator is removed.
* Two joins at the same time make one membership, and a failed join is reported.
* Built-in Stripe checkout sells only the prices in PYLON_STRIPE_CHECKOUT_PRICES. Set it before you update if you use the route.
* Built-in checkout needs a signed-in user, makes one Stripe customer per user, and has a rate limit.
* `ctx.request.url` has only a trusted host. With no public URL set, it is a path, and the server warns at start.
* A password reset request answers in the same way and time with and without an account.
* A CAPTCHA that is set only in part stops the server at start. Before, it was off without a message.
* With CAPTCHA on, a password reset request needs a token: requestPasswordReset(email, captchaToken).
* Other people's requests cannot block reset and sign-in links to an address.
* A bad Apple key is reported at start, and its value is never in an answer or a log.
* A new wallet sign-in nonce does not cancel the earlier ones for the same address.
* Audit values have a size limit, and PYLON_AUDIT_RETENTION_DAYS deletes old events.
* A signing key on a read-only mount loads again.
* A database error after a user delete no longer removes the credentials of a user who still exists.
* A deactivated account keeps its password, API keys and linked accounts when somebody uses a reset link or a sign-in code.
* Expired invites no longer block new ones.
* Clients receive the email addresses that the server normalizes at start.
* A password reset mail that could not be sent no longer blocks the next request for a minute.
* /api/auth/me always contains merged_guest_id.
* The OIDC orgs claim is no longer empty when the database fails, so relying apps keep their memberships.
* A guest with many rows keeps all of them at sign-in, and a merge that fails part way is finished later.
* An OIDC refresh that fails with a server error does not use up the refresh token.
* SCIM finds an existing account whose address is stored with capital letters, and its user list leaves out accounts without an email address.
* Old invites no longer hide pending ones in an org with a long history.
* No sign-in link is mailed when it could not be stored.

#### Server limits, jobs and shards

* A very large cache TTL no longer stops the cache.
* The Redis-compatible server answers "invalid expire time" for a TTL that is too large.
* The cache servers limit wrong passwords and refuse short ones on a public address.
* The Redis-compatible server limits the size of a command, more so before AUTH.
* The Redis-compatible server limits its connections and the time to AUTH.
* Connection limits count an IPv6 network as one client.
* Only an admin with no active organization can call an internal function.
* Shard tickets stop renewing after 24 hours or when the user has no session.
* A session-only shard connection no longer gets a ticket.
* An anonymous WebSocket can no longer send presence as "admin".
* Streamed text cannot start its own Server-Sent Event.
* Caches no longer store the canonical host redirect.
* /api/ai/stream no longer sends the provider error text to the client.
* Every /admin response has Cache-Control: no-store.
* The metrics token no longer reads job payloads, workflow input and output, or function results.
* /health/deep gives the reason of a fault only to an operator.
* A forwarded shard request keeps the response headers, and /?shard= on the main port is the home page.
* A client LLM call is capped at 4,096 output tokens by default.
* An AI stream stops the provider call when the client leaves.
* The AI proxy limits what it reads from a provider.
* A forwarded shard request counts against the client, not the machine that forwarded it.
* Rate limits count an IPv6 network as one client and hold at most 100,000 keys.
* Each machine cleans its own rate limiters.
* The request log cuts a path or an error at 1,024 bytes.
* CF-Connecting-IPv6 counts only with Pseudo IPv4 on.
* Slow request bodies no longer hold worker slots, and a slow upload that still moves is not cut after 120 seconds.
* A client that stops reading a response no longer holds a worker.
* The server limits open HTTP connections and closes idle ones.
* Running out of file descriptors for a moment no longer drops open connections.
* Requests for shards that do not exist no longer read the database each time.
* The server limits its live WebSockets by its memory and to 500 for each client address (PYLON_WS_MAX_CONNECTIONS, PYLON_WS_MAX_PER_IP), and closes connections whose client is gone.
* The WebSocket port (HTTP port + 1) counts connections by the client address that a trusted proxy reports.
* Messages that wait for slow WebSocket clients use at most 1/8 of the memory of the server.
* A WebSocket message from a client can be at most 256 KB (PYLON_WS_MAX_MESSAGE), and a client that sends too fast is slowed down.
* The end of a WebSocket connection is no longer announced to every client. Rooms announce who leaves, as before.
* The event stream port counts streams by the client address that a trusted proxy reports, and answers 429 or 503 over the limit.
* The shard port closes a connection that does not finish its handshake.
* WebTransport handshakes have a time limit, and unfinished ones are capped. The default for PYLON_SHARD_WS_MAX_PER_IP is now 500.
* A WebTransport client that stops reading loses its session.
* One player can no longer stop a WebAssembly shard with inputs that are slow to apply.
* Refused shard inputs count against the input rate of the player.
* Uploads to local storage stream to disk and no longer use memory for the whole file.
* Uploads keep disk space free for the database, uploads that got no bytes are deleted after 24 hours, and PYLON_FILES_MAX_BYTES_PER_USER limits the files of each user.
* Limited the streamed function calls that one user can run at the same time.
* Limited the memory that resumable streams keep for each user and in total.
* `ctx.services` requests stop when the function is cancelled, and a silent service instance no longer uses up all the request threads.
* A workflow that is started or signaled many times no longer adds a job for each one.
* Replicas on Postgres catch up after a large backlog of changes.
* Presence traffic no longer delays data changes between replicas.
* Limited the size of a collaborative document (16 MiB, PYLON_CRDT_MAX_DOC_BYTES).
* Connections on the separate WebSocket, SSE, shard and RESP ports close when the server closes them, also while a child process runs.
* A stopping server waits for its running jobs, and no other server starts them meanwhile.
* Retrying a dead job twice at the same time queues it once.
* `pylon db copy --remove-nul` stops when two JSON keys would become one.
* `pylon db copy` reads the source without changing it, also from a read-only backup.
* A client at its stream limit can resume a stream that still runs.
* Shard clients that use their session reconnect after a move when the transfer ticket has expired.
* A workflow that sleeps after an event wakes up on time.
* A slow client no longer misses the result of a live query.
* A stored file no longer changes: a second PUT to its upload URL gets 409.
* A retry of a job at the moment it fails for the last time no longer leaves a second copy of it.
* `pylon db copy` names the column of a queued job that it cannot copy.

#### Pages and functions

* `serverData` reads can no longer filter or sort on private fields.
* A strict-policy write is checked against the locked row.
* `pylon dev` refuses its sign-in shortcuts to cross-site requests without an Origin header.
* HTML pages served from the client build get the same framing headers as SSR pages.
* The review toolbar asks before a link replaces the running review.
* Page cursors contain ids of visible rows only.
* Review notes and screenshots belong to one review and are deleted when it expires.
* The review toolbar removes private values from element HTML without running it.
* Function calls no longer wait for seconds after a start while the client bundle is compressed.
* A late reply can no longer settle the next request of a function call.
* A function result that the server cannot read fails at once instead of at the timeout.
* Server functions: `v.int()` accepts whole numbers only and `v.datetime()` accepts ISO 8601 text only.
* Pages: a URL that starts with several slashes renders with its normalized path.
* Page cache: a slow render does not replace the result of a render that started later.
* Traces: credentials in field names are removed.
* A failed client build is tried again at most every 30 seconds.
* The build error page shows the build output only in dev mode.
* Requests for client files count toward the rate limit until a build exists.
* Images: every source that is not available gives the same 404 answer.
* Images: remote sources are checked and requested with the same parsed URL.
* Images: the number of queued background encodes and remembered failures is limited.
* Images: the disk cache has a size limit.
* LLM: requests do not follow redirects.
* LLM: provider replies have size limits.
* LLM: provider error bodies are read up to 8 KB and redacted in one pass.
* Not-found pages for signed-in requests are not compressed.
* OG images: memory is released after each render.
* Functions: the text of database and system errors stays in the server log. The caller gets the code and a reference.
* Pages: error.tsx gets the message of errors that have a code. Other errors have a reference to the server log.
* `ctx.auth.providerToken`: calls no longer wait for each other. Provider requests end after 20 seconds.
* Reactive queries have size limits per subscription and per user.
* Reactive queries of one user do not hold back other users.
* Reactive queries: subscriptions sent again have a rate limit of their own.
* Workflows: a step result that the database refuses counts as a failed attempt.
* Workflows on Postgres: values with a NUL character are saved.
* Workflows on Postgres: finished runs no longer stay in memory.
* Jobs: a handler that panics counts as a failed attempt, and the worker continues.
* Jobs: a job that ends the server each time it runs is dead after 5 times.
* Jobs: dead jobs are kept for 7 days, at most 1000 of them. A retried dead job stays retried after a restart.
* `agent()`: maxInputChars and maxHistoryChars limit what one conversation costs.
* User purge: a row that changes owner during the purge is not deleted.
* A failed policy lookup no longer looks like a deleted or hidden row.
* User export uses less memory.
* Graph queries fail instead of leaving out a relation that could not be read.
* User purge works on a relay with constant traffic.
* Workers: the page cursor key is read without blocking.
* SQLite: a failed read by id or by field is an error, not a missing row.
* Review notes that were not sent before the update stay.
* A function that returns or saves an object with two keys that differ only in broken characters gets the error `VALUE_NOT_READABLE`.

#### Data and sync

* Policies: a failed lookup in a rule answers 503 and is not treated as a normal result.
* Policies: update rules read the new total of a counter field.
* Client writes check the policy on the row that the write changes, also on Postgres, and hidden rows answer like missing rows.
* Queries: includes and lookups give no information about hidden rows or server-only fields.
* Sync relay: API keys do not get relay tokens.
* Sync and uploads: a client can name the user a write belongs to, and the server refuses it for another session.
* Pushes and uploads name the user they are for; a server that sees another user applies nothing.
* Page cursors no longer contain ids of rows that the caller cannot read.
* Sync pull: the memory for one page has a limit.
* User purge deletes all rows of the user and removes their data from the change log. An organization that has other members, and a row that the user only created for another user, stay and are listed in `rows_kept`. The export has all rows of the user.
* Clients can no longer write `stripeCustomerId` on the User entity.
* Scheduled jobs check that the user who scheduled them still exists, is active and is still a member of the organization.
* `ctx.scheduler` refuses an `auth: "admin"` function when the caller is not an admin.
* The encryption admin routes refuse an admin session with an active organization.
* Writes refuse a value that is not text in a text or datetime field.
* Encrypted field values are bound to their row on every write.
* Studio sign-out needs a POST request.
* Writes refuse the NUL character in text and JSON, and `pylon db copy --remove-nul` copies older values without it.
* Generated ids no longer show how many ids a server made since it started.
* Row ids made by the clients cannot be predicted from other ids.
* The vector search route no longer sends scores to clients and refuses the `dot` metric for them. `ctx.db.vectorSearch` is unchanged.
* `pylon db copy` keeps the CRDT history of older files private.
* Browsers and proxies no longer store Studio pages.
* One graph query can add at most 100,000 related rows and 64 MB.
* Queries on SQLite have a time limit of 60 seconds, and a `$like` value takes at most 1,000 bytes.
* An aggregate with more groups than `PYLON_QUERY_MAX_LIMIT` fails with an error.
* The function rate limit counts guests by address.
* The request limiter frees the memory of old callers and counts IPv6 clients by network.
* The queue to the sync relay has a memory limit, and large changes go in smaller batches.
* `GET /api/auth/me` returns `merged_guest_id` after a guest signs in.
* The TypeScript and Swift sync engines show and store synced rows only for the user they belong to, also after a restart with another user.
* A queued write or file whose user is not known stays stored on the device, hidden and unsent.
* A revoked row leaves every open tab.
* Queued writes are shown only to the user who made them.
* Failed writes and row copies of an earlier user are deleted from the device when another account signs in.
* A queued file can be opened only by the user who queued it.
* A guest's queued files go only to the account that the guest was merged into.
* A guest's queued writes go only to the account that the guest was merged into.
* A tab opened during an account change shows only the rows of the signed-in user.
* SSE uses the scheme of baseUrl, and a new sseUrl option sets another address. Without a port in baseUrl, SSE connects to /events on the same host instead of a separate port.
* An upload uses the credentials of one user from start to end.
* Infinite queries do not stop at a short or empty page. `loadPage` accepts `after` and returns `nextCursor`.
* A guest's queued writes go to an account only when the server says that the sign-in merged that guest.
* A replica check gets to the end of a large table of which the user may see few rows.
* An upload that continues in another organization gets 409 `SESSION_CHANGED`.
* A failed request in `InfiniteQuery.loadMore` no longer loses rows.
* Every tab drops the rows of an infinite query on an organization switch.
* A write made right after a cookie sign-in is sent as the new user.
* Tabs with different sessions of one user send their writes.
* A storage error at startup no longer lets a change of organization erase offline writes.
* Stored rows of another user are not shown at startup when the client can tell who is signed in.
* Swift: rows pulled before the session was known are not saved under the next user.
* A document edit is never sent as another user.
* `setSessionToken` no longer deletes writes that were made offline.
* A cookie change during the first sync no longer stores rows under the earlier user.
* Swift: rows deleted while a first sync was interrupted no longer stay on the device.
* Infinite queries show no row twice during a rolling deploy.
* Infinite queries drop their rows when another user or organization signs in.
* Unsent writes stay on screen when the server asks for a full resync.
* Update rules see the right value of a counter in a document edit.
* A temporary server failure no longer rejects queued writes in the Swift client.
* A write or a collaborative edit stays queued when the database fails for a moment, and the clients send it again later. Reads that fail for a moment answer 503.
* Key rotation on Postgres no longer deadlocks with a write of the same collaborative row.
* A failed request in an infinite query no longer loses rows, and `useInfiniteQuery` with `pageSize` 0 no longer loops.
* A client whose cursor is refused again after a snapshot recovers.
* A queued upload is sent only in the organization it was queued in.

### Features

* **auth:** `POST /api/auth/email/change/request` needs a proof besides the session: a TOTP or backup code in `code` when TOTP is on, else `currentPassword`, else `emailCode` from the new `POST /api/auth/email/change/send-code`, else a sign-in in the last 10 minutes. Without it the answer is 401 `PROOF_REQUIRED`, and `error.method` names the proof. A finished change sends a notice to the old address, and ends the user's trusted devices and other pending changes. Only the link in the last email works. A request that the send limit refuses does not use up the code.
* **auth:** a password reset removes every session, API key, passkey, linked account, connection and trusted device of the account, and the answer has the counts. A password change ends sessions, trusted devices and pending email changes, and reports how many API keys, passkeys and linked accounts remain; `revokeCredentials: true` removes them too.
* **auth:** wrong guesses no longer lock an email address or a phone number for 24 hours. After 50 wrong guesses in 24 hours (10 from one network) Pylon sends 12-digit codes instead. Size the code input with `codeLength` from the send answer: an input fixed at 6 digits cannot take such a code. `CODE_LOCKED` is gone. `Retry-After` gives the time until the next code can be sent. Two servers that get a request for one address or phone number at the same time send one code, and a code that could not be stored does not make the next request wait. `POST /api/auth/password/register` returns `codeLength`. In `pylon_auth`, `MagicCodeBackend::replace` takes the place of `put`, and `CodeFailureLedger` has two new methods, `record_unless_since` and `forget`.
* **auth:** `GET /api/auth/accounts` lists the linked sign-in providers of a user, and `DELETE /api/auth/accounts/<id>` removes one, except the last way to sign in. The clients have `listLinkedAccounts` and `unlinkAccount`. A user whose provider gives no email address (Steam, X, Reddit) confirms account changes with a recent sign-in.
* **auth:** `DELETE /api/auth/sessions/<id>` ends one session. `GET /api/auth/sessions` gives each session's `id` and marks the `current` one. The TypeScript client has `revokeSession`. On Postgres, ending all sessions of a user also ends one that another server makes at that moment. Two changes to one session at the same time, such as a second factor and an organization switch, are both kept.
* **auth:** a new TOTP secret replaces the old one only after the user confirms it. A backup code cannot confirm a new secret. Turning on TOTP needs the password, a code sent to the user's email address (`POST /api/auth/totp/enroll/send-code`), or a sign-in in the last 10 minutes; without it the answer is 401 `PROOF_REQUIRED` with `error.method`. The clients have `enrollTotp`, `sendTotpEnrollCode` and `verifyTotp`. A new secret works only if the secret it replaces is still active. Turning TOTP off removes the backup codes. `POST /api/auth/totp/verify` answers 401 when the session has ended.
* **auth:** a user with TOTP on must enter a code before they add a passkey (401 `SECOND_FACTOR_REQUIRED`).
* **auth:** the OIDC provider signs a user with TOTP in to a client app only after the second factor or from a trusted device. Without it, `/oidc/authorize` sends the user to `PYLON_TOTP_URL` (default: `PYLON_LOGIN_URL`) with `step=totp`. OIDC codes are stored in the auth database, so they work on every server and end when the user's grants are revoked.
* **auth:** native federated sign-in reads workspaces from the identity provider with the posted `access_token`, not from the id_token, and refuses an access token of another sign-in (401 `INVALID_ACCESS_TOKEN`). Without an `access_token`, memberships stay as they are.
* **auth:** Sign in with Apple on the web and SAML sign-in work without the provider in `PYLON_CSRF_ORIGINS`. The CSRF check refused their form posts.
* **auth:** a session made on a customer domain works only on that domain, and ends when the domain is detached. A session made on a host that Pylon does not know yet works only on that host, and ends with the customer domain if the host becomes one. A customer domain is a trusted origin only for requests to itself, and a wallet sign-in message there must name it. Name the app's own extra hosts in `PYLON_TRUSTED_HOSTS`. In `pylon_auth`, `SessionBackend` has three new required methods: `bind_host`, `apply_attached` and `remove_by_id`, and `rotate` takes the host that the old session is bound to and must check it in the same step. `update` takes the one change to store (`SessionChange`), not the whole session.
* **connections:** new providers `quickbooks` and `quickbooks_sandbox`. `accountId` is the QuickBooks company id. In `pylon_auth`, `AccountCheck` has `url` with `{id}` in it instead of `url_prefix`, and `id_field` is optional.
* **connections:** Clover and Toast connections are stored only after the provider confirms the merchant or the restaurant. The Clover app needs permission to read merchants, and Toast credentials need `restaurants:read`.
* **admin:** the export of one user has no tokens, keys, password hashes or `serverOnly` fields, and `omitted_fields` names what is left out. `GET /api/export` lists connections without tokens and keys in `connections_to_reconnect`, not in `entities`. They must be connected again after a restore, and `POST /api/import` reports them.
* **agents:** only a caller with the rights of a live run can steer it (`RUN_BUSY` for others). The owner of a run that server code started with a `context` can continue it only when the agent declares `canUseContext(ctx, run)`; without it the answer is `RUN_CONTEXT_DENIED`. Text queued for a run that failed reaches the next generation only if that one has no additional rights. A loop whose run was taken over by a newer turn stops and can no longer change the run. A message sent to a run just as its turn ends answers `RUN_BUSY` for administrators too; it was queued and lost. Continuing a run that another turn changed at that moment answers `RUN_BUSY` too. Pylon adds the server-only table `_AgentGeneration`.
* **postgres:** servers that start at the same time on one database create the sign-in tables one after the other. One of them could fail to start.
* **functions:** only a value made by `ctx.response` becomes a raw webhook response. A copy of one, or one returned through `ctx.runAction`, is sent as JSON.
* **functions:** stored function traces no longer hold tickets, signed URLs, tokens or secrets in named fields and URLs, also in cut-off JSON and in JSON inside text.
* **functions:** `process.stdout` and all console methods write to stderr, and text that a function prints cannot be read as a message to the host.
* **ssr:** client navigation takes page data only from a page of the same site, which the server marks with the `X-Pylon-Nav` header. A proxy in front of Pylon must pass that header, and `ctx.response` cannot set it. HTML that a user wrote cannot replace the page data.
* **ssr:** remote images in `opengraph-image` load only from public addresses, up to 10 MB each. A card whose layout and images take longer than 10 seconds fails.
* **sync:** a live document update is checked against the row it was read with.
* **shards:** a hand-over gives each connection a ticket for its own identity only, a spectator cannot receive the ticket of a disconnected player, and the shard port relays to another machine only after that machine accepts the WebSocket upgrade.
* **cache:** `pylon cache` listens on localhost only, unless `PYLON_CACHE_REQUIRE_TOKEN` is set, and refuses requests from web pages. The Redis-protocol server needs a password to listen on other addresses. A slow request no longer blocks the others.
* **policy:** an `auth` value the caller does not have (`auth.userId` of a visitor, `auth.tenantId` with no active org) equals nothing except a literal `null`. `data.ownerId == auth.userId` no longer allows a visitor to reach rows with no owner. `auth.userId == null` still finds visitors. To share rows that have no owner, write `data.ownerId == null`.
* **entities:** a client can no longer write a `serverOnly` field through the entity routes or sync push. The write answers 403 `FORBIDDEN_FIELD`. Server functions write it as before.
* **entities:** a client write whose value does not fit the type of a text, number, boolean or id field answers 400 `INVALID_FIELD_TYPE`. SQLite stored such a value.
* **functions:** a function gets only the arguments that its `args` declare, also inside nested objects and unions. Other keys are dropped, and the server logs their names once. A webhook still gets the full body as `rawBody`.
* **functions:** a `GET` to `/api/webhooks/<name>` runs with no signed-in user, so a link on another website cannot run a function as a visitor. Other methods run as the caller.
* **ssr:** `auth: "user"` on a page or a route refuses visitors and guests on the server with 401. It had no effect before.
* **auth:** an OAuth, org SSO or SAML sign-in finishes only in the browser that started it; another browser gets `SIGN_IN_OTHER_BROWSER`. A page on another origin that posts the code itself must fetch the start URL with `credentials: "include"`, or send the new `binding` value from the start answer with `code` and `state`.
* **auth:** `POST /api/auth/email/change/confirm` needs the session of the user who asked for the change. Signed out it answers 401, and from another account 403 `WRONG_ACCOUNT`. The email names the account.
* **auth:** phone sign-in needs a `phoneVerified` field on the User entity (501 `PHONE_SIGN_IN_NOT_SET_UP` without it) and signs in to an existing account only when its number is verified.
* **auth:** a client can no longer write `walletAddress`, `phoneVerified`, `scimActive`, `scimId`, `scimExternalId`, `disabledAt`, `bannedAt` or `lockedAt` on a User row, nor `phone` when the entity declares `phoneVerified`. Write them in a server function.
* **auth:** a membership mirrored from an identity provider (`removeMissing`, the default) ends when the provider ends the user's grant, and stops counting when the provider has not confirmed it for 7 days.
* **auth:** a person who left an org and signs in through its SSO comes back with the role they had last, or the default role when that is lower. A custom `default_role` works; it became `member` before. Pylon adds the tables `_OrgFormerMember` and `_OrgMirror`.
* **sync:** a pull sends each changed row once, as it is now, and only the id of a deleted row. Code that reads `data` of a pulled delete gets nothing.
* **rooms:** `GET /api/rooms` lists a free room only to its members. An app that shows a public list of rooms needs an entity for it.
* **rooms:** presence data has a limit of 16 KB, a room message 64 KB and a room name 512 bytes. A user can be in 100 rooms on one machine. A connection can open 2,000 collaborative documents and send 120 presence or topic frames a second.
* **create-pylon:** the output ends with steps for a coding agent: read `AGENTS.md`, load the `pylon` skill, extend `/internal/design` and `/internal/components`, then build the screens. An agent that ran the command did not load those files, because its session started before they existed. `AGENTS.md` has the same start steps.
* **auth:** an org admin can no longer change an owner's role or remove an owner; only an owner can. `PUT` and `DELETE /api/auth/orgs/:id/members/:user_id` answer 403 `FORBIDDEN`. The check, the last-owner check and the write are one transaction, so two owners cannot remove each other at the same time.
* **auth:** an org invite stops working when its sender leaves the org or can no longer grant the invited role. The accept answers 400 `INVITE_WITHDRAWN`. Removing a member or lowering their role also deletes the pending invites they can no longer send and the pending invites to their own address. Server code that writes invite rows sets `invitedBy` to a member who may grant the role, or to an empty string.
* **auth:** in `pylon_auth`, `OrgStore::change_role` and `OrgStore::remove_member` take the acting user and check their role, and `OrgStore::create_invite` checks the inviter's role and returns a `Result`. `OrgStore::set_role` is gone.
* **examples:** `erp` and `linear` refuse direct client writes to `OrgMember` and `OrgInvite`. Their server functions write those rows. An app copied from them should make the same change to its policies.
* **llm:** `POST /api/llm/complete` and `POST /api/ai/stream` are off for clients by default and answer 403 `LLM_CLIENT_ACCESS_DISABLED`. `llm({ clientAccess: true })` opens them to signed-in users with a verified email. A guest session gets 401. Admins and `ctx.llm` in server functions work as before.
* **auth:** `auth({ password: { signUp: false } })` turns off `POST /api/auth/password/register`, for an app where people sign up with an emailed code or a provider. The route answers 403 `PASSWORD_SIGN_UP_DISABLED`. Accounts that have a password still sign in with it.
* **auth:** a throwaway email address is checked against the public disposable-email-domains list (about 12,000 domains, before: 80), which each release refreshes. A subdomain of a listed domain counts too. `POST /api/auth/magic/send` makes the check as well. An account that exists keeps signing in with its address.
* **auth:** an app that signs people in for several products can name the product in the sign-in code and verification emails. `PYLON_EMAIL_BRAND_<KEY>_APP_NAME` defines an email brand. `POST /api/auth/magic/send`, `POST /api/auth/password/register` and `POST /api/auth/email/send-verification` take `emailBrand` with its key; the email then uses the brand's name as `{{app_name}}` and as the sender's display name. A key with no variable is ignored. `EmailMessage` has an optional `from_name`.
* **services:** a service can run one instance, on its own machine, for each row of an entity. `service({ ..., per: "Film", maxInstances: 500, deleteAfterIdleDays: 30 })` declares it; `maxInstances` (1 to 10,000) is required with `per`, and `urlEnv`, `tokenEnv` and `keepAwake` are refused. In an action, `ctx.services.instance("editor", film.id)` makes the instance on first use and returns it, `.fetch(path, init)` sends a request with the instance's token (the token never reaches function code; the response streams, the request body is 16 MB at most), and `ctx.services.destroy("editor", film.id)` deletes it. An instance starts as a copy of a template machine that ran `setup` at deploy, so a new one is healthy in about 6 seconds. Its environment holds `PYLON_SERVICE_TOKEN`, `PYLON_SERVICE_KEY` and `PYLON_SERVICE_DATA_DIR`, a directory kept across releases. A new release reaches an instance on its next wake, or within about 30 seconds when it is in use; an instance that does not answer its health path in 30 seconds goes back to the release it ran. The host deletes an instance when its row is deleted, when it was idle for `deleteAfterIdleDays`, and when the service or the project is removed. `pylon dev` runs one local process per key, with its files in `.pylon/services/<name>/<key>/`. Not supported: more than one machine per key, GPUs, preview environments. See `concepts/services` in the docs.
* **services:** `instance.store(path, { name, contentType, public })` stores the body of a GET to the instance in the app's file storage and returns `{ id, url, size }`. The host downloads the body, so it does not pass through the function and can be as large as the upload limit. The calling user owns the file. Before, an instance could only return a file through `fetch`, which put every byte through the function and then through `ctx.files.store`, with its 25 MiB limit.
* **sdk:** `urlEnv` is optional in the `ManifestService` type. `service()` requires it without `per` and refuses `maxInstances` and `deleteAfterIdleDays` there. `buildManifest` refuses a `per` that names no entity of the app, and a service with `per` cannot set `PYLON_SERVICE_TOKEN`, `PYLON_SERVICE_KEY` or `PYLON_SERVICE_DATA_DIR` in `env` or `vars`.
* **cli:** `pylon services instances <name>` lists the instances of a service with `per`: key, status, release, last use and cost this month. `pylon services logs <name> [key]` and `pylon services restart <name> [key]` take the key of one instance. `pylon services destroy <name> <key>` deletes one instance with its files, and asks first unless `--yes` is given. `pylon services` has an INSTANCES column ("12 of 500"). `pylon deploy` checks the `per` rules before it uploads anything.
* **llm:** an app can declare more LLM providers in `llm({ providers })`, by name, each with `protocol` (`openai` or `anthropic`), `baseUrl`, `apiKeyEnv` and `models`. A `ctx.llm` call whose model a provider lists goes to that provider; any other model goes to the provider set in env, as before. Any provider with an OpenAI Chat Completions or Anthropic Messages API (Gemini, OpenRouter, Groq, a local model server) works without a new Pylon release. Before, `ctx.llm` used one provider per server, `anthropic` or `openai`, and `PYLON_LLM_BASE_URL` always got `/v1/chat/completions` appended, so an endpoint on another path, such as Gemini's `/v1beta/openai/chat/completions`, could not be reached. `PYLON_LLM_BASE_URL` keeps its meaning. The runtime checks the declarations at boot and refuses to start with `INVALID_LLM_CONFIG` for a bad name, a URL that is not HTTPS (HTTP is allowed for localhost), a URL with credentials or a query, a bad env var name, or a model listed twice. `apiKeyEnv` cannot name a variable that starts with `PYLON_` or `STACK0_`, or `DATABASE_URL`: those hold Pylon's and Stack0's own credentials, and the host sends the key to the provider's URL. An operator who sets `PYLON_LLM_KEY_ENVS` (comma-separated names) allows only the variables in that list. `PYLON_LLM_TIMEOUT_SECS` above 86400 uses 86400. A provider whose key env var is unset logs a warning, and calls to its models fail with `LLM_NOT_CONFIGURED`, naming the variable.
* **llm:** `thoughts: true` in a `ctx.llm` request asks for the model's summary of its reasoning. The reply carries it as a `{ type: "thinking", thinking }` block before the text and tool calls, and a stream sends `thinking_delta` events. Only Gemini through its OpenAI-protocol endpoint sends one; Pylon takes it out of the `<thought>` tags at the start of the content, also when a stream cuts a tag between two chunks. A `<thought>` tag later in the answer stays in the answer text. Other providers refuse the request with `LLM_UNSUPPORTED`. A `thinking` block sent back in a follow-up request does not reach the provider.
* **llm:** `PYLON_LLM_PROVIDER` set to a value other than `anthropic` or `openai` stops the server at boot with `INVALID_LLM_CONFIG`. Before, it logged a warning and every `ctx.llm` call failed with `LLM_NOT_CONFIGURED`.
* **files:** on Stack0, a private file (`visibility: "private"`, the default, or `public: false` in `ctx.files.store`) now goes to Stack0's private storage, not the public CDN. Its id starts with `private_`, its URL is `/api/files/<id>`, and `GET /api/files/<id>` checks the owner, then redirects to a presigned URL. Before, every Stack0 file went to the public CDN whatever its visibility, and Stack0 recorded no owners. Stack0 now records each file's owner in its metadata, so `ownerTracked` is true and `DELETE /api/files/<id>` and `/api/files/confirm` check the owner, as on local disk. A Stack0 asset uploaded before this release has no recorded owner: it stays public, and only an unscoped admin or server code can delete it.
* **files:** `ctx.files.storeFromUrl(url, { name, contentType, public })` fetches a URL on the server and stores the response, up to the upload limit, without passing the bytes through the function. The fetch refuses addresses on the server's own network, also after a redirect, and URLs that are not `http` or `https` or that hold credentials.
* **files:** `ctx.files.externalUrl(fileId, { ttlSecs })` returns a URL that a service outside the app can fetch the file from with no session. On Stack0 it is the CDN URL of a public file, which does not expire, or a presigned URL for a private one. On S3 the bucket setting decides, not the file: with `PYLON_S3_PUBLIC_URL` set, every file gets `<PYLON_S3_PUBLIC_URL>/<id>`, which does not expire; without it, every file, also one stored with `public: true`, gets a presigned URL that expires after `ttlSecs` (default 3600, at most 7 days). Store the file id, not a presigned URL, and ask for a new URL when you need one. Local disk answers `NO_EXTERNAL_URL`.
* **files:** `PYLON_FILES_PROVIDER` set to anything but `local`, `stack0` or `s3` stops the server at boot. Before, a typo or a mis-cased name (`Stack0`) stored every upload on local disk with no error.
* **files:** `ctx.files.info` reports the content type of a Stack0 file. It was always missing, so a check such as "is this an image" refused every Stack0 file.
* **functions:** an RPC from a function that declares a `timeout` waits up to that timeout plus 30 seconds for its reply, and at most 2,147,483,647 ms, the longest delay `setTimeout` takes. The fixed 60-second limit made a `ctx.llm.complete` call longer than 60 seconds fail inside a function with `timeout: 180`.
* **react:** `callFn(name, args, { timeoutMs })` and `SyncEngine.fn(name, args, { timeoutMs })` replace the 30-second request timeout, so the client can wait for a long action.
* **llm:** OpenAI-protocol usage counts thinking tokens as output when the provider reports them only in `total_tokens`. Gemini does this, so `usage.output_tokens` missed most of a thinking model's billed output.
* **storage:** `FileStorage::init_upload` and `FileStorage::store` take a `Visibility`, so a backend can choose where to put the file. New `store_reader` streams a file of known size, `external_url` returns a URL for outside services, and `accepts_local_put` replaces the `requires_owner_check` test that decided whether `PUT /api/files/local-put/<id>` writes.
* **llm:** a tool call from an OpenAI-protocol provider keeps its `extra_content` and sends it back with the call. Gemini puts its thought signature there and refuses, with a 400, any follow-up request that drops it, so a tool loop on Gemini failed at its second step.
* **release:** the runtime and builder images are built once, while CI runs, and handed to the publishing job as files. In 0.22.80 the publishing job built the runtime image a second time (13 minutes) because the build cache it was meant to reuse was not there.
* **cli:** `pylon services --project <slug>` lists the project's services. It took the slug for a subcommand and printed "Unknown services command".
* **release:** the release workflow builds the macOS and Windows binaries and the runtime and builder images while CI is still testing the commit, and publishes them only after CI passes. Before, each build started after CI, so a release took the CI run plus the Windows build (60 minutes for 0.22.78). The npm check after publishing waits up to 5 minutes for a tarball to be downloadable. The Windows test job no longer saves a 6.6 GB build cache that took 17 minutes to write and pushed the repository over GitHub's 10 GB cache limit.
* **cli:** `pylon deploy` no longer refuses an app that declares `requireEnv("PYLON_PUBLIC_URL", ...)` or another variable Stack0 Cloud sets on every machine. The check asked for a secret of that name, and Cloud refuses one (`PROTECTED_KEY`), so the deploy could not pass. The CLI now asks the host which variables it sets and counts them as present.
* **auth:** a signed-in user who is a platform admin (`auth({ user: { adminField } })` or `PYLON_ADMIN_EMAILS`) and a member of the active org now carries that org's role. Before, the session had `is_admin: true` and `roles: []`, so `<HasRole role="owner">` hid the org's controls from its owner and `ctx.auth.roles` was empty in functions. The admin-token context keeps `["admin"]`, and an API key still gets no org role.
* **services:** an app can declare services: HTTP servers in any language that run beside it, each on its own machine. `service({ name, dir, setup, start, healthPath, urlEnv, tokenEnv, ... })` in `buildManifest({ services })` adds one. `pylon deploy` checks that each directory exists and that the project has each secret the service reads, and ships the directory with the app. The builder packs each service into `services.tar.gz` and lists them, with a hash of each one's files, in the COMPLETE marker; a host that does not deploy services fails the build. Stack0 Cloud runs each service on a Fly Sprite, sets its URL and a shared token on the app, and starts the new app version only after each service answers its health path. `pylon services` lists them, `pylon services logs <name>` prints the server's output, and `pylon services restart <name>` restarts one. See `concepts/services` in the docs.
* **runtime:** the error rate counts server errors only. A 5xx response (or a status below 100) is an error; a 4xx response is a client error, counted on its own. `GET /metrics` (JSON) adds `client_error` and `client_errors_per_minute`, and the Prometheus output adds `pylon_http_requests_client_errors_total`. `pylon_http_requests_errors_total` and `error` now count 5xx only, so a dashboard or an alert on them no longer fires on 404s from scanners or on 429s from the rate limiter. Studio's Overview, Metrics and Health use the new rule; Metrics shows the client errors next to the error rate, and the Logs status filter has "Server errors (5xx)" and "Client errors (4xx)". `pylon status` shows the two counts.
* **studio:** Health shows the disk (free and total space of the disk that holds the database), the database size (SQLite file and log, or `pg_database_size` and the open and checked-out connections on Postgres) and the file storage (count and size of local uploads, from a scan that runs at most every 5 minutes on its own thread). A disk with less than 10% free is a warning, less than 3% a problem.
* **studio:** Metrics shows the page cache: hit rate, fresh hits, pages served while a new render ran, pages served because a render failed, requests with no stored page, and the memory the cache uses. `GET /metrics` and `GET /admin/health` include the same numbers under `ssr_cache`.
* **runtime:** the request log keeps `PYLON_REQUEST_LOG_SIZE` requests (1,000 by default, up to 50,000). On a SQLite app it is appended to `<database file>.requests.jsonl` every 5 seconds and on shutdown, and read back at start, so a restart or a deploy keeps it. `PYLON_REQUEST_LOG_FILE` sets the path; a Postgres app needs it to keep the log. `GET /admin/logs/tail` takes `limit`.
* **runtime:** memory numbers (machine, pylon process, function runners) are read on macOS too, so `/metrics` and Studio's Health page show them in local development.
* **templates:** every template with a frontend builds its `components/ui/` primitives on [ui-sdk](https://ui-sdk.dev) (`@ui-sdk/react` and `@ui-sdk/core`, pinned to `0.1.0-beta.12`). Radix, the `radix-ui` package and `components.json` are gone from the templates. `Button` takes `render` where it took `asChild`; a `Promise` returned from `onClick` keeps the button pending. `Select` takes its options as `items` and reports a change through `onValueChange`. The five back-office templates and `saas` have a `Sheet` for navigation on small screens.
* **templates:** every template with a frontend serves `/internal/design` (each design token in `app/globals.css`) and `/internal/components` (each component in `components/ui/` with its variants and states), under a sidebar layout. `robots.ts` and the page metadata keep search engines out. `AGENTS.md` has the rules for components: reuse before writing, compose from small parts, build behavior on ui-sdk, use tokens, keep the gallery current.
* **templates:** in `barebones`, `todo` and `marketplace` the root layout is the document shell, and the page chrome is in a route group layout (`app/(app)/layout.tsx`, `app/(market)/layout.tsx`).
* **studio:** Studio has a new design. A 220px sidebar lists the entities with their row counts, then the app pages and the runtime pages; the page fills the rest of the window. An entity opens as a dense table: 32px rows, 50 rows a page, a pinned first column, a sort on each column header, and an equals filter on each string, number, boolean and reference field. An id shows in a short form with a copy button. A reference field (`field.id("Company")`) shows the name of the row it points to, as a link that opens that row. A click on a row opens it in a panel on the right; the list stays in view, Escape closes the panel, and the row has a URL (`/studio/e/Deal?row=<id>`). Insert uses the same panel, with one editor for each field or a JSON body. Every delete asks first. Bulk actions show while rows are selected. Overview is one strip of numbers, the request chart, and compact job, workflow and entity tables. Studio follows the system color scheme; the account menu switches between system, light and dark. Under 768px the sidebar is a sheet.
* **studio:** Studio has four new pages under Runtime. **Logs** is the request log, newest first, with a live tail, filters for status, method and text, and a detail panel; it also lists the recent function calls with their database operations, and the audit events. **Metrics** shows the request rate, the error rate and p50, p95 and p99 latency for the last 60 minutes, with tables by route and by function. **Jobs** shows the queue by state, the dead-letter queue (with Retry), each job's payload, attempts, error and timings (with Cancel for a job that has not started), the cron schedules with their last and next run (with Run now), and the handlers. **Workflows** lists the runs by state and shows the steps of a run with timings and errors, with Cancel. Health lists checks for errors, latency, the job queue and workflows, and Overview links to each page.
* **studio:** Live sync shows change events for a Studio operator, with the fields of each changed row. The page reads the new operator change stream, `GET /admin/changes/stream` (Server-Sent Events, admin only). The stream is on the admin surface: the sync WebSocket of the app is not involved. A `serverOnly` or `encrypted` value shows as `[redacted]`. A session cookie from another origin is refused, and the server serves 8 streams at most. Before, the page opened the sync WebSocket, which does not accept an operator session, and showed nothing.
* **studio:** Studio extensions load. `studio.entry.tsx` never loaded: its bundle imports `react` by name and the Studio page had no import map. The page now maps `react`, `react-dom`, `react-dom/client`, `react/jsx-runtime` and `react/jsx-dev-runtime` to modules under `/studio/modules/` that re-export the React that Studio runs on, and the CLI bundles the entry with the automatic JSX runtime. Custom renderers, custom pages and the `footer` and `headerActions` slots render.
* **studio:** an extension can handle a `kind: "custom"` row action or bulk action. Register a handler under `actions` in `studio.entry.tsx`, by action id. Studio calls it with the rows, its API client, `toast` and `refresh`. An action with no handler is disabled and names the missing id.
* **studio:** Health runs checks from the new `GET /admin/health` (admin only): a timed read of the database, a probe of the functions runtime, how long the oldest due job waits, whether this machine runs the cron schedules, the realtime clients and the change sequence, the readiness state, memory, and the Pylon and app versions.
* **studio:** a table filter has two conditions, "contains" and "is equal to", and both run on the server over every row. `GET /api/entities/<entity>` takes `contains[<field>]=<text>` next to `filter[<field>]=<value>`. Logs has a Sessions tab.
* **runtime:** `GET /metrics` (JSON) has `latency_ms`: p50, p95 and p99 for the last 60 minutes and for each minute, from a fixed histogram for each minute. A row of `GET /admin/logs/tail` has `bytes_in`, `bytes_out`, `user` (the id of the signed-in caller) and `studio` (true for a request that Studio made).
* **runtime:** `POST /api/jobs/<id>/cancel` cancels a job that has not started (admin only). It answers 409 `JOB_NOT_PENDING` for a job that runs or is finished. SQLite and Postgres.
* **runtime:** a task in `GET /api/scheduler` has `schedule` (its cron expression) and `next_run` (the Unix time of its next match in the next 8 days, or `null`).
* **studio:** the sidebar shows the username of the signed-in Studio operator. `GET /api/auth/session` returns it as `operator: { username }` for an operator's own session.
* **studio:** the sign-in page, the "No operators yet" page and the "access denied" page have the same look as Studio, in light and dark.
* **studio:** Studio is built on [ui-sdk](https://ui-sdk.dev) (`@ui-sdk/react` and `@ui-sdk/core`, pinned to `0.1.0-beta.12`). `radix-ui`, `sonner` and `next-themes` are gone from its bundle. With no `sidebar.footer` in `studio.config.ts`, the sidebar has no footer card.
* **cli:** `pylon admin create`, `passwd`, `list` and `rm` run with no `PYLON_ADMIN_TOKEN` against a local dev server that has none. Before, the command stopped and asked for the variable, though the dev server did not check it. Any other Pylon answers 401, and the error says to set the token.

* **ssr:** a cached page past its `revalidate` window is served at once and rendered again in the background. Before, the visitor who found the page expired waited for the whole render (0.7 to 0.9 s for one app's home page, against 6 ms for a cached one), which on a site with few visitors was almost every visit. One render runs per page however many visitors arrive. The response carries `X-Pylon-Cache: stale-while-revalidate` and a short `Cache-Control`. A stored page older than `PYLON_SSR_STALE_MAX_SECS` (default one day; `0` restores the old behavior) is rendered before it is served. A finished render that is no longer cacheable (a 404, a redirect, a page that now reads the session) removes the stored page. Pages cached with `export const revalidate`; not `auth-bucketed` pages.
* **functions:** `ctx.db.count(entity, filter?)` counts the matching rows in the database. No row is loaded and the 10,000-row limit of `ctx.db.query` does not apply; `$order`, `$limit` and `$offset` are ignored. Before, the only way to count was `(await ctx.db.query(...)).length`, which loaded every row into the function runner and stopped at 10,000. SQLite and Postgres, inside a mutation's transaction too. Under `strictPolicies` the caller needs a read policy that allows the whole entity. Not available on a page's `serverData`.
* **runtime:** `GET /api/files/<id>` and files in `public/` send an `ETag` (file size and modification time) and answer a matching `If-None-Match` with 304. A `Range` request whose `If-Range` names another version gets the whole file. Before, there was no validator, so a browser or CDN downloaded the whole file again each time its copy expired.
* **runtime:** `GET /api/files/<id>` on local storage streams the file from disk. Before, each request read the whole file into memory, a range request for a few bytes of a video included.
* **runtime:** a public file from `GET /api/files/<id>` is sent with `public, max-age=3600` (was 300). `PYLON_PUBLIC_FILE_MAX_AGE_SECS` sets the lifetime.
* **runtime:** the client build has brotli and gzip copies of its text files, written at build time; the runtime sends one by `Accept-Encoding`, with `Vary: Accept-Encoding`. A 2.5 MB build is 0.6 MB with brotli.
* **ssr:** named imports from a namespace barrel (`import { Dialog } from "radix-ui"`) are rewritten at build time to the package they re-export, so each route bundles only the Radix packages it uses. Veritas home: 191 KB → 158 KB gzip of JavaScript (the 55 KB shared Radix chunk is gone).
* **sync:** a reconcile applies its fetch when change events arrive during it, and leaves alone only the rows those events wrote. Before, any event during the fetch discarded it and the engine retried with backoff with no end. An entity that is written all the time never reconciled: an open admin page on an app with a crawler log fetched 6 pages every 28 s for as long as the tab was open. TypeScript, Swift and C# engines.
* **sync:** the reconcile fetch (`/api/entities/<E>/cursor?sync=1`) honours `sync: { limit }`. It returns the newest `limit` rows the caller can see, the same set as the snapshot. Before, it applied the scope and not the limit: an entity capped at 2,000 rows sent up to 20,000 per reconcile.
* **sync:** a reconcile whose fetch keeps failing is retried with a backoff that doubles up to 5 minutes. Before, the backoff stopped at 10 s, and each open tab asked every 10 s with no end.
* **ssr:** `<Link>` fetches the destination page only on a real signal: a cursor that stays on the link for 80 ms, a touch that stays down for 60 ms without moving, a mouse press, or focus. Before, every `mouseenter` and `touchstart` started a server render, so a scroll through a list of card links asked for one render per card (in one app, 26 pages in a minute, each 25 to 38 s because they queued on the runner). A tab also keeps at most two page prefetches waiting on the server.
* **runtime:** a `<Link>` page prefetch carries `X-Pylon-Prefetch: 1`. The server answers it 503 instead of rendering while 4 or more renders are in flight (`PYLON_SSR_PREFETCH_MAX_RENDERS`; `0` serves a prefetch from the render cache only). A click is never refused.
* **ssr:** `<Link>` prefetch on sight waits until the page has painted and the browser is idle, and is skipped under Save-Data or on 2G. Hover, touch, `pointerdown` and focus fetch the chunks at once.
* **sync:** a capped entity (`sync: { limit }`) pages its snapshot across the per-request scan budget instead of stopping at it. Before, its backward walk emitted what it had after 50,000 scanned rows with no continuation, so after a bulk import of rows other users see, in-scope rows older than the import never reached the replica (a Veritas rep synced 70 of ~7,400 properties). The continuation carries the backward position. A storage error mid-walk now returns 503 with a resumable token instead of falling back.
* **lint:** PYL009 no longer reports a dynamic offline route (`/jobs/[id]`) as unserved: offline routes use file-system patterns and the app manifest uses `:id`; both are compared in one form. PYL008 and PYL010 ignore `serverData` in comments and strings, and a commented-out `export const navigation = "client"` (or `metadata`) no longer counts.
* **ssr:** the head modulepreloads the route entry and its whole static import graph. The graph walk followed only the entry's `./chunks/` imports and missed chunk-to-chunk imports (`./x.js`), so those chunks loaded in a second wave; the entry itself loaded only when its `<script>` arrived at the end of a streamed body. Capped at 64 files.
* **sync:** the IndexedDB persistence module is imported statically. As a dynamic `import()` it was a separate chunk fetched after everything else, a round trip before the replica could open. On the Veritas home page (150 ms, 1.6 Mbps) the JS loads in one wave instead of three, and the persistence chunk arrives at about 0.6 s instead of 2.1 s.
* **runtime:** server-rendered HTML is compressed (brotli or gzip by `Accept-Encoding`) and still streams: the encoder flushes at every streamed chunk. A request with credentials is compressed only when its URL has no query string and no dynamic segment (BREACH). Cached renders are compressed for every request.
* **runtime:** a streamed (chunked) response now reaches the client chunk by chunk. The vendored tiny_http wrote chunked bodies through `io::copy`, which held them until 8 KB had accumulated, so a page's shell waited for its Suspense boundaries.
* **runtime:** API and sync responses of 1 KB or more are compressed with brotli (quality 5) or gzip by `Accept-Encoding`, with `Vary: Accept-Encoding`. `/api/auth/*` is not compressed (it carries session tokens).
* **runtime:** static files (`/_pylon/build/*`, `public/`, a built `web/dist/`, the offline app's worker, manifest and version) no longer count against the per-IP rate limiter. A page load could 429 its own chunks after about 50 requests.
* **react:** `$gt`, `$gte`, `$lt` and `$lte` in a local `useQuery` filter now work on strings and datetimes, not only numbers. Timestamps compare as times, strings by character code, the same as the server; `orderBy` on strings no longer uses locale order. An operator that cannot apply matches nothing and warns in development. Shared cases (`query-filter-cases.json`) run on both the client and the server.
* **sync:** the session commits as soon as `/api/auth/me` answers. A sign-in no longer holds `sessionResolved()` and `useSession()` until the new user's snapshot finishes (15.7 s on a slow phone for the Veritas build). New `syncProgress()` / `useSyncProgress()` report the pull (`pulling`, `snapshot`, `rows`, `pages`, `synced`).
* **sync:** a first sync no longer downloads every entity a second time through `/api/entities/<E>/cursor` (28 requests, 6.5 MB on the Veritas build). The automatic reconcile on connect and visibility runs only when the app was offline since the replica last matched the server and that match is 5 minutes old (`autoReconcileIntervalMs`), or after a snapshot that could not remove deleted rows; never right after a complete snapshot or on every foreground, and an observed entity with no rows is not fetched while a snapshot is coming or after one filled the replica.
* **sync:** pull pages grow: 1,000 rows, then double per full page up to 10,000 rows or about 4 MB (`limit=`, `PYLON_SYNC_PAGE_BYTES`). A 25,000-row first sync takes 5 requests instead of 25. Reconcile fetches grow from 1,000 to 5,000 rows per page.
* **sync:** a far-behind cursor gets a snapshot of current rows instead of a 410. The engine applies it in place, deletes rows the snapshot no longer holds (keeping writes not yet on the server), and resumes the log from the snapshot's seq; the replica is not wiped. Clients send `snapshot_ok=1`; older clients still get the 410. The reconcile after a connect is skipped when the pull received a complete snapshot.
* **sync:** `useSession()` asks `/api/auth/me` only when the session is not known for the current token, and joins a request in flight (`refreshSessionIfStale`). A screen that mounted many session readers sent one request each.
* **ssr:** instant navigation. A client navigation to an offline route, or to a page that exports `navigation = "client"`, renders from the client route table with no page fetch. History, scroll and the `pylon:navigation` event are unchanged; the title comes from the page's static `metadata.title`. Routes that need `serverData` fetch as before.
* **ssr:** `<Link>` warms route chunks when the browser is idle, not only on viewport entry, and loads the entry of an instant-navigation route ahead of the tap. Hover no longer fetches a page payload for such a route.
* **lint:** PYL010 flags a page that exports `navigation = "client"` and reads `serverData`.
* **offline:** `useAppUpdate()` in `@pylonsync/react` reports a new deploy to an open app (`updateReady`, `version`, `builtAt`, `latestVersion`). It checks `/_pylon/version` when the page becomes visible and every five minutes, and sees a new service worker when it finishes installing. `apply()` waits until the outbox has no pending writes, tells the new worker to take over, and reloads once; a reload that lands on the same build does not reload again. `<AppUpdateBar />` is a minimal unstyled notice.
* **offline:** the runtime serves `/_pylon/version` (`{ version, builtAt, install }`, `no-store`) from `pylon-version.json` in the client build. The service worker answers `pylon:skip-waiting` and `pylon:version` messages.
* **offline:** `reinstallRecommended` is true on an iOS home-screen app when the manifest's name, short name, icons (including the icon file bytes), display mode or start URL changed since it was added. A change to these values also gives the build a new service worker version.

* **connections:** `owner: "app"` declares one connection for the whole app (the business's own account). Any server function reads it with `ctx.connections.get`, including for an anonymous visitor; only an admin connects, changes, or removes it.
* **connections:** `kind: "api_key"` stores key fields instead of an OAuth grant. `ctx.connections.setCredentials(name, fields)` stores them; for Stripe, Square, and Toast the provider checks the key first.
* **connections:** business providers `square`, `stripe` (Connect), `clover`, `calendly` (PKCE), and `mailchimp`. `get` returns `accountId` (the merchant or account id) and `metadata` (Mailchimp's `dc`).
* **connections:** hosted connections. With `PYLON_CONNECTIONS_TOKEN`, `/_pylon/connections` lets the hosting platform list, store, and remove app connections; with `PYLON_CONNECTIONS_BROKER_URL` and `PYLON_CONNECTIONS_BROKER_TOKEN`, refreshes go to the platform, so the app holds no client secret.
* **connections:** boot fails on an unknown `owner` or `kind`, `fields` on an OAuth connection, or a connection name declared twice. Existing `_Connection` tables gain the `accountId`, `metadata`, and `credentials` columns at boot.

* **auth:** `PYLON_AUTH_CODE_LENGTH` sets the digits in magic, email-verification, and phone codes, from 4 to 8 (default 6). An invalid value stops the server at boot. `/api/auth/magic/send`, `/api/auth/email/send-verification`, and `/api/auth/phone/send-code` return `codeLength`.
* **auth:** each email and phone number has a daily wrong-guess limit across codes: `10^length / 1000`, at least 10 (10 for 4 digits, 1,000 for 6). When it is reached, sends and verifies return `429 CODE_LOCKED` until the oldest wrong guess is 24 hours old. A correct code clears the count. The count is stored in `_pylon_code_failures` (SQLite or Postgres), so a restart does not reset it.
* **auth:** `PYLON_SMS_TEMPLATE_SIGN_IN_CODE` sets the sign-in SMS text, with `{{code}}` and `{{app_name}}`. The app name comes from `PYLON_APP_NAME`, then `PYLON_EMAIL_APP_NAME`. The default text names the app when one is set.

### Removed

* **cli:** `pylon init` is removed. `npm create @pylonsync/pylon@latest <name>` is the one way to make a project. `pylon init` prints that command and exits with a usage error. The quickstart uses the scaffolder.
* **create-pylon:** the `web`, `vite` and `mac` platforms and their template folders are removed, with `packages/ui` and the per-platform copies of `barebones`, `chat`, `todo` and `b2b`. No template could reach them: `--platforms` already applied only to `mobile` (`expo`) and `consumer` (`ios`, `expo`). A platform name other than `ios` or `expo` is an error for those two templates.

### Bug Fixes

* **server:** a page load no longer gets 503 `OVERLOADED` answers on a small machine. On one or two CPUs, 0.22.106 allowed one address 8 requests at once; a browser sends 30 to 40. Every machine now has 256 request slots, and one address holds at most 64. `PYLON_HTTP_INFLIGHT_MAX` and `PYLON_HTTP_PER_IP_MAX` still change both. The start log prints the limits in use.
* **auth:** with email verification required, an unverified user gets no more than a visitor from every route: pages, form routes, WebSocket, SSE, shards and all of `/api`, except the routes needed to verify the address.
* **auth:** expired verification tokens are deleted every 10 minutes, used or not. `POST /api/auth/password/reset/request` answers 400 `INVALID_EMAIL` for text that is not an email address.
* **auth:** an account can have 100 API keys. A key name can have 200 bytes and its scopes 4 KB.
* **runtime:** a filter with an empty `$in` list inside a server function matches no row on SQLite, as it does outside one. An unknown filter operator is refused with `INVALID_FILTER`.
* **sync:** a presence or topic frame from another room member carries only the room, event, topic and data, and the TypeScript, Swift and C# clients refuse one that claims to be a data change.
* **ssr:** client navigation and redirects follow only `http`, `https`, `mailto`, `tel` and `sms` links, and a redirect with control characters is refused.
* **encryption:** text that starts with `enc:` in an encrypted field is encrypted like any other text. It was stored as is, and could not be read again.
* **ssr:** a cached markdown page is never marked `public`.
* **runtime:** a page nested more than 256 levels deep has no markdown version. A shard socket takes frames of 1 MiB at most, and a WASM shard takes inputs of 64 KB at most. One IP address can use at most a quarter of the request slots.
* **studio:** the Studio sign-in page reads only the operator accounts, not every linked account of the app.
* **auth:** the connections a user made to other services are removed when the user is deleted and when their address is first proven.
* **auth:** deleting a User row through the batch, transaction or sync routes ends the user's sessions, keys and connections, as the entity route does.
* **auth:** a password change no longer overwrites a reset that finished first (409 `PASSWORD_CHANGED`), and a passkey registration no longer outlives the removal of the account's credentials.
* **auth:** turning TOTP off or replacing its secret has the login rate limit. SCIM stores an address in lower case, as sign-in looks it up. Starting a connection to another service needs a session, not an API key.
* **auth:** a tenant origin is trusted only as `https://<host>` on the default port, and a wallet sign-in message only for a plain host.
* **runtime:** the request log does not keep the token of an org invite link. With `PYLON_TRUST_PROXY_HOPS`, all `X-Forwarded-For` lines count as one list. The user export and purge routes use the entity set in `auth.user.entity`.
* **auth:** a passkey stays with the user who registered it (409 `PASSKEY_TAKEN`).
* **auth:** sign-up, phone codes, password changes and org invites have rate limits. An invite email shows the org name on one line, without links.
* **client:** the OAuth buttons of `<SignIn />` start at Pylon's start endpoint. `oauthStartUrl` is exported.
* **crdt:** a document update from another machine follows the read rules of the row. An update that builds on edits the server does not have answers 409 `CRDT_MISSING_EDITS`.
* **crdt:** the update rule of a document push reads through the push's own transaction on Postgres. It took a second database connection.
* **sync:** a reactive query that starts during an org switch runs in the new org.
* **services:** a new row with the id of a deleted row gets a new service instance. Until the old one is gone, `ctx.services.instance` throws `SERVICE_INSTANCE_DELETING`.
* **jobs:** job ids are random, and `ctx.scheduler.cancel` cannot cancel the runtime's own jobs.
* **studio:** `POST /admin/studio-ticket` accepts `PYLON_STUDIO_TOKEN` (32 characters or more), a key that a hosting platform holds to sign an app's owner in to Studio. The key opens no other route, and the environment of function code does not hold it. `pylon studio` answered 401 because Stack0 Cloud sent the read-only metrics token, which cannot open Studio.
* **auth:** with `PYLON_REQUIRE_EMAIL_VERIFICATION=1`, a user whose email is not verified cannot create an API key.
* **auth:** `DELETE /api/admin/users/<id>/purge` removes the user's API keys, passkeys, linked accounts and trusted devices too, and reports `api_keys_revoked`. Before, an API key of a purged user kept working.
* **router:** `GET /api/manifest` answers 404 outside dev mode unless the caller is an admin, as `GET /api/openapi.json` does. `PYLON_OPENAPI_PUBLIC=true` makes both public.
* **auth:** a JWT from `POST /api/auth/jwt` names its session (`sid`) and works on Pylon only while that session is live. The caller's role comes from the org membership, not from the JWT. A JWT cannot issue or manage credentials: those routes answer 403 `JWT_AUTH_FORBIDDEN`. `POST /api/auth/oauth/refresh/<provider>` and accepting an org invite need a session too, and refuse API keys. A JWT issued by an older version works until it expires; rotate `PYLON_JWT_SECRET` if you set a long lifetime.
* **auth:** a sign-out or revocation counts for requests on every server that shares the database, within 5 seconds at most. It closes the open connections of that session: the sync WebSocket, the SSE port, shard connections and function streams. Other servers do so at once with a cluster bus, and within 30 seconds without one. When the session store cannot be written, sign-out and org selection answer 503 `SESSION_STORE_FAILED`. A database outage closes no connection.
* **files:** on a public S3 bucket, only the user who uploaded a file can delete it. Pylon records the owner as a salted hash in `<key>.owner`. A file uploaded by an older version has no record, so only an unscoped admin or `ctx.files.delete` can delete it.
* **connections:** a connection must be finished in the browser that started it, or in one that is signed in as the user who did. Any other browser gets `CONNECTION_OTHER_BROWSER`. A connection that was started before the upgrade must be started again.
* **shards:** `POST /api/shards/<id>/input` sends an input only as the caller's own subscriber. A caller with no user and no ticket gets 401.
* **sync:** one push reads the change log at most once, after the policy check, and applies at most 10,000 changes. The rest are answered `pending`, which the clients keep queued and send again.
* **search:** each facet is counted once however often a query names it, and a SQLite search does not wait for writers.
* **functions:** `/health/deep` asks each function process whether it can answer. Before, a process whose functions all waited on the network for more than 125 to 250 ms was reported as wedged, and a call that timed out while it waited could end the process with its other calls. The probe takes up to 2 seconds for a process that does not answer.
* **sse:** a request to the SSE port that arrives in several packets keeps its token. Before, it could be read as anonymous.
* **auth:** the first sign-in that proves an address removes the credentials of an account registered with it before: password, TOTP, phone, wallet, sessions, API keys, passkeys, linked accounts, trusted devices, OIDC grants and pending email changes. Before, someone who registered another person's address kept access after that person signed in with a code, a magic link, a password reset, OAuth, org SSO or a trusted mint. A request that already carries a session of the user removes nothing. The User entity needs an `emailVerified` field.
* **auth:** `POST /api/auth/jwt` and the passkey registration, list and delete routes answer 403 `API_KEY_AUTH_FORBIDDEN` to an API key. Before, a scoped key could be exchanged for a JWT or a passkey with no scopes.
* **auth:** deleting a user, by the user or by an admin, deletes their passkeys, and passkey sign-in answers 401 when the account no longer exists. Before, a deleted user could sign in with a passkey.
* **auth:** SIWE accepts a message only for the app's own domains: `PYLON_PUBLIC_URL`, `PYLON_CANONICAL_HOST`, `PYLON_TRUSTED_HOSTS`, `PYLON_TRUSTED_ORIGINS` and platform domains, or `localhost` in dev mode. Before, it compared the domain with the request's `Host` header, which the caller chooses. An app that uses SIWE with none of these set must set `PYLON_PUBLIC_URL`.
* **auth:** only an owner can invite an owner to an org. Before, an admin could invite a second account as owner.
* **react:** a server render no longer starts the sync engine. Before, the first `db.useQuery` in a server render started one that ran until the process ended. Without a `baseUrl` it used `http://localhost:4321`, so each `pylon dev` on another port synced with the app on port 4321. The engine now starts by itself only where `window` exists (browsers and React Native). A Node or Bun script that needs live data must call `await db.sync.start()`.
* **files:** `GET /api/files/<id>` answers 503 `STORAGE_UNAVAILABLE` with `Retry-After: 5` when Stack0 cannot say who owns the file (it refused with 429, failed with a 5xx, or did not answer). Before, it answered 404 "File not found", so a client stopped asking for a file that exists. No bytes are served either way. A record that Stack0 says is missing, or that cannot be read, is still a 404. The same applies when Stack0 cannot make the download URL: before, that answered 500.
* **files:** on Stack0, Pylon keeps a file's owner for 10 minutes and its download URL for 30 minutes, so reading a file no longer asks Stack0 twice each time. Stack0 allows 200 requests a minute per key, and a page that showed 100 files used all of them. Deleting a file, or recording its owner, drops what Pylon kept for it.
* **runtime:** the request log and `/metrics` record the status of each frontend response. Before, every page, file and redirect that the frontend served was recorded as 200, so a page that called `notFound()` showed as 200 in Studio's Logs and a page that failed to render did not count as an error.
* **react:** `<Link>` keeps its prefetch and `seed` when a component passes it a ref, as a ui-sdk part does for the element in `render` (`<Button render={<Link href="/" />}>`). Before, the caller's ref replaced the one `<Link>` uses, and the link navigated without a prefetch.
* **sync:** a replication read of an entity with `sync: { where }` reads only the rows its scope can keep. The snapshot pull, the `sync: { limit }` walk and the reconcile fetch (`/api/entities/<E>/cursor?sync=1`) paged through every row of the table and dropped out-of-scope rows in memory: on Veritas, 264,282 page queries a day on an 85,000-row table, 39% of the database's time. The scope, with the caller's values filled in, now runs in the query on Postgres and SQLite (`exists(...)` becomes an `EXISTS` subquery); a part a store cannot run (on SQLite, time comparisons) keeps more rows, and every row is still checked as before, so the rows sent do not change.
* **sync:** on Postgres, the snapshot of an entity with `sync: { limit }` was empty. The Postgres store could not read newest first, and the runtime read that as no rows.
* **offline:** a deploy no longer breaks open pages of an app with `buildManifest({ offline })`. The service worker kept the build manifest from its install and served it cache first, so a page loaded from the new build got the old build's route files, which the deploy had removed: every click became a full page load until every tab was closed. The worker now fetches the manifest network first, and the client runtime does not use a manifest of another build. When a click finds that the server runs a newer build, or a route entry or `dynamic()` chunk fails to load after a deploy, the page moves once: it waits for pending writes, the waiting worker takes over, and the link opens in the new build. Offline, the page keeps its screen. A page that moved and is still on the old build does not move again for a minute. New `moveToLatestBuild()` in `@pylonsync/react`.
* **search:** adding a `search:` block to an entity that already has rows now indexes those rows. The runtime records the search config each index was built for (`_pylon_search_index_state`) and, on open, builds an index whose recorded config is missing or differs from the manifest: FTS rows and facet bitmaps on SQLite, the `tsvector` table on Postgres. A change to the `text`, `facets` or `sortable` list also rebuilds. The build indexes 1,000 rows per transaction and records its position, so writes continue during a build and a restart continues where it stopped. Up to 200,000 rows are indexed before the server starts; a larger table is indexed in the background, and until it finishes, search and `$search` on that entity return 503 `SEARCH_INDEX_BUILDING`. Progress is logged every 100,000 rows. Indexes from earlier versions have no record and are rebuilt once, which fixes facet counts that held only rows written after the block was added.
* **search:** a whole float facet value has one key: `3` and `3.0` are both `"3"`, for writes, filters and rebuilds. Before, a float column read back as `3.0` and was counted apart from the value written as `3`.
* **search:** `SearchQuery` accepts `pageSize`, the spelling in the `ctx.db.search` TypeScript types, as well as `page_size`. Before, `pageSize` was ignored and every page had 20 hits.
* **connections:** a callback whose path names a different connection than its state is refused.
* **auth:** `/api/auth/email/send-verification` now uses the `EMAIL_VERIFY` email template overrides, like the post-registration email.

## [0.8.0](https://github.com/pylonsync/pylon/compare/v0.7.0...v0.8.0) (2026-09-04)


### Features

* **cli:** native Windows support ([0c33719](https://github.com/pylonsync/pylon/commit/0c33719ea8dd5b49e78c46ad858436321bf5d9c3))
* **cli:** pylon upgrade works on Windows ([5edfae7](https://github.com/pylonsync/pylon/commit/5edfae7af8f999ded38a692c0b380e5842fc584b))
* **site:** bring pylonsync.com into this repo ([4224cf4](https://github.com/pylonsync/pylon/commit/4224cf4d1f454ce7a1944a68bb0ece458e959ae1))
* **ssr:** add a `pathname` page prop and deprecate `url` ([bf615ff](https://github.com/pylonsync/pylon/commit/bf615ffe85cb917520c624d81f8c54f736c784ab))


### Bug Fixes

* **cli:** add the win32 platform package to the lockfile ([4911420](https://github.com/pylonsync/pylon/commit/4911420fd011c24756812fc2d4e8f7597c13ad08))
* **cli:** declare the windows-sys feature the disk check needs ([06e8cd8](https://github.com/pylonsync/pylon/commit/06e8cd8abfa40956e93d3c038765a46657890320))
* **frontend:** read and write the fallback build dir from one list ([9dbf341](https://github.com/pylonsync/pylon/commit/9dbf3416c93436c1d57371e9476c5166eeb7ed97))
* **install:** install.ps1 exited 0 on failure ([4c5b56b](https://github.com/pylonsync/pylon/commit/4c5b56b7349cecbe76e4039bf9ff71b1837e76ed))
* **runtime:** dual-stack listeners refused every IPv4 client on Windows ([e2a5152](https://github.com/pylonsync/pylon/commit/e2a5152679f2afdf51eb4666d07833f8484eabf9))
* **runtime:** the HTTP and cache servers bound IPv6-only on Windows ([b8cfc10](https://github.com/pylonsync/pylon/commit/b8cfc1020d03c268c9b6aa194310871d02e9affa))
* **saml:** name libxml2's nested include dir on MSVC ([33fb02d](https://github.com/pylonsync/pylon/commit/33fb02d87166016d2438d326e990361b21607b56))
* **saml:** XmlSecKeyFormat assumed a u32 C enum ([bfd54bf](https://github.com/pylonsync/pylon/commit/bfd54bfa4f45d47b780209b7aa66ee26b8182e6c))
* **site:** point every retired usesmallware.com reference at Stack0 Cloud ([4103984](https://github.com/pylonsync/pylon/commit/4103984abef5caa375f8c7fe0bb700c6ffa2c49b))
* **site:** serve install.ps1, and stop the installers drifting ([ebbbd6a](https://github.com/pylonsync/pylon/commit/ebbbd6a2643858289834c28b70aaa8c9dbc4bb92))

## [0.7.0](https://github.com/pylonsync/pylon/compare/v0.6.1...v0.7.0) (2026-09-03)


### Features

* **auth:** mirror org memberships from a federated Pylon IdP ([1f473c3](https://github.com/pylonsync/pylon/commit/1f473c3e2470acb95a67d6f628ca47cc05c11915))
* **auth:** the OIDC IdP carries org memberships as an `orgs` claim ([3f2a46e](https://github.com/pylonsync/pylon/commit/3f2a46e9bb4fc86fc2345206e783c2ba06f3ab25))


### Bug Fixes

* **cli:** re-vendor the SDK source after the org federation config ([dffcc62](https://github.com/pylonsync/pylon/commit/dffcc628a6b2037020e843d8fbafb8a785ba1e2d))

## [0.6.0](https://github.com/pylonsync/pylon/compare/v0.5.7...v0.6.0) (2026-08-28)


### Features

* **relay:** serve the sync relay from relay.stack0.app ([9cf9dc2](https://github.com/pylonsync/pylon/commit/9cf9dc2f1a46400cdceea3deb97bb390816b6bc5))
* **ssr:** free-tier attribution badge on cloud apps ([1f94f8d](https://github.com/pylonsync/pylon/commit/1f94f8dc3e44cfcf838778cc4ba4da401b66ceac))


### Bug Fixes

* **cli:** follow the Stack0 Cloud rename in stored credentials ([bd6ea65](https://github.com/pylonsync/pylon/commit/bd6ea6509d3ffb67a81825566cde61c61f40a214))

## [0.5.1](https://github.com/pylonsync/pylon/compare/v0.5.0...v0.5.1) (2026-08-26)


### Bug Fixes

* **builder:** install the xmlsec libs the CLI links against ([6cc2d89](https://github.com/pylonsync/pylon/commit/6cc2d890ef9bd5c22ad849231b8b2286c479e564))
* **cli:** three messages that pointed somewhere wrong ([9256c8d](https://github.com/pylonsync/pylon/commit/9256c8dd5d84b435bc4657c8e09be0d777d5171c))
* **create-pylon:** Ctrl+D cancels; label the manifest handoff ([d2f61df](https://github.com/pylonsync/pylon/commit/d2f61df772e12dbe0b62530835e1e6c4d6d2757c))
* **policy:** a wrong-case entity name says which entity exists ([6c3be9a](https://github.com/pylonsync/pylon/commit/6c3be9ad7374282c487b3fa62d794863b9132524))
* **runtime:** routine startup lines log at INFO, not WARN ([b001f37](https://github.com/pylonsync/pylon/commit/b001f37763c69e47fb4541cab657387b4f040634))

## [0.5.0](https://github.com/pylonsync/pylon/compare/v0.4.29...v0.5.0) (2026-08-22)


### Features

* **runtime:** ship reliable horizontal scaling ([f9c9eec](https://github.com/pylonsync/pylon/commit/f9c9eec381e2bfa63778e3230de34f94ac18c02e))

## [0.4.0](https://github.com/pylonsync/pylon/compare/v0.3.385...v0.4.0) (2026-08-09)


### Features

* **auth:** support custom organization roles end-to-end ([84c9a5c](https://github.com/pylonsync/pylon/commit/84c9a5ca946ca6dad4581ab4842f9ab3fe155379))

## [0.3.96](https://github.com/pylonsync/pylon/compare/v0.3.95...v0.3.96) (2026-05-15)


### Bug Fixes

* **next/proxy:** `createPylonProxy({ matcher })` was load-bearing in name only — the matcher option was used to populate the returned `config.matcher` (which Next 16 extracts at build time) but the runtime function ignored it. Consumers who composed Pylon's proxy under a broader outer `config.matcher` (e.g. to also handle `/login` in their own logic) hit `ERR_TOO_MANY_REDIRECTS` when an anonymous user landed on `/login`: Pylon redirected `/login` → `/login?next=/login`, browser followed, same proxy ran, infinite loop.

  Fix has two parts:
  - **Self-loop guard:** Pylon's proxy never redirects to a path equal to its own `loginUrl`. Catches the immediate crash even when the matcher option is unused.
  - **Runtime matcher gate:** the `matcher` option is now consulted at request time. Requests whose path doesn't match the option fall through with `NextResponse.next()`, leaving them for the consumer's outer proxy logic. A minimal Next-style pattern compiler handles `:path*`, `:rest+`, single-segment `:slug`, and exact paths — the patterns Pylon's docs actually show. Anything more exotic falls through to the matcher's regex anchor and is treated as a literal.

  Surfaced by yapless's composed proxy that wanted to handle "signed-in user hits /login" itself.

## [0.3.95](https://github.com/pylonsync/pylon/compare/v0.3.94...v0.3.95) (2026-05-15)


### Bug Fixes

* **storage/postgres:** auto-migrate at boot was silently failing on Postgres deploys with field-level `unique: true` columns. The introspection query (`INTROSPECT_INDEXES_SQL`) returned constraint-backed indexes (the auto-generated `<table>_<col>_key` PG creates to back a `UNIQUE` column) alongside real indexes. The diff then saw them in the live schema but not in the manifest's (empty) index list and emitted `DROP INDEX User_email_key`, which PG refuses with `cannot drop index "User_email_key" because constraint User_email_key on table "User" requires it`. The error aborted the rest of the plan, so every subsequent `ADD COLUMN` / `CREATE INDEX` in the same migration silently skipped — looked like a successful boot, schema didn't actually update.

  Three-part fix:
  - `INTROSPECT_INDEXES_SQL` now joins `pg_constraint` and filters out indexes that back UNIQUE or PRIMARY KEY constraints. The diff stops seeing the auto-generated backing indexes entirely.
  - `RemoveIndex` emit emits `ALTER TABLE ... DROP CONSTRAINT IF EXISTS ... CASCADE` before `DROP INDEX IF EXISTS ...`. Defense-in-depth: if a constraint-backed index ever leaks past the new snapshot filter, the drop succeeds either way.
  - `apply_plan` no longer bails on the first statement failure. Logs an error per failing statement via `tracing::error!` and continues to the next; the first error is still returned so the caller's logs surface a failure signal, but subsequent statements get their chance to apply. Partial-apply is safe because Pylon's schema ops are expand-compatible — next boot's plan_from_live picks up whatever didn't land and retries.

  Real-world failure: pylon-cloud's control plane had been silently failing every migration since the User entity was created. The corsOriginOverride column addition surfaced it because that was the first new field anyone tried to use right after a deploy. Every prior migration that touched a Postgres deploy with a unique field was silently no-op'ing.

## [0.3.94](https://github.com/pylonsync/pylon/compare/v0.3.93...v0.3.94) (2026-05-15)


### Bug Fixes

* **runtime/oauth-state:** the Postgres and SQLite OAuth-state backends discarded errors on every `put` (the call was `let _ = c.execute(...)`). If the connection dropped, schema drifted, or a constraint failed, the state silently wasn't stored, the operator saw nothing in the logs, and every OAuth callback then 403'd with `OAUTH_INVALID_STATE`. Surfaced by pylon-cloud: 302 on `/login/google`, 403 on `/callback/google` 5 seconds later, same machine — state "stored" between the two never actually hit the DB.

  Fix:
  - Every `put` failure now logs `tracing::error!("[oauth-state] PG put failed — state will not be stored, callback will 403 with OAUTH_INVALID_STATE")` with the token prefix (8 chars, enough to correlate without leaking the full token) and the underlying error.
  - Every `take` failure path is similarly logged. `Ok(None)` (genuinely missing row) logs at warn.
  - `PostgresOAuthBackend::connect` now does a roundtrip probe (insert + delete a sentinel row) so a broken-but-not-yet-failed connection fails at boot, not on the next user's sign-in attempt.

  Same `let _ =` pattern existed across other backends; this release fixes OAuth state specifically because that's the one pylon-cloud hit. Other backends will follow as we audit them.

## [0.3.93](https://github.com/pylonsync/pylon/compare/v0.3.92...v0.3.93) (2026-05-15)


### Bug Fixes

* **runtime/auth:** the runtime previously fell back to in-process in-memory auth stores when a configured persistent backend (Postgres via `DATABASE_URL`, SQLite via `PYLON_SESSION_DB`) failed to connect at boot. The fallback logged a `warn!` and continued serving — but every auth flow on the server now lived in a per-process map that gets wiped on restart. On Pylon Cloud (single-machine, `auto_stop_machines=stop`), this produced a consistent `OAUTH_INVALID_STATE` failure: a user clicks "Sign in with Google", the machine stops while they auth at Google, the callback wakes a fresh machine with no state, the state token validates as missing.

  Fix: any explicitly-configured backend that fails to open now returns a boot error and pylon refuses to start. The previous fallback would silently degrade prod deploys; we'd rather crashloop with a clear message than serve auth requests against ephemeral state. Affects sessions, magic codes, OAuth state, account links, API keys, verification, audit, trusted devices, org SSO, SAML.

  Operator-visible: if you ever saw `[pylon] PG <thing> backend unavailable` warn lines in your logs, those connections were never working — pylon is now telling you immediately at boot rather than burying it in a warn nobody reads. Investigate the connection error before redeploying.

### Migration

If your pylon-cloud / self-hosted deploy was depending on the silent fallback (very rare; would only matter if Postgres / SQLite was unreachable and you didn't notice), pylon will now fail to boot. Fix the connection or remove `DATABASE_URL` / `PYLON_SESSION_DB` to opt into in-memory explicitly.

## [0.3.92](https://github.com/pylonsync/pylon/compare/v0.3.91...v0.3.92) (2026-05-14)


### Fixes

* **release:** v0.3.91's CI binary build failed with "cannot update the lock file because --locked was passed" — `release.sh` refreshed `bun.lock` but not `Cargo.lock`. Result: 10 of 11 npm packages shipped at 0.3.91, but `@pylonsync/cli` stayed at 0.3.90 because the prebuilt binary upload step was skipped. v0.3.92 re-runs the full release path with a fresh Cargo.lock so the CLI dispatcher catches up.
* **release.sh:** auto-refresh `Cargo.lock` via `cargo update -p pylon-cli --workspace` after the version bump, alongside the existing `bun.lock` refresh. Catches the exact failure mode that produced v0.3.91's missing CLI binary.

## [0.3.91](https://github.com/pylonsync/pylon/compare/v0.3.90...v0.3.91) (2026-05-13)


### Breaking

* **storage:** `POST /api/files/upload` (multipart proxy) **removed**. The old endpoint parsed the entire upload body in memory before forwarding to the storage backend — 30MB+ uploads OOM'd the multipart parser. Replaced with a 3-step direct-to-storage flow:

  1. `POST /api/files/init` → `{ uploadUrl, assetId, cdnUrl, expiresAt }`
  2. Client PUTs raw bytes to `uploadUrl` (S3 for Stack0, pylon's `/api/files/local-put/<id>` for local). Bytes never transit pylon for CDN-backed backends.
  3. `POST /api/files/confirm` with `{ assetId }` → `{ id, url, size }` and records ownership.

  The legacy endpoint returns `410 Gone` with a migration hint so old clients see a useful error instead of a 404.

* **storage:** `GET /api/files/<id>` now 302-redirects to the CDN URL for backends that have one (Stack0). Previously it proxied bytes through pylon's process even when a CDN URL was available — a 2x memory hit on every download. Local backend still streams from disk.

* **storage:** new `DELETE /api/files/<assetId>` endpoint. Owner-gated. Routes to the active backend's delete (Stack0's `DELETE /v1/cdn/assets/<id>` or local fs unlink). Pre-0.3.91 there was no way to delete a Stack0 asset from the framework.


### Migration

```ts
// Pre-0.3.91 (multipart proxy, removed):
const form = new FormData();
form.append("file", file);
await fetch("/api/files/upload", { method: "POST", body: form });

// 0.3.91+ (3-step direct-to-storage):
const init = await fetch("/api/files/init", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ filename: file.name, mimeType: file.type, size: file.size }),
}).then((r) => r.json());
await fetch(init.uploadUrl, { method: "PUT", body: file, headers: { "Content-Type": file.type } });
const stored = await fetch("/api/files/confirm", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({ assetId: init.assetId }),
}).then((r) => r.json());
```

Persist both `stored.url` (display) and `stored.id` (so you can `DELETE /api/files/<id>` later).


### Closes the Stack0 rollout

Final entry in the v0.3.87 → 0.3.91 Stack0-rollout sequence. v0.3.87 wired the provider, v0.3.88 added `/v1`, v0.3.89 added `projectSlug`, v0.3.90 fixed the confirm Content-Type, v0.3.91 reshapes the API so bytes never proxy through pylon. Yapless's 10MB+ Mac recording uploads now succeed end-to-end without touching pylon's memory.

## [0.3.90](https://github.com/pylonsync/pylon/compare/v0.3.89...v0.3.90) (2026-05-13)


### Bug Fixes

* **storage/stack0:** the upload confirm step (`POST /v1/cdn/upload/<id>/confirm`) used `ureq::Request::call()` which sends no body and no `Content-Type`. Stack0 requires `Content-Type: application/json` on the confirm endpoint and returns `415 Unsupported Media Type` otherwise — uploads got their bytes onto the CDN but the asset stayed half-confirmed and `store()` returned an error to the caller. Fixed by switching to `send_json(serde_json::json!({}))`, matching Stack0's SDK behaviour.


### Closes the Stack0 rollout

Fourth and last fix in the Stack0-rollout sequence: v0.3.87 routed uploads through the provider, v0.3.88 added `/v1` to the base URL, v0.3.89 added `projectSlug` to the init body, v0.3.90 sets `Content-Type` on the confirm step. End-to-end Stack0 uploads now succeed: response includes `"url": "https://cdn.stack0.dev/..."`.

## [0.3.89](https://github.com/pylonsync/pylon/compare/v0.3.88...v0.3.89) (2026-05-13)


### Bug Fixes

* **storage/stack0:** Stack0's `/v1/cdn/upload` requires a `projectSlug` field on the request body — pylon omitted it, so every upload was rejected with `400 Bad Request` (no useful error from Stack0 about what was missing). Adds `PYLON_STACK0_PROJECT_SLUG` env var, includes the value in the upload-init body, and validates the var at server boot.
* **storage/stack0:** Boot-time validation: `PYLON_FILES_PROVIDER=stack0` now refuses to start the server when `PYLON_STACK0_API_KEY` or `PYLON_STACK0_PROJECT_SLUG` is missing. The earlier silent fallback to local storage masked the misconfiguration until end users hit upload failures.


### Migration

Apps already on Stack0 must add `PYLON_STACK0_PROJECT_SLUG=<your-slug>` to their environment alongside the existing `PYLON_STACK0_API_KEY`. Pylon will refuse to boot otherwise.

Third in the v0.3.87 → 0.3.88 → 0.3.89 Stack0-rollout sequence. v0.3.87 routed uploads through the provider, v0.3.88 fixed the missing `/v1` prefix, v0.3.89 adds the required `projectSlug`. Voice clone / avatar uploads work end-to-end from this release.

## [0.3.81](https://github.com/pylonsync/pylon/compare/v0.3.80...v0.3.81) (2026-05-12)


### Features

* **feature-flags:** new `@pylonsync/feature-flags` package (at `packages/plugins/feature-flags/`) — local-eval flags with boolean + multivariate variants, percentage rollouts, 11 targeting predicate ops, JSON payloads per variant, deterministic FNV-1a bucketing. Framework has no equivalent.
* **webhooks:** new `@pylonsync/webhooks` package (at `packages/plugins/webhooks/`) — Svix-compatible outbound webhook delivery (HMAC-SHA256 signed, replay protection, secret-rotation overlap, exponential-backoff retries). Framework has no outbound delivery.


### Project structure

* New `packages/plugins/` subdirectory for optional TS extension packages. Keeps framework core (sdk, functions, sync), client bindings (react, next, swift), and CLI tooling visually separate from opt-in plugins. The `@pylonsync/stripe` package also moved here.


### Refactoring

* **plugin:** remove orphaned Rust plugin shells from `crates/plugin/src/builtin/`. Most were type-only sketches that never got wired into the runtime or SDK. The genuinely useful ones (cache, tenant_scope, rate_limit, ai_proxy, csrf, email SMTP, file_storage, net_guard, search) stay. The truly-dead ones get TS replacements only where the framework didn't already cover the use case — see Features above. Deletes 21 files, ~5000 LOC.


### Documentation

* **plugins:** new docs pages under `/plugins/*` for stripe, organizations, feature-flags, webhooks. Each page covers install, config, manifest fragment, wrapper-file pattern, env vars, lifecycle hooks, security notes. Overview restructured to split TS packages from runtime Rust hooks.


### Withdrawn (don't use these — they duplicated framework functionality)

* ~~`@pylonsync/api-keys`~~ — Framework already provides `/api/auth/api-keys` (mint/list/revoke + bearer-auth verification). Removed.
* ~~`@pylonsync/two-factor`~~ — Framework already provides `/api/auth/totp/*` (enroll/verify/disable + backup codes). Removed.
* ~~`@pylonsync/email`~~ — Framework already supports SendGrid/Resend/Stack0/webhook via `PYLON_EMAIL_PROVIDER` env + `ctx.email.send()`. Removed.
* ~~`@pylonsync/audit-log`~~ — Framework already provides `AuditAction`/`AuditEvent` + `/api/auth/audit{,/tenant}` routes. Removed.
* ~~`@pylonsync/organizations`~~ — Framework already provides Org/OrgMember/OrgInvite as manifest entities + `/api/auth/orgs/*` routes. The plugin's "permission system" was just a thin TS wrapper over the policy DSL's existing `auth.hasRole(...)`. The "teams" feature inside it had no current consumer and will come back as a focused `@pylonsync/teams` package when one materializes. Removed.

## [0.3.80](https://github.com/pylonsync/pylon/compare/v0.3.79...v0.3.80) (2026-05-11)


### Features

* **stripe:** new `@pylonsync/stripe` package — declarative billing for Pylon apps. Replaces the ~400 lines of per-app Stripe boilerplate (customer creation, checkout, billing portal, webhook signature + event routing, plan derivation, subscription state) with one config block: `stripe({ referenceType, plans, hooks })` returns a manifest fragment + handler factories. Auto-derives URL allowlist from `PYLON_PUBLIC_URL` (closes the "hardcoded yapless.com vs getyapless.com" bug class), wires the canonical `Subscription` entity with tenant-scoped policies, fires lifecycle hooks (`onSubscriptionActivate`/`Update`/`Cancel`, `onInvoice`, `onEvent`, `onCustomerCreate`), and ships idempotent webhook upsert via `_pylonStripeUpsertSubscription`. Built-in double-trial guard, RBAC via `authorizeReference` (default: org owners + admins, or self for `referenceType: 'user'`), constant-time signature verification with replay-window check + multi-secret rotation support. 13 tests cover signature verification + URL allowlist edge cases.

## [0.3.79](https://github.com/pylonsync/pylon/compare/v0.3.78...v0.3.79) (2026-05-11)


### Bug Fixes

* **auth/oauth:** `PYLON_OAUTH_<provider>_REDIRECT` now falls back to `{PYLON_PUBLIC_URL}/api/auth/callback/<provider>` before the old `http://localhost:3000/...` default. Every production deploy that set `PYLON_PUBLIC_URL` (the typical case — Pylon Cloud sets it automatically) but forgot the per-provider `_REDIRECT` env shipped Google with `redirect_uri=http://localhost:3000/...` and got `redirect_uri_mismatch` at the IdP. Localhost only kicks in now when neither env is set (local dev). Applies to all builtins (google/github/microsoft/apple/discord/etc.) AND generic OIDC providers (Auth0/Okta/Keycloak/etc.).

## [0.3.78](https://github.com/pylonsync/pylon/compare/v0.3.77...v0.3.78) (2026-05-11)


### Features

* **runtime/logger:** Optional Tinybird request-log shipper. When `PYLON_TINYBIRD_TOKEN` + `PYLON_PROJECT_ID` are set in env, every completed HTTP request emits one NDJSON row to a configured Tinybird datasource (defaults to `request_log`). Disabled at runtime if either env is unset — zero cost for standalone deployments. Designed for Pylon Cloud's per-project Logs page: cloud sets the envs on each customer Fly machine at provision time, the shipper batches up to 100 events / 2s and POSTs to `{host}/v0/events?name=request_log`. Bounded `mpsc::sync_channel` (capacity 2048) drops on backpressure rather than blocking the request hot path. Optional envs: `PYLON_TINYBIRD_HOST` (defaults to `https://api.tinybird.co`), `PYLON_DEPLOYMENT_ID`, `PYLON_REGION` (falls back to `FLY_REGION`), `PYLON_TINYBIRD_DATASOURCE` (defaults to `request_log`).

## [0.3.77](https://github.com/pylonsync/pylon/compare/v0.3.76...v0.3.77) (2026-05-11)


### Bug Fixes

* **runtime/jobs:** `JobQueue::restore_from` now also re-populates the in-memory dead-letter queue from disk on startup, not just pending/running/retrying. Dead-letter rows were always persisted by `try_enqueue_job` → `JobStore::save` (the SQLite table has them with `status='dead'`), but `restore_from` skipped them, so `/api/jobs/dead` returned `[]` after every restart even though the rows were still on disk. Operators lost visibility into failed jobs at the exact moment they most needed it (right after a deploy that may have caused the failures). Fix re-pushes dead rows into the in-memory VecDeque in chronological order and threads them into the next-id calculation so a restored `job_999` doesn't get clobbered by a fresh enqueue. Regression test covers the round-trip.

## [0.3.76](https://github.com/pylonsync/pylon/compare/v0.3.75...v0.3.76) (2026-05-11)


### Bug Fixes

* **runtime/scheduler:** P0 — `ctx.scheduler.runAfter` / `runAt` now propagates the scheduling caller's identity (user_id, is_admin, tenant_id) to the dispatched job instead of running every scheduled callback with anonymous auth. Apps whose internal mutations reject anonymous direct callers (a common defense against HTTP smuggling) silently failed every scheduled handler — pylon-cloud's `provisionMachine` hit this on first cloud-side create, dead-lettering after 3 retries on `UNAUTHENTICATED`. New `JobAuth` field on `Job` carries the identity through the in-memory queue + the SQLite job store (schema migrated on open; existing rows deserialize as `auth = None` → anonymous, matching pre-fix behavior). Framework cron jobs (`pylon.cache.cleanup`, `pylon.rooms.cleanup`) and dead-letter retries keep the anonymous default. The schedule-time smuggle gate (added in 0.3.73) already enforces chain-of-custody — only admin/internal callers can enqueue internal:true targets — so admin-scheduled jobs running as admin is consistent, not a new escalation surface. Two regression tests cover the round-trip + the back-compat anonymous default.

## [0.3.75](https://github.com/pylonsync/pylon/compare/v0.3.74...v0.3.75) (2026-05-11)


### Features

* **sdk:** `auth({ org: { entity, memberEntity, inviteEntity, disabled } })` config now flows through the TS SDK to the manifest. Rust side accepted it in v0.3.74 but the SDK helper hadn't been updated — apps had to hand-write the snake_case JSON. Now `auth({ org: { disabled: true } })` reads cleanly in TS for apps that want to keep their own org flow without the framework's routes adding parallel write paths. Same camelCase → snake_case translation pattern as the rest of `auth({...})`.

## [0.3.74](https://github.com/pylonsync/pylon/compare/v0.3.73...v0.3.74) (2026-05-11)


### Breaking changes

* **auth/org:** Org / OrgMember / OrgInvite are now **manifest entities** instead of hardcoded Rust structs. Apps that use the framework's `/api/auth/orgs/*` surface must declare `Org`, `OrgMember`, and `OrgInvite` entities in their schema with the required fields (see docs). The previous SQLite + Postgres `OrgBackend` impls are deleted — org / member / invite data now flows through the same DataStore as every other entity. **Migration**: pylon-cloud and other apps with their own `Organization` / `OrgMember` entities point the framework at their names via `auth.org.{ entity, member_entity, invite_entity }` in the manifest. Apps that want to keep custom flow can set `auth.org.disabled = true` and the framework's routes return 501. No data migration tool ships — if you have org data in the old SQLite/PG tables, write a one-time copy into your new entities before upgrading.


### Features

* **auth/org:** Apps customize the Org / OrgMember / OrgInvite schema freely. Add `logo`, `industry`, `billingEmail`, `plan`, `title`, `department`, anything else — the framework reads only the required fields it manages and leaves the rest alone. Same `/api/auth/orgs/*` HTTP surface; the underlying schema is now app-owned.

## [0.3.73](https://github.com/pylonsync/pylon/compare/v0.3.72...v0.3.73) (2026-05-10)


### Bug Fixes

* **router,plugin:** P1 — `POST /api/crdt/<entity>/<row>` now (a) requires the materialized row to exist before merging the LoroDoc patch (returns 404 `ROW_NOT_FOUND` instead of accumulating CRDT sidecar state for phantom rows) and (b) runs the plugin chain's `before_update` / `after_update` hooks so TenantScopePlugin / audit_log / validation observe the write. The v0.3.70 `HookEnforcingDataStore` fix wrapped `ctx.db.update` but not this binary CRDT path, leaving relation mutations and audit trails to silently skip the chain. Caught in the 2026-05-10 codex pass-3 audit.
* **auth,runtime:** P3 — WS handshake now uses the same bearer-resolution chain HTTP does (admin token / API key / JWT / session). New shared helper `pylon_auth::resolve_bearer_token`. New `pylon_runtime::ws::WsAuth` bundle carries the four pieces (sessions, API-key store, admin token, JWT secret + issuer) through the WS upgrade. Before this fix the WS subprotocol auth resolved ONLY session tokens — admin tokens / API keys / JWT bearers that worked over HTTP silently failed over WS, and revocation / admin-promotion semantics diverged. Five regression tests on the shared resolver cover admin / wrong-admin / bad-API-key / none / JWT-misconfigured paths. Caught in the 2026-05-10 codex pass-3 audit.

## [0.3.72](https://github.com/pylonsync/pylon/compare/v0.3.71...v0.3.72) (2026-05-10)


### Bug Fixes

* **runtime,policy:** P0 — WS + SSE change-event broadcasts now run a per-client tenant filter. Each connected client's `AuthContext` is captured at registration time and stored on the shard's client entry; before the shard worker forwards a change event, it calls `policy.check_entity_read(entity, &client.auth, &row)` and skips clients that fail. Without this filter every connected client received every change event from every tenant — a cross-tenant data leak via subscription. New types `ws::WsClient` (carries auth) + `ws::BroadcastJob::Change` / `BroadcastJob::Plain` enum + `sse::SseClient` (carries auth) + `sse::SseJob`. Both hubs now require an `Arc<PolicyEngine>` at construction. `WsHub::new(policy)` and `SseHub::new(policy)` are breaking-API in their signatures (no in-tree callers outside the runtime + benches; bench/test sites updated). Caught in the 2026-05-10 codex pass-3 audit.
* **runtime:** P0 (cont.) — dedicated SSE port now authenticates incoming connections by parsing the initial HTTP request for `Authorization: Bearer`, the framework session cookie (`PYLON_COOKIE_NAME` / default `pylon_session`), or `?token=` query param. Resolves through the existing `SessionStore`. Rejects unauthenticated callers with `401 AUTH_REQUIRED` outside dev mode unless the operator opts in via `PYLON_SSE_PORT_ACKNOWLEDGE_UNAUTH=1`. Browsers using `EventSource` carry the session cookie automatically on same-origin; native clients use bearer or `?token=`.
* **functions:** P1 — `ctx.scheduler.runAfter / runAt` now refuses to enqueue an `internal:true` target when the calling function is itself public (non-internal) AND the caller's auth is non-admin. Without this gate any public action that exposed scheduler parameters became an internal-fn smuggling proxy: a non-admin caller could `runAfter(0, "rollupUsage", {...})` to run an internal cron with arbitrary args, and the dispatched job would execute under anonymous auth context. New `ScheduleCallerInfo { caller_internal, caller_is_admin }` flows through the schedule hook. `FnRunner::call_with_caller_internal` exposes the propagation; `FnOpsImpl::call` wires `def.internal` at every top-level + nested mutation path. Internal cron self-perpetuation (`internal -> internal scheduling`) and admin contexts continue to work. Caught in the 2026-05-10 codex pass-3 audit.

### Deferred to 0.3.73

* **router (P1):** `/api/crdt/<entity>/<row>` binary CRDT update path bypasses plugin hooks and doesn't verify row tenant before merging the LoroDoc patch. Real gap but requires a logged-in caller crafting binary CRDT update messages with another tenant's row id.
* **runtime (P3):** WS bearer-subprotocol auth resolves only session tokens, while HTTP bearer additionally accepts admin tokens / API keys / JWT. Revocation + admin-promotion semantics diverge. Needs a shared resolver across the WS upgrade + HTTP routes.

## [0.3.71](https://github.com/pylonsync/pylon/compare/v0.3.70...v0.3.71) (2026-05-10)


### Bug Fixes

* **runtime,plugin:** P2 — `HookEnforcingDataStore.link/unlink` now runs the plugin chain (TenantScopePlugin, audit_log, validation) instead of forwarding straight to the inner store. Previously a TS-mutation `ctx.db.link("Doc", id, "tenantOwner", "other-tenant")` skipped the chain entirely, undoing v0.3.70's "every TS mutation path" claim for relation mutations. SQLite `TxStore.link/unlink` also now records sync change events so subscribers see relation flips, matching the Postgres path. Caught in the 2026-05-10 codex pass-3 audit.
* **router:** P2 — `/api/ai/stream` now per-user rate limited (default 30/hour, configurable via `PYLON_AI_RATE_LIMIT_MAX` / `PYLON_AI_RATE_LIMIT_WINDOW`) and refuses client model overrides unless the operator opts in via `PYLON_AI_MODELS_ALLOWED` (comma-separated allowlist). Without these gates a logged-in user could request the most expensive model the provider key supports and burn shared spend. Admins skip both gates so internal tooling isn't blocked. Caught in the 2026-05-10 codex pass-3 audit.
* **router:** P3 — `GET /api/openapi.json` now requires admin/dev-mode. The full spec includes batch/transact + entity surface, useful reconnaissance for attackers probing app shape. Public clients use the typed SDK and don't need it. Returns 404 outside dev for non-admin callers (rather than 403, to avoid confirming the route exists). Caught in the 2026-05-10 codex pass-3 audit.
* **runtime:** P0 partial mitigation — the dedicated SSE port (port+2) currently broadcasts every change event to every connected client with no auth and no per-client tenant filter. Pylon Cloud does NOT expose this port, so the cloud surface is unaffected, but self-hosted deploys that bind it on a public interface leak cross-tenant row data. Stop-gap added: loud boot-time warning, plus `PYLON_SSE_PORT_DISABLE=1` kill switch for deploys that don't need the SSE fallback transport. Full per-client tenant filter + cookie/bearer auth gate ships in v0.3.72. Caught in the 2026-05-10 codex pass-3 audit.

## [0.3.70](https://github.com/pylonsync/pylon/compare/v0.3.69...v0.3.70) (2026-05-10)


### Bug Fixes

* **runtime,plugin:** P1 — `ctx.db.insert/update/delete` from a TS function handler now fires the same plugin chain (TenantScopePlugin, validation, audit_log, webhooks, ...) as the entity-API path. Previously TS-mutation writes bypassed the chain entirely, so a non-admin caller could pass `{tenantId: "other"}` directly through `ctx.db.insert("Doc", {...})` and plant rows in another tenant's space, even though TenantScopePlugin's `before_insert` was correctly rejecting the same payload on `POST /api/entities/Doc`. New `HookEnforcingDataStore` wrapper installed across both SQLite (`TxStore`) and Postgres (`PgBufferedTxStore`) mutation paths, plus the two nested-mutation paths (`action -> ctx.runMutation`). Three regression tests prove the gate fires: cross-tenant insert rejected, same-tenant insert stamped, admin override allowed. Caught in the 2026-05-10 codex pass-2 audit.
* **runtime:** P2 — SSE fast path `/api/fn/:name` for `Accept: text/event-stream` callers now returns `404 FN_NOT_FOUND` for internal-and-non-admin requests (matching the router's non-streaming path) instead of `403 FN_INTERNAL`, which leaked which functions exist by name. Also switched anonymous rate-limit identity from a global `"anon"` bucket to the per-peer-IP key the router uses, so one bad actor can't lock everyone else out of the SSE endpoint. Caught in the 2026-05-10 codex pass-2 audit.
* **release:** regenerate `bun.lock` so workspace versions track the published package.json versions. Stale lockfile entries from 0.3.63 caused `bun publish` to rewrite `workspace:*` deps to `0.3.63` instead of the current version — `@pylonsync/react@0.3.64` through `@pylonsync/react@0.3.69` all shipped with frozen `@pylonsync/sdk: 0.3.63` + `@pylonsync/sync: 0.3.63` nested deps. Apps that pulled `@pylonsync/react` at any of those versions got the SDK at 0.3.63 nested under react, missing every SDK fix from 0.3.64 forward (Files API owner gate, PYLON_SECRET fail-loud, advisoryLock primitive). The 0.3.70 publish ships react/next/react-native with correctly-rewritten 0.3.70 internal deps. Caught in the 2026-05-10 codex pass-2 audit.

## [0.3.69](https://github.com/pylonsync/pylon/compare/v0.3.68...v0.3.69) (2026-05-10)


### Features

* **functions:** new `ctx.db.advisoryLock(key: string): Promise<void>` primitive for closing TOCTOU windows on quota / uniqueness checks. Backed by `pg_advisory_xact_lock` on Postgres (held until the mutation tx commits or rolls back); noop on SQLite where writers are already serialized at the connection level. Application code can write `await ctx.db.advisoryLock(\`org_count:\${userId}\`); /* count + insert */` and trust that two concurrent mutations on the same key serialize without manual transaction-isolation tuning. Wired through DataStore trait → PgTxStore → PgBufferedTxStore → DbOp protocol → TS DbWriter interface. Three regression tests on the key-pair hash (deterministic, distinct keys hash differently, empty key doesn't panic). Caught in the 2026-05-09 codex security audit.

## [0.3.68](https://github.com/pylonsync/pylon/compare/v0.3.67...v0.3.68) (2026-05-09)


### Bug Fixes

* **router,storage:** P1 — `GET /api/files/:id` now requires the requester to be the file's owner (or `is_admin`). Previously any authenticated identity could fetch any file by id; file IDs are timestamp-based so they're enumerable. New uploads stamp a `FileOwner { user_id, tenant_id }` sidecar at upload time; the router's GET handler returns 404 for non-owner / non-admin reads (404 not 403, to avoid leaking which IDs exist in another user's space). Files predating this change have no sidecar and remain readable as a one-release transition (logged as legacy on every read). Stack0 backend opts out via `requires_owner_check() = false` since CDN-level auth handles access there. New regression tests: `rejects_other_users_file_id`, `allows_owner_and_admin`, `legacy_file_with_no_owner_is_readable` in `pylon-runtime`, plus `local_owner_round_trip` and `local_owner_rejects_traversal` in `pylon-storage`.
* **auth:** P2 — `seal_secret` no longer silently downgrades to `plain:` envelopes when `PYLON_SECRET` (or the legacy `PYLON_SSO_ENCRYPTION_KEY` alias) is set but unparseable. The previous `sso_encryption_key()` returned `None` for both "unset" and "set-but-malformed" — operators believed encryption was on while their values were persisted in cleartext. The new public `resolve_sso_encryption_key() -> Result<Option<[u8; 32]>, String>` distinguishes the two cases; `seal_secret` / `unseal_secret` propagate the parse error; the runtime panics at boot if PYLON_SECRET is set but invalid (refuses to start with a misconfigured key). Six regression tests added covering unset, empty, malformed, valid hex round-trip, legacy-alias errors, and PYLON_SECRET-takes-precedence ordering.

## [0.3.67](https://github.com/pylonsync/pylon/compare/v0.3.66...v0.3.67) (2026-05-09)


### Bug Fixes

* **auth:** P0 — `auth.user.adminField` and `PYLON_ADMIN_EMAILS` no longer promote API-key contexts to `is_admin`. A leaked or scoped `pk.*` token for an admin-allowlisted user previously escalated to full admin on every privileged route. Caught in the 2026-05-09 codex security audit.
* **auth:** P0 — `POST /api/auth/native-session` rejects API-key-authed callers (403 `API_KEY_AUTH_FORBIDDEN`). The endpoint mints a real SessionStore entry that bypasses session-only routes; allowing API-key auth to mint sessions was a privilege-escalation path. Regression test added.
* **runtime:** P1 — streaming `/api/fn/:name` (SSE fast path) now enforces `def.internal && !is_admin` like the non-streaming router path. The fast path previously bypassed the gate, letting any caller invoke an internal function by setting `Accept: text/event-stream`.
* **plugin:** P1 — `TenantScopePlugin` now overrides `before_insert` (was a no-op default) so registering the plugin actually stamps + validates `tenantId` on every insert. Non-admin callers can no longer override the tenant id to plant rows in another tenant's space; admin contexts retain explicit-override capability for migration tooling. Two regression tests added.


### Features

* **auth:** `POST /api/auth/native-session` for desktop / native-app handoff. Cookie-session-gated; mints a real SessionStore token that works on both HTTP `Authorization: Bearer <token>` AND the WebSocket `bearer.<token>` subprotocol. Closes the gap where JWTs from `/api/auth/jwt` passed HTTP but the SyncEngine's WS reconnect-looped with `unauthorized: bearer token required`. No admin token needed — the cookie itself proves identity, and we mint a session for the same user only (no privilege escalation). New canonical endpoint for the `/auth/desktop` redirect pattern.
* **docs:** add `docs/auth/sessions.md` covering when to use `/api/auth/native-session` vs `/api/auth/jwt`, the desktop-handoff flow, and SDK guidance.

## [0.3.65](https://github.com/pylonsync/pylon/compare/v0.3.64...v0.3.65) (2026-05-09)


### Features

* **auth:** rename `PYLON_SSO_ENCRYPTION_KEY` → `PYLON_SECRET`. Matches the `<framework>_SECRET` convention used by better-auth, NextAuth, Auth.js. The old name remains a legacy alias — existing deployments don't need to update env vars to upgrade. Boot-time warning + doc references now use the new name.

## [0.3.64](https://github.com/pylonsync/pylon/compare/v0.3.63...v0.3.64) (2026-05-09)


### Features

* **auth:** PYLON_ADMIN_EMAILS env-var allowlist for declarative admin promotion. Comma-separated list of verified email addresses; matched users get auth.is_admin lifted on every request. When `auth.user.adminField` is configured, the User row's flag is persisted on first match so removing the email from the env doesn't demote — revoke explicitly.


### Bug Fixes

* **storage:** plan_from_snapshot now detects index shape drift (columns / unique / partial-WHERE predicate) and emits RemoveIndex + AddIndex to recreate. Auto-heals indexes created by older Pylon binaries that silently dropped a WHERE clause.
* **storage:** plan_from_snapshot now drops indexes that were removed from the manifest. The previous version only iterated over manifest indexes, so dropping an index from schema left it in the DB forever.
* **storage:** Postgres RemoveIndex SQL now correctly prefixes index names with `<entity>_` to match AddIndex's namespace. Previously emitted bare logical names that no-op'd against the prefixed DB names.
* **storage:** SQLite gains a RemoveIndex handler (was previously rejected as `SQLITE_OP_UNSUPPORTED`).
* **runtime:** WS / SSE / RESP / shard-WS / cache-server bind sites now use dual-stack `[::]:port` with v4 fallback. Fixes macOS clients connecting to `localhost` over IPv6 (`::1`) hitting connection-refused on v4-only listeners.

## [0.2.0](https://github.com/pylonsync/pylon/compare/v0.1.0...v0.2.0) (2026-04-24)


### Features

* **cli:** add 'pylon start' — production server command ([a39483e](https://github.com/pylonsync/pylon/commit/a39483e1e8dc7bd96fecd9ff8417cc0f7384e24b))
* **cli:** auto-restart pylon dev on functions/ changes via self-exec ([0247568](https://github.com/pylonsync/pylon/commit/024756853e7660df4bcbee0364bb390e72644fb2))


### Bug Fixes

* **docker:** broken [@pylonsync](https://github.com/pylonsync) symlinks + stale [@pylon](https://github.com/pylon) runtime lookup ([21644f5](https://github.com/pylonsync/pylon/commit/21644f5da25bfae03dcaec3669f5af15637b1767))
* **fly:** drop PYLON_DEV_MODE=false override that fought the Dockerfile default ([6ad04ea](https://github.com/pylonsync/pylon/commit/6ad04ea3bcdf1a2befa484da3faa3bf94ab90b32))
* remove pre-rebrand APIs (AgentDBProvider, @pylon/*, v.money, shard(), etc.) from marketing site; fix pylon-plugin api_keys stale prefix-length test ([7cd4d45](https://github.com/pylonsync/pylon/commit/7cd4d458d43391ea8e63b2863dff5e54f34bdf28))
* **studio:** derive base URL from request Host/X-Forwarded-Proto instead of hardcoded localhost ([704559c](https://github.com/pylonsync/pylon/commit/704559c7506733523083d6e780da306b36738513))
