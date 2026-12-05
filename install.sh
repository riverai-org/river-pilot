#!/bin/sh
set -eu

repo=riverai-org/river-pilot
github_base=https://github.com
github_api_base=https://api.github.com
bin="$HOME/.local/bin"
channel=${RIVER_PILOT_CHANNEL:-release}
# Release identities, set before the first release (docs/releasing.md): the
# SHA-256 of the ID of the Apple Developer ID team that signs River Pilot.app,
# which the app's signing team must match, and the updater's minisign public
# key, the key line of crates/installer/src/updater.pub.
team_sha256=9c9713473237326ae843a74bd7cdaa452e0807efde15eecae8d13d4a3bc0f1cc
updater_key=RWQp1UzuNaAnYeBo23T8SUzHb+ZD+Vn9psuSU1U+CT1YXr+/IBmA0hLr

max_metadata_bytes=4194304
max_installer_bytes=268435456
max_archive_bytes=1073741824

fail() {
  echo "River Pilot install: $*" >&2
  exit 1
}

case "$team_sha256 $updater_key" in
  *PLACEHOLDER*) fail "this install.sh has no release identities yet; see docs/releasing.md." ;;
esac

case "$channel" in
  release) channel_tag=river-pilot/latest ;;
  main) channel_tag=river-pilot/main ;;
  *) fail "Invalid River Pilot channel: $channel (expected release or main)" ;;
esac
daemon_command=${RIVER_PILOT_DAEMON_COMMAND:-install}
case "$daemon_command" in
  install|heal) ;;
  *) fail "Invalid RIVER_PILOT_DAEMON_COMMAND: $daemon_command (expected install or heal)" ;;
esac

build_release_tag() {
  case "$channel" in
    release) printf 'river-pilot/%s\n' "$1" ;;
    main) printf 'river-pilot/main-%s\n' "$1" ;;
  esac
}

# Validates a release asset URL from a manifest or pointer, accepting either
# our repository's GitHub asset API URL (returning `api:<path>`) or a direct
# public release download URL (returning `direct:<url>`).
parse_asset_url() {
  pau_url=$1
  case "$pau_url" in
    "https://api.github.com/repos/$repo/releases/assets/"*)
      pau_id=${pau_url##*/}
      case "$pau_id" in ''|*[!0-9]*) fail "Invalid release asset URL: $pau_url" ;; esac
      [ "$pau_url" = "https://api.github.com/repos/$repo/releases/assets/$pau_id" ] || fail "Invalid release asset URL: $pau_url"
      printf 'api:repos/%s/releases/assets/%s\n' "$repo" "$pau_id"
      ;;
    "https://github.com/$repo/releases/download/"*)
      pau_rest=${pau_url#"https://github.com/$repo/releases/download/"}
      LC_ALL=C eval 'case "$pau_rest" in ""|/*|*/|*//*|*[![:alnum:]._/-]*|.|..|./*|../*|*/.|*/..|*/./*|*/../*) fail "Invalid release asset URL: $pau_url" ;; */*) ;; *) fail "Invalid release asset URL: $pau_url" ;; esac'
      printf 'direct:%s\n' "$pau_url"
      ;;
    *) fail "Release asset is outside $repo: $pau_url" ;;
  esac
}

# Rewrites a validated https://github.com/... URL to $github_base (no-op in
# production; lets hermetic local tests point at a scratch HTTP server).
rewrite_github_url() {
  case "$1" in
    https://github.com/*) printf '%s/%s\n' "$github_base" "${1#https://github.com/}" ;;
    *) printf '%s\n' "$1" ;;
  esac
}

# Optional GitHub token from the environment (used only against GitHub's API on
# private-repo or rate-limit fallbacks, never sent to public CDN URLs).
github_token() {
  gt_tok=${GH_TOKEN:-${GITHUB_TOKEN:-}}
  [ -n "$gt_tok" ] || return 1
  case "$gt_tok" in
    *\"*|*\\*|*[![:graph:]]*) return 1 ;;
  esac
  printf '%s' "$gt_tok"
}

# Runs curl with HTTPS-only (including redirects), TLS 1.2+, bounded redirects,
# timeouts, and size cap.
curl_https() {
  ch_max_time=$1
  ch_max_bytes=$2
  shift 2
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 \
    --silent --show-error --location --max-redirs 5 \
    --connect-timeout 30 --max-time "$ch_max_time" \
    --max-filesize "$ch_max_bytes" \
    -H "User-Agent: river-pilot-install" \
    "$@"
}

check_downloaded_size() {
  cds_file=$1
  cds_max_bytes=$2
  cds_label=$3
  [ -f "$cds_file" ] || fail "$cds_label download produced no file."
  cds_size=$(wc -c < "$cds_file" | tr -d '[:space:]')
  if [ "$cds_size" -gt "$cds_max_bytes" ]; then
    rm -f "$cds_file"
    fail "$cds_label exceeded the maximum allowed size ($cds_max_bytes bytes)."
  fi
}

last_http_code=

# Direct unauthenticated HTTPS download (zero GitHub REST API calls).
# Returns 0 on HTTP 200, 2 on HTTP 401/403/404/429 (so caller can fall back for
# private repos or rate limits), and fails on network/5xx/size errors.
fetch_public() {
  fp_url=$1
  fp_dest=$2
  fp_max_time=$3
  fp_max_bytes=$4
  fp_label=$5
  rm -f "$fp_dest"
  fp_status=0
  fp_code=$(curl_https "$fp_max_time" "$fp_max_bytes" -o "$fp_dest" -w '%{http_code}' "$fp_url") || fp_status=$?
  if [ "$fp_status" -ne 0 ]; then
    rm -f "$fp_dest"
    fail "Could not download $fp_label (curl exit $fp_status)."
  fi
  last_http_code=$fp_code
  case "$fp_code" in
    200)
      check_downloaded_size "$fp_dest" "$fp_max_bytes" "$fp_label"
      return 0
      ;;
    401|403|404|429)
      rm -f "$fp_dest"
      return 2
      ;;
    *)
      rm -f "$fp_dest"
      fail "GitHub returned HTTP $fp_code for $fp_label."
      ;;
  esac
}

