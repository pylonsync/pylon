#nullable enable
using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace Pylon
{
    /// <summary>Settings for the live-query engine, set with <see cref="PylonClientOptions.Live"/>.</summary>
    public sealed class LiveOptions
    {
        /// <summary>The live socket URL. Default: <c>/api/sync/ws</c> on the base URL.</summary>
        public Uri? WsUrl { get; set; }

        /// <summary>
        /// Connect through the sync relay: before each connect, get a signed target from
        /// <c>GET /api/sync/relay-token</c>. For apps whose server has a relay configured.
        /// </summary>
        public bool UseRelay { get; set; }

        public TimeSpan PingInterval { get; set; } = TimeSpan.FromSeconds(25);
        public TimeSpan ReconnectBaseDelay { get; set; } = TimeSpan.FromMilliseconds(500);
        public TimeSpan ReconnectMaxDelay { get; set; } = TimeSpan.FromSeconds(30);
    }

    /// <summary>
    /// The engine behind <see cref="LiveQuery"/>: an in-memory replica of the
    /// rows the caller may read, kept current from <c>/api/sync/pull</c> and
    /// the live socket. The same rules as the TypeScript and Swift engines:
    /// <list type="bullet">
    /// <item>a pull pages through the snapshot and the change log; live frames that arrive meanwhile wait and then apply against the new cursor;</item>
    /// <item>a change applies only above the cursor, and a delete or a revocation fences older inserts and updates of its row;</item>
    /// <item>410 RESYNC_REQUIRED starts the replica over once, then backs off;</item>
    /// <item>after a reconnect it pulls from the cursor, then removes rows the server no longer returns (a revocation sent while disconnected).</item>
    /// </list>
    /// </summary>
    internal sealed class LiveSync : IDisposable
    {
        readonly PylonClient _client;
        readonly LiveOptions _options;
        readonly object _gate = new object();
        readonly Dictionary<string, Dictionary<string, PylonValue>> _tables =
            new Dictionary<string, Dictionary<string, PylonValue>>(StringComparer.Ordinal);
        readonly Dictionary<string, ulong> _tombstones = new Dictionary<string, ulong>(StringComparer.Ordinal);
        readonly List<LiveQuery> _queries = new List<LiveQuery>();
        readonly SemaphoreSlim _pullLock = new SemaphoreSlim(1, 1);
        readonly Random _random = new Random();

        ulong _cursor;
        long _revision;
        /// <summary>Bumped by every session change; a socket connected under an older one is dropped.</summary>
        int _session;
        bool _synced;
        int _epoch;
        int _consecutive410;
        List<PylonValue>? _hold;
        string? _syncToken;
        bool _tokenObserved;
        CancellationTokenSource? _run;
        /// <summary>Cancelled when the current socket's connection ends.</summary>
        CancellationTokenSource? _connection;
        IPylonSocket? _socket;
        int _connects;

        public LiveSync(PylonClient client, LiveOptions options)
        {
            _client = client;
            _options = options;
        }

        internal ulong Cursor
        {
            get { lock (_gate) return _cursor; }
        }

        internal bool HasRow(string entity, string id)
        {
            lock (_gate) return _tables.TryGetValue(entity, out var t) && t.ContainsKey(id);
        }

        internal PylonValue? Row(string entity, string id)
        {
            lock (_gate) return _tables.TryGetValue(entity, out var t) && t.TryGetValue(id, out var r) ? r : null;
        }

        internal int Count(string entity)
        {
            lock (_gate) return _tables.TryGetValue(entity, out var t) ? t.Count : 0;
        }

        internal bool Connected
        {
            get { lock (_gate) return _socket?.IsOpen == true; }
        }

        /// <summary>
        /// The client's token changed (sign-in, sign-out, refresh to another
        /// identity). The visible set may differ: start over, and reconnect so
        /// the socket carries the new token.
        /// </summary>
        internal void OnTokenChanged()
        {
            IPylonSocket? socket;
            lock (_gate)
            {
                if (_run == null) return;
                if (string.Equals(_client.Token, _syncToken, StringComparison.Ordinal)) return;
                ResetLocked();
                // The reconnect carries this token, and the next pull must not reset again.
                _syncToken = _client.Token;
                _session++;
                socket = _socket;
            }
            NotifyAll();
            try
            {
                socket?.Abort();
            }
            catch (Exception)
            {
                // Already closed.
            }
        }

        /// <summary>Drop the live socket without a close frame, as a lost network does.</summary>
        internal void DropSocketForTest()
        {
            IPylonSocket? s;
            lock (_gate) s = _socket;
            try
            {
                s?.Abort();
            }
            catch (Exception)
            {
                // Already closed.
            }
        }

        // ---- queries ----

        public LiveQuery Add(string entity, LiveQueryOptions options)
        {
            var q = new LiveQuery(this, entity, options);
            bool start;
            lock (_gate)
            {
                _queries.Add(q);
                start = _run == null;
                if (start) _run = new CancellationTokenSource();
            }
            if (start)
            {
                var ct = _run!.Token;
                _ = SocketFactory.Run(() => RunAsync(ct));
            }
            else
            {
                Notify(new HashSet<string> { entity });
            }
            return q;
        }

        /// <summary>Add a query without starting the socket loop (tests drive the pull and frames).</summary>
        internal LiveQuery Attach(string entity, LiveQueryOptions options)
        {
            var q = new LiveQuery(this, entity, options);
            lock (_gate) _queries.Add(q);
            return q;
        }

        public void Remove(LiveQuery q)
        {
            CancellationTokenSource? stop = null;
            lock (_gate)
            {
                if (!_queries.Remove(q) || _queries.Count > 0) return;
                stop = _run;
                _run = null;
            }
            Stop(stop);
        }

        void Stop(CancellationTokenSource? run)
        {
            IPylonSocket? socket;
            lock (_gate)
            {
                socket = _socket;
                _socket = null;
                ResetLocked();
            }
            run?.Cancel();
            try
            {
                socket?.Abort();
            }
            catch (Exception)
            {
                // Already closed.
            }
        }

        public void Dispose()
        {
            CancellationTokenSource? run;
            lock (_gate)
            {
                _queries.Clear();
                run = _run;
                _run = null;
            }
            Stop(run);
        }

        // ---- the connection loop ----

        async Task RunAsync(CancellationToken ct)
        {
            var attempts = 0;
            while (!ct.IsCancellationRequested)
            {
                var opened = false;
                try
                {
                    int session;
                    lock (_gate) session = _session;
                    var (url, credential) = await TargetAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    using var socket = SocketFactory.Create(64 * 1024 * 1024);
                    var protocols = new List<string>();
                    if (!string.IsNullOrEmpty(credential)) protocols.Add("bearer." + Uri.EscapeDataString(credential));
                    await socket.ConnectAsync(url, new Dictionary<string, string>(), protocols, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    opened = true;
                    lock (_gate)
                    {
                        // The session changed while this socket connected: it carries
                        // the old token. Drop it and connect again at once.
                        if (session != _session)
                        {
                            socket.Abort();
                            socket.Dispose();
                            continue;
                        }
                        _socket = socket;
                        // Hold live frames from the first one: until the catch-up
                        // pull lands, a frame must not move the cursor past rows
                        // the pull has not delivered.
                        _hold ??= new List<PylonValue>();
                    }
                    var reconnect = Interlocked.Increment(ref _connects) > 1;
                    using var connection = CancellationTokenSource.CreateLinkedTokenSource(ct);
                    try
                    {
                        lock (_gate) _connection = connection;
                        _ = PingAsync(socket, connection.Token);
                        // Changes broadcast between the last pull and this open are
                        // in the log: pull them. After a reconnect, also drop rows the
                        // server stopped returning (a revocation sent while away).
                        _ = SocketFactory.Run(() => CatchUpAsync(reconnect, connection.Token));
                        await ReceiveAsync(socket, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    }
                    finally
                    {
                        // Every exit stops this connection's ping and catch-up tasks.
                        connection.Cancel();
                        lock (_gate)
                        {
                            if (ReferenceEquals(_connection, connection)) _connection = null;
                        }
                    }
                    lock (_gate)
                    {
                        if (ReferenceEquals(_socket, socket)) _socket = null;
                    }
                    socket.Dispose();
                }
                catch (OperationCanceledException) when (ct.IsCancellationRequested)
                {
                    return;
                }
                catch (Exception e)
                {
                    _client.Dispatcher.Post(() => _client.RaiseLiveError(e));
                }
                if (ct.IsCancellationRequested) return;
                attempts = opened ? 1 : attempts + 1;
                var max = Math.Min(_options.ReconnectMaxDelay.TotalMilliseconds,
                    _options.ReconnectBaseDelay.TotalMilliseconds * Math.Pow(2, Math.Min(attempts - 1, 20)));
                try
                {
                    await SocketFactory.Delay(TimeSpan.FromMilliseconds(_random.NextDouble() * max), ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                }
                catch (OperationCanceledException)
                {
                    return;
                }
                // Catch up before the next connect attempt.
                await PullSafeAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
            }
        }

        /// <summary>Pull until one succeeds (backing off between tries), then reconcile after a reconnect.</summary>
        async Task CatchUpAsync(bool reconnect, CancellationToken ct)
        {
            for (var attempt = 0; !ct.IsCancellationRequested; attempt++)
            {
                if (await PullSafeAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext))
                {
                    if (reconnect) await ReconcileAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    return;
                }
                var delay = Math.Min(30_000, _options.ReconnectBaseDelay.TotalMilliseconds * Math.Pow(2, Math.Min(attempt, 10)));
                try
                {
                    await SocketFactory.Delay(TimeSpan.FromMilliseconds(delay), ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                }
                catch (OperationCanceledException)
                {
                    return;
                }
            }
        }

        async Task<(Uri Url, string? Credential)> TargetAsync(CancellationToken ct)
        {
            var token = _client.Token;
            if (_options.UseRelay)
            {
                var relay = await _client.RequestAsync("GET", "/api/sync/relay-token", null, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                var url = relay["url"].AsStringOr(null);
                var blob = relay["token"].AsStringOr(null);
                if (url == null || blob == null) throw PylonException.Decoding("the relay token response has no url or token");
                var sep = url.Contains("?") ? "&" : "?";
                return (new Uri($"{url}{sep}since={Cursor.ToString(CultureInfo.InvariantCulture)}"), blob);
            }
            if (_options.WsUrl != null) return (_options.WsUrl, token);
            var b = new UriBuilder(_client.BaseUrl) { Scheme = _client.BaseUrl.Scheme == "https" ? "wss" : "ws", Path = "/api/sync/ws", Query = "" };
            if (_client.BaseUrl.IsDefaultPort) b.Port = -1;
            return (b.Uri, token);
        }

        async Task PingAsync(IPylonSocket socket, CancellationToken ct)
        {
            var ping = Encoding.UTF8.GetBytes("{\"type\":\"ping\"}");
            try
            {
                while (!ct.IsCancellationRequested)
                {
                    await SocketFactory.Delay(_options.PingInterval, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    await socket.SendAsync(ping, true, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                }
            }
            catch (Exception)
            {
                // The socket closed; the receive side reconnects.
            }
        }

        async Task ReceiveAsync(IPylonSocket socket, CancellationToken ct)
        {
            while (!ct.IsCancellationRequested)
            {
                var message = await socket.ReceiveAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                if (message.Closed) return;
                if (message.Text) OnText(Encoding.UTF8.GetString(message.Bytes));
            }
        }

        /// <summary>One text frame from the live socket.</summary>
        internal void OnText(string text)
        {
            PylonValue msg;
            try
            {
                msg = PylonValue.Parse(text);
            }
            catch (PylonException)
            {
                return;
            }
            // A change event: seq, entity, and kind, with no `type` or `type`
            // "change". Presence and topic frames hold another client's data.
            var type = msg["type"].AsStringOr(null);
            var seq = msg["seq"];
            if ((type == null || type == "change") && seq.IsNumber && seq.AsDouble() > 0 && msg["entity"].Kind == PylonValueKind.String &&
                msg["kind"].Kind == PylonValueKind.String)
            {
                var touched = new HashSet<string>(StringComparer.Ordinal);
                lock (_gate)
                {
                    if (_hold != null)
                    {
                        _hold.Add(msg);
                        return;
                    }
                    ApplyLiveLocked(new[] { msg }, touched);
                }
                Notify(touched);
                return;
            }
            switch (msg["type"].AsStringOr(null))
            {
                case "row-revoked":
                {
                    var entity = msg["entity"].AsStringOr(null);
                    var id = msg["row_id"].AsStringOr(null);
                    if (entity == null || id == null) return;
                    lock (_gate)
                    {
                        var at = msg["seq"].IsNumber && msg["seq"].AsDouble() > 0 ? msg["seq"].AsULong() : _cursor;
                        RemoveLocked(entity, id, at);
                    }
                    Notify(new HashSet<string> { entity });
                    return;
                }
                case "session-changed":
                {
                    // The session changed server-side (an org switch, a revoke): the
                    // visible set may differ. Start over under the current token,
                    // retrying the pull for as long as this connection lasts.
                    CancellationToken ct;
                    lock (_gate)
                    {
                        ResetLocked();
                        _hold ??= new List<PylonValue>();
                        ct = _connection?.Token ?? CancellationToken.None;
                    }
                    NotifyAll();
                    _ = SocketFactory.Run(() => CatchUpAsync(false, ct));
                    return;
                }
            }
        }

        // ---- pull ----

        async Task<bool> PullSafeAsync(CancellationToken ct)
        {
            try
            {
                await PullAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                return true;
            }
            catch (OperationCanceledException)
            {
                return false;
            }
            catch (Exception e)
            {
                _client.Dispatcher.Post(() => _client.RaiseLiveError(e));
                return false;
            }
        }

        /// <summary>Catch up from the cursor: the snapshot (from 0) and the change log, all pages.</summary>
        internal async Task PullAsync(CancellationToken ct = default)
        {
            await SocketFactory.WaitAsync(_pullLock, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
            try
            {
                await PullLockedAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
            }
            finally
            {
                _pullLock.Release();
            }
        }

        async Task PullLockedAsync(CancellationToken ct)
        {
            // Another identity sees other rows: start over under the new token.
            var token = _client.Token;
            var reset = false;
            lock (_gate)
            {
                if (_tokenObserved && !string.Equals(token, _syncToken, StringComparison.Ordinal))
                {
                    ResetLocked();
                    reset = true;
                }
                _syncToken = token;
                _tokenObserved = true;
            }
            if (reset)
            {
                NotifyAll();
                // The socket carries the old token: reconnect with the new one.
                IPylonSocket? old;
                lock (_gate) old = _socket;
                try
                {
                    old?.Abort();
                }
                catch (Exception)
                {
                    // Already closed.
                }
            }

            ulong since;
            int epoch;
            lock (_gate)
            {
                since = _cursor;
                epoch = _epoch;
                // Keep a hold the socket opened: its frames wait for this pull.
                _hold ??= new List<PylonValue>();
            }
            var startedFromZero = since == 0;
            var touched = new HashSet<string>(StringComparer.Ordinal);
            try
            {
                string? snapshotAfter = null;
                var hasMore = false;
                var first = true;
                while (first || snapshotAfter != null || hasMore)
                {
                    first = false;
                    // snapshot_after is opaque and already URL-encoded by the server: append it as is.
                    var path = "/api/sync/pull?since=" + since.ToString(CultureInfo.InvariantCulture);
                    if (snapshotAfter != null) path += "&snapshot_after=" + snapshotAfter;
                    var resp = await _client.RequestAsync("GET", path, null, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    var next = resp["cursor"]["last_seq"].IsNumber ? resp["cursor"]["last_seq"].AsULong() : since;
                    lock (_gate)
                    {
                        if (epoch != _epoch) return;
                        foreach (var c in resp["changes"].Items)
                        {
                            var s = c["seq"];
                            if (s.IsNumber && s.AsULong() > _cursor) ApplyLocked(c, touched);
                        }
                        if (next > _cursor) _cursor = next;
                    }
                    var advanced = next > since;
                    since = next;
                    snapshotAfter = resp["snapshot_after"].AsStringOr(null);
                    if (snapshotAfter == "") snapshotAfter = null;
                    hasMore = snapshotAfter == null && resp["has_more"].Kind == PylonValueKind.Bool &&
                              resp["has_more"].AsBool() && advanced;
                }
                List<PylonValue>? held;
                lock (_gate)
                {
                    held = _hold;
                    _hold = null;
                    if (held != null && held.Count > 0) ApplyLiveLocked(held, touched);
                    _synced = true;
                    if (!startedFromZero) _consecutive410 = 0;
                }
                NotifyAll();
            }
            catch (PylonException e) when (e.Kind == PylonErrorKind.Http && e.Status == 410)
            {
                int attempt;
                lock (_gate) attempt = _consecutive410++;
                if (attempt == 0)
                {
                    // The cursor is from another server lifetime or fell off the
                    // log: snapshot from zero, once.
                    lock (_gate) ResetLocked();
                    NotifyAll();
                    await PullLockedAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    return;
                }
                // Snapshotting did not converge: back off instead of re-snapshotting.
                var delay = TimeSpan.FromMilliseconds(Math.Min(30_000, 1000 * Math.Pow(2, Math.Min(attempt, 5))));
                _ = SocketFactory.Run(async () =>
                {
                    try
                    {
                        await SocketFactory.Delay(delay, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                        await PullSafeAsync(ct).ConfigureAwait(SocketFactory.ContinueOnContext);
                    }
                    catch (OperationCanceledException)
                    {
                    }
                });
            }
            finally
            {
                lock (_gate)
                {
                    // A failed pull keeps holding (frames still must not move the
                    // cursor) but drops what it held: the retry fetches those
                    // changes from the log.
                    if (_hold != null && _hold.Count > 0) _hold = new List<PylonValue>();
                }
                if (touched.Count > 0) Notify(touched);
            }
        }

        internal Task ReconcileForTestAsync() => ReconcileAsync(CancellationToken.None);

        /// <summary>Remove local rows of live entities that the server no longer returns.</summary>
        async Task ReconcileAsync(CancellationToken ct)
        {
            List<string> entities;
            lock (_gate)
            {
                entities = new List<string>();
                foreach (var q in _queries)
                {
                    if (!entities.Contains(q.Entity)) entities.Add(q.Entity);
                }
            }
            foreach (var entity in entities)
            {
                if (ct.IsCancellationRequested) return;
                await ReconcileEntityAsync(entity, ct).ConfigureAwait(SocketFactory.ContinueOnContext);
            }
        }

        /// <summary>
        /// One per reconcile fetch in flight: the ids of the entity's rows that a change event wrote since the
        /// fetch started. The fetch may have read past such a row before the event, so the sweep leaves it alone.
        /// Guarded by _gate. Parity with the TS engine's reconcileWatches.
        /// </summary>
        readonly List<(string Entity, HashSet<string> Ids)> _reconcileWatches = new List<(string, HashSet<string>)>();

        /// <summary>
        /// One entity's sweep. A change event that lands during the fetch does not discard it: the sweep applies,
        /// and skips the rows such events wrote. An entity that changes all the time still reconciles.
        /// </summary>
        async Task ReconcileEntityAsync(string entity, CancellationToken ct)
        {
            var watch = (Entity: entity, Ids: new HashSet<string>(StringComparer.Ordinal));
            ulong cursorBefore;
            int epoch;
            lock (_gate)
            {
                cursorBefore = _cursor;
                epoch = _epoch;
                _reconcileWatches.Add(watch);
            }
            try
            {
                var server = new HashSet<string>(StringComparer.Ordinal);
                var dropAll = false;
                try
                {
                    string? after = null;
                    var pages = 0;
                    do
                    {
                        var page = await _client.ListCursorAsync(entity, after, 500, ct, replication: true).ConfigureAwait(SocketFactory.ContinueOnContext);
                        foreach (var row in page.Data)
                        {
                            var id = row["id"].AsStringOr(null);
                            if (id != null) server.Add(id);
                        }
                        after = page.HasMore ? page.NextCursor : null;
                        // A table this large is out of scope for a sweep; keep what is there.
                        if (++pages > 200) return;
                    } while (after != null);
                }
                catch (PylonException e) when (e.Kind == PylonErrorKind.Http && (e.Status == 404 || e.Status == 403))
                {
                    dropAll = true;
                }
                catch (Exception e) when (!(e is OperationCanceledException))
                {
                    _client.Dispatcher.Post(() => _client.RaiseLiveError(e));
                    return;
                }
                var touched = false;
                lock (_gate)
                {
                    if (epoch != _epoch) return;
                    if (!_tables.TryGetValue(entity, out var table)) return;
                    foreach (var id in new List<string>(table.Keys))
                    {
                        // Written by an event during the fetch: the event is the newer state.
                        if (!dropAll && watch.Ids.Contains(id)) continue;
                        if (dropAll || !server.Contains(id))
                        {
                            RemoveLocked(entity, id, cursorBefore);
                            touched = true;
                        }
                    }
                }
                if (touched) Notify(new HashSet<string> { entity });
            }
            finally
            {
                lock (_gate) _reconcileWatches.Remove(watch);
            }
        }

        // ---- the replica (call with _gate held) ----

        void ApplyLiveLocked(IEnumerable<PylonValue> changes, HashSet<string> touched)
        {
            foreach (var c in changes)
            {
                var seq = c["seq"].AsULong();
                if (seq <= _cursor) continue;
                ApplyLocked(c, touched);
                _cursor = seq;
            }
        }

        void ApplyLocked(PylonValue change, HashSet<string> touched)
        {
            var entity = change["entity"].AsStringOr(null);
            var id = change["row_id"].AsStringOr(null);
            var kind = change["kind"].AsStringOr(null);
            var seq = change["seq"].IsNumber ? change["seq"].AsULong() : 0;
            if (entity == null || id == null || kind == null) return;
            foreach (var watch in _reconcileWatches)
            {
                if (watch.Entity == entity) watch.Ids.Add(id);
            }
            var key = entity + "\u0000" + id;
            if ((kind == "insert" || kind == "update") && _tombstones.TryGetValue(key, out var fence) && seq < fence) return;
            if (!_tables.TryGetValue(entity, out var table))
            {
                table = new Dictionary<string, PylonValue>(StringComparer.Ordinal);
                _tables[entity] = table;
            }
            var data = change["data"];
            switch (kind)
            {
                case "insert":
                    if (data.Kind != PylonValueKind.Object) return;
                    table[id] = WithId(data, id, null);
                    break;
                case "update":
                    if (data.Kind != PylonValueKind.Object) return;
                    table.TryGetValue(id, out var existing);
                    table[id] = WithId(data, id, existing);
                    break;
                case "delete":
                    table.Remove(id);
                    Fence(key, seq);
                    break;
                default:
                    return;
            }
            touched.Add(entity);
        }

        void RemoveLocked(string entity, string id, ulong seq)
        {
            if (_tables.TryGetValue(entity, out var table)) table.Remove(id);
            Fence(entity + "\u0000" + id, seq);
        }

        void Fence(string key, ulong seq)
        {
            if (!_tombstones.TryGetValue(key, out var old) || seq > old) _tombstones[key] = seq;
        }

        /// <summary>`data` over `existing`, with `id` set to the row id (data cannot change it).</summary>
        static PylonValue WithId(PylonValue data, string id, PylonValue? existing)
        {
            var fields = new List<KeyValuePair<string, PylonValue>>();
            if (existing != null) fields.AddRange(existing.Fields);
            fields.AddRange(data.Fields);
            fields.Add(new KeyValuePair<string, PylonValue>("id", id));
            return PylonValue.Object(fields);
        }

        void ResetLocked()
        {
            _tables.Clear();
            _tombstones.Clear();
            _cursor = 0;
            _synced = false;
            // An active hold stays (empty): the pull after a reset owns it.
            if (_hold != null) _hold = new List<PylonValue>();
            _epoch++;
        }

        // ---- delivery ----

        void NotifyAll()
        {
            HashSet<string> all;
            lock (_gate)
            {
                all = new HashSet<string>(StringComparer.Ordinal);
                foreach (var q in _queries) all.Add(q.Entity);
            }
            Notify(all);
        }

        void Notify(HashSet<string> entities)
        {
            if (entities.Count == 0) return;
            var deliveries = new List<(LiveQuery Query, List<PylonValue> Rows, bool Synced, long Revision)>();
            lock (_gate)
            {
                foreach (var q in _queries)
                {
                    if (!entities.Contains(q.Entity)) continue;
                    var rows = _tables.TryGetValue(q.Entity, out var table)
                        ? q.Select(table.Values)
                        : new List<PylonValue>();
                    // Numbered under the lock: a result taken later has a higher
                    // number, whichever thread posts first.
                    deliveries.Add((q, rows, _synced, ++_revision));
                }
            }
            foreach (var d in deliveries)
            {
                var (q, rows, synced, revision) = d;
                _client.Dispatcher.Post(() =>
                {
                    bool live;
                    lock (_gate) live = _queries.Contains(q);
                    if (live) q.Deliver(rows, synced, revision);
                });
            }
        }
    }
}
