//! A development build's model requests say so, never a release's id.
mod sent_user_agent;

#[tokio::test]
async fn a_development_builds_requests_say_dev() {
    assert!(river_pilot_harness::build::BUILD.get().is_none());
    assert_eq!(sent_user_agent::sent_user_agent().await, "river-pilot/dev");
}
