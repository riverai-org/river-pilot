//! Replaces secrets of known shapes in a transcript item before it leaves
//! this machine. Every string leaf of the item's JSON is scanned, so no
//! field list has to be kept current. Shapes, not meaning: a secret that
//! looks like prose passes, and the owner's preview is the second check.

use std::{collections::BTreeMap, sync::LazyLock};

use regex::{Regex, RegexSet};
use serde_json::Value;

struct Pattern {
    kind: &'static str,
    regex: &'static str,
}

const PATTERNS: &[Pattern] = &[
    Pattern {
        kind: "private key",
        regex: r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----|[\s\S]*\z)",
    },
    Pattern {
        kind: "jwt",
        regex: r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
    },
    Pattern {
        kind: "github token",
        regex: r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b",
    },
    Pattern {
        kind: "aws access key",
        regex: r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b",
    },
    Pattern {
        kind: "aws secret key",
        regex: r#"(?i)\baws[_-]?secret[_-]?access[_-]?key\b["']?\s*[=:]\s*["']?[^\s"',;<>]{8,}"#,
    },
    Pattern {
        kind: "slack token",
        regex: r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b",
    },
    Pattern {
        kind: "notion token",
        regex: r"\b(?:ntn_[A-Za-z0-9]{20,}|secret_[A-Za-z0-9]{20,})\b",
    },
    Pattern {
        kind: "google token",
        regex: r"\b(?:ya29\.[A-Za-z0-9_.-]{20,}|1//0[A-Za-z0-9_-]{20,}|GOCSPX-[A-Za-z0-9_-]{20,})",
    },
    Pattern {
        kind: "stripe key",
        regex: r"\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}\b",
    },
    Pattern {
        kind: "api key",
        regex: r"\b(?:sk-ant-[A-Za-z0-9_-]{16,}|sk-[A-Za-z0-9_-]{20,}|AIza[A-Za-z0-9_-]{30,})\b",
    },
    Pattern {
        kind: "bearer token",
        regex: r"(?i)\b(?:bearer|authorization:)\s+[A-Za-z0-9._~+/=-]{16,}",
    },
    Pattern {
        kind: "url credentials",
        regex: r"\b[a-z][a-z0-9+.-]*://[^\s/:@]+:[^\s/@]+@",
    },
    Pattern {
        kind: "assigned secret",
        // The name may be quoted, as a key is in JSON.
        regex: r#"(?i)\b(?:api[_-]?key|secret[_-]?key|secret|token|password|passwd)\b["']?\s*[=:]\s*["']?[^\s"',;]{8,}"#,
    },
];

static SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new(PATTERNS.iter().map(|p| p.regex)).expect("the patterns compile")
});
static REGEXES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    PATTERNS
        .iter()
        .map(|p| Regex::new(p.regex).expect("the patterns compile"))
        .collect()
});

/// Redacts every string in `value` in place and counts the replacements
/// by kind.
pub fn value(value: &mut Value) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    walk(value, &mut counts);
    counts
}