# Direct HTTPS call to GitHub's REST API, passing any bearer token via stdin
# (`--config -`) so it never appears in process arguments. `fetch_api` tries
# unauthenticated first and only retries with a token on HTTP 401/403/404/429.
curl_api_once() {
  cao_api_path=$1
  cao_accept=$2
  cao_dest=$3
  cao_max_time=$4
  cao_max_bytes=$5
  cao_label=$6
  cao_use_token=$7
  cao_url="$github_api_base/$cao_api_path"
  rm -f "$cao_dest"
  cao_status=0
  if [ "$cao_use_token" = 1 ] && cao_tok=$(github_token); then
    cao_code=$(printf 'header = "Authorization: Bearer %s"\n' "$cao_tok" \
      | curl_https "$cao_max_time" "$cao_max_bytes" \
          -H "Accept: $cao_accept" \
          -H "X-GitHub-Api-Version: 2022-11-28" \
          --config - \
          -o "$cao_dest" -w '%{http_code}' "$cao_url") || cao_status=$?
  else
    cao_code=$(curl_https "$cao_max_time" "$cao_max_bytes" \
      -H "Accept: $cao_accept" \
      -H "X-GitHub-Api-Version: 2022-11-28" \
      -o "$cao_dest" -w '%{http_code}' "$cao_url") || cao_status=$?
  fi
  if [ "$cao_status" -ne 0 ]; then
    rm -f "$cao_dest"
    fail "Could not reach GitHub API for $cao_label (curl exit $cao_status)."
  fi
  last_http_code=$cao_code
  case "$cao_code" in
    200)
      check_downloaded_size "$cao_dest" "$cao_max_bytes" "$cao_label"
      return 0
      ;;
    401|403|404|429)
      rm -f "$cao_dest"
      return 2
      ;;
    *)
      rm -f "$cao_dest"
      fail "GitHub API returned HTTP $cao_code for $cao_label."
      ;;
  esac
}

fetch_api() {
  fa_api_path=$1
  fa_accept=$2
  fa_dest=$3
  fa_max_time=$4
  fa_max_bytes=$5
  fa_label=$6
  # Try unauthenticated first so GH_TOKEN/GITHUB_TOKEN are only sent when
  # GitHub refuses anonymous access (private repo or anonymous rate limit).
  if curl_api_once "$fa_api_path" "$fa_accept" "$fa_dest" "$fa_max_time" "$fa_max_bytes" "$fa_label" 0; then
    return 0
  fi
  fa_unauth_code=$last_http_code
  if github_token > /dev/null 2>&1; then
    if curl_api_once "$fa_api_path" "$fa_accept" "$fa_dest" "$fa_max_time" "$fa_max_bytes" "$fa_label" 1; then
      return 0
    fi
    if { [ "$fa_unauth_code" = 403 ] || [ "$fa_unauth_code" = 429 ]; } && [ "$last_http_code" = 401 ]; then
      last_http_code=$fa_unauth_code
    fi
  fi
  return 2
}

# Runs `gh` only as an optional private-repo fallback, clearing GH_TOKEN and
# GITHUB_TOKEN because direct HTTPS already tried them.
run_gh_fallback() {
  command -v gh > /dev/null 2>&1 || return 127
  env -u GH_TOKEN -u GITHUB_TOKEN GH_PROMPT_DISABLED=1 GH_NO_UPDATE_NOTIFIER=1 NO_COLOR=1 gh "$@"
}

# Invokes the verified installer helper; when handing off to a legacy
# pre-HTTPS installer that passed `gh_can_read_repo`, clears GH_TOKEN and
# GITHUB_TOKEN to match the stored `gh` credentials that were probed.
run_installer() {
  ri_legacy=$1
  shift
  if [ "$ri_legacy" = true ]; then
    env -u GH_TOKEN -u GITHUB_TOKEN "$@"
  else
    "$@"
  fi
}

# Returns 0 only when `gh` is installed AND signed in via its own stored
# credentials (ignoring transient GH_TOKEN/GITHUB_TOKEN shell env vars that
# launchd/systemd background updaters do not inherit).
gh_can_read_repo() {
  run_gh_fallback api "repos/$repo/releases/tags/$channel_tag" > /dev/null 2>&1
}

# Extracts top-level `.body` from a GitHub Release JSON file into $2 without
# requiring jq, plutil, or python3 (falls back to POSIX awk on minimal hosts).
extract_release_body() {
  erb_src=$1
  erb_dest=$2
  if command -v jq > /dev/null 2>&1; then
    if jq -er '.body' "$erb_src" > "$erb_dest" 2> /dev/null; then
      return 0
    fi
  fi
  if [ "$(uname -s)" = Darwin ] && command -v plutil > /dev/null 2>&1; then
    if plutil -extract body raw -o - "$erb_src" > "$erb_dest" 2> /dev/null; then
      return 0
    fi
  fi
  if command -v python3 > /dev/null 2>&1; then
    if python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["body"])' "$erb_src" > "$erb_dest" 2> /dev/null; then
      return 0
    fi
  fi
  awk '
      BEGIN { s = "" }
      { s = s $0 "\n" }
      END {
        n = length(s)
        depth = 0
        in_str = 0
        esc = 0
        for (i = 1; i <= n; i++) {
          c = substr(s, i, 1)
          if (in_str) {
            if (esc) { esc = 0 }
            else if (c == "\\") { esc = 1 }
            else if (c == "\"") { in_str = 0 }
            continue
          }
          if (c == "{") { depth++; continue }
          if (c == "}") { depth--; continue }
          if (c == "\"" && depth == 1 && substr(s, i, 6) == "\"body\"") {
            rest = substr(s, i + 6)
            if (match(rest, /^[ \t\r\n]*:[ \t\r\n]*"/)) {
              j = i + 6 + RLENGTH
              out = ""
              while (j <= n) {
                ch = substr(s, j, 1)
                if (ch == "\"") { print out; exit 0 }
                if (ch == "\\") {
                  j++
                  if (j > n) exit 1
                  e = substr(s, j, 1)
                  if (e == "\"" || e == "\\" || e == "/") out = out e
                  else if (e == "n") out = out "\n"
                  else if (e == "r") out = out "\r"
                  else if (e == "t") out = out "\t"
                  else out = out "\\" e
                } else {
                  out = out ch
                }
                j++
              }
              exit 1
            }
          }
          if (c == "\"") { in_str = 1 }
        }
        exit 1
      }
    ' "$erb_src" > "$erb_dest"
}

