# Rayforce features in the Deepmarker RFTP services

Review date: 2026-11-22. This records observations from the local checkouts, not a deployment
change. Deepmarker checkout: `~/code/dm`; Rayforce source checkout: `~/code/rayforce` at
`16b6c8e9`. The installed Arch package reported `rayforce-git 3.0.1.r351.gfef93273-1`.
The installed commit is newer than the checked-out source commit; feature conclusions below
were checked against the installed commit's Git history as well as the local source docs.

## Features already adopted

- `quotes.rfl` uses nanosecond wall-clock timestamps (Rayforce #1196). The earlier handoff's
  whole-second uncertainty workaround is obsolete; retain the remaining explicit clock-skew
  policy unless its semantics are separately reviewed.
- `quotes.rfl` uses keyed `upsert` and keeps complete observations rather than aggregating
  fields independently. `last` skips numeric nulls, so that correctness constraint remains.
- `bars.rfl` now serves existing Coinlake-exported OHLCV databases through `bars_history`.
  It preserves venue and resolution and rolls up bars; it needs a configured `BARS_ROOT`.
  This is a read-only historical service, separate from the quote-state process. Its presence
  is newer than the Gloom handoff and does not establish that it is installed or running.
- The persistent connection helper uses outbound-close hooks and backoff, but still owns
  application-level invalidation and resubscription. Those are not replaceable solely by an
  IPC transport reconnect.

## IPC deadline experiment

Follow-up on 2026-11-23: Rayforce PR #1392 fixed the interrupted-poll error handling, and the
installed package was upgraded to `rayforce-git 3.0.1.r388.g3663c93bf-1`. With that binary,
the RFTP depth integration test now passes when a stopped owner causes a timed book request:
the replica invalidates its book, the owner survives on resume, and the replica reconnects and
restores the book. The Deepmarker checkout has local changes adding configurable book RPC
deadlines and this regression test; they have not been deployed.

Rayforce's `.ipc.send` supports a third timeout argument (#589); the installed version contains
the feature. Several RFTP comments claiming there is no response timeout are now stale. The
book replica currently performs unbounded synchronous snapshot, page and tail requests. A
per-request timeout is attractive because its timer-based watchdog cannot run while a send is
blocked.

An isolated experiment added 500 ms book request deadlines and used the existing depth test
fixture. The existing depth suite passed before the change. After freezing its owner with
`SIGSTOP`, the replica's send timed out, closed the connection and invalidated its local book.
After `SIGCONT`, however, the owner exited with status 0 instead of continuing to serve, and the
replica's retries were refused. This happened twice with the installed binary. The peer exit is
an observation; its cause and whether it occurs in other timeout scenarios are not established.
The proposed RFL modifications and failing test were reverted; no deployed service was changed.

Before adopting deadlines in production, reproduce the behavior with minimal isolated Rayforce
client and server processes, verify the installed executable against its reported build and
test a current source build. Investigate cancellation and process lifecycle on peer resume.
The timeout contract says it sends a best-effort cancel and closes the client connection; do not
assume that it is equivalent to the existing idle watchdog. Once the peer remains available,
test timeout during each restore phase, retry, invalidation, owner recovery and bounded latency,
then update the RFL, tests and operator documentation together. Timeout budgets should be
configurable and appropriate for both fast tail calls and potentially larger snapshot pages.

Follow-up: the installed binary reproduced the depth-owner exit with a minimal tickerplant,
depth owner and timed client; a standalone Rayforce server without RFTP remained alive. A
`strace` of the installed depth owner showed `epoll_wait` returning `EINTR` when the paused
process resumed and the pending IPC cancellation delivered `SIGURG`. An instrumented clean
source build observed `errno == EAGAIN` at the subsequent error check. The poll loop calls
`xport_woke` between `epoll_wait` and its `errno` check, so clobbering of the interrupted
call's error is a strong candidate, not yet a verified source fix. Forcing the isolated depth
owner's IPC transport to TCP kept it alive in the same installed-binary experiment. This is
evidence about that experiment, not a reason to change production transport policy without
further testing. Preserve the `epoll_wait` error before any wakeup work and test an actual
source fix, including the same signal and shared-memory conditions, before adopting deadlines.

## Further review candidates

- `healthcheck.rfl`, `flowcheck.rfl`, quote subscriptions and depth subscriptions also use
  synchronous sends without explicit deadlines. Apply a bound only after verifying each call's
  failure and reconnect semantics, including close hooks and partial subscription setup.
- `rdb_init.rfl` and `checker.rfl` still connect once. Reuse of the persistent connection helper
  requires defining how each service handles missed data; automatic reconnection alone is not
  safe recovery.
- `bars.rfl` catches errors while opening a database and treats that database as unavailable.
  Distinguishing absent databases from corrupt or malformed ones may improve diagnostics; it
  needs separate validation rather than a mechanical rewrite.
- Evaluate newer join, index and table operators against the existing depth benchmarks and
  correctness tests before replacing custom reconciliation. Faster primitives do not remove
  source-sequence, snapshot or whole-row correctness requirements.
