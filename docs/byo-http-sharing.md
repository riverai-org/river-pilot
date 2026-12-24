# Custom HTTP share destinations

River Pilot can publish, update, and revoke shared text artifacts against any
HTTPS server you host. Add a destination in **Settings → Sharing → Custom Share
Destinations**, or edit `share-providers.toml` beside `config.toml` on the
computer running the daemon (`crates/core/src/share_byo.rs`).

River Pilot v1 shares text artifacts only: UTF-8 plain text, Markdown, HTML,
SVG, JSON, CSV, source files, briefs, and plans (UTF-16 text files with a BOM
are transcoded to UTF-8 before upload — `crates/core/src/artifact_shares.rs`).
Binary files, NUL bytes, archives, PDFs, and raster images are rejected before
upload (`is_unsupported_binary_or_image` in `crates/core/src/artifact_shares.rs`,
`HttpByoShareProvider::validate_upload` in `crates/core/src/share_byo.rs`).

Your server gets text only. In Markdown, images and links that lead to files on
your computer are replaced by words, and paths that say something about you are
sent only after you confirm them (`crates/core/src/share_paths.rs`,
[Shared links](privacy.md#shared-links)). Only GitHub gists hold images today.

## Endpoints

River Pilot strips any trailing `/` from the configured base URL (`<base>`),
appends the path below, and URL-encodes `<id>`
(`canonical_dest`, `HttpByoShareProvider::endpoint_url` in
`crates/core/src/share_byo.rs`).

| Method and path | Purpose | Accepted success statuses |
| --- | --- | --- |
| `HEAD <base>/shares` | Connection and credential probe | `200`–`299`, or `405` |
| `POST <base>/shares` | Publish a new share | `200`, `201` |
| `PUT <base>/shares/<id>` | Update an existing share in place | `200`, `201` |
| `DELETE <base>/shares/<id>` | Revoke a share by remote ID | `204`, `410` (unless `{"revoked": false}`), or `200`/`404` with `{"revoked": true}` |
| `POST <base>/shares/revoke-by-source` | Revoke a share whose remote ID was never recorded | `204`, or `200` with `{"revoked": true}` |

## Transport security

- **HTTPS only, except loopback.** Configured base URLs and share URLs returned
  by the server must use `https://`. Plain `http://` is allowed only for
  loopback hosts: `localhost`, `*.localhost`, or a loopback IPv4/IPv6 address
  (`validate_url` in `crates/core/src/share_byo.rs`, `is_loopback_url` in
  `crates/core/src/provider.rs`).
- **URL restrictions.** Embedded credentials (`user:pass@`), whitespace, and
  control characters are rejected on all URLs. Configured base URLs also forbid
  query strings and fragments; returned share URLs (`url` / `shareUrl`) may
  include them (`validate_url` in `crates/core/src/share_byo.rs`).
- **No redirects.** River Pilot configures its HTTP client with
  `reqwest::redirect::Policy::none()` and rejects any `3xx` response, so
  credentials are never carried across a redirect (`HttpByoShareProvider::new`,
  `HttpByoShareProvider::send` in `crates/core/src/share_byo.rs`).

## Authentication headers and token storage

When a token is saved for a destination, River Pilot sends it on every request
(`HEAD`, `POST`, `PUT`, `DELETE`) using the destination's configured
`auth_header` and `auth_scheme` (`HttpByoShareProvider::build_req`,
`build_auth_value` in `crates/core/src/share_byo.rs`):

- Default header: `Authorization`. Default scheme: `Bearer`.
- Non-empty `auth_scheme`: `<auth_header>: <auth_scheme> <token>`.
- Empty `auth_scheme`: `<auth_header>: <token>` (raw token).
- No saved token (or a token bound to a different URL): the header is omitted.

`auth_scheme` must be empty or at most 64 RFC 7230 token (`tchar`) bytes
(`validate_auth_scheme` in `crates/core/src/share_byo.rs`). Framing and
hop-by-hop headers are forbidden as `auth_header`: `host`, `content-length`,
`transfer-encoding`, `connection`, `cookie`, `upgrade`, `te`, `trailer`,
`proxy-authorization`, `content-type`, `expect`, `keep-alive`,
`proxy-connection`, and `accept-encoding` (`HttpProviderConfig::validate_and_normalize`
in `crates/core/src/share_byo.rs`).

Tokens are never written to `share-providers.toml`. Each token is stored in a
destination-bound JSON envelope (`{"dest":"<canonical-url>","secret":"<token>"}`)
through `SystemSecrets` (`crates/core/src/api_keys.rs`, `crates/core/src/share_byo.rs`):

- **macOS:** the login Keychain.
- **Windows:** a DPAPI-encrypted regular file under `<config-dir>/api-keys/`
  (reparse points refused).
- **Linux and other Unix:** a plaintext regular file with exact mode `0600`
  inside a mode `0700` `<config-dir>/api-keys/` directory (opened with
  `O_NOFOLLOW`). Copying or backing up that config directory includes usable
  credentials.

Reading a secret whose `dest` does not match the destination's canonical URL
returns no token. Changing a destination's URL in Settings clears the saved
token unless a new token is saved in the same edit (`read_secret`,
`save_provider_inner` in `crates/core/src/share_byo.rs`). Local token strings
and header-assembly buffers use `Zeroizing`; the `reqwest` header value is
marked sensitive (`set_sensitive(true)`) and scrubbed from error strings.

## Request and response shapes

All JSON requests carry `Content-Type: application/json` (via `reqwest`'s
`.json(...)`).

### `HEAD <base>/shares` — Connection probe

Used by **Test** / **Test connection** in Settings (`probe_with_secret`,
`test_connection` in `crates/core/src/share_byo.rs`).

- `200`–`299` or `405 Method Not Allowed`: connection succeeded (`405` lets
  minimal write-only servers omit `HEAD` while still checking reachability and
  auth).
- `401` or `403`: credentials rejected.
- `3xx`: rejected (redirects are refused).
- Any other status (`404`, `5xx`, and so on): failed probe.

### `POST <base>/shares` and `PUT <base>/shares/<id>` — Publish and update

Request JSON (`HttpByoShareProvider::send_upload` in
`crates/core/src/share_byo.rs`):

```json
{
  "shareId": "550e8400-e29b-41d4-a716-446655440000",
  "sourceKey": "64-hex-sha256",
  "startedAtMs": 1765570000000,
  "title": "Architecture notes",
  "filename": "notes.md",
  "contentType": "text/markdown; charset=utf-8",
  "revision": 1,
  "liveSync": true,
  "bytesBase64": "IyBOb3Rlcwo="
}
```

- `shareId`: River Pilot's local share identifier (UUIDv4).
- `sourceKey`: 64-character lowercase hex SHA-256 of
  `river-pilot-share-v1\0<host_id>\0<kind>\0<target_identity>`, where `<host_id>`
  is the River Pilot host ID rather than a DNS hostname
  (`compute_source_key` in `crates/core/src/artifact_shares.rs`).
- `startedAtMs`: Unix timestamp in milliseconds captured inside the local
  upload transaction before sending (`ShareUpload::upload_started_at_ms` in
  `crates/core/src/artifact_shares.rs`). Store this to fence late revokes.
- `revision`: unsigned integer starting at `1`; increments on new content
  revisions, and retried updates resend the same revision number.
- `bytesBase64`: standard Base64 encoding of the UTF-8 artifact bytes. A max-size
  50 MB artifact expands to roughly 66.7 MB inside the JSON body; size server
  request-body limits accordingly.

Success response (`200 OK` or `201 Created` only; `202` and `204` are rejected):

```json
{
  "id": "remote-share-id",
  "url": "https://shares.example.com/v/remote-share-id"
}
```

- `id`: JSON string, trimmed before validation. Required on `POST`: non-empty,
  at most 256 bytes, not `.` or `..`, and no control characters
  (`valid_remote_id` in `crates/core/src/share_byo.rs`). Optional on `PUT`;
  when present and non-null, its trimmed value must equal `<id>` (a server may
  not change a share's remote ID during an update).
- `url` (or fallback `shareUrl`): required JSON string, trimmed and checked
  with `validate_url` (HTTPS or loopback HTTP, no embedded credentials; query
  strings and fragments allowed).

Non-`200`/`201` status handling on `PUT <base>/shares/<id>`:

- **`410 Gone`** (unless the JSON body has `{"revoked": false}`), or
  **`404 Not Found` with JSON `{"revoked": true}`**: mapped to
  `ShareError::RemoteGone` (`send_upload` in `crates/core/src/share_byo.rs`).
  When the share is `active`, had no earlier uncertain upload, and the
  thread/artifact is still shareable, River Pilot marks it `revoked`, stops
  live sync, and clears its URL so the user must publish explicitly to create a
  new link. Otherwise the share transitions to `pending_revoke` and River Pilot
  sends `DELETE /shares/<id>` (twice when the grace window applies), so servers
  must still confirm `DELETE` on gone IDs with `204`, `410`, or `404`
  `{"revoked": true}` (`crates/core/src/artifact_shares.rs`).
- **Any other status** — including a bare or HTML `404` without
  `{"revoked": true}`, `410` with `{"revoked": false}`, `429`, `5xx`, or a
  timeout/transport error: treated as a retryable failure. Because each failed
  `PUT` arms the `120 s` uncertain-upload grace window when it fails, the next
  live-sync attempt hits `UploadGraceActiveError` and reschedules for the
  remaining grace plus `1 s` without spending one of the 5 backoff slots
  (`LIVE_SYNC_RETRY_DELAYS`: `2 s, 5 s, 15 s, 30 s, 60 s` in
  `crates/core/src/artifact_shares.rs`). In practice, live sync sends about one
  `PUT` every `121 s` on fast errors (up to ~`181 s` when each request times out
  at `60 s`), for 6 `PUT`s total over roughly 10–15 minutes before pausing
  until the user clicks **Retry sync**.

### `DELETE <base>/shares/<id>` — Revoke by remote ID

Sent with no request body whenever River Pilot has recorded a remote `id`
(`HttpByoShareProvider::revoke` in `crates/core/src/share_byo.rs`).

Confirmed only on:

- `204 No Content`,
- `410 Gone` (unless JSON body contains `{"revoked": false}`), or
- `200 OK` or `404 Not Found` with JSON `{"revoked": true}`.

Every other response — including `202 Accepted`, a bare or HTML `404`, `200`
without `{"revoked": true}`, `{"revoked": false}`, `3xx`, and `5xx` — is
treated as unconfirmed and retried.

### `POST <base>/shares/revoke-by-source` — Revoke without a remote ID

Sent whenever a share is revoked before a remote `id` was saved — including
after **any** failed `POST /shares` (non-`200`/`201`, `3xx`, invalid or
oversized response, timeout, transport error, or daemon crash). Request JSON
(`HttpByoShareProvider::revoke` in `crates/core/src/share_byo.rs`):

```json
{
  "shareId": "550e8400-e29b-41d4-a716-446655440000",
  "sourceKey": "64-hex-sha256",
  "revokedAtMs": 1765570015000
}
```

Servers should revoke or tombstone any matching share created with
`startedAtMs <= revokedAtMs` so a delayed retry cannot delete a newer re-share
of the same artifact. Expect `POST /shares/revoke-by-source` to arrive twice
after a failed `POST /shares`: once right away, and again after the `120 s`
grace window.

Confirmed only on:

- `204 No Content`, or
- `200 OK` with JSON `{"revoked": true}`.

`404`, `410`, `202`, `200` without `{"revoked": true}`, `{"revoked": false}`,
`3xx`, and `5xx` are treated as unconfirmed and retried.

## Limits and timeouts

| Limit or timeout | Value | Source |
| --- | --- | --- |
| TCP/TLS connect timeout | `10 s` | `HttpByoShareProvider::new` (`share_byo.rs`) |
| `HEAD /shares` probe timeout | `15 s` | `HTTP_REQUEST_TIMEOUT` (`share_byo.rs`) |
| `POST`, `PUT`, `DELETE` request timeout | `60 s` | `HttpByoShareProvider::new` (`share_byo.rs`) |
| HTTP client automatic retries | `0` (disabled) | `reqwest::retry::never()` (`share_byo.rs`) |
| Max artifact size before Base64 | `50,000,000` bytes (50 MB; ~66.7 MB JSON) | `MAX_SHARE_BYTES` (`artifact_shares.rs`) |
| Max response body size | `262,144` bytes (256 KiB) | `MAX_RESPONSE_BYTES` (`share_byo.rs`), `read_capped` (`http_body.rs`) |
| Uncertain-upload revoke grace window | `120 s` (`60 s` timeout + `60 s` margin) | `PRODUCTION_UNCERTAIN_UPLOAD_GRACE_MS` (`artifact_shares.rs`) |

`read_capped` (`crates/core/src/http_body.rs`) rejects responses upfront when
`Content-Length` exceeds 256 KiB and aborts before buffering any chunk that
would push the total over 256 KiB.

## Revocation lifecycle and retries

River Pilot persists a `pending_revoke` tombstone before contacting the server,
both on manual revoke and when a shared thread is marked private, restricted,
or deleted (`crates/core/src/artifact_shares.rs`).

1. **Retries until settled.** Any unconfirmed revoke keeps the share in
   `pending_revoke` and retries in the background along a capped schedule:
   `250 ms`, `1 s`, `2 s`, `5 s`, `15 s`, `30 s`, then every `60 s` until the
   server confirms revocation (`REVOKE_RETRY_DELAYS` in
   `crates/core/src/artifact_shares.rs`). Pending revokes survive daemon
   restarts (`recover_pending_revokes`).
2. **Uncertain-upload grace window.** River Pilot sets `upload_uncertain = 1`
   before every upload send and keeps it set on any failed `POST /shares`
   (including pre-upload rejections via `persist_late_upload_revoke_conn`) and
   on any `PUT` failure past pre-upload validation (non-`200`/`201`, `3xx`,
   invalid or oversized response, timeout, transport error, or daemon crash;
   `PreUploadError` and `UploadGraceActiveError` leave an existing `active`
   share unchanged on `PUT`). When an uncertain share is revoked (including
   every failed `POST /shares`), River Pilot revokes once immediately, waits a
   monotonic `120 s` grace window measured from the failed upload (re-armed in
   full on restart), and sends a second revoke before finalizing the row as
   `revoked` (`execute_remote_revoke_once` in
   `crates/core/src/artifact_shares.rs`). While that grace window is active,
   `PUT` updates defer until it expires (`UploadGraceActiveError`).
3. **Config errors and removed providers.** A whole-file read or parse error in
   `share-providers.toml` makes all custom destinations unavailable. A single
   invalid `http` entry makes that destination unavailable while valid entries
   continue publishing and revoking, **but** still sets `ByoLoad.failed`, which
   blocks **Forget shares from removed provider** across all providers and keeps
   revokes for any missing provider retrying instead of parking until every
   `http` entry parses cleanly (`load_providers_status` in `share_byo.rs`).
   While a destination's config is unavailable, its revokes stay retryable and
   publish/update fail closed. If the file loads cleanly without the provider's
   ID, the revoke is parked — never dropped automatically — and retried when a
   later read sees the original entry (same ID and URL) restored in
   `share-providers.toml` by hand (picked up on the next sharing action or list,
   another Settings save, or a daemon restart; hand edits are not file-watched).
4. **Explicitly forgetting a removed provider.** The only way to clear a
   pending revoke without server confirmation is for the local user on that
   computer to click **Forget shares from removed provider** in **Settings →
   Sharing → Active Shares** once `share-providers.toml` loads cleanly without
   that provider (`share_forget_removed_provider_workflow` in
   `crates/core/src/artifact_shares.rs`). Forgetting marks those shares
   `abandoned`. Settings then refuses to re-add a destination with that ID (pick
   a new ID), and refuses to delete it if added back by hand
   (`OutstandingSharesError` in `crates/core/src/share_byo.rs`). If you add the
   provider back to `share-providers.toml` by hand, River Pilot retries revoking
   the forgotten shares on daemon startup (`recover_pending_revokes` step 4),
   clearing retirement once confirmed.

## `share-providers.toml` format

`share-providers.toml` lives beside `config.toml` and must be a regular file
with exact mode `0600` on Unix (`mode & 0o777 == 0o600`; mode `0644` or `0400`
files, symlinks, and Windows reparse points fail to load, making all custom
destinations unavailable — `crates/core/src/private_file.rs`).

```toml
[[providers]]
kind = "http"
id = "team-shares"
label = "Team Share Server"
url = "https://shares.example.com"
auth_header = "Authorization"
auth_scheme = "Bearer"
auth_gated = true
audience_label = "Team SSO"
```

- `id`: normalized to ASCII lowercase; 1–49 characters (`a-z`, `0-9`, single
  `-`, no leading/trailing `-`, no `--`). Settings refuses built-in provider
  IDs such as `github-gist`; a hand-edited entry colliding with a built-in ID
  is skipped with a warning (`normalize_id`, `ensure_not_reserved`,
  `build_providers_status` in `crates/core/src/share_byo.rs`).
- `label`: required; 1–80 characters, no control characters.
- `auth_gated`: declares the server's viewer access policy to River Pilot and
  sets the default audience label (`"Restricted"` when `true`,
  `"Anyone with the link"` when `false`). It does not turn on viewer
  authentication; your server must enforce viewer auth independently of the
  upload/revoke token.
- `audience_label`: optional; up to 120 characters, no control characters
  (overrides the `auth_gated` default).
- Entries with an unknown `kind` and unrecognized fields are preserved across
  saves so newer configurations survive rollback (`ShareProvidersFile::parse_str`,
  `save_to` in `crates/core/src/share_byo.rs`).
- **Settings/API mutation guards vs. hand edits:** Settings and `share_byo`
  operations refuse to re-add a removed destination, change a destination's URL,
  or delete it while active, pending, in-flight, or uncertain shares exist
  (`outstanding_shares_error` in `crates/core/src/share_byo.rs`). Hand-editing
  `share-providers.toml` bypasses those guards: changing a URL by hand while
  shares remain active causes later revokes to contact the new server, whose
  `204` can mark the share revoked locally while the original link stays live.
  Always confirm revocations in **Settings → Sharing → Active Shares** before
  repointing or removing an entry by hand. (To restore a removed destination
  whose revokes are parked, add its original entry with the same ID and URL
  back to `share-providers.toml` by hand.)
