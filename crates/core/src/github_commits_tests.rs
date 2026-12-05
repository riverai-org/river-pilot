use serde_json::json;

use crate::github_commits::{Commit, commits, is_missing_repository, query, repository, sha};

#[test]
fn a_repository_is_an_owner_and_a_name_and_never_an_option_or_a_path() {
    for valid in ["acme/app", "a/b", "acme/service-", "acme/x.y_z"] {
        let (owner, name) = valid.split_once('/').unwrap();
        assert_eq!(repository(valid).unwrap(), (owner, name));
    }
    for invalid in [
        "",
        "webapp",
        "-h/repo",
        "org/",
        "org/.",
        "org/..",
        "org/repo/pull",
        "org/repo name",
        "org/repo\n-f",
    ] {
        assert!(repository(invalid).is_err(), "{invalid:?} must be refused");
    }
}

#[test]
fn only_lower_case_hex_of_seven_to_forty_digits_is_a_sha() {
    let full = "2ecdb3a77af6cbcc81110d49ceeb47495dec5bfc";
    for valid in ["2ecdb3a", "2ecdb3a77a", full] {
        assert_eq!(sha(valid).unwrap(), valid);
    }
    let long = format!("{full}0");
    for invalid in [
        "2ecdb3", "2ECDB3A", "2ecdb3g", "main", "HEAD~1", "-2ecdb3a", &long,
    ] {
        assert!(sha(invalid).is_err(), "{invalid:?} must be refused");
    }
}

#[test]
fn every_revision_is_a_variable_of_one_query() {
    assert_eq!(
        query(2),
        "query($owner:String!,$name:String!,$c0:String!,$c1:String!){repository(owner:$owner,name:$name){ c0:object(expression:$c0){...on Commit{oid messageHeadline}} c1:object(expression:$c1){...on Commit{oid messageHeadline}}}}"
    );
}

#[test]
fn a_sha_names_a_commit_only_when_github_resolves_it_to_one_that_starts_with_it() {
    let output = json!({"data": {"repository": {
        "c0": {"oid": "2ecdb3a77af6cbcc81110d49ceeb47495dec5bfc", "messageHeadline": "river-pilot: link"},
        "c1": null,
        "c2": {},
        "c3": {"oid": "ffffffffffffffffffffffffffffffffffffffff", "messageHeadline": "a branch"},
    }}})
    .to_string();
    assert_eq!(
        commits(&output, &["2ecdb3a", "615d93e3", "a1b2c3d", "abc1234"]).unwrap(),
        [
            Some(Commit {
                oid: "2ecdb3a77af6cbcc81110d49ceeb47495dec5bfc".into(),
                headline: "river-pilot: link".into(),
            }),
            None,
            None,
            None,
        ]
    );
    assert_eq!(
        commits(r#"{"data":{"repository":null}}"#, &["2ecdb3a", "abc1234"]).unwrap(),
        [None, None]
    );
    assert_eq!(
        commits(
            r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND","message":"Could not resolve to a Repository with the name 'acme/ap'."}]}"#,
            &["fae56938"],
        )
        .unwrap(),
        [None]
    );
    assert!(
        commits(
            r#"{"data":{"repository":null},"errors":[{"type":"RATE_LIMITED","message":"API rate limit exceeded"}]}"#,
            &["2ecdb3a"],
        )
        .is_err()
    );
    assert!(commits(r#"{"errors":[{"type":"FORBIDDEN"}]}"#, &["2ecdb3a"]).is_err());
    assert!(is_missing_repository(
        "gh: Could not resolve to a Repository with the name 'acme/ap'."
    ));
    assert!(!is_missing_repository("gh: API rate limit exceeded"));
    let missing_error = anyhow::Error::new(crate::workflow::CommandFailure::failed(
        "gh: Could not resolve to a Repository with the name 'acme/ap'.".into(),
        "gh: Could not resolve to a Repository with the name 'acme/ap'.".into(),
    ));
    assert!(crate::workflow::command_says(
        &missing_error,
        is_missing_repository
    ));
}