# Extracts a flat JSON string field (`build_id`) from $1 without requiring jq.
extract_build_id() {
  ebi_src=$1
  if command -v jq > /dev/null 2>&1; then
    if ebi_out=$(jq -er '.build_id | select(type == "string")' "$ebi_src" 2> /dev/null) && [ -n "$ebi_out" ]; then
      printf '%s\n' "$ebi_out"
      return 0
    fi
  fi
  if [ "$(uname -s)" = Darwin ] && command -v plutil > /dev/null 2>&1; then
    if ebi_out=$(plutil -extract build_id raw -o - "$ebi_src" 2> /dev/null) && [ -n "$ebi_out" ]; then
      printf '%s\n' "$ebi_out"
      return 0
    fi
  fi
  if command -v python3 > /dev/null 2>&1; then
    if ebi_out=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); v=d["build_id"]; assert isinstance(v,str); print(v)' "$ebi_src" 2> /dev/null) && [ -n "$ebi_out" ]; then
      printf '%s\n' "$ebi_out"
      return 0
    fi
  fi
  tr -d '\r\n' < "$ebi_src" | sed -n 's/.*"build_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p'
}

# Finds an asset's API path by exact name in a GitHub Release JSON file, with a
# POSIX awk fallback for minimal Linux hosts without jq or python3.
extract_release_asset_path() {
  erap_src=$1
  erap_name=$2
  if command -v jq > /dev/null 2>&1; then
    erap_url=$(jq -er --arg name "$erap_name" '.assets[] | select(.name == $name) | .url' "$erap_src") || return 1
  elif command -v python3 > /dev/null 2>&1; then
    erap_url=$(python3 -c 'import json,sys; r=json.load(open(sys.argv[1])); print(next(a["url"] for a in r.get("assets",[]) if a.get("name")==sys.argv[2]))' "$erap_src" "$erap_name") || return 1
  else
    erap_url=$(awk -v target="$erap_name" -v prefix="https://api.github.com/repos/$repo/releases/assets/" '
      BEGIN { s = "" }
      { s = s $0 "\n" }
      END {
        if (!match(s, /"assets"[ \t\r\n]*:[ \t\r\n]*\[/)) exit 1
        rest = substr(s, RSTART + RLENGTH)
        target_re = target
        gsub(/[][\\.^$*+?(){}|]/, "\\\\&", target_re)
        prefix_re = prefix
        gsub(/[][\\.^$*+?(){}|]/, "\\\\&", prefix_re)
        n = length(rest)
        depth = 0; in_str = 0; esc = 0; obj_start = 0
        for (i = 1; i <= n; i++) {
          c = substr(rest, i, 1)
          if (in_str) {
            if (esc) { esc = 0 }
            else if (c == "\\") { esc = 1 }
            else if (c == "\"") { in_str = 0 }
            continue
          }
          if (c == "\"") { in_str = 1; continue }
          if (c == "]" && depth == 0) break
          if (c == "{") {
            if (depth == 0) obj_start = i
            depth++
          } else if (c == "}") {
            depth--
            if (depth == 0 && obj_start > 0) {
              obj = substr(rest, obj_start, i - obj_start + 1)
              if (match(obj, "\"name\"[ \t\r\n]*:[ \t\r\n]*\"" target_re "\"")) {
                if (match(obj, "\"url\"[ \t\r\n]*:[ \t\r\n]*\"" prefix_re "[0-9]+\"")) {
                  m = substr(obj, RSTART, RLENGTH)
                  sub(/^"url"[ \t\r\n]*:[ \t\r\n]*"/, "", m)
                  sub(/"$/, "", m)
                  print m
                  exit 0
                }
              }
              obj_start = 0
            }
          }
        }
        exit 1
      }
    ' "$erap_src") || return 1
  fi
  erap_parsed=$(parse_asset_url "$erap_url")
  case "$erap_parsed" in
    api:*) printf '%s\n' "${erap_parsed#api:}" ;;
    *) return 1 ;;
  esac
}

# Downloads the authoritative channel pointer JSON (`build_id`, `manifest_url`)
# into $1 from the pointer release's `.body` via direct HTTPS (unauthenticated
# first, falling back to GH_TOKEN/GITHUB_TOKEN and optional `gh` CLI only when
# GitHub refuses anonymous access). Fails closed on rate limit instead of
# substituting `/releases/latest`, which can lag behind a DMG-less rollback.
fetch_channel() {
  fc_dest=$1
  if fetch_api "repos/$repo/releases/tags/$channel_tag" \
      "application/vnd.github+json" "$tmp/channel-release.json" 60 "$max_metadata_bytes" \
      "the $channel_tag release"; then
    if extract_release_body "$tmp/channel-release.json" "$tmp/channel-body.json"; then
      mv -f "$tmp/channel-body.json" "$fc_dest"
      return 0
    fi
    rm -f "$tmp/channel-body.json"
  fi
  fc_api_code=$last_http_code
  rm -f "$tmp/channel-gh.json"
  if run_gh_fallback api "repos/$repo/releases/tags/$channel_tag" --jq '.body' > "$tmp/channel-gh.json" 2> /dev/null; then
    check_downloaded_size "$tmp/channel-gh.json" "$max_metadata_bytes" "the $channel_tag channel"
    mv -f "$tmp/channel-gh.json" "$fc_dest"
    return 0
  fi
  rm -f "$tmp/channel-gh.json"
  rm -f "$fc_dest"
  if [ "$fc_api_code" = 403 ] || [ "$fc_api_code" = 429 ]; then
    fail "GitHub API rate limit exceeded while reading the $channel_tag release (HTTP $fc_api_code). Try again later, or set GITHUB_TOKEN / run 'gh auth login'."
  fi
  fail "Cannot read the $channel_tag release of $repo (HTTP ${fc_api_code:-unknown}). If the repository is private, set GITHUB_TOKEN or install GitHub CLI and run 'gh auth login'."
}

# Downloads a release asset into $4: validates the manifest/pointer URL first,
# tries direct public CDN `$github_base/$repo/releases/download/$tag/$filename`
# (zero API calls, zero `gh`), and falls back to GitHub's asset API via HTTPS
# (with optional GITHUB_TOKEN) and then optional `gh` CLI only on 401/403/404.
fetch_manifest_asset() {
  fma_tag=$1
  fma_filename=$2
  fma_manifest_url=$3
  fma_dest=$4
  fma_max_time=$5
  fma_max_bytes=$6
  fma_label=$7

  fma_parsed=$(parse_asset_url "$fma_manifest_url")
  case "$fma_parsed" in
    direct:*)
      fma_direct_url=$(rewrite_github_url "${fma_parsed#direct:}")
      fma_api_path=
      ;;
    api:*)
      fma_direct_url="$github_base/$repo/releases/download/$fma_tag/$fma_filename"
      fma_api_path=${fma_parsed#api:}
      ;;
  esac

  if fetch_public "$fma_direct_url" "$fma_dest" "$fma_max_time" "$fma_max_bytes" "$fma_label"; then
    return 0
  fi
  if [ -n "$fma_api_path" ]; then
    if fetch_api "$fma_api_path" "application/octet-stream" "$fma_dest" "$fma_max_time" "$fma_max_bytes" "$fma_label"; then
      return 0
    fi
    if run_gh_fallback api -H 'Accept: application/octet-stream' "$fma_api_path" > "$fma_dest" 2> /dev/null; then
      check_downloaded_size "$fma_dest" "$fma_max_bytes" "$fma_label"
      return 0
    fi
  fi
  rm -f "$fma_dest"
  fail "Cannot download $fma_label from $repo (HTTP ${last_http_code:-unknown}). If the repository is private, set GITHUB_TOKEN or install GitHub CLI and run 'gh auth login'."
}

install_river_pilot() {
  app="/Applications/River Pilot.app"
  bundle_id=ai.river.pilot
  # This app's own processes, its window and the daemon it runs from its
  # bundle: never another app's `river-pilot`, such as one beside it under
  # another name that takes turns on the same data.
  running_pattern="^$(printf '%s' "$app/Contents/MacOS/river-pilot" | sed 's/[][\.*^$+?(){}|]/\\&/g')( |\$)"

  check_not_running() {
    if pgrep -f "$running_pattern" > /dev/null; then
      fail "Quit River Pilot before installing. The running app was not changed."
    else
      status=$?
      [ "$status" -eq 1 ] || fail "Cannot check whether River Pilot is running (pgrep exit $status)."
    fi
  }

  # The app bundle the launcher at $1 runs, as this script or the installer
  # quotes it; empty when it names none.
  launcher_target() {
    sed -n -e 's/.*daemon|move) exec "\(.*\)\/Contents\/MacOS\/river-pilot".*/\1/p' \
      -e "s/.*daemon|move) exec '\\(.*\\)\\/Contents\\/MacOS\\/river-pilot'.*/\\1/p" "$1" | head -n 1
  }

  # Whether this app may replace the launcher at $1: nothing is there, or it
  # runs this app, or a bundle with this app's identifier (a copy that
  # moved). Any other launcher, another app's above all, stays as it is.
  own_launcher() {
    [ -e "$1" ] || [ -L "$1" ] || return 0
    target=$(launcher_target "$1")
    [ -n "$target" ] || return 1
    [ "$target" = "$app" ] && return 0
    [ -f "$target/Contents/Info.plist" ] \
      && [ "$(plutil -extract CFBundleIdentifier raw -o - "$target/Contents/Info.plist" 2> /dev/null)" = "$bundle_id" ]
  }

  verify_archive_entries() {
    LC_ALL=C tar -Ptzf "$1" > "$tmp/tar.names" || fail "Cannot list River-Pilot.app.tar.gz entries."
    LC_ALL=C tar -Ptzvf "$1" > "$tmp/tar.list" || fail "Cannot inspect River-Pilot.app.tar.gz entries."
    awk '
      function reject(msg) {
        printf "River Pilot install: unsafe archive entry: %s\n", msg > "/dev/stderr"
        failed = 1
        exit 1
      }
      function valid_path(p, is_dir, allow_top_appledouble,    norm, n, parts, i) {
        if (p == "" || substr(p, 1, 1) == "/") return ""
        norm = p
        if (substr(norm, 1, 2) == "./") norm = substr(norm, 3)
        if (is_dir) sub(/\/$/, "", norm)
        if (norm == "") return ""
        n = split(norm, parts, "/")
        for (i = 1; i <= n; i++) {
          if (parts[i] == "" || parts[i] == "." || parts[i] == "..") return ""
        }
        if (parts[1] == "River Pilot.app") return norm
        if (allow_top_appledouble && n == 1 && parts[1] == "._River Pilot.app") return norm
        return ""
      }
      function check_symlink_target(norm_name, target,    dir, depth, parts, tn, tparts, i, c) {
        if (target == "" || substr(target, 1, 1) == "/") reject("absolute or empty symlink target for " norm_name ": " target)
        dir = norm_name
        sub(/\/[^\/]+$/, "", dir)
        if (dir == norm_name) reject("top-level symlink not allowed: " norm_name)
        depth = split(dir, parts, "/")
        if (depth < 1 || parts[1] != "River Pilot.app") reject("symlink outside River Pilot.app: " norm_name)
        tn = split(target, tparts, "/")
        for (i = 1; i <= tn; i++) {
          c = tparts[i]
          if (c == "" || c == ".") continue
          if (c == "..") {
            depth--
            if (depth < 1) reject("symlink escapes River Pilot.app: " norm_name " -> " target)
          } else {
            depth++
            parts[depth] = c
          }
        }
        if (depth < 1 || parts[1] != "River Pilot.app") reject("symlink escapes River Pilot.app: " norm_name " -> " target)
      }
      NR == FNR {
        names[FNR] = $0
        n_names = FNR
        next
      }
      {
        n_list = FNR
        if (FNR > n_names) reject("archive listing mismatch")
        raw = names[FNR]
        type = substr($0, 1, 1)
        if (type != "-" && type != "d" && type != "l" && type != "h") {
          reject("unsupported entry type (" type ") for " raw)
        }
        rest = $0
        if (!sub(/^[dlh-][^ ]+ +[^ ]+ +[0-9]+ +[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9] +[0-9][0-9]:[0-9][0-9] /, "", rest) &&
            !sub(/^[dlh-][^ ]+ +[0-9]+ +[^ ]+ +[^ ]+ +[0-9]+ +[A-Z][a-z][a-z] +[0-9]+ +([0-9][0-9]:[0-9][0-9]|[0-9][0-9][0-9][0-9]) /, "", rest)) {
          reject("unparseable archive metadata: " $0)
        }
        norm = valid_path(raw, type == "d", type == "-")
        if (norm == "") reject("disallowed path: " raw)
        if (norm == "River Pilot.app") {
          if (type != "d") reject("River Pilot.app must be a directory")
          has_app = 1
        } else if (substr(norm, 1, 16) == "River Pilot.app/") {
          has_app = 1
        }
        key = tolower(norm)
        if (type == "-" || type == "d") {
          if (rest != raw) reject("unparseable archive entry: " raw)
          non_symlinks[key] = 1
        } else if (type == "l") {
          if (norm == "River Pilot.app" || norm == "._River Pilot.app") reject("disallowed symlink: " raw)
          prefix = raw " -> "
          if (length(rest) <= length(prefix) || substr(rest, 1, length(prefix)) != prefix) {
            reject("unparseable symlink entry: " raw)
          }
          target = substr(rest, length(prefix) + 1)
          check_symlink_target(norm, target)
          symlinks[key] = 1
        } else if (type == "h") {
          if (norm == "River Pilot.app" || norm == "._River Pilot.app") reject("disallowed hardlink: " raw)
          prefix = raw " link to "
          if (length(rest) <= length(prefix) || substr(rest, 1, length(prefix)) != prefix) {
            reject("unparseable hardlink entry: " raw)
          }
          target = substr(rest, length(prefix) + 1)
          tnorm = valid_path(target, 0, 0)
          if (tnorm == "" || tnorm == "River Pilot.app") reject("disallowed hardlink target for " raw ": " target)
          hardlinks[++n_hardlinks] = tnorm
          non_symlinks[key] = 1
        }
        if (norm != "._River Pilot.app") {
          entries[++n_entries] = norm
        }
      }
      END {
        if (failed) exit 1
        if (n_names == 0 || n_names != n_list) reject("empty or mismatched archive listing")
        if (!has_app) reject("archive does not contain River Pilot.app")
        for (p in symlinks) {
          if (p in non_symlinks) reject("conflicting symlink and non-symlink entry: " p)
        }
        for (i = 1; i <= n_entries; i++) {
          p = tolower(entries[i])
          while (index(p, "/") > 0) {
            sub(/\/[^\/]+$/, "", p)
            if (p in symlinks) reject("entry traverses symlink " p ": " entries[i])
          }
        }
        for (i = 1; i <= n_hardlinks; i++) {
          p = tolower(hardlinks[i])
          if (p in symlinks) reject("hardlink targets symlink: " hardlinks[i])
          while (index(p, "/") > 0) {
            sub(/\/[^\/]+$/, "", p)
            if (p in symlinks) reject("hardlink target traverses symlink " p ": " hardlinks[i])
          }
        }
      }
    ' "$tmp/tar.names" "$tmp/tar.list" || exit 1
  }

  [ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || fail "River Pilot requires an Apple silicon Mac."
  os_version=$(sw_vers -productVersion)
  [ "${os_version%%.*}" -ge 14 ] || fail "River Pilot requires macOS 14 or newer (found $os_version)."
  command -v curl > /dev/null || fail "curl is required."
  if ! command -v minisign > /dev/null && ! command -v gh > /dev/null; then
    fail "Cannot verify River Pilot before extraction: install minisign ('brew install minisign') and rerun, or download River-Pilot.dmg from https://github.com/$repo/releases/latest."
  fi
  check_not_running
  [ ! -L "$app" ] || fail "$app is a symlink; refusing to replace it."
  [ ! -e "$app" ] || [ -d "$app" ] || fail "$app is not an app directory."
  if [ -d "$app" ] && existing=$(plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist" 2> /dev/null) \
    && [ "$existing" != "$bundle_id" ]; then
    fail "$app is another app ($existing), and this script never replaces it. Move it aside, or install River Pilot by hand under another name."
  fi
  tmp=$(mktemp -d /Applications/.river-pilot-install.XXXXXX) || fail "Cannot write to /Applications."
  chmod 700 "$tmp"
  launcher=
  installed=false
  cleanup() {
    status=$?
    trap - EXIT
    if [ "$installed" = false ] && [ -d "$tmp/previous.app" ]; then
      if [ -e "$app" ] && ! mv "$app" "$tmp/failed.app"; then
        echo "River Pilot install: previous app is preserved at $tmp/previous.app; cannot move failed install" >&2
        exit 1
      fi
      if ! mv "$tmp/previous.app" "$app"; then
        echo "River Pilot install: restore failed; previous app is preserved at $tmp/previous.app" >&2
        exit 1
      fi
    fi
    rm -rf "$tmp"
    if [ -n "$launcher" ]; then rm -f "$launcher"; fi
    exit "$status"
  }
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  echo "Downloading the newest River Pilot $channel manifest"
  fetch_channel "$tmp/channel.json"
  build_id=$(plutil -extract build_id raw -o - "$tmp/channel.json")
  [ "${#build_id}" -eq 15 ] || fail "Invalid build ID: $build_id"
  printf '%s\n' "$build_id" | grep -Eq '^[0-9]{6}-[0-9a-f]{8}$' || fail "Invalid build ID: $build_id"
  tag=$(build_release_tag "$build_id")
  manifest_url=$(plutil -extract manifest_url raw -o - "$tmp/channel.json")
  fetch_manifest_asset "$tag" latest.json "$manifest_url" "$tmp/latest.json" 60 "$max_metadata_bytes" "River Pilot $build_id manifest"
  [ "$(plutil -extract build_id raw -o - "$tmp/latest.json")" = "$build_id" ] || fail "Channel and manifest build IDs differ."
  archive_url=$(plutil -extract platforms.darwin-aarch64.url raw -o - "$tmp/latest.json")
  echo "Downloading River Pilot $build_id"
  fetch_manifest_asset "$tag" River-Pilot.app.tar.gz "$archive_url" "$tmp/River-Pilot.app.tar.gz" 900 "$max_archive_bytes" "River Pilot $build_id"
  archive_sig=$(plutil -extract platforms.darwin-aarch64.signature raw -o - "$tmp/latest.json") \
    || fail "Manifest has no signature for River-Pilot.app.tar.gz."
  [ -n "$archive_sig" ] || fail "Manifest has an empty signature for River-Pilot.app.tar.gz."
  printf '%s' "$archive_sig" | tr -d '[:space:]' | base64 --decode > "$tmp/River-Pilot.app.minisig" \
    || fail "Cannot decode River-Pilot.app.tar.gz signature."
  [ -s "$tmp/River-Pilot.app.minisig" ] || fail "Cannot decode River-Pilot.app.tar.gz signature."
  echo "Verifying River Pilot $build_id archive"
  if command -v minisign > /dev/null; then
    minisign -V -q -m "$tmp/River-Pilot.app.tar.gz" -P "$updater_key" -x "$tmp/River-Pilot.app.minisig" \
      || fail "River Pilot $build_id does not carry a valid River Pilot updater signature."
  elif command -v gh > /dev/null; then
    gh attestation verify "$tmp/River-Pilot.app.tar.gz" --repo "$repo" \
      --signer-workflow "$repo/.github/workflows/river-pilot.yml" > /dev/null \
      || fail "Cannot verify River Pilot $build_id before extraction (gh attestation verify failed; install minisign with 'brew install minisign' or update gh)."
  else
    fail "Cannot verify River Pilot $build_id before extraction: install minisign ('brew install minisign') and rerun, or download River-Pilot.dmg from https://github.com/$repo/releases/latest."
  fi
  verify_archive_entries "$tmp/River-Pilot.app.tar.gz"
  mkdir -m 700 "$tmp/stage"
  tar --no-same-permissions -xzf "$tmp/River-Pilot.app.tar.gz" -C "$tmp/stage"
  for entry in "$tmp/stage"/* "$tmp/stage"/.[!.]* "$tmp/stage"/..?*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    base=${entry##*/}
    case "$base" in
      "River Pilot.app") ;;
      "._River Pilot.app") [ -f "$entry" ] && [ ! -L "$entry" ] || fail "Archive extracted unexpected entry: $base" ;;
      *) fail "Archive extracted unexpected entry: $base" ;;
    esac
  done
  staged="$tmp/stage/River Pilot.app"
  [ -d "$staged" ] && [ ! -L "$staged" ] || fail "Archive does not contain River Pilot.app."
  [ "$(plutil -extract RiverPilotBuildID raw -o - "$staged/Contents/Info.plist")" = "$build_id" ] || fail "Downloaded app build ID does not match $build_id."
  [ "$(plutil -extract CFBundleIdentifier raw -o - "$staged/Contents/Info.plist")" = "$bundle_id" ] || fail "Downloaded app has the wrong bundle identifier."
  [ "$(lipo -archs "$staged/Contents/MacOS/river-pilot")" = arm64 ] || fail "Downloaded app is not arm64."
  echo "Verifying the Apple signature and notarization"
  team=$(codesign -dv "$staged" 2>&1 | sed -n 's/^TeamIdentifier=//p')
  printf '%s\n' "$team" | grep -Eqx '[A-Z0-9]{10}' || fail "Downloaded app is not signed by an Apple Developer ID team."
  [ "$(printf '%s' "$team" | shasum -a 256 | cut -d' ' -f1)" = "$team_sha256" ] || fail "Downloaded app is signed by another Apple team ($team)."
  codesign --verify --deep --strict --test-requirement "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"$team\" and identifier \"$bundle_id\"" "$staged"
  xcrun stapler validate "$staged"
  spctl --assess --type execute "$staged"

  # Older builds' bundled updater still requires an authenticated `gh` for
  # future updates; refuse installing them before touching $bin or $app when
  # `gh` cannot read this repository.
  legacy_installer=false
  if [ ! -x "$staged/Contents/MacOS/river-pilot-installer" ] \
    || ! "$staged/Contents/MacOS/river-pilot-installer" supports direct-https > /dev/null 2>&1; then
    if ! gh_can_read_repo; then
      fail "River Pilot $build_id's updater requires an authenticated GitHub CLI (gh) for future updates. Wait for a newer release or install GitHub CLI and run 'gh auth login'."
    fi
    legacy_installer=true
  fi

  mkdir -p "$bin"
  launcher=$(mktemp "$bin/.river-pilot.XXXXXX")
  cat > "$launcher" <<EOF
