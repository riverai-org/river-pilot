//! Which of two app builds is newer, by the history of the commits they
//! were built from, so a check never installs an older build than the one
//! installed on its own (`install::stage`).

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

/// How `channel` stands to `installed`. `compare(base, head)` is GitHub's
/// comparison status of the two commits (`ahead` when `head` is newer),
/// asked only when the builds differ. Every build comes from main, so two
/// builds never diverge; should two ever do, the older build date is the
/// older build, as the daemon's installer judges (`daemon::stage`). An
/// unknown answer fails, so nothing is staged on a guess.
pub fn order(
    installed: &BuildId,
    channel: &BuildId,
    compare: impl FnOnce(&str, &str) -> Result<String>,
) -> Result<Order> {
    if installed == channel {
        return Ok(Order::Same);
    }
    let status = compare(installed.commit(), channel.commit()).with_context(|| {
        format!("Comparing River Pilot {channel} with the installed {installed}")
    })?;
    Ok(match status.trim() {
        "ahead" => Order::Newer,
        "identical" => Order::Same,
        "behind" => Order::Older,
        "diverged" if channel.date() < installed.date() => Order::Older,
        "diverged" => Order::Newer,
        other => bail!(
            "GitHub compared River Pilot {channel} with the installed {installed} as {other:?}, not ahead, behind, identical or diverged"
        ),
    })
}

/// GitHub's comparison status of commit `head` to commit `base`.
pub fn github(base: &str, head: &str) -> Result<String> {
    release::compare_commits(base, head)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLED: &str = "261125-eb355e68";

    fn order_by(channel: &str, status: Result<&str>) -> Result<Order> {
        let installed = BuildId::parse(INSTALLED).unwrap();
        let channel = BuildId::parse(channel).unwrap();
        let mut asked = None;
        let order = order(&installed, &channel, |base, head| {
            asked = Some((base.to_owned(), head.to_owned()));
            status.map(|status| format!("{status}\n"))
        });
        if installed != channel {
            assert_eq!(
                asked,
                Some(("eb355e68".to_owned(), channel.commit().to_owned())),
                "compares the installed commit with the channel's"
            );
        }
        order
    }

    #[test]
    fn the_commits_history_orders_two_builds() {
        assert_eq!(
            order_by("261126-963df909", Ok("ahead")).unwrap(),
            Order::Newer
        );
        assert_eq!(
            order_by("261120-5afec96b", Ok("behind")).unwrap(),
            Order::Older
        );
        assert_eq!(
            order_by("261126-eb355e68", Ok("identical")).unwrap(),
            Order::Same
        );
    }

    #[test]
    fn the_same_build_is_never_compared() {
        assert_eq!(
            order_by(INSTALLED, Err(anyhow::anyhow!("not asked"))).unwrap(),
            Order::Same
        );
    }

    #[test]
    fn diverged_builds_are_ordered_by_build_date() {
        assert_eq!(
            order_by("261124-12345678", Ok("diverged")).unwrap(),
            Order::Older
        );
        assert_eq!(
            order_by("261125-12345678", Ok("diverged")).unwrap(),
            Order::Newer
        );
        assert_eq!(
            order_by("261126-12345678", Ok("diverged")).unwrap(),
            Order::Newer
        );
    }

    #[test]
    fn a_failed_or_unknown_comparison_orders_nothing() {
        let error = order_by("261126-963df909", Err(anyhow::anyhow!("HTTP 502"))).unwrap_err();
        assert!(format!("{error:#}").contains("HTTP 502"), "{error:#}");
        assert!(
            format!("{error:#}").contains("Comparing River Pilot"),
            "{error:#}"
        );
        assert!(order_by("261126-963df909", Ok("")).is_err());
        assert!(order_by("261126-963df909", Ok("unknown")).is_err());
    }
}
