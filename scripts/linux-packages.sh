#!/usr/bin/env bash
# Builds native Debian (.deb) and RPM (.rpm) desktop packages for open-source
# River Pilot from an assembled Linux desktop bundle (`scripts/linux-bundle.sh`)
# using pinned nFPM.
#
# Installs into an FHS layout that preserves every River Pilot runtime invariant:
#   /usr/lib/river-pilot/
#     river-pilot                              Tauri desktop binary
#     river-pilot-installer                    Bundled installer (refuses swaps on pkg installs)
#     river-pilot-window                       Window starter (attaches to systemd user daemon if present)
#     bundle.json                              Metadata + RiverPilotPackageManager ("deb" | "rpm")
#     THIRD-PARTY-NOTICES.txt                  Read beside current_exe() by Settings -> About
#     icon.png
#     daemon/linux-{x86_64,aarch64}/river-pilot-daemon
#   /usr/bin/river-pilot                       CLI launcher wrapper
#   /usr/share/applications/ai.river.pilot.desktop
#   /usr/share/metainfo/ai.river.pilot.metainfo.xml
#   /usr/share/icons/hicolor/{32x32,64x64,128x128,256x256}/apps/ai.river.pilot.png
#   /usr/share/icons/hicolor/scalable/apps/ai.river.pilot.svg
#   /usr/share/doc/river-pilot/THIRD-PARTY-NOTICES.txt
#   /usr/share/licenses/river-pilot/LICENSE
#
# Runs identically on Linux and macOS (for example in `macos-release`, where the
# cross-arch glibc-2.31 remote daemons and desktop binaries are assembled).
#
#   scripts/linux-packages.sh \
#     --bundle-tar River-Pilot-linux-desktop-<arch>.tar.gz \
#     --arch x86_64|aarch64 \
#     --deb-version <0.0.0.YYYYMMDD.HHMMSS+gCOMMIT8-1> \
#     --rpm-version <0.0.0.YYYYMMDD.HHMMSS> \
#     --rpm-release <1.gCOMMIT8> \
#     --icons-dir apps/desktop/src-tauri/icons \
#     --license LICENSE \
#     --out-dir <dir> \
#     [--nfpm <path-to-nfpm>] \
#     [--package-name <slug>] [--product-name <name>] [--bundle-dir-name <dir>] \
#     [--bundle-id <id>] [--executable-name <bin>] [--installer-name <bin>] \
#     [--daemon-name <bin>] [--url-scheme <scheme>] [--asset-prefix <prefix>] \
#     [--vendor <vendor>] [--maintainer <maintainer>] [--homepage <url>] \
#     [--developer-id <id>] [--developer-name <name>] \
#     [--gpg-key-file <private.asc>] \
#     [--gpg-public-key-gpg <keyring.gpg>] [--apt-repo-url <https://...>] \
#     [--gpg-public-key-asc <pubkey.asc>] [--rpm-repo-url <https://...>] \
#     [--allow-insecure-repo-url]
set -euo pipefail

bundle_tar='' arch='' deb_version='' rpm_version='' rpm_release=''
icons_dir='' license_file='' out_dir='' nfpm_bin="${NFPM:-nfpm}"
gpg_key_file='' gpg_public_key_gpg='' gpg_public_key_asc=''
apt_repo_url='' rpm_repo_url='' allow_insecure_repo_url=false
package_name='river-pilot'
product_name='River Pilot'
bundle_dir_name=''
bundle_id='ai.river.pilot'
executable_name=''
installer_name=''
daemon_name=''
url_scheme=''
asset_prefix='River-Pilot-linux'
vendor='River Pilot'
maintainer='River Pilot Maintainers <river-pilot@users.noreply.github.com>'
homepage='https://github.com/riverai-org/river-pilot'
developer_id='ai.river.pilot'
developer_name='River Pilot Maintainers'

