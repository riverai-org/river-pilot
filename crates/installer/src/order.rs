//! Which of two app or daemon builds is newer, so a check never installs an
//! older build than the one installed on its own (`install::stage`,
//! `daemon::upgrade`, `daemon::stage`).
//!
//! Ordering resolves locally with zero GitHub API calls whenever builds carry
//! monotonic UTC Unix epoch timestamps or have different `YYMMDD` build dates,
//! falling back to GitHub `/compare` only for legacy same-day builds whose
//! timestamps are absent or tied.

use std::cmp::Ordering;

use anyhow::{Context, Result, bail};

use crate::{release, state::BuildId};

/// How a channel's build stands to the installed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// Built from a later commit: an update.
    Newer,
    /// Built from the same commit, such as the same build published on the
    /// other channel: nothing to install.
    Same,
    /// Built from an earlier commit: installing it would go back.
    Older,
}

/// A build being ordered, pairing its [`BuildId`] with its optional monotonic
/// UTC Unix epoch build timestamp (seconds since 1970-01-01T00:00:00Z).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildRef<'a> {
    pub id: &'a BuildId,
    pub timestamp: Option<u64>,
}

impl<'a> BuildRef<'a> {
    pub fn new(id: &'a BuildId, timestamp: Option<u64>) -> Self {
        Self {
            id,
            timestamp: timestamp.filter(|&ts| ts > 0),
        }
    }
}

/// Whether [`order`] can decide `installed` vs `channel` locally without
/// calling GitHub's `/compare` API (same build/commit, differing `YYMMDD`
/// dates, or distinct positive timestamps on both builds).
pub fn can_order_locally(installed: BuildRef<'_>, channel: BuildRef<'_>) -> bool {
    if installed.id == channel.id || installed.id.commit() == channel.id.commit() {
        return true;
    }
    if channel.id.date() != installed.id.date() {
        return true;
    }
    matches!(
        (installed.timestamp, channel.timestamp),
        (Some(installed_ts), Some(channel_ts)) if channel_ts != installed_ts
    )
}

/// How `channel` stands to `installed`:
///
/// 1. Same `BuildId` or same 8-char commit prefix -> `Order::Same` (0 API calls).
/// 2. Strictly different `YYMMDD` build dates (derived from UTC commit
///    timestamp and verified inside every signed bundle/archive):
///    - `channel.date() > installed.date()` -> `Order::Newer` (0 API calls).
///    - `channel.date() < installed.date()` -> `Order::Older` (0 API calls).
/// 3. Same `YYMMDD` build date and both builds carry a monotonic UTC Unix
///    epoch `timestamp` (`> 0`):
///    - `channel_ts > installed_ts` -> `Order::Newer` (0 API calls).
///    - `channel_ts < installed_ts` -> `Order::Older` (0 API calls).
/// 4. Same `YYMMDD` build date with missing or tied timestamps (legacy
///    same-day builds): falls back to `compare(installed.commit(),
///    channel.commit())` (GitHub `/compare`). On `"diverged"` (including HTTP
///    404 "No common ancestor"), only an untimestamped legacy install moving
///    to a timestamped build is treated as `Order::Newer`; any other same-day
///    divergence (including a timestamped install seeing an untimestamped
///    legacy rollback) stays `Order::Older` so automatic checks never silently
///    downgrade. An unknown answer fails so nothing is staged on a guess.
pub fn order(
    installed: BuildRef<'_>,
    channel: BuildRef<'_>,
    compare: impl FnOnce(&str, &str) -> Result<String>,
) -> Result<Order> {
    if installed.id == channel.id || installed.id.commit() == channel.id.commit() {
        return Ok(Order::Same);
    }
    match channel.id.date().cmp(installed.id.date()) {
        Ordering::Greater => return Ok(Order::Newer),
        Ordering::Less => return Ok(Order::Older),
        Ordering::Equal => {}
    }
    if let (Some(installed_ts), Some(channel_ts)) = (installed.timestamp, channel.timestamp) {
        match channel_ts.cmp(&installed_ts) {
            Ordering::Greater => return Ok(Order::Newer),
            Ordering::Less => return Ok(Order::Older),
            Ordering::Equal => {}
        }
    }
    let status = compare(installed.id.commit(), channel.id.commit()).with_context(|| {
        format!(
            "Comparing River Pilot {} with the installed {}",
            channel.id, installed.id
        )
    })?;
    Ok(match status.trim() {
        "ahead" => Order::Newer,
        "identical" => Order::Same,
        "behind" => Order::Older,
        "diverged" if installed.timestamp.is_none() && channel.timestamp.is_some() => Order::Newer,
        "diverged" => Order::Older,
        other => bail!(
            "GitHub compared River Pilot {} with the installed {} as {other:?}, not ahead, behind, identical or diverged",
            channel.id,
            installed.id
        ),
    })
}