fn walk(value: &mut Value, counts: &mut BTreeMap<&'static str, usize>) {
    match value {
        Value::String(text) => {
            if let Some(redacted) = text_in(text, counts) {
                *text = redacted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| walk(item, counts)),
        Value::Object(fields) => fields.values_mut().for_each(|field| walk(field, counts)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The redacted text, or `None` when nothing matched.
pub fn text(text: &str) -> Option<String> {
    text_in(text, &mut BTreeMap::new())
}

fn text_in(text: &str, counts: &mut BTreeMap<&'static str, usize>) -> Option<String> {
    let matched = SET.matches(text);
    if !matched.matched_any() {
        return None;
    }
    let mut out = text.to_owned();
    for index in matched {
        let pattern = &PATTERNS[index];
        let regex = &REGEXES[index];
        let hits = regex.find_iter(&out).count();
        if hits == 0 {
            continue;
        }
        *counts.entry(pattern.kind).or_default() += hits;
        out = regex
            .replace_all(&out, format!("[redacted:{}]", pattern.kind))
            .into_owned();
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_shape_is_replaced_and_near_misses_are_kept() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "private key",
                "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----",
                "-----BEGIN CERTIFICATE-----\nMIIE\n-----END CERTIFICATE-----",
            ),
            (
                "jwt",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
                "eyJ.short.token",
            ),
            (
                "github token",
                "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
                "ghp_short",
            ),
            ("aws access key", "AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN"),
            (
                "slack token",
                "xoxb-1234567890-abcdefghij",
                "xox-1234567890-abcdefghij",
            ),
            (
                "notion token",
                "ntn_abcdefghijklmnopqrstuvwxyz",
                "ntn_short",
            ),
            (
                "api key",
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyz",
                "sk-short",
            ),
            (
                "bearer token",
                "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
                "the bearer of bad news",
            ),
            (
                "url credentials",
                "postgres://acme:hunter2@db.internal/acme",
                "https://db.internal/acme",
            ),
            (
                "assigned secret",
                "export API_KEY=abcdefghijklmnop",
                "token: short",
            ),
            (
                "assigned secret",
                r#"{"password": "abcdefghijklmno"}"#,
                r#"{"password": "short"}"#,
            ),
        ];
        for (kind, secret, near_miss) in cases {
            let redacted = text(secret).unwrap_or_else(|| panic!("{kind} not redacted: {secret}"));
            assert!(
                redacted.contains(&format!("[redacted:{kind}]")),
                "{kind}: {redacted}"
            );
            assert!(
                !redacted.contains(secret),
                "{kind}: secret survived in {redacted}"
            );
            assert_eq!(
                text(near_miss),
                None,
                "{kind}: near miss {near_miss} redacted"
            );
        }
    }

    #[test]
    fn every_string_leaf_of_an_item_is_scanned_and_counted() {
        let mut item = json!({
            "kind": "tool",
            "text": "ran: curl -H 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz'",
            "tool": {"name": "bash", "input": {"command": "export GITHUB_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789"}},
            "attachments": [{"name": "AKIAIOSFODNN7EXAMPLE.txt"}],
            "seq": 7,
        });
        let counts = value(&mut item);
        assert_eq!(counts["bearer token"], 1);
        assert_eq!(counts["github token"], 1);
        assert_eq!(counts["aws access key"], 1);
        assert_eq!(item["seq"], 7);
        assert!(
            item["text"]
                .as_str()
                .unwrap()
                .contains("[redacted:bearer token]")
        );
        assert!(
            item["tool"]["input"]["command"]
                .as_str()
                .unwrap()
                .contains("[redacted:github token]")
        );
        assert!(
            item["attachments"][0]["name"]
                .as_str()
                .unwrap()
                .contains("[redacted:aws access key]")
        );
    }

    #[test]
    fn ordinary_transcript_text_is_untouched() {
        let mut item = json!({
            "text": "Commit 3f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39 fixed the scheduler; see https://github.com/acme/app/pull/14028",
        });
        assert!(value(&mut item).is_empty());
    }

    #[test]
    fn a_private_key_still_streaming_is_redacted_to_the_end_of_the_text() {
        let streaming =
            "Here it is:\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA";
        assert_eq!(
            text(streaming).as_deref(),
            Some("Here it is:\n[redacted:private key]")
        );
        let finished =
            "-----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----\nthen prose";
        assert_eq!(
            text(finished).as_deref(),
            Some("[redacted:private key]\nthen prose")
        );
    }

    #[test]
    fn expanded_provider_stripe_aws_and_pem_patterns_redact_secrets_only() {
        // Built with `concat!` so secret scanners (gitleaks) never flag synthetic test fixtures.
        let secrets: &[(&str, &str)] = &[
            ("api key", concat!("sk-", "ant-api03-1234567890abcdef")),
            (
                "api key",
                concat!("sk-", "ant-admin01-abcdefghijklmnopqrstuvwxyz"),
            ),
            (
                "stripe key",
                concat!("sk_", "live_", "4eC39HqLyjWDarjtT1zdp7dc"),
            ),
            (
                "stripe key",
                concat!("rk_", "live_", "51H7x2K9mNpQrStUvWxYz0123"),
            ),
            (
                "stripe key",
                concat!("sk_", "test_", "4eC39HqLyjWDarjtT1zdp7dc"),
            ),
            (
                "stripe key",
                concat!("rk_", "test_", "51H7x2K9mNpQrStUvWxYz0123"),
            ),
            ("aws access key", concat!("AKIA", "IOSFODNN7EXAMPLE")),
            ("aws access key", concat!("ASIA", "IOSFODNN7EXAMPLE")),
            (
                "aws secret key",
                concat!(
                    "aws_secret_access_key = ",
                    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
                ),
            ),
            (
                "aws secret key",
                concat!(
                    "export AWS_SECRET_ACCESS_KEY=",
                    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
                ),
            ),
            (
                "aws secret key",
                concat!(
                    r#"{"aws_secret_access_key": ""#,
                    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                    r#""}"#
                ),
            ),
            (
                "aws secret key",
                concat!(
                    "aws-secret-access-key: ",
                    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"
                ),
            ),
            (
                "private key",
                concat!(
                    "-----BEGIN ",
                    "PKCS8 PRIVATE KEY-----\nMIIE\n-----END ",
                    "PKCS8 PRIVATE KEY-----"
                ),
            ),
            (
                "private key",
                concat!(
                    "-----BEGIN ",
                    "ED25519 PRIVATE KEY-----\nMC4CAQAw\n-----END ",
                    "ED25519 PRIVATE KEY-----"
                ),
            ),
            (
                "private key",
                concat!(
                    "-----BEGIN ",
                    "PRIVATE KEY-----\nMIIE\n-----END ",
                    "PRIVATE KEY-----"
                ),
            ),
        ];

        for (kind, sample) in secrets {
            let redacted = text(sample).unwrap_or_else(|| panic!("{kind} not redacted: {sample}"));
            assert!(
                redacted.contains(&format!("[redacted:{kind}]")),
                "{kind}: got {redacted}"
            );
            assert!(
                !redacted.contains("EXAMPLEKEY")
                    && !redacted.contains("4eC39HqLyjWDarjtT1zdp7dc")
                    && !redacted.contains("51H7x2K9mNpQrStUvWxYz0123")
                    && !redacted.contains("1234567890abcdef")
                    && !redacted.contains("ASIAIOSFODNN7EXAMPLE")
                    && !redacted.contains("MC4CAQAw"),
                "{kind}: secret survived in {redacted}"
            );
        }

        // Normal prose, code, type annotations, publishable keys, and non-private PEM blocks stay untouched.
        for benign in [
            "sk-ant-short",
            "sk_live_short",
            "sk_test_helper_function_name",
            "pk_live_4eC39HqLyjWDarjtT1zdp7dc",
            "pk_test_4eC39HqLyjWDarjtT1zdp7dc",
            "ASIA12345678",
            "AKIA12345678",
            "let field = \"aws_secret_access_key\";",
            "struct Creds { aws_secret_access_key: Option<String> }",
            "aws_secret_access_key = short",
            "-----BEGIN PUBLIC KEY-----\nMIIBIjAN\n-----END PUBLIC KEY-----",
            "-----BEGIN X509 CERTIFICATE-----\nMIIE\n-----END X509 CERTIFICATE-----",
            "fn parse_stripe_webhook(event_id: &str) -> bool { !event_id.is_empty() }",
        ] {
            assert_eq!(
                text(benign),
                None,
                "benign text was unexpectedly redacted: {benign}"
            );
        }
    }
}
