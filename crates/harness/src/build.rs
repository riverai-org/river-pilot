//! The build this process runs, the one name River Pilot gives it everywhere: the
//! updater's installed build, telemetry's `service.version`, the daemon's
//! label (`river_pilot_core::app::label`), and the `User-Agent` of every request
//! the harness sends ([`user_agent`]).

use std::sync::OnceLock;

/// This process's published build, `YYMMDD-COMMIT8`: the id the updater
/// reports. Set once as a daemon starts, from its app bundle or the
/// `build-id` file beside it, and only to an id the installer parses
/// (`river_pilot_installer::BuildId`); a development build has none.
pub static BUILD: OnceLock<String> = OnceLock::new();

/// This process's published build's monotonic UTC Unix epoch timestamp
/// (seconds), set alongside [`BUILD`] from the app bundle's
/// `RiverPilotBuildTimestamp` or the `build-timestamp` file beside the daemon.
pub static BUILD_TIMESTAMP: OnceLock<u64> = OnceLock::new();

/// What a build without an id sends in place of one: never an id it is not.
pub const DEVELOPMENT: &str = "dev";

/// The `User-Agent` of every request the harness sends, to every provider
/// alike: `river-pilot/` and this build's id, or `river-pilot/dev` for a development
/// build.
pub fn user_agent() -> String {
    user_agent_of(BUILD.get().map(String::as_str))
}

/// [`user_agent`] for `build`. A build that is not a plain token, which no
/// build id the installer parses is not, counts as none: a header the HTTP
/// client would refuse would stop every request.
pub fn user_agent_of(build: Option<&str>) -> String {
    let build = build.filter(|build| {
        !build.is_empty()
            && build
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });
    format!("river-pilot/{}", build.unwrap_or(DEVELOPMENT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_build_sends_its_id_and_any_other_build_sends_dev() {
        assert_eq!(
            user_agent_of(Some("261127-8d8b83e8")),
            "river-pilot/261127-8d8b83e8"
        );
        assert_eq!(user_agent_of(None), "river-pilot/dev");
        // Nothing that could break the header, or pass for an id it is not.
        for bad in ["", "261127 8d8b83e8", "261127-8d8b83e8\r\nx: y", "é"] {
            assert_eq!(user_agent_of(Some(bad)), "river-pilot/dev", "{bad:?}");
        }
    }
}
