use serde_json::json;

use crate::legacy::{reject_remote_cwd, reject_remote_input};

#[test]
fn a_remote_prefixed_working_directory_is_refused() {
    assert!(reject_remote_cwd("/Users/me/project").is_ok());
    assert!(
        reject_remote_cwd("/tmp/a:b").is_ok(),
        "a colon inside a local path is fine"
    );
    assert!(reject_remote_cwd(r"C:\Users\ada\project").is_ok());
    assert!(reject_remote_cwd("D:/work/repo").is_ok());
    assert!(reject_remote_cwd(r"\\?\C:\Users\ada\project").is_ok());
    assert!(reject_remote_cwd(r"\\server\share\project").is_ok());
    let error = reject_remote_cwd("devbox:/work/project").unwrap_err();
    assert!(error.to_string().contains("devbox"), "{error:#}");
}

#[test]
fn a_remote_in_a_request_or_saved_intent_is_refused() {
    assert!(reject_remote_input(&json!({"cwd": "/work"}), "Creating a thread").is_ok());
    assert!(
        reject_remote_input(&json!({"cwd": "/work", "remote": ""}), "Creating a thread").is_ok()
    );
    let error = reject_remote_input(
        &json!({"operation": "worktree", "cwd": "/work", "remote": "devbox"}),
        "A saved workspace setup",
    )
    .unwrap_err();
    assert!(error.to_string().contains("devbox"), "{error:#}");
}