/// Whether a channel's daemon build is newer than the installed daemon build,
/// using only local/manifest metadata (zero GitHub `/compare` calls).
///
/// - Identical `BuildId` or commit -> `false` (already current).
/// - Differing `YYMMDD` dates -> `channel.date() > installed.date()` (checked
///   first so an untrusted timestamp can never override an older build date).
/// - Same day and both carry monotonic timestamps -> `channel_ts > installed_ts`
///   (falls back to `true` on an exact-second tie).
/// - Same day without both timestamps -> `true` (allows legacy same-day
///   upgrades without timestamps).
pub fn is_daemon_newer(installed: BuildRef<'_>, channel: BuildRef<'_>) -> bool {
    if installed.id == channel.id || installed.id.commit() == channel.id.commit() {
        return false;
    }
    match channel.id.date().cmp(installed.id.date()) {
        Ordering::Greater => return true,
        Ordering::Less => return false,
        Ordering::Equal => {}
    }
    if let (Some(installed_ts), Some(channel_ts)) = (installed.timestamp, channel.timestamp) {
        match channel_ts.cmp(&installed_ts) {
            Ordering::Greater => return true,
            Ordering::Less => return false,
            Ordering::Equal => {}
        }
    }
    true
}

/// Whether `candidate` is strictly older than the installed daemon build,
/// using only local/archive metadata (zero GitHub `/compare` calls).
pub fn is_daemon_older(installed: BuildRef<'_>, candidate: BuildRef<'_>) -> bool {
    if installed.id == candidate.id || installed.id.commit() == candidate.id.commit() {
        return false;
    }
    match candidate.id.date().cmp(installed.id.date()) {
        Ordering::Greater => return false,
        Ordering::Less => return true,
        Ordering::Equal => {}
    }
    if let (Some(installed_ts), Some(candidate_ts)) = (installed.timestamp, candidate.timestamp) {
        match candidate_ts.cmp(&installed_ts) {
            Ordering::Greater => return false,
            Ordering::Less => return true,
            Ordering::Equal => {}
        }
    }
    false
}

