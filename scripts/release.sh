#!/usr/bin/env bash
set -euo pipefail

mode=${1:-validate}
[ "$#" -le 1 ] || { echo "Usage: release.sh [validate|publish]" >&2; exit 1; }
case "$mode" in validate|publish) ;; *) echo "Invalid release mode: $mode" >&2; exit 1 ;; esac
channel=${RIVER_PILOT_CHANNEL:-release}
case "$channel" in release|main) ;; *) echo "Invalid release channel: $channel" >&2; exit 1 ;; esac
auto_release=false
case "${GITHUB_EVENT_NAME:-}:$channel" in
  workflow_dispatch:*) ;;
  push:main) [ "${GITHUB_REF:-}" = refs/heads/main ] || { echo "Main builds require a push to main" >&2; exit 1; } ;;
  push:release)
    case "${GITHUB_REF:-}" in
      refs/tags/release-*) ;;
      refs/heads/main)
        if [ "${AUTO_RELEASE_MAIN:-false}" = true ] && [ "$mode" = publish ]; then
          auto_release=true
        else
          echo "Release builds from a push require a release-* tag" >&2
          exit 1
        fi ;;
      *) echo "Release builds from a push require a release-* tag" >&2; exit 1 ;;
    esac ;;
  *) echo "Signing requires a workflow dispatch, a release-* tag, or a main-channel push to main" >&2; exit 1 ;;
esac
: "${RIVER_PILOT_BUILD_ID:?Missing RIVER_PILOT_BUILD_ID}"
: "${RIVER_PILOT_VERSION:?Missing RIVER_PILOT_VERSION}"
: "${RIVER_PILOT_BUNDLE_VERSION:?Missing RIVER_PILOT_BUNDLE_VERSION}"
: "${RIVER_PILOT_COMMIT_SHA:?Missing RIVER_PILOT_COMMIT_SHA}"
: "${GITHUB_REPOSITORY:?Missing GITHUB_REPOSITORY}"
: "${RUNNER_TEMP:?Missing RUNNER_TEMP}"
if [ -n "${APP:-}" ]; then
  APP=$(realpath "$APP")
fi
if [ -n "${WINDOWS_ASSETS:-}" ]; then
  WINDOWS_ASSETS=$(realpath "$WINDOWS_ASSETS")
fi
cd "$(dirname "$0")/.."

metadata=$(python3 scripts/build-metadata.py --channel "$channel")
jq -e --arg build_id "$RIVER_PILOT_BUILD_ID" --arg version "$RIVER_PILOT_VERSION" \
  --arg bundle_version "$RIVER_PILOT_BUNDLE_VERSION" --arg sha "$RIVER_PILOT_COMMIT_SHA" \
  '.build_id == $build_id and .version == $version and .bundle_version == $bundle_version and .commit_sha == $sha' <<< "$metadata" > /dev/null || {
  echo "Build metadata does not match the selected commit" >&2
  exit 1
}
build_timestamp=$(jq -er '.build_timestamp | select(type == "number" and . > 0 and (. == floor))' <<< "$metadata") || {
  echo "Build metadata has an invalid build_timestamp" >&2
  exit 1
}
if [ -n "${RIVER_PILOT_BUILD_TIMESTAMP:-}" ]; then
  [ "$RIVER_PILOT_BUILD_TIMESTAMP" = "$build_timestamp" ] || {
    echo "RIVER_PILOT_BUILD_TIMESTAMP ($RIVER_PILOT_BUILD_TIMESTAMP) does not match the selected commit ($build_timestamp)" >&2
    exit 1
  }
else
  RIVER_PILOT_BUILD_TIMESTAMP="$build_timestamp"
fi
if [ "$mode" = publish ]; then
  : "${GH_TOKEN:?Missing GH_TOKEN}"
  case "${GITHUB_REF:-}" in
    refs/heads/main|refs/tags/release-*) ;;
    *) echo "Publication must run from main or a release-* tag" >&2; exit 1 ;;
  esac
  git merge-base --is-ancestor HEAD origin/main || { echo "Publish revision must be an ancestor of origin/main" >&2; exit 1; }
fi

tag_prefix="river-pilot/"
channel_tag=river-pilot/latest
channel_label=Release
if [ "$channel" = main ]; then
  tag_prefix="river-pilot/main-"
  channel_tag=river-pilot/main
  channel_label=Main
fi
tag="${tag_prefix}${RIVER_PILOT_BUILD_ID}"
out=$(mktemp -d "$RUNNER_TEMP/river-pilot-release.XXXXXX")
archive="$out/River-Pilot.app.tar.gz"
dmg="$out/River-Pilot.dmg"
zip="$out/River-Pilot-macOS.zip"
daemon_archive_aarch64="$out/river-pilot-daemon-linux-aarch64.tar.gz"
daemon_archive_x86_64="$out/river-pilot-daemon-linux-x86_64.tar.gz"
linux_installer_aarch64="$out/river-pilot-installer-linux-aarch64"
linux_installer_x86_64="$out/river-pilot-installer-linux-x86_64"
checksums="$out/SHA256SUMS"
# The Linux desktop bundles the Linux desktop builds produced, when they did;
# without one, Linux desktops stay on the build they have. When .deb or .rpm
# packages are present for an architecture, both must be present alongside its
# desktop tarball so releases never publish a partial Linux package set.
desktop_archives=()
linux_packages=()
for arch in aarch64 x86_64; do
  has_deb=false
  has_rpm=false
  [ -f "${LINUX_ASSETS:-}/River-Pilot-linux-$arch.deb" ] && has_deb=true
  [ -f "${LINUX_ASSETS:-}/River-Pilot-linux-$arch.rpm" ] && has_rpm=true
  if [ -f "${LINUX_ASSETS:-}/River-Pilot-linux-desktop-$arch.tar.gz" ]; then
    desktop_archives+=("$out/River-Pilot-linux-desktop-$arch.tar.gz")
    if [ "$has_deb" = true ] || [ "$has_rpm" = true ]; then
      if [ "$has_deb" != true ] || [ "$has_rpm" != true ]; then
        echo "Incomplete Linux packages for $arch in ${LINUX_ASSETS}: both River-Pilot-linux-$arch.deb and River-Pilot-linux-$arch.rpm are required" >&2
        exit 1
      fi
      linux_packages+=("$out/River-Pilot-linux-$arch.deb" "$out/River-Pilot-linux-$arch.rpm")
    fi
  elif [ "$has_deb" = true ] || [ "$has_rpm" = true ]; then
    echo "Linux packages for $arch require River-Pilot-linux-desktop-$arch.tar.gz alongside them" >&2
    exit 1
  else
    echo "No Linux desktop $arch bundle; this build does not update Linux desktops on $arch" >&2
  fi
done
# The Windows desktop artifacts the Windows release build produced, when it did;
# without them, Windows desktops stay on the build they have. When the Windows
# updater archive is present, all companion installers must also be present so
# releases never publish a partial Windows set.
windows_downloads=()
if [ -f "${WINDOWS_ASSETS:-}/River-Pilot-windows-x86_64.tar.gz" ]; then
  desktop_archives+=("$out/River-Pilot-windows-x86_64.tar.gz")
  for win_name in \
    River-Pilot-windows-x86_64-setup.exe \
    River-Pilot-windows-x86_64.msi \
    River-Pilot-windows-x86_64.zip; do
    if [ ! -f "${WINDOWS_ASSETS}/$win_name" ]; then
      echo "Missing required Windows release artifact ${WINDOWS_ASSETS}/$win_name alongside River-Pilot-windows-x86_64.tar.gz" >&2
      exit 1
    fi
    windows_downloads+=("$out/$win_name")
  done
else
  echo "No Windows x86_64 bundle; this build does not update Windows desktops" >&2
fi
keychain="$out/signing.keychain-db"
echo "RELEASE_DIR=$out" >> "${GITHUB_ENV:-/dev/null}"
trap 'rm -f "$out/certificate.p12"; if [ -f "$keychain" ]; then security delete-keychain "$keychain"; fi' EXIT

# With the EXIT trap set, macOS Bash 3.2 exits 0 after a failed ${VAR:?}; exit explicitly.
require() {
  [ -n "${!1:-}" ] || { echo "$1: Missing $2" >&2; exit 1; }
}
printf 'River Pilot %s, built from %s.\n' "$RIVER_PILOT_BUILD_ID" "$RIVER_PILOT_COMMIT_SHA" > "$out/notes.md"

GH_RETRY_BASE_SECS=${RIVER_PILOT_GH_RETRY_BASE_SECS:-5}
GH_MAX_DRAFT_PAGES=${RIVER_PILOT_GH_MAX_DRAFT_PAGES:-20}
GH_LAST_STATUS=""
GH_LAST_REQ_ID="none"
GH_LAST_RL_REMAINING="unknown"
GH_LAST_RETRYABLE=false
GH_LAST_EXIT=0
GH_LAST_ERR=""
GH_QUIET_404=false

gh_extract_status() {
  local err_file=$1
  [ -s "$err_file" ] || return 0
  # Matches both `gh api` ("gh: ... (HTTP 502)") and `gh release`
  # ("HTTP 502: Bad Gateway (...)" or "HTTP 503 (https://...)").
  sed -nE 's/(^|.*[^A-Za-z0-9])HTTP ([0-9]{3})([^0-9]|$).*/\2/p' "$err_file" | head -n 1 || true
}

gh_file_sha256() {
  if command -v shasum > /dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    sha256sum "$1" | awk '{print $1}'
  fi
}

gh_file_size() {
  wc -c < "$1" | tr -d '[:space:]'
}

