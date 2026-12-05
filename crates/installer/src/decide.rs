use crate::state::{BuildId, Health, Transaction};

/// Seconds a launched build has to load its update controls.
pub const HEALTH_TIMEOUT: u64 = 120;
/// Seconds a supervised activation waits for the new build to start at all.
pub const LAUNCH_TIMEOUT: u64 = 60;
/// Unsupervised activations roll back after this many failed launches.
pub const CRASH_LIMIT: u32 = 2;

/// What the installer can observe about an activation in flight.
#[derive(Clone, Debug)]
pub struct Facts {
    /// Build of the bundle at the app path; `None` when missing or unreadable.
    pub target: Option<BuildId>,
    pub health: Option<Health>,
    /// Whether the process in `health` is alive.
    pub running: bool,
    /// Whether a daemon is copying the Mac app's store from before the
    /// daemon right now (`daemon_agent::migrating`): the window waits for
    /// it before its update controls can load, so the copy's time is not
    /// the build's.
    pub migrating: bool,
    pub now: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The new build loaded its update controls; keep it.
    Commit,
    /// The swap never happened; the previous build is still in place.
    Abandon,
    /// The new build has not proven itself yet and still has time.
    Wait,
    /// The new build failed; swap the previous build back.
    Rollback(Failure),
    /// Neither build is at the app path; reinstall.
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    NeverLaunched,
    Crashed,
    Unresponsive,
}

impl Failure {
    pub fn describe(self) -> &'static str {
        match self {
            Self::NeverLaunched => "did not start",
            Self::Crashed => "quit before its update controls loaded",
            Self::Unresponsive => "did not load its update controls in time",
        }
    }
}

