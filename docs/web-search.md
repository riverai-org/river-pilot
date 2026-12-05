# Web search

**Settings → Agent → Web search** picks one of three search modes, saved to
`web-search-mode.toml` beside `config.toml` and applied at each thread's next
turn:

- **Provider-hosted search**: OpenAI and Claude models use their provider's
  own web search; the provider runs it and charges per search. Answers show
  their sources as links. An OpenAI answer can arrive with a citation the
  provider did not turn into a link; River Pilot cannot tell which page it names,
  so it drops the marker and links the pages that turn opened. A notification,
  a question or a message to another thread loses such a marker too, without
  the links. A Needs-you item keeps its words as declared, and the window
  shows them without the marker. Claude gets `web_search_20260318` (dynamic
  filtering) on Claude 4.6 and later, and `web_search_20250305` on older
  models, Vertex, Foundry, and the zero-data-retention models listed in
  `hosted.anthropicDirectModels` (default `claude-opus-5-5`). With
  `serperFallback` (on by default), other models use the Serper tool below
  while a key is saved.
- **Serper**: every model gets the `web_search` tool below.
- **None**: no search tool. Agents can still fetch web pages with shell
  commands such as `curl`.

Claude's search results are encrypted for the Anthropic organization that
ran the search, and the API refuses to decrypt them for any other
organization. Which organization serves a request depends on the endpoint
and, behind a gateway, on the model, so a thread sends its earlier searches
back as they came only to the model and endpoint that ran them. After the thread changes model or endpoint, each
earlier search goes as text instead, with its encrypted fields left out: the
query, each result's title and URL, and any code execution output that was not
encrypted. Searches recorded by builds that did not note their model always go
as text.

Provider-hosted search is the default until a mode is chosen. Settings shows
only the mode and the fallback switch; the hosted search's
options keep these defaults unless the file sets them:

```toml
mode = "hosted"          # "hosted", "serper", or "none"
serperFallback = true

[hosted]
maxUses = 5              # Claude searches per turn
contextSize = "medium"   # OpenAI: "low", "medium", or "high"
allowedDomains = []      # or blockedDomains; at most 100, not both
anthropicTool = "auto"   # or "web_search_20260318", "web_search_20250305"
anthropicDirectModels = ["claude-opus-5-5"]
```

The Serper `web_search` tool, backed by [Serper](https://serper.dev), needs
a Serper API key on the host that runs the thread. Save one in
**Settings → Agent → Serper**: the field is masked, the saved key is never shown
again, and **Replace key** and **Remove key** change it. The key is kept the
way River Pilot keeps its ChatGPT session: a file readable only by you (mode 0600),
`web-search-key` in the host's data directory, never in `config.toml`, never
logged, and never returned to a window or an agent. River Pilot does not copy it to
linked hosts; a thread on a host without its own key has no `web_search` tool.
To give a linked host a key, write it to `web-search-key` in that host's data
directory (`~/.local/share/river-pilot` on Linux) with mode 0600.

The tool takes `query`, `num` (1–20, default 10), and `type` (`search`,
`news`, or `scholar`) and returns each result's title, URL, snippet, and date,
plus answer box and knowledge graph summaries when Serper has them. Results are
framed as untrusted web content. Each query has a 15-second timeout and counts
against two daily limits on the host, kept in `web-search.toml` beside
`config.toml`:

```toml
dailyLimit = 10000      # queries per local day across all threads
threadDailyLimit = 50   # queries per local day for one thread
```

Over a limit the call fails with an error and Serper is not contacted. Counts
reset at local midnight; Settings shows today's count, and Analytics charts
the searches. A `web-search.toml` that names a limit keeps it when the default
changes. `baseUrl` (default
`https://google.serper.dev`) points the tool elsewhere, such as a local test
server; it must be https, or http to a loopback address.
