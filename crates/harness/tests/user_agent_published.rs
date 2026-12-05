//! A published build's model requests name it, as the updater does.
mod sent_user_agent;

#[tokio::test]
async fn a_published_builds_requests_carry_its_build_id() {
    river_pilot_harness::build::BUILD
        .set("261127-8d8b83e8".to_owned())
        .unwrap();
    assert_eq!(
        sent_user_agent::sent_user_agent().await,
        "river-pilot/261127-8d8b83e8"
    );
}