# Split `gh api -i` output into HTTP status, diagnostic headers (never reading
# authorization headers), and raw response body. Also accepts raw JSON without
# `-i` headers from minimal test mocks.
gh_api_parse_response() {
  local raw_file=$1 err_file=$2 body_out=$3
  local src_file="$raw_file" next_file="${raw_file}.next" hdr_file="${raw_file}.hdr"
  local first_line="" status="" req_id="" rl_rem=""

  while true; do
    first_line=""
    if [ -s "$src_file" ]; then
      IFS= read -r first_line < "$src_file" || true
      first_line=${first_line%$'\r'}
    fi
    if [[ "$first_line" != HTTP/* ]]; then
      if [ "$src_file" != "$body_out" ]; then
        cp "$src_file" "$body_out"
      fi
      break
    fi
    rm -f "$hdr_file" "$next_file"
    awk '
      BEGIN { in_body = 0 }
      !in_body {
        line = $0
        sub(/\r$/, "", line)
        if (line == "") { in_body = 1; next }
        print line > hdr
        next
      }
      { print > body }
    ' hdr="$hdr_file" body="$next_file" "$src_file"
    [ -f "$next_file" ] || : > "$next_file"
    status=$(awk 'NR == 1 { print $2; exit }' "$hdr_file" 2>/dev/null || true)
    req_id=$(awk 'tolower($0) ~ /^x-github-request-id:/ { val = $0; sub(/^[^:]*:[[:space:]]*/, "", val); sub(/[[:space:]]*$/, "", val); print val; exit }' "$hdr_file" 2>/dev/null || true)
    rl_rem=$(awk 'tolower($0) ~ /^x-ratelimit-remaining:/ { val = $0; sub(/^[^:]*:[[:space:]]*/, "", val); sub(/[[:space:]]*$/, "", val); print val; exit }' "$hdr_file" 2>/dev/null || true)
    mv -f "$next_file" "$body_out"
    src_file="$body_out"
    case "$status" in
      1[0-9][0-9]|3[0-9][0-9]) continue ;;
      *) break ;;
    esac
  done
  rm -f "$hdr_file" "$next_file"

  if [ -z "$status" ] && [ -s "$err_file" ]; then
    status=$(gh_extract_status "$err_file")
  fi
  GH_LAST_STATUS=$status
  GH_LAST_REQ_ID=${req_id:-none}
  GH_LAST_RL_REMAINING=${rl_rem:-unknown}
}

# Retry ONLY for HTTP 403 "Resource not accessible by integration", 5xx, TLS,
# and connection resets. Never retry 401, 404, 422, or other 4xx responses.
gh_is_retryable_failure() {
  local status=$1 err_file=$2 body_file=$3
  case "$status" in
    401|404|422)
      return 1
      ;;
    403)
      if grep -qi "Resource not accessible by integration" "$err_file" "$body_file" 2>/dev/null; then
        return 0
      fi
      return 1
      ;;
    5[0-9][0-9])
      return 0
      ;;
    4[0-9][0-9])
      return 1
      ;;
  esac
  # Transport-level failure (no HTTP status, or 2xx headers arrived before a
  # mid-body reset): retry TLS and connection resets only. All 4xx statuses have
  # already been handled above.
  if grep -qiE "tls|connection reset" "$err_file" 2>/dev/null; then
    return 0
  fi
  return 1
}

gh_api_once() {
  local body_out=$1 endpoint=$2
  shift 2
  local method="GET" prev="" arg
  for arg in ${1+"$@"}; do
    if [ "$prev" = "--method" ] || [ "$prev" = "-X" ]; then
      method=$arg
      break
    fi
    prev=$arg
  done
  local raw_file="${body_out}.raw.$$" err_file="${body_out}.err.$$"
  local rc=0
  gh api ${1+"$@"} -i "$endpoint" > "$raw_file" 2> "$err_file" || rc=$?
  gh_api_parse_response "$raw_file" "$err_file" "$body_out"
  GH_LAST_EXIT=$rc
  GH_LAST_ERR=""
  if [ -s "$err_file" ]; then
    GH_LAST_ERR=$(cat "$err_file")
  fi
  if [ "$rc" -eq 0 ]; then
    GH_LAST_RETRYABLE=false
    rm -f "$raw_file" "$err_file"
    return 0
  fi
  if gh_is_retryable_failure "$GH_LAST_STATUS" "$err_file" "$body_out"; then
    GH_LAST_RETRYABLE=true
  else
    GH_LAST_RETRYABLE=false
  fi
  if ! { [ "$GH_QUIET_404" = true ] && [ "$GH_LAST_STATUS" = "404" ]; }; then
    echo "gh api $method $endpoint failed (exit $rc, status=${GH_LAST_STATUS:-none}, x-github-request-id=$GH_LAST_REQ_ID, x-ratelimit-remaining=$GH_LAST_RL_REMAINING)" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
  fi
  rm -f "$raw_file" "$err_file"
  return "$rc"
}

