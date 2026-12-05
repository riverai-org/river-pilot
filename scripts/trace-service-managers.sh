#!/bin/sh
# Puts a stand-in for each command that reaches a user or system service
# manager in directory $1, to go first on a test step's PATH: it logs the
# call to $2, then runs the real command. A test step that ran with them
# fails when anything called one (scripts/check-service-manager-calls.sh):
# no test reaches the runner's own manager. A test that stands in for a
# manager puts its own stand-ins first on its PATH (river_pilot_harness::fixture),
# ahead of these, so its calls never reach them.
set -eu
dir=$1
log=$2
mkdir -p "$dir"
: > "$log"
for tool in systemctl systemd-run busctl loginctl systemd-inhibit; do
  real=$(command -v "$tool" || true)
  {
    echo '#!/bin/sh'
    echo "printf '%s %s\\\\n' $tool \"\$*\" >> '$log'"
    if [ -n "$real" ]; then
      echo "exec '$real' \"\$@\""
    else
      echo 'exit 1'
    fi
  } > "$dir/$tool"
  chmod 755 "$dir/$tool"
done