#!/bin/sh
set -eu
case "\${1:-}" in daemon|move) exec "$app/Contents/MacOS/river-pilot" "\$@";; esac
project=\$(cd "\${1:-.}" && pwd)
umask 077
log_dir="\${XDG_STATE_HOME:-\$HOME/.local/state}/river-pilot"
mkdir -p "\$log_dir"
date -u >> "\$log_dir/launch.log"
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 "$app/Contents/MacOS/river-pilot" "\$project" >> "\$log_dir/launch.log" 2>&1 &)
echo "River Pilot startup log: \$log_dir/launch.log"
EOF
  chmod +x "$launcher"
  check_not_running
  run="run 'river-pilot [dir]' ($bin must be on PATH) or open $app"
  if own_launcher "$bin/river-pilot"; then
    mv -f "$launcher" "$bin/river-pilot"
  else
    # Another app's command, or one this app cannot tell is its own,
    # stays as it is.
    rm -f "$launcher"
    other=$(launcher_target "$bin/river-pilot")
    echo "Left $bin/river-pilot as it is: it opens ${other:-another program}, not $app."
    run="open $app"
  fi
  launcher=
  if [ -x "$staged/Contents/MacOS/river-pilot-installer" ]; then
    run_installer "$legacy_installer" "$staged/Contents/MacOS/river-pilot-installer" install --channel "$channel" --bundle "$staged"
    installed=true
    echo "Installed River Pilot $build_id; $run"
    return
  fi
  if [ -d "$app" ]; then mv "$app" "$tmp/previous.app"; fi
  mv "$staged" "$app"
  installed=true
  echo "Installed River Pilot $build_id; $run"
}