while [ $# -gt 0 ]; do
  case "$1" in
    --bundle-tar) bundle_tar=$2; shift 2 ;;
    --arch) arch=$2; shift 2 ;;
    --deb-version) deb_version=$2; shift 2 ;;
    --rpm-version) rpm_version=$2; shift 2 ;;
    --rpm-release) rpm_release=$2; shift 2 ;;
    --icons-dir) icons_dir=$2; shift 2 ;;
    --license) license_file=$2; shift 2 ;;
    --out-dir) out_dir=$2; shift 2 ;;
    --nfpm) nfpm_bin=$2; shift 2 ;;
    --gpg-key-file) gpg_key_file=$2; shift 2 ;;
    --gpg-public-key-gpg) gpg_public_key_gpg=$2; shift 2 ;;
    --gpg-public-key-asc) gpg_public_key_asc=$2; shift 2 ;;
    --apt-repo-url) apt_repo_url=$2; shift 2 ;;
    --rpm-repo-url) rpm_repo_url=$2; shift 2 ;;
    --allow-insecure-repo-url) allow_insecure_repo_url=true; shift ;;
    --package-name) package_name=$2; shift 2 ;;
    --product-name) product_name=$2; shift 2 ;;
    --bundle-dir-name) bundle_dir_name=$2; shift 2 ;;
    --bundle-id) bundle_id=$2; shift 2 ;;
    --executable-name) executable_name=$2; shift 2 ;;
    --installer-name) installer_name=$2; shift 2 ;;
    --daemon-name) daemon_name=$2; shift 2 ;;
    --url-scheme) url_scheme=$2; shift 2 ;;
    --asset-prefix) asset_prefix=$2; shift 2 ;;
    --vendor) vendor=$2; shift 2 ;;
    --maintainer) maintainer=$2; shift 2 ;;
    --homepage) homepage=$2; shift 2 ;;
    --developer-id) developer_id=$2; shift 2 ;;
    --developer-name) developer_name=$2; shift 2 ;;
    *) echo "linux-packages.sh: unknown argument $1" >&2; exit 64 ;;
  esac
done

: "${bundle_tar:?--bundle-tar is required}"
: "${arch:?--arch is required}"
: "${deb_version:?--deb-version is required}"
: "${rpm_version:?--rpm-version is required}"
: "${rpm_release:?--rpm-release is required}"
: "${icons_dir:?--icons-dir is required}"
: "${license_file:?--license is required}"
: "${out_dir:?--out-dir is required}"

[ -n "$bundle_dir_name" ] || bundle_dir_name=$product_name
[ -n "$executable_name" ] || executable_name=$package_name
[ -n "$installer_name" ] || installer_name="${executable_name}-installer"
[ -n "$daemon_name" ] || daemon_name="${executable_name}-daemon"
[ -n "$url_scheme" ] || url_scheme=$package_name
window_starter_name="${package_name}-window"

case "$package_name" in
  ''|*[!a-z0-9.+-]*) echo "linux-packages.sh: invalid package name: $package_name" >&2; exit 1 ;;
esac
case "$bundle_id" in
  ''|*[!A-Za-z0-9._-]*) echo "linux-packages.sh: invalid bundle id: $bundle_id" >&2; exit 1 ;;
esac
case "$executable_name" in
  ''|*[!A-Za-z0-9._-]*) echo "linux-packages.sh: invalid executable name: $executable_name" >&2; exit 1 ;;
esac
case "$installer_name" in
  ''|*[!A-Za-z0-9._-]*) echo "linux-packages.sh: invalid installer name: $installer_name" >&2; exit 1 ;;
esac
case "$daemon_name" in
  ''|*[!A-Za-z0-9._-]*) echo "linux-packages.sh: invalid daemon name: $daemon_name" >&2; exit 1 ;;
esac
case "$url_scheme" in
  ''|*[!A-Za-z0-9.+-]*) echo "linux-packages.sh: invalid URL scheme: $url_scheme" >&2; exit 1 ;;
esac
case "$asset_prefix" in
  ''|*[!A-Za-z0-9._-]*) echo "linux-packages.sh: invalid asset prefix: $asset_prefix" >&2; exit 1 ;;
esac

case "$arch" in
  x86_64) nfpm_arch=amd64 ;;
  aarch64) nfpm_arch=arm64 ;;
  *) echo "linux-packages.sh: unsupported arch $arch (expected x86_64 or aarch64)" >&2; exit 64 ;;
esac

