# Measuring performance

Backend load, against a copy of a real store (never the live file):

```sh
sqlite3 "file:$HOME/.local/share/river-pilot/threads.sqlite?mode=ro" \
  "VACUUM INTO '$HOME/tmp/river-pilot-perf/data/threads.sqlite'"
cp "$HOME/.local/share/river-pilot/remote-control-host-id" "$HOME/tmp/river-pilot-perf/data/"
RIVER_PILOT_PERF_STORE=$HOME/tmp/river-pilot-perf/data RIVER_PILOT_PERF_SECS=30 \
  cargo test -q -p river-pilot-core perf_live_load -- --ignored --nocapture
```

`perf_live_load` streams ten threads for `RIVER_PILOT_PERF_SECS` and prints the
store-lock wait every interaction pays (`probe_ms`), process CPU, the
`threads`/`needs_human`/`pr_index`/`plans` query costs, `create` latency,
and each event's rate and bytes. `RIVER_PILOT_PERF_PROJECTOR=1` also runs the
projector (`core/src/projector.rs`), to compare `probe_ms` with and without
it, and prints the `directory` and `turns` rows it wrote, when the fold
of the threads that start found behind finished, and how many threads
still have turns to fold.

Frame times: `pnpm run test:desktop -- --spec tests/stream-frames.e2e.mjs`
(`RIVER_PILOT_STREAM_THREADS=200` for a long sidebar). In a running app,
`localStorage.setItem('river-pilot-perf', '1')` and a reload log `river-pilot-perf`
lines every 10 s to the WebView console: frame p50/p95/max, frames over
50 ms per minute, and backend event rates in events and KB per second.

`tests/new-thread-latency.e2e.mjs` guards ⌘N: 200 threads, a 3 s
`git status`, median time to a focused composer under 250 ms.