install_daemon() {
  arch=$1
  installer_asset="river-pilot-installer-linux-$arch"
  for tool in curl minisign; do
    command -v "$tool" > /dev/null || fail "$tool is required; install it (for example: sudo apt-get install -y $tool)."
  done
  command -v systemctl > /dev/null || fail "river-pilot-daemon runs as a systemd --user service; this host has no systemctl."
  tmp=$(mktemp -d) || fail "Cannot create a temporary directory."
  chmod 700 "$tmp"
  staged_installer=
  trap 'rm -rf "$tmp"; if [ -n "${staged_installer:-}" ]; then rm -f "$staged_installer"; fi' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  echo "Reading the River Pilot $channel channel from $repo"
  fetch_channel "$tmp/channel.json"
  build_id=$(extract_build_id "$tmp/channel.json") || fail "Cannot read the build ID from $channel_tag."
  printf '%s\n' "$build_id" | grep -Eqx '[0-9]{6}-[0-9a-f]{8}' || fail "Invalid build ID: $build_id"
  tag=$(build_release_tag "$build_id")
  echo "Downloading $installer_asset $build_id"
  downloaded=false
  if fetch_public "$github_base/$repo/releases/download/$tag/$installer_asset" \
      "$tmp/$installer_asset" 900 "$max_installer_bytes" "$installer_asset" \
    && fetch_public "$github_base/$repo/releases/download/$tag/$installer_asset.sig" \
      "$tmp/$installer_asset.sig" 60 "$max_metadata_bytes" "$installer_asset.sig"; then
    downloaded=true
  else
    rm -f "$tmp/$installer_asset" "$tmp/$installer_asset.sig"
    if fetch_api "repos/$repo/releases/tags/$tag" "application/vnd.github+json" \
        "$tmp/build-release.json" 60 "$max_metadata_bytes" "the $tag release" \
      && bin_api=$(extract_release_asset_path "$tmp/build-release.json" "$installer_asset") \
      && sig_api=$(extract_release_asset_path "$tmp/build-release.json" "$installer_asset.sig") \
      && fetch_api "$bin_api" "application/octet-stream" "$tmp/$installer_asset" 900 "$max_installer_bytes" "$installer_asset" \
      && fetch_api "$sig_api" "application/octet-stream" "$tmp/$installer_asset.sig" 60 "$max_metadata_bytes" "$installer_asset.sig"; then
      downloaded=true
    else
      rm -f "$tmp/$installer_asset" "$tmp/$installer_asset.sig"
      if run_gh_fallback release download "$tag" --repo "$repo" --dir "$tmp" --clobber \
          --pattern "$installer_asset" --pattern "$installer_asset.sig" 2> /dev/null; then
        check_downloaded_size "$tmp/$installer_asset" "$max_installer_bytes" "$installer_asset"
        check_downloaded_size "$tmp/$installer_asset.sig" "$max_metadata_bytes" "$installer_asset.sig"
        downloaded=true
      fi
    fi
  fi
  [ "$downloaded" = true ] \
    || fail "Cannot download $installer_asset from the $tag release (HTTP ${last_http_code:-unknown}). If the repository is private, set GITHUB_TOKEN or install GitHub CLI and run 'gh auth login'."
  base64 -d < "$tmp/$installer_asset.sig" > "$tmp/river-pilot-installer.minisig"
  minisign -V -q -m "$tmp/$installer_asset" -P "$updater_key" -x "$tmp/river-pilot-installer.minisig" \
    || fail "river-pilot-installer $build_id does not carry a valid River Pilot updater signature."
  # Stage under $bin (not /tmp, which may be mounted noexec) and verify direct
  # HTTPS capability BEFORE replacing an existing helper on disk unless `gh` is
  # authenticated to read this repository.
  mkdir -p "$bin"
  staged_installer="$bin/.river-pilot-installer.$$"
  install -m 0755 "$tmp/$installer_asset" "$staged_installer"
  legacy_installer=false
  if ! "$staged_installer" supports direct-https > /dev/null 2>&1; then
    if ! gh_can_read_repo; then
      fail "River Pilot $build_id's installer requires an authenticated GitHub CLI (gh) to install the daemon. Wait for a newer release or install GitHub CLI and run 'gh auth login'."
    fi
    legacy_installer=true
  fi
  mv -f "$staged_installer" "$bin/river-pilot-installer"
  staged_installer=
  config="${RIVER_PILOT_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/river-pilot}/config.toml"
  if [ ! -s "$config" ]; then
    mkdir -p "$(dirname "$config")"
    (umask 077; rm -f "$config.tmp" && printf '[remoteControl]\nenabled = true\n' > "$config.tmp") \
      && mv -f "$config.tmp" "$config" \
      || fail "Cannot write $config."
    echo "Seeded $config with remote control on"
  fi
  case "$daemon_command" in
    install) run_installer "$legacy_installer" "$bin/river-pilot-installer" install --daemon --channel "$channel" ;;
    heal) run_installer "$legacy_installer" "$bin/river-pilot-installer" heal --daemon ;;
  esac
}