# Validate Debian and RPM version strings before calling nFPM.
printf '%s\n' "$deb_version" | grep -qE '^[0-9][0-9A-Za-z.+~]*-[0-9A-Za-z.+~]+$' || {
  echo "linux-packages.sh: invalid Debian version: $deb_version" >&2
  exit 1
}
printf '%s\n' "$rpm_version" | grep -qE '^[0-9A-Za-z._~^]+$' || {
  echo "linux-packages.sh: invalid RPM version: $rpm_version" >&2
  exit 1
}
printf '%s\n' "$rpm_release" | grep -qE '^[0-9A-Za-z._~^]+$' || {
  echo "linux-packages.sh: invalid RPM release: $rpm_release" >&2
  exit 1
}

[ -f "$bundle_tar" ] || { echo "linux-packages.sh: missing bundle tar $bundle_tar" >&2; exit 1; }
[ -d "$icons_dir" ] || { echo "linux-packages.sh: missing icons dir $icons_dir" >&2; exit 1; }
[ -s "$license_file" ] || { echo "linux-packages.sh: missing license file $license_file" >&2; exit 1; }
command -v "$nfpm_bin" > /dev/null 2>&1 || {
  echo "linux-packages.sh: nfpm binary not found ($nfpm_bin)" >&2
  exit 1
}

# Fail closed on partial GPG signing or repository registration configuration;
# cleanly no-op when optional signing/repo inputs are all unset.
gpg_key_abs=''
gpg_pub_gpg_abs=''
gpg_pub_asc_abs=''
if [ -n "$gpg_key_file" ]; then
  [ -s "$gpg_key_file" ] || { echo "linux-packages.sh: missing or empty --gpg-key-file $gpg_key_file" >&2; exit 1; }
  gpg_key_abs=$(realpath "$gpg_key_file")
elif [ -n "${NFPM_RPM_PASSPHRASE:-}" ]; then
  echo "linux-packages.sh: NFPM_RPM_PASSPHRASE is set without --gpg-key-file (partial GPG signing configuration)" >&2
  exit 1
fi

validate_repo_url() {
  local label=$1 url=$2
  case "$url" in
    *[[:space:]]*) echo "linux-packages.sh: $label must not contain whitespace: $url" >&2; exit 1 ;;
    https://*) ;;
    http://*)
      if [ "$allow_insecure_repo_url" != true ]; then
        echo "linux-packages.sh: $label must use https:// (pass --allow-insecure-repo-url only for local dev tests): $url" >&2
        exit 1
      fi
      ;;
    *) echo "linux-packages.sh: invalid $label: $url" >&2; exit 1 ;;
  esac
}

if [ -n "$apt_repo_url" ]; then
  [ -n "$gpg_public_key_gpg" ] || {
    echo "linux-packages.sh: --apt-repo-url requires --gpg-public-key-gpg" >&2
    exit 1
  }
  validate_repo_url "--apt-repo-url" "$apt_repo_url"
fi
if [ -n "$gpg_public_key_gpg" ]; then
  [ -s "$gpg_public_key_gpg" ] || { echo "linux-packages.sh: missing or empty --gpg-public-key-gpg $gpg_public_key_gpg" >&2; exit 1; }
  gpg_pub_gpg_abs=$(realpath "$gpg_public_key_gpg")
fi

if [ -n "$rpm_repo_url" ]; then
  [ -n "$gpg_public_key_asc" ] || {
    echo "linux-packages.sh: --rpm-repo-url requires --gpg-public-key-asc" >&2
    exit 1
  }
  validate_repo_url "--rpm-repo-url" "$rpm_repo_url"
fi
if [ -n "$gpg_public_key_asc" ]; then
  [ -s "$gpg_public_key_asc" ] || { echo "linux-packages.sh: missing or empty --gpg-public-key-asc $gpg_public_key_asc" >&2; exit 1; }
  gpg_pub_asc_abs=$(realpath "$gpg_public_key_asc")
fi

icons_abs=$(cd "$icons_dir" && pwd)
license_abs=$(realpath "$license_file")
mkdir -p "$out_dir"
out_abs=$(cd "$out_dir" && pwd)

for icon_name in 32x32.png 64x64.png 128x128.png 128x128@2x.png icon.svg; do
  [ -s "$icons_abs/$icon_name" ] || {
    echo "linux-packages.sh: missing icon $icons_abs/$icon_name" >&2
    exit 1
  }
done

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