/// GitHub's comparison status of commit `head` to commit `base`.
pub fn github(base: &str, head: &str) -> Result<String> {
    release::compare_commits(base, head)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: &str = "261125-eb355e68";

    fn order_legacy_same_day(channel: &str, status: Result<&str>) -> Result<Order> {
        let installed = BuildId::parse(INSTALLED).unwrap();
        let channel = BuildId::parse(channel).unwrap();
        let mut asked = None;
        let result = order(
            BuildRef::new(&installed, None),
            BuildRef::new(&channel, None),
            |base, head| {
                asked = Some((base.to_owned(), head.to_owned()));
                status.map(|status| format!("{status}\n"))
            },
        );
        if installed != channel && installed.commit() != channel.commit() {
            assert_eq!(
                asked,
                Some(("eb355e68".to_owned(), channel.commit().to_owned())),
                "legacy same-day builds without timestamps fall back to /compare"
            );
        }
        result
    }

    #[test]
    fn timestamps_order_same_day_and_cross_day_builds_without_compare() {
        let installed = BuildId::parse("261208-11111111").unwrap();
        let newer_same_day = BuildId::parse("261208-22222222").unwrap();
        let older_same_day = BuildId::parse("261208-00000000").unwrap();
        let newer_next_day = BuildId::parse("261209-33333333").unwrap();

        let never = |_: &str, _: &str| -> Result<String> { panic!("compare must not be called") };

        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_730_000)),
                BuildRef::new(&newer_same_day, Some(1_796_740_000)),
                never
            )
            .unwrap(),
            Order::Newer
        );
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_730_000)),
                BuildRef::new(&older_same_day, Some(1_796_720_000)),
                never
            )
            .unwrap(),
            Order::Older
        );
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_730_000)),
                BuildRef::new(&newer_next_day, Some(1_796_820_000)),
                never
            )
            .unwrap(),
            Order::Newer
        );
    }

    #[test]
    fn cross_day_builds_without_timestamps_order_by_date_without_compare() {
        let installed = BuildId::parse("261204-138e26ef").unwrap();
        let newer = BuildId::parse("261208-2a6597da").unwrap();
        let older = BuildId::parse("261201-5afec96b").unwrap();

        let never = |_: &str, _: &str| -> Result<String> { panic!("compare must not be called") };

        // Legacy install (None) -> new build (Some): ordered by date with 0 API calls.
        assert_eq!(
            order(
                BuildRef::new(&installed, None),
                BuildRef::new(&newer, Some(1_796_740_000)),
                never
            )
            .unwrap(),
            Order::Newer
        );
        // Legacy install (None) -> legacy build (None): ordered by date with 0 API calls.
        assert_eq!(
            order(
                BuildRef::new(&installed, None),
                BuildRef::new(&older, None),
                never
            )
            .unwrap(),
            Order::Older
        );
        // New install (Some) -> legacy older build (None): ordered by date with 0 API calls.
        assert_eq!(
            order(
                BuildRef::new(&newer, Some(1_796_740_000)),
                BuildRef::new(&installed, None),
                never
            )
            .unwrap(),
            Order::Older
        );
    }

    #[test]
    fn same_build_or_same_commit_is_never_compared() {
        let installed = BuildId::parse(INSTALLED).unwrap();
        let same_commit = BuildId::parse("261126-eb355e68").unwrap();
        let never = |_: &str, _: &str| -> Result<String> { panic!("compare must not be called") };

        assert_eq!(
            order(
                BuildRef::new(&installed, None),
                BuildRef::new(&installed, None),
                never
            )
            .unwrap(),
            Order::Same
        );
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_000_000)),
                BuildRef::new(&same_commit, Some(1_796_086_400)),
                never
            )
            .unwrap(),
            Order::Same
        );
    }

    #[test]
    fn legacy_same_day_builds_without_timestamps_fall_back_to_compare() {
        assert_eq!(
            order_legacy_same_day("261125-963df909", Ok("ahead")).unwrap(),
            Order::Newer
        );
        assert_eq!(
            order_legacy_same_day("261125-5afec96b", Ok("behind")).unwrap(),
            Order::Older
        );
        assert_eq!(
            order_legacy_same_day("261125-aaaaaaaa", Ok("identical")).unwrap(),
            Order::Same
        );
        assert_eq!(
            order_legacy_same_day("261125-12345678", Ok("diverged")).unwrap(),
            Order::Older
        );

        // Same-day diverged (e.g. HTTP 404 "No common ancestor"): only a legacy
        // untimestamped install moving to a timestamped build upgrades; a newer
        // timestamped install seeing an untimestamped legacy build or a tied
        // timestamp stays Older to preserve downgrade protection.
        let installed = BuildId::parse("261208-bbbbbbbb").unwrap();
        let other = BuildId::parse("261208-aaaaaaaa").unwrap();
        assert_eq!(
            order(
                BuildRef::new(&installed, None),
                BuildRef::new(&other, Some(1_796_740_000)),
                |_, _| Ok("diverged".to_owned()),
            )
            .unwrap(),
            Order::Newer
        );
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_740_000)),
                BuildRef::new(&other, None),
                |_, _| Ok("diverged".to_owned()),
            )
            .unwrap(),
            Order::Older
        );
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_740_000)),
                BuildRef::new(&other, Some(1_796_740_000)),
                |_, _| Ok("diverged".to_owned()),
            )
            .unwrap(),
            Order::Older
        );
    }

    #[test]
    fn tied_same_day_timestamps_fall_back_to_compare() {
        let installed = BuildId::parse("261208-11111111").unwrap();
        let channel = BuildId::parse("261208-22222222").unwrap();
        let mut called = false;
        let result = order(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&channel, Some(1_796_740_000)),
            |base, head| {
                called = true;
                assert_eq!(base, "11111111");
                assert_eq!(head, "22222222");
                Ok("behind".to_owned())
            },
        )
        .unwrap();
        assert!(called);
        assert_eq!(result, Order::Older);
    }

    #[test]
    fn zero_timestamps_are_treated_as_absent() {
        let installed = BuildId::parse("261204-138e26ef").unwrap();
        let newer = BuildId::parse("261208-2a6597da").unwrap();
        let never = |_: &str, _: &str| -> Result<String> { panic!("compare must not be called") };
        assert_eq!(BuildRef::new(&installed, Some(0)).timestamp, None);
        assert_eq!(
            order(
                BuildRef::new(&installed, Some(0)),
                BuildRef::new(&newer, Some(0)),
                never
            )
            .unwrap(),
            Order::Newer
        );
    }

    #[test]
    fn a_failed_or_unknown_fallback_comparison_orders_nothing() {
        let rate_limited = order_legacy_same_day(
            "261125-963df909",
            Err(anyhow::Error::new(release::AccessError::RateLimited)),
        )
        .unwrap_err();
        assert_eq!(
            rate_limited.downcast_ref::<release::AccessError>(),
            Some(&release::AccessError::RateLimited)
        );
        assert!(
            format!("{rate_limited:#}").contains("Comparing River Pilot"),
            "{rate_limited:#}"
        );

        let error =
            order_legacy_same_day("261125-963df909", Err(anyhow::anyhow!("HTTP 502"))).unwrap_err();
        assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
        assert!(
            format!("{error:#}").contains("Comparing River Pilot"),
            "{error:#}"
        );
        assert!(order_legacy_same_day("261125-963df909", Ok("")).is_err());
        assert!(order_legacy_same_day("261125-963df909", Ok("unknown")).is_err());
    }

    #[test]
    fn daemon_ordering_prevents_same_day_downgrades_when_timestamps_exist() {
        let installed = BuildId::parse("261208-bbbbbbbb").unwrap();
        let earlier_same_day = BuildId::parse("261208-aaaaaaaa").unwrap();
        let later_same_day = BuildId::parse("261208-cccccccc").unwrap();
        let earlier_day = BuildId::parse("261204-138e26ef").unwrap();

        assert!(!is_daemon_newer(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&earlier_same_day, Some(1_796_730_000)),
        ));
        assert!(is_daemon_older(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&earlier_same_day, Some(1_796_730_000)),
        ));

        assert!(is_daemon_newer(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&later_same_day, Some(1_796_750_000)),
        ));
        assert!(!is_daemon_older(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&later_same_day, Some(1_796_750_000)),
        ));

        // Legacy untimestamped daemon: cross-day downgrade blocked, same-day upgrade allowed.
        assert!(!is_daemon_newer(
            BuildRef::new(&installed, None),
            BuildRef::new(&earlier_day, None),
        ));
        assert!(is_daemon_older(
            BuildRef::new(&installed, None),
            BuildRef::new(&earlier_day, None),
        ));
        assert!(is_daemon_newer(
            BuildRef::new(&earlier_same_day, None),
            BuildRef::new(&installed, Some(1_796_740_000)),
        ));
        assert!(!is_daemon_newer(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&installed, Some(1_796_740_000)),
        ));
    }

    #[test]
    fn forged_future_timestamp_cannot_override_older_build_date() {
        let installed = BuildId::parse("261208-bbbbbbbb").unwrap();
        let older_day = BuildId::parse("261204-138e26ef").unwrap();
        let never = |_: &str, _: &str| -> Result<String> { panic!("compare must not be called") };

        assert_eq!(
            order(
                BuildRef::new(&installed, Some(1_796_740_000)),
                BuildRef::new(&older_day, Some(1_999_999_999)),
                never,
            )
            .unwrap(),
            Order::Older
        );
        assert!(!is_daemon_newer(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&older_day, Some(1_999_999_999)),
        ));
        assert!(is_daemon_older(
            BuildRef::new(&installed, Some(1_796_740_000)),
            BuildRef::new(&older_day, Some(1_999_999_999)),
        ));
    }
}
