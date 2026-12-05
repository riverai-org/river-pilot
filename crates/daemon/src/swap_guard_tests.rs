use anyhow::anyhow;
use river_pilot_installer::AccessError;

use crate::swap_guard::{check, manifest_level, this_desktop};

#[test]
fn a_daemon_newer_than_the_published_desktop_is_refused() {
    let error = check(3, Ok(2), "river-pilot/main", false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("level 3"), "{error}");
    assert!(error.contains("level 2"), "{error}");
    assert!(error.contains("publish/update the client first"), "{error}");
    assert!(error.contains("--force-protocol"), "{error}");
}

#[test]
fn a_daemon_at_or_below_the_published_desktop_passes() {
    check(2, Ok(2), "river-pilot/main", false).unwrap();
    check(2, Ok(3), "river-pilot/main", false).unwrap();
}

#[test]
fn an_unreadable_manifest_is_refused_unless_forced() {
    let error = check(2, Err(anyhow!("HTTP 502")), "river-pilot/main", false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("HTTP 502"), "{error}");
    assert!(
        !error.contains("`gh auth status`"),
        "public errors must not assume gh CLI: {error}"
    );
    assert!(
        error.contains("if every machine that links to this host already runs River Pilot at link level 2 or newer, pass --force-protocol"),
        "{error}"
    );
    check(2, Err(anyhow!("HTTP 502")), "river-pilot/main", true).unwrap();
    check(3, Ok(2), "river-pilot/main", true).unwrap();
}

/// Access failures (private repository 404/403 or API rate limits) surface a
/// clear fix without assuming `gh` is required for public releases.
#[test]
fn access_and_rate_limit_failures_explain_their_fix_cleanly() {
    let private_err = anyhow::Error::new(AccessError::UnauthorizedOrNotFound {
        status: 404,
        repository: "riverai-org/river-pilot".to_owned(),
        detail: "release river-pilot/main".to_owned(),
    })
    .context("reading the river-pilot/main release");
    let error = check(2, Err(private_err), "river-pilot/main", false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("HTTP 404"), "{error}");
    assert!(error.contains("If the repository is private"), "{error}");
    assert!(error.contains("GITHUB_TOKEN"), "{error}");
    assert!(error.contains("--force-protocol"), "{error}");

    let rate_err = anyhow::Error::new(AccessError::RateLimited)
        .context("reading the river-pilot/main release");
    let error = check(2, Err(rate_err), "river-pilot/main", false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("rate limit"), "{error}");
    assert!(error.contains("--force-protocol"), "{error}");
}

/// Settings' guard: a build may replace a host's daemon when nobody who
/// links to it today is cut off.
#[test]
fn this_desktop_installs_what_cuts_nobody_off() {
    // No daemon there yet: nobody links to it.
    this_desktop("box", 2, None, false).unwrap();
    // The host's daemon already needs as much, or more.
    this_desktop("box", 2, Some(2), false).unwrap();
    this_desktop("box", 2, Some(3), false).unwrap();
    // A published desktop's level is the published one.
    this_desktop("box", 3, Some(2), true).unwrap();
    // A development build that raises the host's level would cut off the
    // machines that run the published app.
    let error = this_desktop("box", 3, Some(2), false)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "this development build of River Pilot raises box's link level from 2 to 3, and machines running the published River Pilot would be cut off. Install it from a terminal with `river-pilot daemon install box`, which checks the published app"
    );
}

#[test]
fn a_manifest_without_a_link_level_cannot_be_read() {
    assert_eq!(
        manifest_level(br#"{"build_id":"261103-abc","link_level":2}"#).unwrap(),
        2
    );
    let error = manifest_level(br#"{"build_id":"261103-abc","version":"x"}"#)
        .unwrap_err()
        .to_string();
    assert!(error.contains("261103-abc"), "{error}");
    assert!(manifest_level(b"not json").is_err());
}