mkdir -p "$stage/unpacked"
tar -xzf "$bundle_tar" -C "$stage/unpacked"
bundle="$stage/unpacked/$bundle_dir_name"
[ -d "$bundle" ] || { echo "linux-packages.sh: $bundle_tar does not contain $bundle_dir_name/" >&2; exit 1; }

for required in \
  "$bundle/$executable_name" \
  "$bundle/$installer_name" \
  "$bundle/THIRD-PARTY-NOTICES.txt" \
  "$bundle/bundle.json" \
  "$bundle/daemon/linux-x86_64/$daemon_name" \
  "$bundle/daemon/linux-aarch64/$daemon_name"; do
  [ -s "$required" ] || { echo "linux-packages.sh: bundle is missing $required" >&2; exit 1; }
done

if [ ! -s "$bundle/icon.png" ]; then
  install -m 0644 "$icons_abs/128x128@2x.png" "$bundle/icon.png"
fi

# Inject RiverPilotPackageManager into each package's bundle.json so the app
# quietly disables in-place self-updates and the bundled installer refuses swaps.
jq '. + {RiverPilotPackageManager: "deb"}' "$bundle/bundle.json" > "$stage/bundle-deb.json"
jq '. + {RiverPilotPackageManager: "rpm"}' "$bundle/bundle.json" > "$stage/bundle-rpm.json"

install_dir="/usr/lib/${package_name}"

# Window starter matching crates/installer/src/linux_app.rs::files().
cat > "$stage/window-starter" <<EOF
#!/bin/sh
daemon="\$HOME/.local/share/${package_name}/daemon/current/${daemon_name}"
if [ -z "\${RIVER_PILOT_HUB_COMMAND:-}" ] && [ -x "\$daemon" ]; then
  RIVER_PILOT_HUB_COMMAND="[\\"\$(printf %s "\$daemon" | sed 's/[\\\\"]/\\\\&/g')\\",\\"link\\"]"
  export RIVER_PILOT_HUB_COMMAND
fi
exec '${install_dir}/${executable_name}' "\$@"
EOF
chmod 0755 "$stage/window-starter"

# CLI launcher matching crates/installer/src/linux_app.rs::files(), plus direct
# pass-through for CLI flags/subcommands (`cli`, `--version`, `--help`, launch-check).
cat > "$stage/cli-launcher" <<EOF
#!/bin/sh
set -eu
daemon="\$HOME/.local/share/${package_name}/daemon/current/${daemon_name}"
if [ "\${1:-}" = daemon ] && [ -x "\$daemon" ]; then
  case "\$#:\${2:-}" in
    2:run | 2:start | 2:stop | 2:status | 2:attach | 2:link | *:send | *:cli) shift; exec "\$daemon" "\$@";;
  esac
fi
case "\${1:-}" in
  daemon|move|cli|--version|-V|--help|-h|--river-pilot-launch-check)
    exec '${install_dir}/${executable_name}' "\$@"
    ;;
esac
project=\$(cd "\${1:-.}" && pwd)
umask 077
log_dir="\${XDG_STATE_HOME:-\$HOME/.local/state}/${package_name}"
mkdir -p "\$log_dir"
date -u >> "\$log_dir/launch.log"
(RIVER_PILOT_CLI=1 RUST_BACKTRACE=1 setsid '${install_dir}/${window_starter_name}' "\$project" >> "\$log_dir/launch.log" 2>&1 &)
echo "${product_name} startup log: \$log_dir/launch.log"
EOF
chmod 0755 "$stage/cli-launcher"

cat > "$stage/app.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=${product_name}
Comment=A desktop harness for teams of coding agents
Exec="${install_dir}/${window_starter_name}" %U
Icon=${bundle_id}
Terminal=false
Categories=Development;
MimeType=x-scheme-handler/${url_scheme};
StartupWMClass=${executable_name}
EOF
chmod 0644 "$stage/app.desktop"