/// The whole recovery policy, as a pure function of the transaction and what
/// the installer observes. Every caller — supervised restart, the hourly
/// agent, adoption at app launch — goes through here.
pub fn decide(transaction: &Transaction, facts: &Facts) -> Decision {
    let Some(target) = &facts.target else {
        return Decision::Missing;
    };
    if target == &transaction.from.id {
        return Decision::Abandon;
    }
    if target != &transaction.to.id {
        return Decision::Missing;
    }
    let launch = facts
        .health
        .as_ref()
        .filter(|health| health.build == transaction.to.id)
        .filter(|health| health.launched_at >= transaction.swapped_at);
    match launch {
        Some(health) if health.healthy => Decision::Commit,
        Some(health) if facts.running => {
            // A supervised launch has the launch timeout to start and the
            // health timeout to load, from the swap. A launch that waited on
            // the store copy restarted its clock as it waited
            // (`touch_launch`), so its deadlines run from that clock: the
            // copy's time is not the build's.
            let started = health.launched_at.max(transaction.swapped_at);
            let supervised_deadline = started + LAUNCH_TIMEOUT + HEALTH_TIMEOUT;
            if facts.migrating {
                Decision::Wait
            } else if facts.now >= health.launched_at + HEALTH_TIMEOUT
                || (transaction.supervised && facts.now >= supervised_deadline)
            {
                Decision::Rollback(Failure::Unresponsive)
            } else {
                Decision::Wait
            }
        }
        Some(health) if transaction.supervised || health.launches >= CRASH_LIMIT => {
            Decision::Rollback(Failure::Crashed)
        }
        Some(_) => Decision::Wait,
        None if transaction.supervised && facts.now >= transaction.swapped_at + LAUNCH_TIMEOUT => {
            Decision::Rollback(Failure::NeverLaunched)
        }
        None => Decision::Wait,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::state::{Build, Channel};

    fn id(text: &str) -> BuildId {
        BuildId::parse(text).unwrap()
    }

    fn transaction(supervised: bool) -> Transaction {
        Transaction {
            from: Build {
                id: id("261001-aaaaaaaa"),
                channel: Channel::Release,
            },
            to: Build {
                id: id("261002-bbbbbbbb"),
                channel: Channel::Release,
            },
            supervised,
            swapped_at: 1_000,
        }
    }

    /// Every combination of what the installer can observe, within bounds
    /// that cover each threshold on both sides.
    fn universe() -> Vec<(Transaction, Facts)> {
        let builds = [
            None,
            Some(id("261001-aaaaaaaa")),
            Some(id("261002-bbbbbbbb")),
            Some(id("261003-cccccccc")),
        ];
        let times = [
            0,
            999,
            1_000,
            1_000 + LAUNCH_TIMEOUT - 1,
            1_000 + LAUNCH_TIMEOUT,
            1_000 + HEALTH_TIMEOUT - 1,
            1_000 + HEALTH_TIMEOUT,
            1_000 + HEALTH_TIMEOUT + LAUNCH_TIMEOUT,
        ];
        let mut cases = Vec::new();
        for supervised in [false, true] {
            for target in &builds {
                let mut healths = vec![None];
                for build in builds.iter().flatten() {
                    for launches in 0..=CRASH_LIMIT + 1 {
                        for launched_at in times {
                            for healthy in [false, true] {
                                healths.push(Some(Health {
                                    build: build.clone(),
                                    launches,
                                    launched_at,
                                    pid: 7,
                                    healthy,
                                    extra: Map::new(),
                                }));
                            }
                        }
                    }
                }
                for health in &healths {
                    for running in [false, true] {
                        for migrating in [false, true] {
                            for now in times {
                                cases.push((
                                    transaction(supervised),
                                    Facts {
                                        target: target.clone(),
                                        health: health.clone(),
                                        running,
                                        migrating,
                                        now,
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        cases
    }

    fn fresh_launch<'a>(transaction: &Transaction, facts: &'a Facts) -> Option<&'a Health> {
        facts
            .health
            .as_ref()
            .filter(|health| health.build == transaction.to.id)
            .filter(|health| health.launched_at >= transaction.swapped_at)
    }

    #[test]
    fn the_new_build_is_kept_only_after_it_proves_it_can_update() {
        for (transaction, facts) in universe() {
            let decision = decide(&transaction, &facts);
            let healthy = facts.target.as_ref() == Some(&transaction.to.id)
                && fresh_launch(&transaction, &facts).is_some_and(|health| health.healthy);
            assert_eq!(
                decision == Decision::Commit,
                healthy,
                "{transaction:?} {facts:?}"
            );
        }
    }

    #[test]
    fn a_running_build_waiting_on_the_store_copy_is_never_unresponsive() {
        for (transaction, facts) in universe() {
            let decision = decide(&transaction, &facts);
            if facts.migrating && facts.running {
                assert_ne!(
                    decision,
                    Decision::Rollback(Failure::Unresponsive),
                    "{transaction:?} {facts:?}"
                );
            }
            // Without a copy the deadlines apply as before.
            let mut without = facts.clone();
            without.migrating = false;
            if !facts.migrating {
                assert_eq!(decide(&transaction, &without), decision);
            }
        }
    }

    #[test]
    fn a_launch_whose_clock_restarted_when_the_copy_ended_has_the_whole_timeout() {
        // A copy ran past the health timeout; the window restarted its clock
        // as it waited (`touch_launch`), so when the copy ends the launch
        // has the whole timeout to load, under the supervised deadline too.
        let transaction = transaction(true);
        let copy_ended = 1_000 + LAUNCH_TIMEOUT + HEALTH_TIMEOUT + 600;
        let facts = Facts {
            target: Some(transaction.to.id.clone()),
            health: Some(Health {
                build: transaction.to.id.clone(),
                launches: 1,
                launched_at: copy_ended,
                pid: 7,
                healthy: false,
                extra: Map::new(),
            }),
            running: true,
            migrating: false,
            now: copy_ended + 1,
        };
        assert_eq!(decide(&transaction, &facts), Decision::Wait);
        let later = Facts {
            now: copy_ended + HEALTH_TIMEOUT,
            ..facts.clone()
        };
        assert_eq!(
            decide(&transaction, &later),
            Decision::Rollback(Failure::Unresponsive),
            "the timeout still applies from the restarted clock"
        );
    }

    #[test]
    fn rollback_only_replaces_an_unhealthy_new_build() {
        for (transaction, facts) in universe() {
            if let Decision::Rollback(_) = decide(&transaction, &facts) {
                assert_eq!(facts.target.as_ref(), Some(&transaction.to.id));
                assert!(!fresh_launch(&transaction, &facts).is_some_and(|health| health.healthy));
            }
        }
    }

    #[test]
    fn a_previous_build_in_place_means_nothing_was_swapped() {
        for (transaction, facts) in universe() {
            let decision = decide(&transaction, &facts);
            assert_eq!(
                decision == Decision::Abandon,
                facts.target.as_ref() == Some(&transaction.from.id),
                "{facts:?}"
            );
            assert_eq!(
                decision == Decision::Missing,
                facts.target.as_ref() != Some(&transaction.from.id)
                    && facts.target.as_ref() != Some(&transaction.to.id),
            );
        }
    }

    #[test]
    fn a_supervised_activation_always_finishes_within_its_deadline() {
        // Except while the daemon copies the older store: that time is the
        // copy's, and the activation finishes once it ends
        // (`a_running_build_waiting_on_the_store_copy_is_never_unresponsive`).
        for (transaction, facts) in universe() {
            let started = fresh_launch(&transaction, &facts)
                .map_or(transaction.swapped_at, |launch| launch.launched_at);
            let deadline = started + LAUNCH_TIMEOUT + HEALTH_TIMEOUT;
            if transaction.supervised && facts.now >= deadline && !facts.migrating {
                assert_ne!(
                    decide(&transaction, &facts),
                    Decision::Wait,
                    "{facts:?} past {deadline}"
                );
            }
        }
    }

    #[test]
    fn an_unsupervised_build_that_keeps_crashing_is_rolled_back() {
        for (transaction, facts) in universe() {
            let Some(launch) = fresh_launch(&transaction, &facts) else {
                continue;
            };
            if facts.target.as_ref() == Some(&transaction.to.id)
                && !launch.healthy
                && !facts.running
                && launch.launches >= CRASH_LIMIT
            {
                assert_eq!(
                    decide(&transaction, &facts),
                    Decision::Rollback(Failure::Crashed)
                );
            }
        }
    }

    #[test]
    fn a_running_build_that_never_loads_is_rolled_back() {
        for (transaction, facts) in universe() {
            let Some(launch) = fresh_launch(&transaction, &facts) else {
                continue;
            };
            if facts.target.as_ref() == Some(&transaction.to.id)
                && !launch.healthy
                && facts.running
                && !facts.migrating
                && facts.now >= launch.launched_at + HEALTH_TIMEOUT
            {
                assert_eq!(
                    decide(&transaction, &facts),
                    Decision::Rollback(Failure::Unresponsive)
                );
            }
        }
    }
}