# The desktop app on Linux: the channel's signed bundle from GitHub, which
# its own river-pilot-installer then installs under ~/.local/lib/river-pilot with a menu
# entry, the `river-pilot` launcher, and an hourly update timer.
install_desktop() {
  arch=$(uname -m)
  case "$arch" in aarch64|x86_64) ;; *) fail "The River Pilot desktop needs Linux on x86_64 or aarch64 (found $arch)." ;; esac
  for tool in curl jq minisign tar; do
    command -v "$tool" > /dev/null || fail "Install $tool first (for example: sudo apt-get install -y $tool)."
  done
  command -v systemctl > /dev/null || fail "River Pilot schedules its updates with a systemd user timer; this host has no systemctl."
  lib="$HOME/.local/lib/river-pilot"
  mkdir -p "$lib"
  # Beside the install path, so the installer moves the bundle in place.
  tmp=$(mktemp -d "$lib/.install.XXXXXX") || fail "Cannot write to $lib."
  chmod 700 "$tmp"
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  echo "Reading the River Pilot $channel channel"
  fetch_channel "$tmp/channel.json"
  build_id=$(jq -er '.build_id' "$tmp/channel.json")
  printf '%s\n' "$build_id" | grep -Eqx '[0-9]{6}-[0-9a-f]{8}' || fail "Invalid build ID: $build_id"
  tag=$(build_release_tag "$build_id")
  manifest_url=$(jq -er '.manifest_url' "$tmp/channel.json")
  fetch_manifest_asset "$tag" latest.json "$manifest_url" "$tmp/latest.json" 60 "$max_metadata_bytes" "River Pilot $build_id manifest"
  [ "$(jq -er '.build_id' "$tmp/latest.json")" = "$build_id" ] || fail "Channel and manifest build IDs differ."
  platform="linux-desktop-$arch"
  jq -e --arg p "$platform" '.platforms[$p]' "$tmp/latest.json" > /dev/null \
    || fail "River Pilot $build_id has no $platform build yet."
  echo "Downloading River Pilot $build_id for $arch"
  archive_url=$(jq -er --arg p "$platform" '.platforms[$p].url' "$tmp/latest.json")
  fetch_manifest_asset "$tag" "River-Pilot-$platform.tar.gz" "$archive_url" "$tmp/River-Pilot.tar.gz" 900 "$max_archive_bytes" "River Pilot $build_id ($platform)"
  jq -er --arg p "$platform" '.platforms[$p].signature' "$tmp/latest.json" | base64 -d > "$tmp/River-Pilot.minisig"
  minisign -V -q -m "$tmp/River-Pilot.tar.gz" -P "$updater_key" -x "$tmp/River-Pilot.minisig" \
    || fail "River Pilot $build_id does not carry a valid River Pilot updater signature."
  mkdir -m 700 "$tmp/stage"
  tar -xzf "$tmp/River-Pilot.tar.gz" -C "$tmp/stage"
  staged="$tmp/stage/River Pilot"
  [ -d "$staged" ] && [ ! -L "$staged" ] || fail "The archive does not contain a River Pilot bundle."
  [ "$(jq -er '.RiverPilotBuildID' "$staged/bundle.json")" = "$build_id" ] || fail "The downloaded bundle is not build $build_id."
  legacy_installer=false
  if [ ! -x "$staged/river-pilot-installer" ] \
    || ! "$staged/river-pilot-installer" supports direct-https > /dev/null 2>&1; then
    if ! gh_can_read_repo; then
      fail "River Pilot $build_id's updater requires an authenticated GitHub CLI (gh) for future updates. Wait for a newer release or install GitHub CLI and run 'gh auth login'."
    fi
    legacy_installer=true
  fi
  run_installer "$legacy_installer" "$staged/river-pilot-installer" install --channel "$channel" --bundle "$staged"
  echo "Run 'river-pilot [dir]' ($bin must be on PATH) or open River Pilot from the app menu"
}

# A Linux desktop session installs the desktop app; a machine without one,
# river-pilot-daemon. RIVER_PILOT_TARGET=daemon or desktop overrides it.
linux_target=${RIVER_PILOT_TARGET:-}
if [ -z "$linux_target" ]; then
  linux_target=daemon
  if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    linux_target=desktop
  fi
fi
case "$(uname -s)-$linux_target" in
  Darwin-*) install_river_pilot < /dev/null ;;
  Linux-daemon)
    arch=$(uname -m)
    case "$arch" in
      aarch64|x86_64) install_daemon "$arch" < /dev/null ;;
      *) fail "river-pilot-daemon installs on Linux x86_64 or aarch64 (found Linux $arch); for the desktop app, run this in a desktop session or set RIVER_PILOT_TARGET=desktop." ;;
    esac
    ;;
  Linux-desktop) install_desktop < /dev/null ;;
  Linux-*) fail "Invalid RIVER_PILOT_TARGET: $linux_target (expected daemon or desktop)" ;;
  *) fail "River Pilot installs on an Apple silicon Mac or Linux (found $(uname -s) $(uname -m))." ;;
esac
