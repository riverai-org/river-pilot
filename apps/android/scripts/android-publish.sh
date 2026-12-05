#!/usr/bin/env bash
# Publishes a signed APK as the GitHub release river-pilot-android/<version code>, then
# points river-pilot-android/latest at it. The River Pilot Android workflow runs this after
# android-release.sh. Safe to run again for the same version code: a published
# release is kept as it is, and only an unfinished one is redone.
#
# Needs gh, GH_TOKEN, GITHUB_REPOSITORY, GITHUB_SHA and GITHUB_SERVER_URL.
set -euo pipefail

if [ $# -ne 4 ]; then
    echo "usage: $0 <apk> <version-code> <apk-sha256> <certificate-sha256>" >&2
    exit 2
fi
apk=$1 version_code=$2 apk_sha256=$3 certificate_sha256=$4
asset=river-pilot-android.apk
if [ "$(basename "$apk")" != "$asset" ]; then
    echo "The APK must be named $asset, the name the latest page links to: $apk" >&2
    exit 2
fi

tag="river-pilot-android/$version_code"
pointer=river-pilot-android/latest
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Prints the release with this tag as JSON, or null. It reads the release list,
# which includes a draft, so a missing release is an answer and a failed request
# is an error that stops the script.
release() {
    gh api --paginate "repos/$GITHUB_REPOSITORY/releases?per_page=100" \
        | jq -s --arg tag "$1" '[.[][] | select(.tag_name == $tag)] | first // null'
}
finished() {
    jq -e --arg asset "$asset" \
        '(.draft | not) and ([.assets[] | select(.name == $asset and .state == "uploaded")] | length == 1)' <<< "$1" > /dev/null
}

published=$(release "$tag")
if [ "$published" != null ]; then
    target=$(jq -r '.target_commitish' <<< "$published")
    if [ "$target" != "$GITHUB_SHA" ]; then
        echo "$tag already targets $target, not $GITHUB_SHA; refusing to overwrite another build's release" >&2
        exit 1
    fi
    if finished "$published"; then
        echo "$tag is already published; keeping its APK"
    else
        # An earlier attempt stopped before the APK was up. Nothing points at it yet.
        echo "$tag is unfinished; removing it and publishing again"
        gh release delete "$tag" --repo "$GITHUB_REPOSITORY" --yes --cleanup-tag
        published=null
    fi
fi
if [ "$published" = null ]; then
    {
        echo "Built from $GITHUB_SHA."
        echo
        echo "- APK SHA-256: \`$apk_sha256\`"
        echo "- Signing certificate SHA-256: \`$certificate_sha256\`"
    } > "$work/notes.md"
    printf '%s  %s\n' "$apk_sha256" "$asset" > "$work/SHA256SUMS"
    gh release create "$tag" "$apk" "$work/SHA256SUMS" --repo "$GITHUB_REPOSITORY" --target "$GITHUB_SHA" \
        --title "River Pilot Android $version_code" --notes-file "$work/notes.md" --latest=false
    published=$(release "$tag")
    if [ "$published" = null ] || ! finished "$published" \
        || ! jq -e '.assets[] | select(.name == "SHA256SUMS" and .state == "uploaded")' <<< "$published" > /dev/null; then
        echo "$tag was created but GitHub does not list it with its APK and SHA256SUMS; run this again to finish" >&2
        exit 1
    fi
fi
if [ -n "${ANDROID_CHECKSUMS_OUT:-}" ]; then
    verify_android_checksums() {
        local file=$1 target_apk=$2 line_count
        line_count=$(wc -l < "$file" | tr -d '[:space:]')
        if [ "$line_count" -ne 1 ] || ! grep -Eq "^[0-9a-f]{64}  $asset\$" "$file"; then
            echo "$tag has a malformed SHA256SUMS for $asset" >&2
            exit 1
        fi
        local actual expected
        actual=$(shasum -a 256 "$target_apk" | cut -d ' ' -f 1)
        expected=$(cut -d ' ' -f 1 "$file")
        if [ "$actual" != "$expected" ]; then
            echo "$tag SHA256SUMS ($expected) does not match $asset ($actual)" >&2
            exit 1
        fi
    }
    if [ -f "$work/SHA256SUMS" ]; then
        verify_android_checksums "$work/SHA256SUMS" "$apk"
        cp "$work/SHA256SUMS" "$ANDROID_CHECKSUMS_OUT"
    else
        if jq -e '.assets[] | select(.name == "SHA256SUMS" and .state == "uploaded")' <<< "$published" > /dev/null; then
            gh release download "$tag" --repo "$GITHUB_REPOSITORY" --pattern SHA256SUMS --dir "$work"
        else
            published_sha256=$(jq -r '.body' <<< "$published" | tr -d '\r' | sed -n 's/^- APK SHA-256: `\([^`]*\)`$/\1/p')
            [ -n "$published_sha256" ] || { echo "$tag has neither SHA256SUMS nor an APK SHA-256 line in its release notes" >&2; exit 1; }
            printf '%s  %s\n' "$published_sha256" "$asset" > "$work/SHA256SUMS"
        fi
        gh release download "$tag" --repo "$GITHUB_REPOSITORY" --pattern "$asset" --dir "$work"
        verify_android_checksums "$work/SHA256SUMS" "$work/$asset"
        cp "$work/SHA256SUMS" "$ANDROID_CHECKSUMS_OUT"
    fi
fi
download=$(jq -er --arg asset "$asset" '.assets[] | select(.name == $asset) | .browser_download_url' <<< "$published")

# The latest page holds no APK of its own, so moving it is one edit and the old
# link works until then. Its first line records the version it points at.
marker='<!-- river-pilot-android version code: '
{
    echo "$marker$version_code -->"
    echo "The current River Pilot Android release is **$version_code**."
    echo
    echo "[Download $asset]($download)"
    echo
    echo "This page only points at the current release. Its notes and source are at"
    echo "[$tag]($GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/tag/$tag)."
} > "$work/pointer.md"

current=$(release "$pointer")
if [ "$current" = null ]; then
    gh release create "$pointer" --repo "$GITHUB_REPOSITORY" --target "$GITHUB_SHA" --prerelease --latest=false \
        --title "River Pilot Android" --notes-file "$work/pointer.md"
    echo "Created $pointer at $version_code"
    exit 0
fi
promoted=$(jq -r '.body' <<< "$current" | tr -d '\r' | sed -n "1s/^$marker\([1-9][0-9]*\) -->\$/\1/p")
if [ -z "$promoted" ]; then
    echo "$pointer does not start with its version line; refusing to guess which release it points at" >&2
    exit 1
fi
# A rerun of an older run publishes its release without taking people back to it.
if [ "$promoted" -gt "$version_code" ]; then
    echo "$pointer already points at $promoted; published $tag without moving it back"
    exit 0
fi
gh release edit "$pointer" --repo "$GITHUB_REPOSITORY" --notes-file "$work/pointer.md" > /dev/null
echo "Moved $pointer from $promoted to $version_code"
