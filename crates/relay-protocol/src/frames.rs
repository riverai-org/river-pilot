use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Bumped when a host or client must change to keep working.
pub const PROTOCOL: u32 = 1;

/// The Tauri events a host forwards to watching clients as they are.
pub const FORWARDED_EVENTS: [&str; 3] = [
    "river-pilot-event",
    "river-pilot-changed",
    "river-pilot-warps",
];

/// A River Pilot host, as a phone lists it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub id: String,
    pub name: String,
    pub protocol: u32,
    pub version: String,
}

/// Phone to host.
#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ClientFrame {
    Call {
        host: String,
        id: u64,
        call: String,
        args: Value,
    },
}

/// Host to phone.
#[derive(Debug, Deserialize, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RelayToClient {
    /// The hosts a phone reaches, sent once it is admitted.
    Hosts { hosts: Vec<HostInfo> },
    Result {
        host: String,
        id: u64,
        result: Value,
    },
    Error {
        host: String,
        id: u64,
        error: String,
    },
    Event {
        host: String,
        event: String,
        payload: Value,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn frames_use_snake_case_tags_and_camel_case_fields() {
        let frame = RelayToClient::Hosts {
            hosts: vec![HostInfo {
                id: "h1".into(),
                name: "laptop".into(),
                protocol: PROTOCOL,
                version: "dev".into(),
            }],
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({"type":"hosts","hosts":[{"id":"h1","name":"laptop","protocol":1,"version":"dev"}]})
        );
        let frame = RelayToClient::Error {
            host: "h1".into(),
            id: 3,
            error: "no".into(),
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({"type":"error","host":"h1","id":3,"error":"no"})
        );
    }

    #[test]
    fn call_bodies_pass_through() {
        let text = r#"{"type":"call","host":"h1","id":7,"call":"act","args":{"action":{"action":"stop","id":"t1"}}}"#;
        let ClientFrame::Call {
            host,
            id,
            call,
            args,
        } = serde_json::from_str(text).unwrap();
        assert_eq!((host.as_str(), id, call.as_str()), ("h1", 7, "act"));
        assert_eq!(args, json!({"action":{"action":"stop","id":"t1"}}));
    }

    #[test]
    fn a_call_from_an_older_phone_with_an_owner_still_reads() {
        let text = r#"{"type":"call","host":"h1","id":7,"call":"snapshot","args":{},"owner":"ann@example.com"}"#;
        let ClientFrame::Call { call, .. } = serde_json::from_str(text).unwrap();
        assert_eq!(call, "snapshot");
    }
}
