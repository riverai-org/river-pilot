//! The third-party notices a release build embeds: the THIRD-PARTY-NOTICES.txt
//! the release scripts generate (scripts/third-party-notices.py) and name in
//! `RIVER_PILOT_THIRD_PARTY_NOTICES` when they build (`build.rs`). river-pilot-installer,
//! river-pilot-daemon and the desktop app link this crate, so each of them carries
//! the notices wherever it travels alone: the installer's own download and
//! self-update, and a daemon `river-pilot daemon install` uploads over ssh.

const EMBEDDED: &str = include_str!(concat!(env!("OUT_DIR"), "/THIRD-PARTY-NOTICES.txt"));

/// What a build without the notices, such as a development build, says
/// instead.
pub const MISSING: &str = "This build of River Pilot embeds no third-party notices, as development builds \
do not. Release builds embed them and carry them as THIRD-PARTY-NOTICES.txt; \
scripts/third-party-notices.py generates them.\n";

/// The notices this build embeds, if it is a release build.
pub fn embedded() -> Option<&'static str> {
    (!EMBEDDED.is_empty()).then_some(EMBEDDED)
}

/// What `licenses` prints: the notices, or why there are none.
pub fn text() -> &'static str {
    embedded().unwrap_or(MISSING)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_without_notices_says_where_release_builds_carry_them() {
        // The tests build without RIVER_PILOT_THIRD_PARTY_NOTICES, as development does.
        if std::env::var_os("RIVER_PILOT_THIRD_PARTY_NOTICES").is_some() {
            return;
        }
        assert_eq!(embedded(), None);
        assert_eq!(text(), MISSING);
        assert!(MISSING.contains("THIRD-PARTY-NOTICES.txt"));
    }
}
