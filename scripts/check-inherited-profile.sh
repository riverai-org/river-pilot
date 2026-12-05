#!/bin/sh
# Fails when anything appeared in the profile ($1) that a CI test step names
# in RIVER_PILOT_HOME, as a shell running the tests may: a test reached state that
# is not its own. A Rust test builds its root through river_pilot_harness::fixture
# (unset_profile, without_profile); a desktop scenario keeps only the
# harness's inputs (apps/desktop/scripts/scenario-env.mjs).
set -eu
profile=$1
if [ -e "$profile" ]; then
  echo "::error::A test wrote to the profile it inherited ($profile):"
  find "$profile" | head -100
  exit 1
fi
