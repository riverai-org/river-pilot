use crate::github_repositories::{LIMIT, complete, owner};

#[test]
fn an_owner_is_a_github_login_and_never_an_option_or_a_path() {
    for valid in ["acme-org", "acme-lab", "a", "A1-b2"] {
        assert_eq!(owner(valid).unwrap(), valid);
    }
    let long = "a".repeat(40);
    for invalid in [
        "",
        "-h",
        "--limit",
        "org-",
        "org/repo",
        "../org",
        "org name",
        "org\n--help",
        "örg",
        long.as_str(),
    ] {
        assert!(owner(invalid).is_err(), "{invalid:?} must be refused");
    }
}

#[test]
fn a_list_that_may_be_cut_at_the_limit_is_refused_not_taken_as_complete() {
    assert_eq!(
        complete("org", "org/a\n\norg/b\n").unwrap(),
        ["org/a", "org/b"]
    );
    let below: String = (1..LIMIT).map(|n| format!("org/r{n}\n")).collect();
    assert_eq!(complete("org", &below).unwrap().len(), LIMIT - 1);
    // A name another owner shares may be past the cut, so none of these may resolve.
    let full = format!("{below}org/tools\n");
    assert!(complete("org", &full).is_err());
}
