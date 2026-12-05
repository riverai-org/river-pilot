# Telemetry

River Pilot sends no telemetry unless it was built to and you say yes. A build
from this repository has no telemetry endpoint, so it never asks, shows no
telemetry settings, records nothing to send, and contacts nothing.

If you run River Pilot for a team, you can build it with an OpenTelemetry
collector of your own as its endpoint (see
[Build-time settings](releasing.md#build-time-settings)): an OTLP/HTTP base URL in `RIVER_PILOT_TELEMETRY_URL`,
and, if the collector wants one, an `Authorization` header value in
`RIVER_PILOT_TELEMETRY_AUTH`. Each daemon then posts OTLP/HTTP JSON to
`<url>/v1/traces` and `<url>/v1/metrics` every five minutes. Any
OpenTelemetry Collector, or any backend that takes OTLP/HTTP, accepts it;
River Pilot ships no collector of its own.

Even then, nothing is sent until the user opts in. On first launch the app
asks, with both choices unchecked, and each can be changed at any time in
**Settings → Privacy**:

- **Performance metrics**: CPU time and memory of River Pilot's own processes,
  the size of its database files and the bytes it wrote per kind of record,
  sampled once a minute.
- **Usage traces**: a span for each turn, model call, tool call and
  question, with the fields below.

The choices are kept per host in `telemetry.toml`, next to its
`config.toml`; a host whose file lacks a choice counts it as off:

```toml
# telemetry.toml
metrics = false
traces = false
```

The daemon notices a change without a restart. Turning a choice off stops it
at once and drops what it had not sent, and while metrics are off the
daemon records no process samples. A process sample is kept only until it
is sent, or known never to be, and then deleted. Batches are split to
stay under 2 MiB, and a single span or sample larger than that is sent on
its own; one the collector refuses is counted and logged, and the export
moves on. The exporter never backfills: it keeps
its place in memory only and starts at the end of the store whenever the
daemon starts or a choice is turned on, so nothing recorded before is ever
sent; a restart loses at most what happened since the last send.
Cumulative counters (CPU time, bytes written) count from the process start.
The `export` key older builds read is ignored, so a host that had telemetry
on by default is asked again, and the export cursor file they kept
(`telemetry-cursor.json`) is removed.

Every span and point carries `service.name` (`river-pilot`) and `host.id`, the
store's random host id, and may carry `service.version` (a release build,
`YYMMDD-<8 hex>`), `os.type` and `host.arch`. Spans are the traces; the
rows from "Every metric point" down are the metrics. What else is sent,
field by field:

| Signal | Fields |
| --- | --- |
| Every span | start and end time; `gen_ai.conversation.id`, the thread's random id; `gen_ai.operation.name` (`invoke_agent`, `chat` or `execute_tool`) on turns, model calls and tool calls |
| `invoke_agent` (a turn) | `river_pilot.end_status`: `idle`, `running`, `waiting`, `delegating`, `failed`, `disconnected` or `killed` |
| `chat <model>` (a model call) | `gen_ai.request.model`; `server.address`; `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `river_pilot.usage.cached_input_tokens`; `river_pilot.prefill_ms`, `river_pilot.ttft_ms`; `river_pilot.compaction`, whether the call was a compaction |
| `execute_tool <tool>` (a tool call) | `gen_ai.tool.name`; `river_pilot.output_bytes`, the size of the stored output |
| `wait_tools` | `river_pilot.running_tools`, a count |
| `retry_backoff` | `river_pilot.retry.attempt`, `river_pilot.retry.max_attempts` |
| `wait_user` (a question) | `river_pilot.blocking`, `river_pilot.dismissed` |
| `compact` | nothing more |
| `error.type` on any span that did not succeed | `interrupted`, `tool_error` or `evicted` |
| Every metric point | the sample time; `river_pilot.component` (`daemon` or `app`); `process.pid`, an integer; on the cumulative `process.cpu.time` and `river_pilot.store.appended`, the process start time |
| `process.cpu.time`, `process.memory.usage` | CPU seconds and resident bytes |
| `river_pilot.disk.usage` | the size of `threads.sqlite` and `threads.sqlite-wal`, as `river_pilot.file` |
| `river_pilot.store.appended` | bytes written per store event kind, as `river_pilot.event.kind`, for the kinds `river_pilot_relay_protocol::telemetry::STORE_EVENT_KINDS` lists |

Names are sent only when they are public:

- `gen_ai.request.model` is a public model id as listed in
  `river_pilot_relay_protocol::telemetry::PUBLIC_MODELS`; any other model is sent
  as its family (`gpt-other`, `claude-other`) or as `other`.
- `gen_ai.tool.name` is the name of a tool River Pilot defines; an MCP tool is
  sent as `other`.
- `server.address` is the host of a public provider API (Anthropic, OpenAI,
  Google, Meta); any other host is sent as `other`.

Never sent: message text, prompts, reasoning, tool arguments or output,
file paths, question text or answers, provider response and tool call ids,
the names of private endpoints, models or tools, this machine's hostname,
and your login. The collector sees the address a batch comes from and the
build's credential, if any.

A host whose collector is unreachable keeps its place and retries with a
backoff of up to 15 minutes. Sending never blocks River Pilot: the daemon reads
its store on its own read-only connection and sends at most one request
every 10 seconds while it catches up.
