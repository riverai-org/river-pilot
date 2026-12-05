# Status board screenshots

`status-board.json` is the current history page from
`status_board_tests::hundred_event_fixture`: 100 source records, 25 feed rows,
no failure rows. The source keeps error records to test their exclusion.
IDs and event timestamps are fixed; there is no random seed.

Regenerate from the repository root:

```sh
RIVER_PILOT_STATUS_FIXTURE_OUTPUT="$PWD/apps/desktop/tests/fixtures/status-board.json" \
  cargo test -p river-pilot-core export_status_board_fixture -- --ignored
cd apps/desktop
pnpm exec prettier --write tests/fixtures/status-board.json
CARGO_TARGET_DIR="$PWD/../../target" pnpm run test:desktop -- \
  --spec tests/status-board.e2e.mjs
```

The desktop spec uses this fixture by default and writes local screenshots to
`docs/status-board/after.png`, `after-empty.png`, `after-needs.png`, and
`after-stats.png` (those captures are not checked into the repository). Set
`RIVER_PILOT_STATUS_FIXTURE` and `RIVER_PILOT_STATUS_SCREENSHOT` to render
another fixture without replacing `after.png`, and
`RIVER_PILOT_STATUS_EMPTY_SCREENSHOT` to write `after-empty.png` elsewhere.

The export writes no PRs. `stats.details.prs` holds one written by hand: the
failing PR the spec attaches for `after-needs.png`. Keep it when regenerating.

The runner names the machine `devbox` (`RIVER_PILOT_TEST_HOST_NAME`), and the spec
checks that the board's host table and the status bar show only that name
before it writes an image, so the images never carry the name of the machine
that rendered them. Every name and title in the images is a fixture's.

`status-board-pass4-before.json` was exported from an earlier layout revision
with the same 100 source records. It has 30 feed rows, including five failure
rows. All 30 rows resolved a warp and had rails. The current view has no rails,
including rows with a resolved warp.

# A call that failed inside the daemon

`failed-inside.json` is what a daemon answers an `act` whose handler failed
partway, as one that panicked does: `parks` to a window whose hello says it
parks a call that may have run (`parks_may_have_run`), `doesNotPark` to one
that does not. `link::serve`'s
`a_call_that_failed_may_have_run_only_for_a_client_that_parks` checks the
daemon still says exactly these, so the window's tests answer as it does.
