#!/bin/sh
# Fails when a test called a service manager's command through the stand-ins
# scripts/trace-service-managers.sh put first on the step's PATH, logged in
# $1: a test's process reaches no user manager but a stand-in of its own
# (river_pilot_harness::isolation::Manager). Lists each call.
set -eu
log=$1
if [ -s "$log" ]; then
  echo "::error::A test reached this runner's service manager:"
  head -100 "$log"
  exit 1
fi