cat > "$stage/app.metainfo.xml" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<component type="desktop-application">
  <id>${bundle_id}</id>
  <metadata_license>CC0-1.0</metadata_license>
  <project_license>Apache-2.0</project_license>
  <name>${product_name}</name>
  <summary>A desktop harness for teams of coding agents</summary>
  <developer id="${developer_id}">
    <name>${developer_name}</name>
  </developer>
  <description>
    <p>
      ${product_name} runs teams of coding agents across many projects, on your
      own machines. Each piece of work is a thread with its own conversation,
      folder or git worktree, scratchpad, plans, and pull requests. Threads
      run inside ${daemon_name} so they keep working when you close the
      window or on remote Linux hosts over SSH.
    </p>
    <ul>
      <li>Your models, your keys: OpenAI, Anthropic, Google, OpenRouter, Groq, DeepSeek, xAI, OpenAI-compatible servers, Ollama, or LM Studio.</li>
      <li>Warps and delegation: spawn workers, delegate plans, ask reviewers for verdicts, and run persistent threads that keep watch.</li>
      <li>Git built in: a worktree per thread and pull request tracking from CI through merge.</li>
      <li>Threads are kept on your own machines. What an agent works with, such as your messages and the files it reads, goes to the model providers you choose.</li>
      <li>The published desktop app reports which features and models you use, never your work. It asks first, with the box already ticked, and you can turn it off in Settings.</li>
    </ul>
  </description>
  <launchable type="desktop-id">${bundle_id}.desktop</launchable>
  <icon type="stock">${bundle_id}</icon>
  <pkgname>${package_name}</pkgname>
  <url type="homepage">${homepage}</url>
  <url type="bugtracker">${homepage}/issues</url>
  <url type="vcs-browser">${homepage}</url>
  <categories>
    <category>Development</category>
  </categories>
  <content_rating type="oars-1.1" />
</component>
EOF
chmod 0644 "$stage/app.metainfo.xml"

cat > "$stage/desktop-hooks.sh" <<'EOF'
#!/bin/sh
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
EOF
chmod 0755 "$stage/desktop-hooks.sh"

deb_postinst="$stage/desktop-hooks.sh"
deb_postrm="$stage/desktop-hooks.sh"
if [ -n "$apt_repo_url" ]; then
  deb_postinst="$stage/deb-postinst.sh"
  cat > "$deb_postinst" <<EOF
#!/bin/sh
set -eu
root="\${DPKG_ROOT:-}"
default_file="\${root}/etc/default/${package_name}"
sources_dir="\${root}/etc/apt/sources.list.d"
sources_file="\${sources_dir}/${package_name}.sources"
if [ -r "\$default_file" ]; then
  # shellcheck disable=SC1090
  . "\$default_file"
fi
if [ "\${1:-configure}" = configure ] && [ "\${repo_add_once:-true}" = "true" ] && [ ! -f "\$sources_file" ]; then
  mkdir -p "\$sources_dir"
  cat > "\$sources_file" <<'SRC'
# Managed by ${package_name} package
Types: deb
URIs: ${apt_repo_url}
Suites: ./
Signed-By: /usr/share/keyrings/${package_name}.gpg
SRC
fi
if [ -z "\$root" ]; then
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  fi
fi
exit 0
EOF
  chmod 0755 "$deb_postinst"

  deb_postrm="$stage/deb-postrm.sh"
  cat > "$deb_postrm" <<EOF
#!/bin/sh
set -eu
root="\${DPKG_ROOT:-}"
sources_file="\${root}/etc/apt/sources.list.d/${package_name}.sources"
keyring_file="\${root}/usr/share/keyrings/${package_name}.gpg"
case "\${1:-}" in
  remove|purge)
    if [ -f "\$sources_file" ]; then
      expected=\$(mktemp)
      trap 'rm -f "\$expected"' EXIT
      cat > "\$expected" <<'SRC'