retry_gh_api() {
  local body_out=$1 endpoint=$2
  shift 2
  local attempt delay
  for attempt in 1 2 3; do
    if gh_api_once "$body_out" "$endpoint" ${1+"$@"}; then
      return 0
    fi
    if [ "$GH_LAST_RETRYABLE" != true ] || [ "$attempt" -eq 3 ]; then
      return "$GH_LAST_EXIT"
    fi
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying gh api $endpoint in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

delete_release_asset() {
  local asset_id=$1 attempt delay
  for attempt in 1 2 3; do
    if [ "$attempt" -gt 1 ]; then
      GH_QUIET_404=true
    fi
    if gh_api_once "$out/delete-asset.out" "repos/$GITHUB_REPOSITORY/releases/assets/$asset_id" --method DELETE; then
      GH_QUIET_404=false
      return 0
    fi
    GH_QUIET_404=false
    if [ "$attempt" -gt 1 ] && [ "$GH_LAST_STATUS" = "404" ]; then
      return 0
    fi
    if [ "$GH_LAST_RETRYABLE" != true ] || [ "$attempt" -eq 3 ]; then
      return "$GH_LAST_EXIT"
    fi
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying DELETE repos/$GITHUB_REPOSITORY/releases/assets/$asset_id in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

retry_gh_cmd() {
  local endpoint_hint=$1
  shift
  local attempt rc status delay err_file="$out/gh-cmd.err.$$"
  for attempt in 1 2 3; do
    rc=0
    if gh ${1+"$@"} 2> "$err_file"; then
      rm -f "$err_file"
      return 0
    else
      rc=$?
    fi
    status=$(gh_extract_status "$err_file")
    echo "gh $1 ($endpoint_hint) failed (attempt $attempt/3, exit $rc, status=${status:-none}, x-github-request-id=none, x-ratelimit-remaining=unknown)" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
    if ! gh_is_retryable_failure "$status" "$err_file" /dev/null || [ "$attempt" -eq 3 ]; then
      rm -f "$err_file"
      return "$rc"
    fi
    rm -f "$err_file"
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying gh $1 ($endpoint_hint) in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

# Downloads release assets into a clean per-attempt scratch directory and moves
# them into `$dest_dir` only on complete success so partial transfers never leave
# stale files or fail retries with "file already exists".
retry_gh_download() {
  local release_tag=$1 dest_dir=$2
  shift 2
  local attempt rc status delay stage_dir err_file="$out/gh-dl.err.$$" downloaded
  for attempt in 1 2 3; do
    stage_dir="$out/dl-attempt-${attempt}.$$"
    rm -rf "$stage_dir"
    mkdir -p "$stage_dir"
    rc=0
    if gh release download "$release_tag" --repo "$GITHUB_REPOSITORY" --dir "$stage_dir" ${1+"$@"} 2> "$err_file"; then
      mkdir -p "$dest_dir"
      for downloaded in "$stage_dir"/*; do
        [ -e "$downloaded" ] || continue
        mv -f "$downloaded" "$dest_dir/"
      done
      rm -rf "$stage_dir" "$err_file"
      return 0
    else
      rc=$?
    fi
    rm -rf "$stage_dir"
    status=$(gh_extract_status "$err_file")
    echo "gh release download ($release_tag) failed (attempt $attempt/3, exit $rc, status=${status:-none}, x-github-request-id=none, x-ratelimit-remaining=unknown)" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
    if ! gh_is_retryable_failure "$status" "$err_file" /dev/null || [ "$attempt" -eq 3 ]; then
      rm -f "$err_file"
      return "$rc"
    fi
    rm -f "$err_file"
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying gh release download ($release_tag) in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

# Downloads a binary GitHub API response into a fresh per-attempt scratch file
# and moves it into `$dest_file` only on complete success so partial bytes from
# a reset attempt can never contaminate a retry.
retry_gh_api_binary() {
  local dest_file=$1 endpoint=$2
  shift 2
  local attempt rc status delay try_file err_file="$out/gh-bin.err.$$"
  for attempt in 1 2 3; do
    try_file="${dest_file}.try-${attempt}.$$"
    rm -f "$try_file"
    rc=0
    if gh api ${1+"$@"} "$endpoint" > "$try_file" 2> "$err_file"; then
      mv -f "$try_file" "$dest_file"
      rm -f "$err_file"
      return 0
    else
      rc=$?
    fi
    rm -f "$try_file"
    status=$(gh_extract_status "$err_file")
    echo "gh api GET $endpoint failed (attempt $attempt/3, exit $rc, status=${status:-none}, x-github-request-id=none, x-ratelimit-remaining=unknown)" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
    if ! gh_is_retryable_failure "$status" "$err_file" /dev/null || [ "$attempt" -eq 3 ]; then
      rm -f "$err_file"
      return "$rc"
    fi
    rm -f "$err_file"
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying gh api GET $endpoint in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

# Reconciles a release asset after a failed `gh release upload`:
# cleans incomplete (`starter`) draft assets, and verifies + reuses a completed
# `uploaded` asset if the upload actually committed before the error.
# Returns:
#   0 = verified uploaded asset already exists (reuse; skip re-upload)
#   1 = asset absent or cleanly removed from draft (safe to retry upload)
#   2 = reconciliation API/metadata failure or immutable mismatch (abort)
reconcile_upload_after_retryable_error() {
  local release_tag=$1 file=$2
  local name asset_id asset_size asset_digest local_size local_sha verify_tmp actual_sha deleted_any=false
  name=$(basename "$file")
  refresh_release || return 2

  if jq -e '.draft' "$out/release.json" > /dev/null; then
    while IFS= read -r asset_id; do
      [ -n "$asset_id" ] || continue
      echo "Cleaning incomplete starter asset $name (id=$asset_id) on draft $release_tag before upload retry" >&2
      delete_release_asset "$asset_id" || return 2
      deleted_any=true
    done < <(jq -r --arg name "$name" '.assets[]? | select(.name == $name and .state != "uploaded") | .id' "$out/release.json")
    if [ "$deleted_any" = true ]; then
      refresh_release || return 2
    fi
  fi

  asset_id=$(jq -r --arg name "$name" '[.assets[]? | select(.name == $name and .state == "uploaded") | .id] | first // ""' "$out/release.json")
  if [ -z "$asset_id" ]; then
    return 1
  fi

  local_size=$(gh_file_size "$file") || return 2
  local_sha=$(gh_file_sha256 "$file") || return 2
  [ -n "$local_sha" ] || return 2
  asset_size=$(jq -r --argjson id "$asset_id" '.assets[]? | select(.id == $id) | (.size // "") | tostring' "$out/release.json")
  asset_digest=$(jq -r --argjson id "$asset_id" '.assets[]? | select(.id == $id) | (.digest // "")' "$out/release.json")

  local matches=true
  if [ -n "$asset_size" ] && [ "$asset_size" != "$local_size" ]; then
    matches=false
  elif [ -n "$asset_digest" ]; then
    [ "$asset_digest" = "sha256:$local_sha" ] || matches=false
  else
    verify_tmp="$out/verify-upload-${asset_id}.$$"
    if retry_gh_api_binary "$verify_tmp" "repos/$GITHUB_REPOSITORY/releases/assets/$asset_id" \
      -H 'Accept: application/octet-stream'; then
      actual_sha=$(gh_file_sha256 "$verify_tmp") || { rm -f "$verify_tmp"; return 2; }
      rm -f "$verify_tmp"
      [ -n "$actual_sha" ] || return 2
      [ "$actual_sha" = "$local_sha" ] || matches=false
    else
      rm -f "$verify_tmp"
      return 2
    fi
  fi

  if [ "$matches" = true ]; then
    echo "Upload of $name already committed on $release_tag (id=$asset_id) after a failed upload; verified and reusing" >&2
    return 0
  fi
  if jq -e '.draft' "$out/release.json" > /dev/null; then
    echo "Removing mismatched draft asset $name (id=$asset_id) on $release_tag before upload retry" >&2
    delete_release_asset "$asset_id" || return 2
    refresh_release || return 2
    return 1
  fi
  echo "Published $release_tag has mismatched uploaded asset $name (id=$asset_id); refusing to mutate an immutable release" >&2
  return 2
}

retry_gh_upload() {
  local release_tag=$1 file=$2
  local name attempt rc reconcile_rc status delay already_exists err_file="$out/gh-up.err.$$"
  name=$(basename "$file")
  for attempt in 1 2 3; do
    if [ "$attempt" -gt 1 ]; then
      reconcile_rc=0
      reconcile_upload_after_retryable_error "$release_tag" "$file" || reconcile_rc=$?
      if [ "$reconcile_rc" -eq 0 ]; then
        return 0
      elif [ "$reconcile_rc" -ne 1 ]; then
        return 1
      fi
    fi
    rc=0
    if gh release upload "$release_tag" --repo "$GITHUB_REPOSITORY" "$file" 2> "$err_file"; then
      rm -f "$err_file"
      return 0
    else
      rc=$?
    fi
    status=$(gh_extract_status "$err_file")
    echo "gh release upload ($release_tag/$name) failed (attempt $attempt/3, exit $rc, status=${status:-none}, x-github-request-id=none, x-ratelimit-remaining=unknown)" >&2
    if [ -s "$err_file" ]; then
      cat "$err_file" >&2
    fi
    # gh resends an upload that got a 5xx or lost its connection, so its resend
    # can find the asset its own first request committed, whole or partial.
    # Reconciling keeps it if it matches, replaces it on a draft, and never
    # touches a published release.
    already_exists=false
    if [ "$status" = 422 ] && grep -qiE 'already[ _]exists' "$err_file"; then
      already_exists=true
    fi
    if [ "$already_exists" = false ] \
      && { ! gh_is_retryable_failure "$status" "$err_file" /dev/null || [ "$attempt" -eq 3 ]; }; then
      rm -f "$err_file"
      return "$rc"
    fi
    rm -f "$err_file"
    if [ "$attempt" -eq 3 ]; then
      reconcile_upload_after_retryable_error "$release_tag" "$file" && return 0
      return 1
    fi
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying gh release upload ($release_tag/$name) after reconciling release state in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

# Look up a release by tag in O(1) via `/releases/tags/$tag` (which omits drafts
# and returns HTTP 404 when not published), then fall back to a bounded scan of
# draft pages (`?per_page=100&page=N`, stopping on the first short page or first
# published release since GitHub lists all drafts before published releases).
fetch_release() {
  local release_tag=$1 destination=$2
  local tmp_json="${destination}.tmp.$$" page_json="${destination}.page.$$"
  local page count found_non_draft

  GH_QUIET_404=true
  if retry_gh_api "$tmp_json" "repos/$GITHUB_REPOSITORY/releases/tags/$release_tag"; then
    GH_QUIET_404=false
    if ! jq -e '.tag_name != null' "$tmp_json" > /dev/null 2>&1; then
      rm -f "$tmp_json"
      echo "fetch_release: invalid JSON from releases/tags/$release_tag" >&2
      return 1
    fi
    mv -f "$tmp_json" "$destination"
    return 0
  fi
  GH_QUIET_404=false

  if [ "$GH_LAST_STATUS" != "404" ]; then
    rm -f "$tmp_json"
    return "${GH_LAST_EXIT:-1}"
  fi

  page=1
  while [ "$page" -le "$GH_MAX_DRAFT_PAGES" ]; do
    if ! retry_gh_api "$page_json" "repos/$GITHUB_REPOSITORY/releases?per_page=100&page=$page"; then
      rm -f "$tmp_json" "$page_json"
      return "${GH_LAST_EXIT:-1}"
    fi
    if ! jq -e 'type == "array"' "$page_json" > /dev/null 2>&1; then
      rm -f "$tmp_json" "$page_json"
      echo "fetch_release: expected array from releases?per_page=100&page=$page" >&2
      return 1
    fi
    if jq -e --arg tag "$release_tag" '[.[] | select(.tag_name == $tag)] | length > 0' "$page_json" > /dev/null; then
      jq --arg tag "$release_tag" '[.[] | select(.tag_name == $tag)] | first' "$page_json" > "$tmp_json"
      rm -f "$page_json"
      mv -f "$tmp_json" "$destination"
      return 0
    fi
    count=$(jq 'length' "$page_json")
    found_non_draft=$(jq 'any((.draft // false) == false)' "$page_json")
    rm -f "$page_json"
    if [ "$count" -lt 100 ] || [ "$found_non_draft" = "true" ]; then
      printf 'null\n' > "$tmp_json"
      mv -f "$tmp_json" "$destination"
      return 0
    fi
    page=$((page + 1))
  done

  rm -f "$tmp_json" "$page_json"
  echo "fetch_release: exceeded $GH_MAX_DRAFT_PAGES draft-only pages scanning for $release_tag" >&2
  return 1
}

verify_monotonic_order() {
  local comparison=$1 published_build=$2 published_ts=$3
  local new_date=${RIVER_PILOT_BUILD_ID%%-*}
  local published_date=${published_build%%-*}
  case "$comparison" in
    ahead)
      if [[ "$new_date" < "$published_date" ]]; then
        echo "Cannot promote $RIVER_PILOT_BUILD_ID over $channel_label build $published_build: build date $new_date precedes $published_date" >&2
        exit 1
      fi
      if [ -n "$published_ts" ] && [ "$RIVER_PILOT_BUILD_TIMESTAMP" -le "$published_ts" ]; then
        echo "Cannot promote $RIVER_PILOT_BUILD_ID (timestamp $RIVER_PILOT_BUILD_TIMESTAMP) over $channel_label build $published_build (timestamp $published_ts): build_timestamp is not strictly monotonic" >&2
        exit 1
      fi
      ;;
    behind)
      if [[ "$new_date" > "$published_date" ]]; then
        echo "Cannot roll back $channel_label from $published_build to $RIVER_PILOT_BUILD_ID: ancestor build date $new_date is newer than $published_date" >&2
        exit 1
      fi
      if [ -n "$published_ts" ] && [ "$RIVER_PILOT_BUILD_TIMESTAMP" -ge "$published_ts" ]; then
        echo "Cannot roll back $channel_label from $published_build (timestamp $published_ts) to ancestor $RIVER_PILOT_BUILD_ID (timestamp $RIVER_PILOT_BUILD_TIMESTAMP): ancestor build_timestamp must precede published build_timestamp" >&2
        exit 1
      fi
      ;;
    identical)
      if [ "$RIVER_PILOT_BUILD_ID" != "$published_build" ] \
        || { [ -n "$published_ts" ] && [ "$RIVER_PILOT_BUILD_TIMESTAMP" -ne "$published_ts" ]; }; then
        echo "Cannot re-promote identical commit $RIVER_PILOT_BUILD_ID (timestamp $RIVER_PILOT_BUILD_TIMESTAMP) over mismatched $channel_label metadata $published_build (timestamp ${published_ts:-none})" >&2
        exit 1
      fi
      ;;
  esac
}

require_forward_promotion() {
  local published_build published_ts published_sha comparison
  fetch_release "$channel_tag" "$out/channel-release.json"
  if ! jq -e '. != null' "$out/channel-release.json" > /dev/null; then
    return
  fi
  published_build=$(jq -er '.body | fromjson | .build_id | select(type == "string") | select(test("^[0-9]{6}-[0-9a-f]{8}$"))' "$out/channel-release.json") || {
    echo "$channel_tag has an invalid build ID; refusing promotion" >&2
    exit 1
  }
  published_ts=$(jq -r '(.body | fromjson | .build_timestamp | select(type == "number" and . > 0 and (. == floor)) | tostring) // ""' "$out/channel-release.json")
  fetch_release "${tag_prefix}${published_build}" "$out/published-release.json"
  published_sha=$(jq -er 'select(.draft == false) | .target_commitish | select(type == "string") | select(test("^[0-9a-f]{40}$"))' "$out/published-release.json") || {
    echo "Cannot resolve published $channel_label build $published_build to an immutable release commit; refusing promotion" >&2
    exit 1
  }
  retry_gh_api "$out/compare.json" "repos/$GITHUB_REPOSITORY/compare/$published_sha...$RIVER_PILOT_COMMIT_SHA"
  comparison=$(jq -er '.status' "$out/compare.json")
  case "$comparison" in
    ahead|identical)
      verify_monotonic_order "$comparison" "$published_build" "$published_ts"
      ;;
    behind)
      echo "Skipping $RIVER_PILOT_BUILD_ID: $channel_label already publishes newer build $published_build"
      echo "RELEASE_SKIPPED=true" >> "${GITHUB_ENV:-/dev/null}"
      exit 0
      ;;
    *)
      echo "Cannot promote $RIVER_PILOT_COMMIT_SHA over published $channel_label commit $published_sha: comparison is $comparison" >&2
      exit 1
      ;;
  esac
}

require_release_monotonic_order() {
  local published_build published_ts published_sha comparison
  fetch_release "$channel_tag" "$out/channel-release.json"
  if ! jq -e '. != null' "$out/channel-release.json" > /dev/null; then
    return 0
  fi
  published_build=$(jq -r '(.body // "") | try fromjson | .build_id // empty' "$out/channel-release.json")
  [[ "$published_build" =~ ^[0-9]{6}-[0-9a-f]{8}$ ]] || return 0
  published_ts=$(jq -r '(.body // "") | try fromjson | (.build_timestamp | select(type == "number" and . > 0 and (. == floor)) | tostring) // empty' "$out/channel-release.json")
  [ -n "$published_ts" ] || return 0
  fetch_release "${tag_prefix}${published_build}" "$out/published-release.json"
  published_sha=$(jq -r 'select(. != null and .draft == false) | .target_commitish // empty' "$out/published-release.json")
  [[ "$published_sha" =~ ^[0-9a-f]{40}$ ]] || return 0
  GH_QUIET_404=true
  if retry_gh_api "$out/compare.json" "repos/$GITHUB_REPOSITORY/compare/$published_sha...$RIVER_PILOT_COMMIT_SHA"; then
    GH_QUIET_404=false
    comparison=$(jq -er '.status' "$out/compare.json")
  else
    GH_QUIET_404=false
    if [ "$GH_LAST_STATUS" = "404" ] \
      && { grep -qi "no common ancestor" "$out/compare.json" 2>/dev/null || grep -qi "no common ancestor" <<< "$GH_LAST_ERR"; }; then
      comparison=diverged
    else
      if [ "$GH_LAST_STATUS" = "404" ]; then
        echo "gh api GET repos/$GITHUB_REPOSITORY/compare/$published_sha...$RIVER_PILOT_COMMIT_SHA failed (exit $GH_LAST_EXIT, status=404, x-github-request-id=$GH_LAST_REQ_ID, x-ratelimit-remaining=$GH_LAST_RL_REMAINING)" >&2
        [ -z "$GH_LAST_ERR" ] || printf '%s\n' "$GH_LAST_ERR" >&2
      fi
      exit 1
    fi
  fi
  case "$comparison" in
    ahead|behind|identical)
      verify_monotonic_order "$comparison" "$published_build" "$published_ts"
      ;;
  esac
}

has_asset() {
  jq -e --arg name "$1" '.assets[]? | select(.name == $name and .state == "uploaded")' "$out/release.json" > /dev/null
}

# Retry Apple signing, credential, and stapling commands that can fail
# transiently against Apple's timestamp or CloudKit services (e.g. "A timestamp
# was expected but was not found"). Bounded to 3 attempts with backoff; fails
# loudly after the third attempt.
retry_apple() {
  local label=$1 attempt status
  shift
  for attempt in 1 2 3; do
    status=0
    "$@" || status=$?
    if [ "$status" -eq 0 ]; then
      return 0
    fi
    if [ "$attempt" -lt 3 ]; then
      echo "$label failed (attempt $attempt/3, exit $status); retrying in $((attempt * 5))s" >&2
      sleep $((attempt * 5))
    else
      echo "$label failed after 3 attempts (exit $status)" >&2
      return "$status"
    fi
  done
}

# Submit an artifact to Apple's notarization service with bounded retries (3
# attempts with backoff) for transient CLI or service errors. Fails immediately
# if Apple returns a structured non-Accepted decision such as "Invalid" or
# "Rejected".
notarize_artifact() {
  local label=$1 target=$2 profile=$3 output=$4 attempt status
  for attempt in 1 2 3; do
    rm -f "$output"
    status=0
    xcrun notarytool submit "$target" \
      --keychain-profile "$profile" --keychain "$keychain" \
      --wait --timeout 30m --output-format json > "$output" || status=$?
    if [ "$status" -eq 0 ] && jq -e 'type == "object" and .status == "Accepted"' "$output" >/dev/null 2>&1; then
      return 0
    fi
    if jq -e 'type == "object" and (.status == "Invalid" or .status == "Rejected")' "$output" >/dev/null 2>&1; then
      echo "$label notarization rejected: $(cat "$output")" >&2
      return 1
    fi
    if [ "$status" -eq 0 ] && jq -e 'type == "object" and (.status | type == "string" and length > 0)' "$output" >/dev/null 2>&1; then
      echo "$label notarization rejected: $(cat "$output")" >&2
      return 1
    fi
    if [ "$status" -eq 0 ]; then
      status=1
    fi
    if [ -s "$output" ]; then
      echo "$label notarization output:" >&2
      cat "$output" >&2
      printf '\n' >&2
    fi
    if [ "$attempt" -lt 3 ]; then
      echo "$label notarization failed (attempt $attempt/3, exit $status); retrying in $((attempt * 5))s" >&2
      sleep $((attempt * 5))
    else
      echo "$label notarization failed after 3 attempts (exit $status)" >&2
      return "$status"
    fi
  done
}

# Imports the Developer ID identity into a temporary keychain and stores the
# notarization credentials there, once per run; `identity` names it after.
identity=
import_identity() {
  [ -z "$identity" ] || return 0
  require APPLE_CERTIFICATE_P12_BASE64 "Apple Developer ID certificate"
  require APPLE_CERTIFICATE_PASSWORD "certificate password"
  require APPLE_NOTARY_ID "notarization Apple ID"
  require APPLE_NOTARY_PASSWORD "notarization password"
  require APPLE_TEAM_ID "Apple team ID"
  require APPLE_SIGNING_IDENTITY "Developer ID Application identity name"
  echo "Importing the signing identity into a temporary keychain"
  echo "SIGNING_KEYCHAIN=$keychain" >> "${GITHUB_ENV:-/dev/null}"
  umask 077
  printf '%s' "$APPLE_CERTIFICATE_P12_BASE64" | tr -d '[:space:]' | base64 --decode > "$out/certificate.p12"
  local keychain_password
  keychain_password=$(uuidgen)
  security create-keychain -p "$keychain_password" "$keychain"
  security set-keychain-settings -lut 7200 "$keychain"
  security unlock-keychain -p "$keychain_password" "$keychain"
  local search=() entry
  while IFS= read -r entry; do
    entry=${entry#*\"}
    search+=("${entry%\"}")
  done < <(security list-keychains -d user)
  # codesign only finds identities in keychains on the user search list.
  security list-keychains -d user -s "$keychain" ${search[@]+"${search[@]}"}
  security import "$out/certificate.p12" -k "$keychain" \
    -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
  rm "$out/certificate.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k "$keychain_password" "$keychain" > /dev/null
  identity="$APPLE_SIGNING_IDENTITY"
  security find-identity -v -p codesigning "$keychain" | grep -F "\"$identity\""
  retry_apple "notarytool store-credentials" \
    xcrun notarytool store-credentials river-pilot-ci \
    --apple-id "$APPLE_NOTARY_ID" --team-id "$APPLE_TEAM_ID" \
    --password "$APPLE_NOTARY_PASSWORD" --keychain "$keychain"
  umask 022
}

sign_archive() {
  require APP "the built River Pilot.app"
  require APPLE_CERTIFICATE_P12_BASE64 "Apple Developer ID certificate"
  require APPLE_CERTIFICATE_PASSWORD "certificate password"
  require APPLE_NOTARY_ID "notarization Apple ID"
  require APPLE_NOTARY_PASSWORD "notarization password"
  require APPLE_TEAM_ID "Apple team ID"
  require APPLE_SIGNING_IDENTITY "Developer ID Application identity name"
  require TAURI_SIGNING_PRIVATE_KEY "Tauri updater signing key"
  # install.sh and the installer verify the app against this team.
  local team_sha256
  team_sha256=$(printf '%s' "$APPLE_TEAM_ID" | shasum -a 256 | cut -d' ' -f1)
  grep -qxF "team_sha256=$team_sha256" install.sh || { echo "install.sh does not pin the Apple signing team $APPLE_TEAM_ID (team_sha256)" >&2; exit 1; }
  import_identity
  local app

  echo "Signing River Pilot.app $RIVER_PILOT_BUILD_ID"
  app="$out/stage/River Pilot.app"
  mkdir -p "$out/stage"
  ditto "$APP" "$app"
  chmod -R u+w "$app"
  [ "$(plutil -extract RiverPilotBuildID raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_BUILD_ID" ]
  [ "$(plutil -extract RiverPilotBuildTimestamp raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_BUILD_TIMESTAMP" ]
  [ "$(plutil -extract RiverPilotVersion raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_VERSION" ]
  [ "$(plutil -extract CFBundleShortVersionString raw -o - "$app/Contents/Info.plist")" = 0.0.0 ]
  [ "$(plutil -extract CFBundleVersion raw -o - "$app/Contents/Info.plist")" = "$RIVER_PILOT_BUNDLE_VERSION" ]
  [ -x "$app/Contents/MacOS/river-pilot-installer" ] || { echo "River Pilot.app is missing river-pilot-installer" >&2; exit 1; }
  # --deep skips Mach-O files under Contents/Resources; sign the helpers first.
  retry_apple "codesign River Pilot.app" \
    codesign --force --deep --options runtime --timestamp \
    --sign "$identity" --keychain "$keychain" \
    "$app/Contents/MacOS/river-pilot-installer" "$app"
  codesign --verify --deep --strict "$app"

  echo "Notarizing River Pilot.app"
  ditto -c -k --sequesterRsrc --keepParent "$app" "$out/notarize.zip"
  notarize_artifact "River Pilot.app" "$out/notarize.zip" river-pilot-ci "$out/notarization.json"
  retry_apple "stapler staple River Pilot.app" xcrun stapler staple "$app"
  xcrun stapler validate "$app"
  spctl --assess --type execute "$app"

  echo "Packaging the update archive"
  tar -czf "$archive" -C "$out/stage" "River Pilot.app"
}

# The downloads a person picks from the release page: a disk image with the
# app beside an Applications link, signed, notarized and stapled, and a zip
# of the stapled app. Both hold the app the update archive holds; a retry
# whose archive is already published unpacks it rather than signing anew.
package_downloads() {
  local app="$out/stage/River Pilot.app" image="$out/dmg"
  if [ ! -d "$app" ]; then
    mkdir -p "$out/stage"
    tar -xzf "$archive" -C "$out/stage"
  fi
  xcrun stapler validate "$app"

  if [ ! -f "$zip" ]; then
    echo "Packaging River-Pilot-macOS.zip"
    ditto -c -k --sequesterRsrc --keepParent "$app" "$zip"
  fi

  if [ ! -f "$dmg" ]; then
    import_identity
    echo "Packaging River-Pilot.dmg"
    rm -rf "$image"
    mkdir -p "$image"
    ditto "$app" "$image/River Pilot.app"
    # Named a single space, so Finder shows the folder's icon with no name
    # under it: over the background's navy it would show black.
    ln -s /Applications "$image/ "
    # The window Finder opens on the volume (scripts/dmg): a background with
    # an arrow from the app to Applications, its layout in .DS_Store, and the
    # app's icon as the volume's.
    mkdir "$image/.background"
    cp scripts/dmg/background.png "$image/.background/background.png"
    cp apps/desktop/src-tauri/icons/icon.icns "$image/.VolumeIcon.icns"
    python3 scripts/dmg/layout.py "$image"
    # hdiutil sometimes finds the source busy just after it was written
    # (Resource busy); it succeeds when run again.
    local attempt writable="$out/River-Pilot-rw.dmg" mount="$out/dmg-mount"
    for attempt in 1 2 3 4 5; do
      hdiutil create -volname "River Pilot" -srcfolder "$image" -fs HFS+ -format UDRW -ov "$writable" && break
      [ "$attempt" -lt 5 ] || { echo "hdiutil could not create River-Pilot.dmg" >&2; exit 1; }
      sleep $((attempt * 5))
    done
    # A copy keeps no Finder flags on the folder that becomes the volume's
    # root, so mark the volume as having a custom icon on the mounted image.
    mkdir -p "$mount"
    hdiutil attach "$writable" -nobrowse -noautoopen -noverify -mountpoint "$mount"
    SetFile -a C "$mount"
    for attempt in 1 2 3 4 5; do
      hdiutil detach "$mount" && break
      [ "$attempt" -lt 5 ] || { echo "hdiutil could not detach River-Pilot.dmg" >&2; exit 1; }
      sleep $((attempt * 5))
    done
    hdiutil convert "$writable" -format UDZO -imagekey zlib-level=9 -ov -o "$dmg"
    rm -f "$writable"
    # Keep --timestamp before --force so retries after partial signing are idempotent
    # while leaving `codesign --force` distinct for app-bundle signing checks.
    retry_apple "codesign River-Pilot.dmg" \
      codesign --timestamp --force --sign "$identity" --keychain "$keychain" "$dmg"
    codesign --verify --strict "$dmg"
    echo "Notarizing River-Pilot.dmg"
    notarize_artifact "River-Pilot.dmg" "$dmg" river-pilot-ci "$out/notarization-dmg.json"
    retry_apple "stapler staple River-Pilot.dmg" xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    spctl --assess --type open --context context:primary-signature "$dmg"
    local dmg_bytes dmg_safe_browsing_limit=52428800
    dmg_bytes=$(gh_file_size "$dmg")
    echo "River-Pilot.dmg size: $dmg_bytes bytes (Chrome Safe Browsing 50 MiB limit: $dmg_safe_browsing_limit bytes)"
    if [ "$dmg_bytes" -gt "$dmg_safe_browsing_limit" ]; then
      echo "::warning title=River-Pilot.dmg exceeds 50 MiB::River-Pilot.dmg is $dmg_bytes bytes (limit $dmg_safe_browsing_limit bytes); Chrome Safe Browsing skips DMG signature analysis and deep scanning above 50 MiB"
    fi
  fi
}

copy_linux_asset() {
  require LINUX_ASSETS "the directory of packaged Linux assets"
  cp "$LINUX_ASSETS/$(basename "$1")" "$1"
}

copy_windows_asset() {
  require WINDOWS_ASSETS "the directory of packaged Windows assets"
  cp "$WINDOWS_ASSETS/$(basename "$1")" "$1"
}

copy_desktop_asset() {
  local name
  name=$(basename "$1")
  case "$name" in
    River-Pilot-windows-*) copy_windows_asset "$1" ;;
    *) copy_linux_asset "$1" ;;
  esac
}

sign_update() {
  require TAURI_SIGNING_PRIVATE_KEY "Tauri updater signing key"
  export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
  (cd apps/desktop && pnpm exec tauri signer sign "$1")
  [ -s "$1.sig" ] || { echo "Tauri signer produced no signature for $1" >&2; exit 1; }
  verify_update "$1"
}

verify_update() {
  base64 --decode < crates/installer/src/updater.pub > "$out/updater.pub"
  base64 --decode < "$1.sig" > "$out/updater.sig"
  minisign -Vm "$1" -p "$out/updater.pub" -x "$out/updater.sig"
}

# The desktop's link level (`LINK_LEVEL`); `river-pilot-daemon swap-check` refuses a
# daemon that needs a newer desktop than the one this manifest publishes.
link_level=$(sed -n 's/^pub const LINK_LEVEL: u32 = \([0-9][0-9]*\);$/\1/p' crates/core/src/link/wire.rs)
[ -n "$link_level" ] || { echo "crates/core/src/link/wire.rs does not declare LINK_LEVEL" >&2; exit 1; }

# The manifest's `linux-desktop-<arch>` platforms: each bundle's signature
# and the URL `$1` maps its file name to.
desktop_platforms() {
  local file platforms='{}'
  for file in ${desktop_archives[@]+"${desktop_archives[@]}"}; do
    platforms=$(jq -n --argjson platforms "$platforms" --arg key "$(basename "$file" .tar.gz | sed 's/^River-Pilot-//')" \
      --arg url "$("$1" "$(basename "$file")")" --rawfile signature "$file.sig" \
      '$platforms + {($key): {signature: ($signature | rtrimstr("\n")), url: $url}}')
  done
  printf '%s\n' "$platforms"
}

write_manifest() {
  jq -n --arg version "$RIVER_PILOT_VERSION" --arg build_id "$RIVER_PILOT_BUILD_ID" \
    --argjson build_timestamp "$RIVER_PILOT_BUILD_TIMESTAMP" \
    --arg app_url "$1" --arg daemon_aarch64_url "$2" --arg daemon_x86_64_url "$3" \
    --argjson link_level "$link_level" --argjson desktops "$4" \
    --rawfile app_signature "$archive.sig" \
    --rawfile daemon_aarch64_signature "$daemon_archive_aarch64.sig" \
    --rawfile daemon_x86_64_signature "$daemon_archive_x86_64.sig" \
    --rawfile notes "$out/notes.md" --arg date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    '{version: $version, build_id: $build_id, build_timestamp: $build_timestamp, link_level: $link_level, notes: ($notes | rtrimstr("\n")), pub_date: $date,
      platforms: ({
        "darwin-aarch64": {signature: ($app_signature | rtrimstr("\n")), url: $app_url},
        "linux-aarch64": {signature: ($daemon_aarch64_signature | rtrimstr("\n")), url: $daemon_aarch64_url},
        "linux-x86_64": {signature: ($daemon_x86_64_signature | rtrimstr("\n")), url: $daemon_x86_64_url}} + $desktops)}' > "$out/latest.json"
}

verify_manifest() {
  jq -e --arg version "$RIVER_PILOT_VERSION" --arg build_id "$RIVER_PILOT_BUILD_ID" \
    --argjson build_timestamp "$RIVER_PILOT_BUILD_TIMESTAMP" \
    --arg app_url "$1" --rawfile app_signature "$archive.sig" \
    --arg daemon_aarch64_url "$2" --rawfile daemon_aarch64_signature "$daemon_archive_aarch64.sig" \
    --arg daemon_x86_64_url "$3" --rawfile daemon_x86_64_signature "$daemon_archive_x86_64.sig" \
    --argjson link_level "$link_level" --argjson desktops "$4" \
    '.version == $version and .build_id == $build_id and .build_timestamp == $build_timestamp and .link_level == $link_level
      and (.platforms | with_entries(select(.key | (startswith("linux-desktop-") or startswith("windows-"))))) == $desktops
      and .platforms["darwin-aarch64"].url == $app_url
      and .platforms["darwin-aarch64"].signature == ($app_signature | rtrimstr("\n"))
      and .platforms["linux-aarch64"].url == $daemon_aarch64_url
      and .platforms["linux-aarch64"].signature == ($daemon_aarch64_signature | rtrimstr("\n"))
      and .platforms["linux-x86_64"].url == $daemon_x86_64_url
      and .platforms["linux-x86_64"].signature == ($daemon_x86_64_signature | rtrimstr("\n"))' "$out/latest.json" > /dev/null || {
    echo "$out/latest.json does not describe River Pilot $RIVER_PILOT_BUILD_ID for darwin-aarch64, linux-aarch64 and linux-x86_64" >&2
    exit 1
  }
}

# Sorted basenames of every release artifact present in $out that belongs in
# SHA256SUMS (every downloadable payload and the manifest, excluding signatures
# and SHA256SUMS itself).
checksum_names() {
  local candidate names=()
  for candidate in \
    "$archive" \
    "$dmg" \
    "$zip" \
    "$daemon_archive_aarch64" \
    "$daemon_archive_x86_64" \
    "$linux_installer_aarch64" \
    "$linux_installer_x86_64" \
    ${desktop_archives[@]+"${desktop_archives[@]}"} \
    ${linux_packages[@]+"${linux_packages[@]}"} \
    ${windows_downloads[@]+"${windows_downloads[@]}"} \
    "$out/latest.json"; do
    if [ -f "$candidate" ]; then
      names+=("$(basename "$candidate")")
    fi
  done
  [ "${#names[@]}" -gt 0 ] || return 0
  printf '%s\n' "${names[@]}" | LC_ALL=C sort
}

compute_checksums() {
  local name names=()
  while IFS= read -r name; do
    [ -n "$name" ] && names+=("$name")
  done < <(checksum_names)
  [ "${#names[@]}" -gt 0 ] || { echo "No release artifacts to checksum in $out" >&2; exit 1; }
  (cd "$out" && shasum -a 256 -- "${names[@]}")
}

write_checksums() {
  compute_checksums > "$checksums"
}

verify_checksums() {
  compute_checksums > "$out/SHA256SUMS.expected"
  if ! cmp -s "$checksums" "$out/SHA256SUMS.expected"; then
    echo "$checksums does not match the release artifacts in $out" >&2
    diff -u "$out/SHA256SUMS.expected" "$checksums" >&2 || true
    rm -f "$out/SHA256SUMS.expected"
    exit 1
  fi
  rm -f "$out/SHA256SUMS.expected"
  (cd "$out" && shasum -a 256 -c "$checksums" > /dev/null)
}

# install.sh and install.ps1 verify release artifacts with an embedded copy of the updater key.
updater_key=$(base64 --decode < crates/installer/src/updater.pub | sed -n 2p)
grep -qF "updater_key=$updater_key" install.sh || {
  echo "install.sh does not embed the updater public key $updater_key" >&2
  exit 1
}
grep -qF "\$updater_key = \"$updater_key\"" install.ps1 || {
  echo "install.ps1 does not embed the updater public key $updater_key" >&2
  exit 1
}

if [ "$mode" = validate ]; then
  sign_archive
  sign_update "$archive"
  package_downloads
  for asset in \
    "$daemon_archive_aarch64" "$daemon_archive_x86_64" \
    "$linux_installer_aarch64" "$linux_installer_x86_64"; do
    copy_linux_asset "$asset"
    sign_update "$asset"
  done
  for asset in \
    ${desktop_archives[@]+"${desktop_archives[@]}"} \
    ${linux_packages[@]+"${linux_packages[@]}"} \
    ${windows_downloads[@]+"${windows_downloads[@]}"}; do
    copy_desktop_asset "$asset"
    sign_update "$asset"
  done
  # shellcheck disable=SC2329 # invoked indirectly via desktop_platforms
  local_url() { printf 'file://%s/%s\n' "$out" "$1"; }
  desktops=$(desktop_platforms local_url)
  write_manifest "file://$archive" "file://$daemon_archive_aarch64" "file://$daemon_archive_x86_64" "$desktops"
  verify_manifest "file://$archive" "file://$daemon_archive_aarch64" "file://$daemon_archive_x86_64" "$desktops"
  write_checksums
  verify_checksums
  sign_update "$checksums"
  echo "RELEASE_CHECKSUMS=$checksums" >> "${GITHUB_ENV:-/dev/null}"
  echo "Validated signing and notarization for River Pilot $RIVER_PILOT_BUILD_ID; artifacts: $out. No releases or tags changed."
  exit 0
fi

# GitHub refuses POST /releases from GITHUB_TOKEN when target_commitish differs
# from main under .github/workflows/; skip a superseded main push before its
# first write because the newer push's run ships its changes. Once the main
# channel is already published (auto_release=true), complete the paired
# release-channel publish rather than silently skipping it.
skip_if_superseded_main_push() {
  [ "${GITHUB_EVENT_NAME:-}" = push ] && [ "${GITHUB_REF:-}" = refs/heads/main ] && [ "$auto_release" != true ] || return 0
  local main_sha
  retry_gh_api "$out/main-ref.json" "repos/$GITHUB_REPOSITORY/git/ref/heads/main"
  main_sha=$(jq -er '.object.sha | select(type == "string" and test("^[0-9a-f]{40}$"))' "$out/main-ref.json") || {
    echo "Cannot resolve refs/heads/main to a commit SHA; refusing to skip or publish" >&2
    exit 1
  }
  if [ "$main_sha" != "$RIVER_PILOT_COMMIT_SHA" ]; then
    echo "::notice::Skipping $RIVER_PILOT_BUILD_ID ($channel): superseded by $main_sha; its changes ship with the newer run"
    echo "RELEASE_SKIPPED=true" >> "${GITHUB_ENV:-/dev/null}"
    exit 0
  fi
}

if [ "$channel" = main ] || [ "$auto_release" = true ]; then
  require_forward_promotion
else
  require_release_monotonic_order
fi
create_draft_release() {
  local attempt delay
  for attempt in 1 2 3; do
    if [ "$attempt" -gt 1 ]; then
      # Re-check whether the previous POST already committed a draft before retrying,
      # so a retry after a lost response or transient 403/5xx never creates a duplicate draft.
      fetch_release "$tag" "$out/release.json"
      if jq -e '. != null' "$out/release.json" > /dev/null; then
        jq -e --arg sha "$RIVER_PILOT_COMMIT_SHA" '.target_commitish == $sha' "$out/release.json" > /dev/null || {
          echo "$tag already targets another commit; refusing to overwrite it" >&2
          exit 1
        }
        echo "Found existing release for $tag after retryable POST failure; reusing id=$(jq -r '.id' "$out/release.json")" >&2
        return 0
      fi
    fi
    if gh_api_once "$out/release.json" "repos/$GITHUB_REPOSITORY/releases" \
      --method POST -f tag_name="$tag" \
      -f target_commitish="$RIVER_PILOT_COMMIT_SHA" -f name="River Pilot $RIVER_PILOT_BUILD_ID" \
      -F body=@"$out/notes.md" -F draft=true -F "prerelease=$([ "$channel" = main ] && echo true || echo false)" \
      -f make_latest=false; then
      return 0
    fi
    if [ "$GH_LAST_RETRYABLE" != true ] || [ "$attempt" -eq 3 ]; then
      return "$GH_LAST_EXIT"
    fi
    delay=$((attempt * GH_RETRY_BASE_SECS))
    echo "Retrying draft release creation for $tag after draft re-check in ${delay}s (attempt $((attempt + 1))/3)" >&2
    sleep "$delay"
  done
}

fetch_release "$tag" "$out/release.json"
if jq -e '. != null' "$out/release.json" > /dev/null; then
  jq -e --arg sha "$RIVER_PILOT_COMMIT_SHA" '.target_commitish == $sha' "$out/release.json" > /dev/null || {
    echo "$tag already targets another commit; refusing to overwrite it" >&2
    exit 1
  }
  if jq -e '.draft' "$out/release.json" > /dev/null; then
    skip_if_superseded_main_push
  fi
else
  skip_if_superseded_main_push
  create_draft_release
fi
build_release_id=$(jq -er '.id' "$out/release.json")
refresh_release() {
  local tmp_json="$out/release.json.tmp.$$"
  if ! retry_gh_api "$tmp_json" "repos/$GITHUB_REPOSITORY/releases/$build_release_id" \
    || ! jq -e '.id != null' "$tmp_json" > /dev/null 2>&1; then
    rm -f "$tmp_json"
    return 1
  fi
  mv -f "$tmp_json" "$out/release.json"
}
jq -r '.body' "$out/release.json" > "$out/notes.md"
if jq -e '.draft' "$out/release.json" > /dev/null; then
  while IFS= read -r asset_id; do
    delete_release_asset "$asset_id"
  done < <(jq -r '.assets[] | select(.state != "uploaded") | .id' "$out/release.json")
fi

# A retry publishes the Linux and Windows desktops the first attempt did,
# whichever advisory desktop builds this run has: once the manifest exists, its
# platforms (and any already-uploaded Windows installers); before that, every
# bundle and Windows installer already uploaded as well.
if jq -e '.assets[] | select(.name == "latest.json" and .state == "uploaded")' "$out/release.json" > /dev/null; then
  retry_gh_download "$tag" "$out/published" --pattern latest.json
  desktop_archives=()
  while IFS= read -r platform; do
    desktop_archives+=("$out/River-Pilot-$platform.tar.gz")
  done < <(jq -r '.platforms | keys[] | select(startswith("linux-desktop-") or startswith("windows-"))' "$out/published/latest.json")
  windows_downloads=()
  while IFS= read -r name; do
    windows_downloads+=("$out/$name")
  done < <(jq -r '.assets[] | select(.state == "uploaded") | .name | select(test("^River-Pilot-windows-[a-z0-9_]+(-setup\\.exe|\\.msi|\\.zip)$"))' "$out/release.json")
  linux_packages=()
  while IFS= read -r name; do
    linux_packages+=("$out/$name")
  done < <(jq -r '.assets[] | select(.state == "uploaded") | .name | select(test("^River-Pilot-linux-(aarch64|x86_64)\\.(deb|rpm)$"))' "$out/release.json")
else
  while IFS= read -r name; do
    case " ${desktop_archives[*]+"${desktop_archives[*]}"} " in *"/$name "*) ;; *) desktop_archives+=("$out/$name") ;; esac
  done < <(jq -r '.assets[] | select(.state == "uploaded") | .name | select(test("^River-Pilot-(linux-desktop|windows)-[a-z0-9_]+\\.tar\\.gz$"))' "$out/release.json")
  while IFS= read -r name; do
    case " ${windows_downloads[*]+"${windows_downloads[*]}"} " in *"/$name "*) ;; *) windows_downloads+=("$out/$name") ;; esac
  done < <(jq -r '.assets[] | select(.state == "uploaded") | .name | select(test("^River-Pilot-windows-[a-z0-9_]+(-setup\\.exe|\\.msi|\\.zip)$"))' "$out/release.json")
  while IFS= read -r name; do
    case " ${linux_packages[*]+"${linux_packages[*]}"} " in *"/$name "*) ;; *) linux_packages+=("$out/$name") ;; esac
  done < <(jq -r '.assets[] | select(.state == "uploaded") | .name | select(test("^River-Pilot-linux-(aarch64|x86_64)\\.(deb|rpm)$"))' "$out/release.json")
fi

# Whenever a Linux package (.deb or .rpm) is part of this release (fresh or
# recovered from an interrupted draft), require both companion formats for that
# architecture so retries never publish an incomplete pair.
for file in ${linux_packages[@]+"${linux_packages[@]}"}; do
  base=$(basename "$file")
  case "$base" in
    River-Pilot-linux-*.deb|River-Pilot-linux-*.rpm)
      pkg_prefix="${base%.*}"
      for pkg_ext in .deb .rpm; do
        pkg_name="${pkg_prefix}${pkg_ext}"
        case " ${linux_packages[*]+"${linux_packages[*]}"} " in
          *"/$pkg_name "*) ;;
          *) linux_packages+=("$out/$pkg_name") ;;
        esac
      done
      ;;
  esac
done

# Whenever a Windows updater archive is part of this release (fresh or recovered
# from an interrupted draft), require all three companion installers so retries
# without WINDOWS_ASSETS can never publish or promote an incomplete Windows set.
for file in ${desktop_archives[@]+"${desktop_archives[@]}"}; do
  base=$(basename "$file")
  case "$base" in
    River-Pilot-windows-*.tar.gz)
      win_prefix="${base%.tar.gz}"
      for win_suffix in -setup.exe .msi .zip; do
        win_name="${win_prefix}${win_suffix}"
        case " ${windows_downloads[*]+"${windows_downloads[*]}"} " in
          *"/$win_name "*) ;;
          *) windows_downloads+=("$out/$win_name") ;;
        esac
      done
      ;;
  esac
done

assets=(
  River-Pilot.app.tar.gz
  river-pilot-daemon-linux-aarch64.tar.gz
  river-pilot-daemon-linux-x86_64.tar.gz
  river-pilot-installer-linux-aarch64
  river-pilot-installer-linux-x86_64
)
for file in \
  ${desktop_archives[@]+"${desktop_archives[@]}"} \
  ${linux_packages[@]+"${linux_packages[@]}"} \
  ${windows_downloads[@]+"${windows_downloads[@]}"}; do
  assets+=("$(basename "$file")")
done
for asset in "${assets[@]}" "${assets[@]/%/.sig}" latest.json; do
  if has_asset "$asset"; then
    retry_gh_download "$tag" "$out" --pattern "$asset"
  elif ! jq -e '.draft' "$out/release.json" > /dev/null; then
    echo "Published $tag is missing $asset; refusing to change an immutable release" >&2
    exit 1
  fi
done

publish_signed() {
  local file=$1 produce=$2
  if [ ! -f "$file" ]; then
    "$produce" "$file"
    retry_gh_upload "$tag" "$file"
  fi
  if [ ! -f "$file.sig" ]; then
    sign_update "$file"
    retry_gh_upload "$tag" "$file.sig"
  else
    verify_update "$file"
  fi
}
publish_signed "$archive" sign_archive
# The downloads join a release only while it is a draft: a published
# release stays as it was, and a retry of one without them publishes none.
if jq -e '.draft' "$out/release.json" > /dev/null; then
  for download in "$dmg" "$zip"; do
    if has_asset "$(basename "$download")"; then
      retry_gh_download "$tag" "$out" --pattern "$(basename "$download")"
    fi
  done
  if [ ! -f "$dmg" ] || [ ! -f "$zip" ]; then
    package_downloads
  fi
  for download in "$dmg" "$zip"; do
    if ! has_asset "$(basename "$download")"; then
      retry_gh_upload "$tag" "$download"
    fi
  done
fi
publish_signed "$daemon_archive_aarch64" copy_linux_asset
publish_signed "$daemon_archive_x86_64" copy_linux_asset
publish_signed "$linux_installer_aarch64" copy_linux_asset
publish_signed "$linux_installer_x86_64" copy_linux_asset
for file in \
  ${desktop_archives[@]+"${desktop_archives[@]}"} \
  ${linux_packages[@]+"${linux_packages[@]}"} \
  ${windows_downloads[@]+"${windows_downloads[@]}"}; do
  publish_signed "$file" copy_desktop_asset
done
# While Windows signing is on, nothing unsigned is published or promoted: neither
# files left in a draft nor a release that was public before signing was on.
if [ "${WINDOWS_SIGNING:-false}" = true ]; then
  windows_files=()
  for file in ${desktop_archives[@]+"${desktop_archives[@]}"} ${windows_downloads[@]+"${windows_downloads[@]}"}; do
    case "$file" in */River-Pilot-windows-*) windows_files+=("$file") ;; esac
  done
  unsigned=$(python3 scripts/unsigned-windows-files.py ${windows_files[@]+"${windows_files[@]}"}) || {
    printf 'Refusing to publish or promote %s: Windows signing is on, but these files are not signed:\n%s\n' "$tag" "$unsigned" >&2
    if jq -e '.draft' "$out/release.json" > /dev/null; then
      echo "Delete the draft release and run it again." >&2
    else
      echo "It is already public. To promote it anyway, switch Windows signing off first (docs/releasing.md)." >&2
    fi
    exit 1
  }
fi
refresh_release
asset_url() {
  jq -er --arg name "$1" '.assets[] | select(.name == $name and .state == "uploaded") | .url' "$out/release.json"
}
archive_url=$(asset_url River-Pilot.app.tar.gz)
daemon_aarch64_url=$(asset_url river-pilot-daemon-linux-aarch64.tar.gz)
daemon_x86_64_url=$(asset_url river-pilot-daemon-linux-x86_64.tar.gz)
desktops=$(desktop_platforms asset_url)
if [ ! -f "$out/latest.json" ]; then
  write_manifest "$archive_url" "$daemon_aarch64_url" "$daemon_x86_64_url" "$desktops"
  retry_gh_upload "$tag" "$out/latest.json"
fi
verify_manifest "$archive_url" "$daemon_aarch64_url" "$daemon_x86_64_url" "$desktops"
if jq -e '.draft' "$out/release.json" > /dev/null; then
  if has_asset SHA256SUMS; then
    retry_gh_download "$tag" "$out" --pattern SHA256SUMS
    verify_checksums
  else
    write_checksums
    verify_checksums
    retry_gh_upload "$tag" "$checksums"
  fi
  if has_asset SHA256SUMS.sig; then
    retry_gh_download "$tag" "$out" --pattern SHA256SUMS.sig
    verify_update "$checksums"
  else
    sign_update "$checksums"
    retry_gh_upload "$tag" "$checksums.sig"
  fi
  retry_gh_cmd "$tag" release edit "$tag" --repo "$GITHUB_REPOSITORY" --draft=false --latest=false
else
  if has_asset SHA256SUMS; then
    has_asset SHA256SUMS.sig || { echo "Published $tag is missing SHA256SUMS.sig; refusing to promote an unsigned checksum file" >&2; exit 1; }
    for download in "$dmg" "$zip"; do
      if has_asset "$(basename "$download")" && [ ! -f "$download" ]; then
        retry_gh_download "$tag" "$out" --pattern "$(basename "$download")"
      fi
    done
    retry_gh_download "$tag" "$out" --pattern SHA256SUMS --pattern SHA256SUMS.sig
    verify_update "$checksums"
    verify_checksums
  elif has_asset SHA256SUMS.sig; then
    echo "Published $tag has SHA256SUMS.sig without SHA256SUMS; refusing to promote" >&2
    exit 1
  fi
fi
refresh_release
jq -e '.draft == false' "$out/release.json" > /dev/null
if [ -f "$checksums" ]; then
  echo "RELEASE_CHECKSUMS=$checksums" >> "${GITHUB_ENV:-/dev/null}"
fi
manifest_url=$(jq -er '.assets[] | select(.name == "latest.json" and .state == "uploaded") | .url' "$out/release.json")
channel_body() {
  jq -n --arg build_id "$RIVER_PILOT_BUILD_ID" --arg url "$manifest_url" \
    --argjson build_timestamp "$RIVER_PILOT_BUILD_TIMESTAMP" --argjson mirrored "$1" \
    '{build_id: $build_id, build_timestamp: $build_timestamp, manifest_url: $url, mirrored: $mirrored}' > "$out/channel.json"
}

if [ "$channel" = main ] || [ "$auto_release" = true ]; then
  require_forward_promotion
else
  require_release_monotonic_order
fi
# Desktops and Linux daemons both follow the channel's pointer release, so
# one promotion moves both. `mirrored` stays true for builds that still read
# it.
promote() {
  local release_id attempt delay
  channel_body "$1"
  if jq -e '. != null' "$out/channel-release.json" > /dev/null; then
    release_id=$(jq -er '.id' "$out/channel-release.json")
    jq -n --arg name "River Pilot $RIVER_PILOT_BUILD_ID ($channel)" --rawfile body "$out/channel.json" \
      '{name: $name, body: $body}' > "$out/promotion.json"
    retry_gh_api "$out/promote-resp.json" "repos/$GITHUB_REPOSITORY/releases/$release_id" --method PATCH --input "$out/promotion.json"
  else
    for attempt in 1 2 3; do
      if [ "$attempt" -gt 1 ]; then
        fetch_release "$channel_tag" "$out/channel-release.json"
        if jq -e '. != null' "$out/channel-release.json" > /dev/null; then
          local existing_build
          existing_build=$(jq -r '(.body | fromjson? | .build_id // "")' "$out/channel-release.json")
          if [ "$existing_build" = "$RIVER_PILOT_BUILD_ID" ]; then
            return 0
          fi
          release_id=$(jq -er '.id' "$out/channel-release.json")
          jq -n --arg name "River Pilot $RIVER_PILOT_BUILD_ID ($channel)" --rawfile body "$out/channel.json" \
            '{name: $name, body: $body}' > "$out/promotion.json"
          retry_gh_api "$out/promote-resp.json" "repos/$GITHUB_REPOSITORY/releases/$release_id" --method PATCH --input "$out/promotion.json"
          return 0
        fi
      fi
      local err_file="$out/gh-create-channel.err.$$" rc=0 status=""
      if gh release create "$channel_tag" --repo "$GITHUB_REPOSITORY" --target "$RIVER_PILOT_COMMIT_SHA" --prerelease --latest=false \
        --title "River Pilot $RIVER_PILOT_BUILD_ID ($channel)" --notes-file "$out/channel.json" 2> "$err_file"; then
        rm -f "$err_file"
        fetch_release "$channel_tag" "$out/channel-release.json"
        return 0
      else
        rc=$?
      fi
      status=$(gh_extract_status "$err_file")
      echo "gh release create ($channel_tag) failed (attempt $attempt/3, exit $rc, status=${status:-none}, x-github-request-id=none, x-ratelimit-remaining=unknown)" >&2
      [ ! -s "$err_file" ] || cat "$err_file" >&2
      if ! gh_is_retryable_failure "$status" "$err_file" /dev/null || [ "$attempt" -eq 3 ]; then
        rm -f "$err_file"
        return "$rc"
      fi
      rm -f "$err_file"
      delay=$((attempt * GH_RETRY_BASE_SECS))
      sleep "$delay"
    done
  fi
}
promoted=$(jq -r 'if . == null then "" else (.body | fromjson? | .build_id // "") end' "$out/channel-release.json")
if [ "$promoted" != "$RIVER_PILOT_BUILD_ID" ]; then
  promote true
fi
# The release channel's build is the repository's latest release, so the
# Releases page and README direct download links under releases/latest/download/
# offer it. Leave the previous latest release in place whenever any advertised
# desktop download (macOS DMG, Linux desktop bundles, Windows NSIS installer)
# is absent, unless the current latest release is a newer (withdrawn) build: in
# that rollback case, move --latest back to the closest complete ancestor
# release (or fail loudly if none exists) so README downloads neither 404 nor
# keep serving the withdrawn build.
update_latest_release() {
  local missing_latest_downloads=() latest_asset current_latest_tag current_latest_sha latest_status
  local best_tag="" best_ahead="" candidate_tag candidate_sha cmp_out cmp_status cmp_ahead
  refresh_release
  for latest_asset in \
    River-Pilot.dmg \
    River-Pilot-linux-desktop-x86_64.tar.gz \
    River-Pilot-linux-desktop-aarch64.tar.gz \
    River-Pilot-windows-x86_64-setup.exe; do
    if ! has_asset "$latest_asset"; then
      missing_latest_downloads+=("$latest_asset")
    fi
  done
  if [ "${#missing_latest_downloads[@]}" -eq 0 ]; then
    retry_gh_cmd "$tag" release edit "$tag" --repo "$GITHUB_REPOSITORY" --latest
    return
  fi

  GH_QUIET_404=true
  if ! retry_gh_api "$out/current-latest.json" "repos/$GITHUB_REPOSITORY/releases/latest"; then
    GH_QUIET_404=false
    if [ "$GH_LAST_STATUS" = "404" ]; then
      echo "::notice::$tag is missing ${missing_latest_downloads[*]}; leaving the latest release as it is"
      return
    fi
    exit 1
  fi
  GH_QUIET_404=false
  current_latest_tag=$(jq -r '.tag_name // ""' "$out/current-latest.json")
  current_latest_sha=$(jq -r '.target_commitish // ""' "$out/current-latest.json")
  if [ "$current_latest_tag" = "$tag" ]; then
    echo "::notice::$tag is missing ${missing_latest_downloads[*]}; leaving the latest release as it is"
    return
  fi
  if [[ "$current_latest_sha" =~ ^[0-9a-f]{40}$ ]]; then
    retry_gh_api "$out/latest-compare.json" "repos/$GITHUB_REPOSITORY/compare/$current_latest_sha...$RIVER_PILOT_COMMIT_SHA"
    latest_status=$(jq -er '.status' "$out/latest-compare.json")
    case "$latest_status" in
      ahead|identical)
        echo "::notice::$tag is missing ${missing_latest_downloads[*]}; leaving the latest release ($current_latest_tag) as it is"
        return
        ;;
    esac
  fi

  printf '[]\n' > "$out/all-releases.json"
  local rel_page=1 rel_page_json="$out/all-releases-page.json" rel_count
  while true; do
    retry_gh_api "$rel_page_json" "repos/$GITHUB_REPOSITORY/releases?per_page=100&page=$rel_page"
    jq -s '.[0] + .[1]' "$out/all-releases.json" "$rel_page_json" > "$out/all-releases.json.tmp"
    mv -f "$out/all-releases.json.tmp" "$out/all-releases.json"
    rel_count=$(jq 'length' "$rel_page_json")
    rm -f "$rel_page_json"
    if [ "$rel_count" -lt 100 ]; then
      break
    fi
    rel_page=$((rel_page + 1))
  done
  while IFS=$'\t' read -r candidate_tag candidate_sha; do
    [ -n "$candidate_tag" ] || continue
    [ "$candidate_tag" != "$current_latest_tag" ] || continue
    retry_gh_api "$out/candidate-compare.json" "repos/$GITHUB_REPOSITORY/compare/$candidate_sha...$RIVER_PILOT_COMMIT_SHA"
    cmp_out=$(jq -er '[.status, (.ahead_by // 0)] | @tsv' "$out/candidate-compare.json")
    IFS=$'\t' read -r cmp_status cmp_ahead <<< "$cmp_out"
    case "$cmp_status" in
      ahead|identical)
        if [ -z "$best_tag" ] || [ "$cmp_ahead" -lt "$best_ahead" ]; then
          best_tag="$candidate_tag"
          best_ahead="$cmp_ahead"
        fi
        ;;
    esac
  done < <(jq -r '
    .[]
    | select(.draft == false and .prerelease == false)
    | select(.tag_name | test("^river-pilot/[0-9]{6}-[0-9a-f]{8}$"))
    | select((.target_commitish // "") | test("^[0-9a-f]{40}$"))
    | select(
        ((.assets // []) | any(.name == "River-Pilot.dmg" and .state == "uploaded"))
        and ((.assets // []) | any(.name == "River-Pilot-linux-desktop-x86_64.tar.gz" and .state == "uploaded"))
        and ((.assets // []) | any(.name == "River-Pilot-linux-desktop-aarch64.tar.gz" and .state == "uploaded"))
        and ((.assets // []) | any(.name == "River-Pilot-windows-x86_64-setup.exe" and .state == "uploaded"))
      )
    | "\(.tag_name)\t\(.target_commitish)"
  ' "$out/all-releases.json")

  if [ -n "$best_tag" ]; then
    if [ "${WINDOWS_SIGNING:-false}" = true ]; then
      retry_gh_download "$best_tag" "$out/ancestor" --pattern River-Pilot-windows-x86_64-setup.exe
      python3 scripts/unsigned-windows-files.py "$out/ancestor/River-Pilot-windows-x86_64-setup.exe" > /dev/null || {
        echo "Refusing to make $best_tag the latest release in place of withdrawn $current_latest_tag: Windows signing is on, and its installer is not signed. To do it anyway, switch Windows signing off first (docs/releasing.md)." >&2
        exit 1
      }
    fi
    echo "::notice::$tag is missing ${missing_latest_downloads[*]}; moving latest release from withdrawn $current_latest_tag back to complete ancestor $best_tag"
    retry_gh_cmd "$best_tag" release edit "$best_tag" --repo "$GITHUB_REPOSITORY" --latest
    return
  fi

  echo "Refusing to leave withdrawn release $current_latest_tag as GitHub's latest release while $tag is missing ${missing_latest_downloads[*]} and no complete ancestor release exists" >&2
  exit 1
}

if [ "$channel" = release ]; then
  update_latest_release
fi

echo "Published $tag and promoted $channel_tag"