# Managed by ${package_name} package
Types: deb
URIs: ${apt_repo_url}
Suites: ./
Signed-By: /usr/share/keyrings/${package_name}.gpg
SRC
      if cmp -s "\$sources_file" "\$expected"; then
        rm -f "\$sources_file"
      elif [ ! -e "\$keyring_file" ]; then
        tmp_src="\${sources_file}.rp-disable"
        awk -v key="/usr/share/keyrings/${package_name}.gpg" '
          function flush_stanza(   i, line, low, saw_enabled) {
            if (n == 0) return
            if (!uses_key) {
              for (i = 1; i <= n; i++) print lines[i]
            } else {
              saw_enabled = 0
              for (i = 1; i <= n; i++) {
                line = lines[i]
                low = tolower(line)
                if (low ~ /^[[:space:]]*enabled[[:space:]]*:/) {
                  if (!saw_enabled) {
                    print "Enabled: no"
                    saw_enabled = 1
                  }
                } else {
                  print line
                }
              }
              if (!saw_enabled) print "Enabled: no"
            }
            n = 0
            uses_key = 0
            in_signed_by = 0
          }
          function check_tokens(val,   parts, k, j) {
            k = split(val, parts, /[[:space:],]+/)
            for (j = 1; j <= k; j++) {
              if (parts[j] == key) uses_key = 1
            }
          }
          /^[[:space:]]*\$/ {
            flush_stanza()
            print \$0
            next
          }
          {
            lines[++n] = \$0
            if (\$0 ~ /^[[:space:]]*#/) next
            low = tolower(\$0)
            if (low ~ /^[[:space:]]*signed-by[[:space:]]*:/) {
              in_signed_by = 1
              val = \$0
              sub(/^[[:space:]]*[Ss][Ii][Gg][Nn][Ee][Dd]-[Bb][Yy][[:space:]]*:[[:space:]]*/, "", val)
              check_tokens(val)
            } else if (in_signed_by && \$0 ~ /^[[:space:]]+/) {
              check_tokens(\$0)
            } else {
              in_signed_by = 0
            }
          }
          END { flush_stanza() }
        ' "\$sources_file" > "\$tmp_src"
        mv -f "\$tmp_src" "\$sources_file"
      fi
      rm -f "\$expected"
      trap - EXIT
    fi
    ;;
esac
if [ -z "\$root" ]; then
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
  fi
fi
exit 0
EOF
  chmod 0755 "$deb_postrm"
fi

if [ -n "$rpm_repo_url" ]; then
  cat > "$stage/app.repo" <<EOF
[${package_name}]
name=${product_name}
baseurl=${rpm_repo_url}
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-${package_name}
EOF
  chmod 0644 "$stage/app.repo"
fi

# nFPM appends "-<release>" to "version" for .deb when release is set; split
# deb_version on its final "-" so the packaged Debian Version matches exactly.
deb_upstream=${deb_version%-*}
deb_revision=${deb_version##*-}

write_nfpm_config() {
  local format=$1 cfg_path=$2 pkg_version=$3 pkg_release=$4 bundle_json=$5
  cat > "$cfg_path" <<EOF
name: ${package_name}
arch: ${nfpm_arch}
platform: linux
version: "${pkg_version}"
release: "${pkg_release}"
section: devel
priority: optional
maintainer: "${maintainer}"
description: |
  A desktop harness for teams of coding agents that keep working while you're away.
  ${product_name} runs teams of coding agents across many projects, on your own
  machines. Each piece of work is a thread with its own conversation, folder or
  git worktree, scratchpad, plans, and pull requests. Threads run inside
  ${daemon_name} so they keep working when you close the window or on remote
  Linux hosts over SSH.
  Group threads into warps, use your own model provider keys or local models
  (Ollama, LM Studio), and review questions, approvals, and pull requests from
  one Needs-you list on desktop or phone.
  Threads are kept on your own machines. What an agent works with, such as your
  messages and the files it reads, goes to the model providers you choose. The
  published desktop app reports which features and models you use, never your
  work. It asks first, with the box already ticked, and you can turn it off in
  Settings. The River Pilot source has the details in docs/privacy.md.
vendor: "${vendor}"
homepage: "${homepage}"
license: "Apache-2.0"
contents:
  - src: "${bundle}/${executable_name}"
    dst: ${install_dir}/${executable_name}
    file_info:
      mode: 0755
  - src: "${bundle}/${installer_name}"
    dst: ${install_dir}/${installer_name}
    file_info:
      mode: 0755
  - src: "${stage}/window-starter"
    dst: ${install_dir}/${window_starter_name}
    file_info:
      mode: 0755
  - src: "${bundle_json}"
    dst: ${install_dir}/bundle.json
    file_info:
      mode: 0644
  - src: "${bundle}/THIRD-PARTY-NOTICES.txt"
    dst: ${install_dir}/THIRD-PARTY-NOTICES.txt
    file_info:
      mode: 0644
  - src: "${bundle}/icon.png"
    dst: ${install_dir}/icon.png
    file_info:
      mode: 0644
  - src: "${bundle}/daemon/linux-x86_64/${daemon_name}"
    dst: ${install_dir}/daemon/linux-x86_64/${daemon_name}
    file_info:
      mode: 0755
  - src: "${bundle}/daemon/linux-aarch64/${daemon_name}"
    dst: ${install_dir}/daemon/linux-aarch64/${daemon_name}
    file_info:
      mode: 0755
  - src: "${stage}/cli-launcher"
    dst: /usr/bin/${package_name}
    file_info:
      mode: 0755
  - src: "${stage}/app.desktop"
    dst: /usr/share/applications/${bundle_id}.desktop
    file_info:
      mode: 0644
  - src: "${stage}/app.metainfo.xml"
    dst: /usr/share/metainfo/${bundle_id}.metainfo.xml
    file_info:
      mode: 0644
  - src: "${icons_abs}/32x32.png"
    dst: /usr/share/icons/hicolor/32x32/apps/${bundle_id}.png
    file_info:
      mode: 0644
  - src: "${icons_abs}/64x64.png"
    dst: /usr/share/icons/hicolor/64x64/apps/${bundle_id}.png
    file_info:
      mode: 0644
  - src: "${icons_abs}/128x128.png"
    dst: /usr/share/icons/hicolor/128x128/apps/${bundle_id}.png
    file_info:
      mode: 0644
  - src: "${icons_abs}/128x128@2x.png"
    dst: /usr/share/icons/hicolor/256x256/apps/${bundle_id}.png
    file_info:
      mode: 0644
  - src: "${icons_abs}/icon.svg"
    dst: /usr/share/icons/hicolor/scalable/apps/${bundle_id}.svg
    file_info:
      mode: 0644
  - src: "${bundle}/THIRD-PARTY-NOTICES.txt"
    dst: /usr/share/doc/${package_name}/THIRD-PARTY-NOTICES.txt
    file_info:
      mode: 0644
  - src: "${license_abs}"
    dst: /usr/share/licenses/${package_name}/LICENSE
    file_info:
      mode: 0644
EOF

  if [ "$format" = deb ] && [ -n "$gpg_pub_gpg_abs" ]; then
    cat >> "$cfg_path" <<EOF
  - src: "${gpg_pub_gpg_abs}"
    dst: /usr/share/keyrings/${package_name}.gpg
    file_info:
      mode: 0644
EOF
  fi

  if [ "$format" = rpm ] && [ -n "$gpg_pub_asc_abs" ]; then
    cat >> "$cfg_path" <<EOF
  - src: "${gpg_pub_asc_abs}"
    dst: /etc/pki/rpm-gpg/RPM-GPG-KEY-${package_name}
    file_info:
      mode: 0644
EOF
  fi

  if [ "$format" = rpm ] && [ -n "$rpm_repo_url" ]; then
    cat >> "$cfg_path" <<EOF
  - src: "${stage}/app.repo"
    dst: /etc/yum.repos.d/${package_name}.repo
    type: config|noreplace
    file_info:
      mode: 0644
EOF
  fi

  local postinst_script="$stage/desktop-hooks.sh"
  local postrm_script="$stage/desktop-hooks.sh"
  if [ "$format" = deb ]; then
    postinst_script="$deb_postinst"
    postrm_script="$deb_postrm"
  fi
  cat >> "$cfg_path" <<EOF
scripts:
  postinstall: "${postinst_script}"
  postremove: "${postrm_script}"
EOF

  if [ "$format" = deb ]; then
    cat >> "$cfg_path" <<'EOF'
depends:
  - "libc6 (>= 2.35)"
  - libwebkit2gtk-4.1-0
  - "libgtk-3-0t64 | libgtk-3-0"
  - libdbus-1-3
recommends:
  - "libayatana-appindicator3-1 | libappindicator3-1"
  - ripgrep
  - git
  - openssh-client
EOF
  else
    cat >> "$cfg_path" <<'EOF'
rpm:
  group: Development/Tools
  summary: "A desktop harness for teams of coding agents"
  compression: gzip
EOF
    if [ -n "$gpg_key_abs" ]; then
      cat >> "$cfg_path" <<EOF
  signature:
    key_file: "${gpg_key_abs}"
EOF
    fi
    cat >> "$cfg_path" <<'EOF'
depends:
  - "libwebkit2gtk-4.1.so.0()(64bit)"
  - "libgtk-3.so.0()(64bit)"
  - "libgdk-3.so.0()(64bit)"
  - "libglib-2.0.so.0()(64bit)"
  - "libgio-2.0.so.0()(64bit)"
  - "libgobject-2.0.so.0()(64bit)"
  - "libdbus-1.so.3()(64bit)"
  - "libc.so.6(GLIBC_2.35)(64bit)"
recommends:
  - ripgrep
  - git
  - openssh-clients
EOF
  fi
}

deb_out="$out_abs/${asset_prefix}-${arch}.deb"
rpm_out="$out_abs/${asset_prefix}-${arch}.rpm"

write_nfpm_config deb "$stage/nfpm-deb.yaml" "$deb_upstream" "$deb_revision" "$stage/bundle-deb.json"
write_nfpm_config rpm "$stage/nfpm-rpm.yaml" "$rpm_version" "$rpm_release" "$stage/bundle-rpm.json"

"$nfpm_bin" package --packager deb --config "$stage/nfpm-deb.yaml" --target "$deb_out"
"$nfpm_bin" package --packager rpm --config "$stage/nfpm-rpm.yaml" --target "$rpm_out"

[ -s "$deb_out" ] || { echo "linux-packages.sh: failed to produce $deb_out" >&2; exit 1; }
[ -s "$rpm_out" ] || { echo "linux-packages.sh: failed to produce $rpm_out" >&2; exit 1; }

if command -v dpkg-deb > /dev/null 2>&1; then
  actual_deb_pkg=$(dpkg-deb -f "$deb_out" Package)
  [ "$actual_deb_pkg" = "$package_name" ] || {
    echo "linux-packages.sh: $deb_out Package is $actual_deb_pkg, expected $package_name" >&2
    exit 1
  }
  actual_deb_arch=$(dpkg-deb -f "$deb_out" Architecture)
  [ "$actual_deb_arch" = "$nfpm_arch" ] || {
    echo "linux-packages.sh: $deb_out Architecture is $actual_deb_arch, expected $nfpm_arch" >&2
    exit 1
  }
  actual_deb_ver=$(dpkg-deb -f "$deb_out" Version)
  [ "$actual_deb_ver" = "$deb_version" ] || {
    echo "linux-packages.sh: $deb_out Version is $actual_deb_ver, expected $deb_version" >&2
    exit 1
  }
fi

if command -v rpm > /dev/null 2>&1; then
  actual_rpm_name=$(rpm -qp --qf '%{NAME}\n' "$rpm_out" 2>/dev/null)
  [ "$actual_rpm_name" = "$package_name" ] || {
    echo "linux-packages.sh: $rpm_out NAME is $actual_rpm_name, expected $package_name" >&2
    exit 1
  }
  actual_rpm_arch=$(rpm -qp --qf '%{ARCH}\n' "$rpm_out" 2>/dev/null)
  [ "$actual_rpm_arch" = "$arch" ] || {
    echo "linux-packages.sh: $rpm_out ARCH is $actual_rpm_arch, expected $arch" >&2
    exit 1
  }
  actual_rpm_vr=$(rpm -qp --qf '%{VERSION}-%{RELEASE}\n' "$rpm_out" 2>/dev/null)
  [ "$actual_rpm_vr" = "${rpm_version}-${rpm_release}" ] || {
    echo "linux-packages.sh: $rpm_out VR is $actual_rpm_vr, expected ${rpm_version}-${rpm_release}" >&2
    exit 1
  }
  if [ -n "$gpg_key_abs" ]; then
    rpm_sig=$(rpm -qp --qf '%{SIGPGP:pgpsig}%{RSAHEADER:pgpsig}%{DSAHEADER:pgpsig}\n' "$rpm_out" 2>/dev/null | sed 's/(none)//g')
    [ -n "$rpm_sig" ] || {
      echo "linux-packages.sh: expected GPG-signed RPM at $rpm_out, but no OpenPGP signature header was found" >&2
      exit 1
    }
    if [ -n "$gpg_pub_asc_abs" ]; then
      mkdir -p "$stage/rpmdb"
      rpm --dbpath "$stage/rpmdb" --import "$gpg_pub_asc_abs"
      rpm --dbpath "$stage/rpmdb" --checksig "$rpm_out"
    fi
  fi
fi

echo "Packaged Linux installers for $product_name ($arch): $deb_out and $rpm_out"
