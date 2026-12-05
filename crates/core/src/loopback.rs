//! The loopback half of a browser sign-in: a listener on 127.0.0.1 that
//! receives one OAuth authorization code at `CALLBACK`, checks its `state`,
//! and answers the browser. `what` names the sign-in in every message
//! ("ChatGPT sign-in").

use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

/// The path the authorization server redirects back to.
pub const CALLBACK: &str = "/auth/callback";

/// A non-blocking listener on `port`, or on any free port when it is 0.
pub fn listener(port: u16, what: &str) -> Result<TcpListener> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .map_err(|error| {
            if error.kind() == ErrorKind::AddrInUse {
                anyhow!("{what} needs loopback port {port}. Finish or cancel the other login using that port, then try again.")
            } else {
                anyhow!("Could not listen for the {what} callback: {error}")
            }
        })?;
    listener
        .set_nonblocking(true)
        .with_context(|| format!("Configure {what} callback listener"))?;
    TcpListener::from_std(listener).with_context(|| format!("Start {what} callback listener"))
}

/// The redirect URI a listener on `port` serves.
pub fn redirect(port: u16) -> String {
    format!("http://127.0.0.1:{port}{CALLBACK}")
}

/// Loopback listeners on one free port: 127.0.0.1, and ::1 as well where
/// this machine has it, so a redirect to `localhost` arrives whichever of
/// the two the browser tries.
pub struct Listener {
    v4: TcpListener,
    v6: Option<TcpListener>,
}

impl Listener {
    pub fn bind(what: &str) -> Result<Self> {
        let v4 = listener(0, what)?;
        let port = v4
            .local_addr()
            .with_context(|| format!("Read the {what} callback port"))?
            .port();
        let v6 = std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port))
            .ok()
            .and_then(|listener| {
                listener.set_nonblocking(true).ok()?;
                TcpListener::from_std(listener).ok()
            });
        Ok(Self { v4, v6 })
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.v4.local_addr()?.port())
    }

    async fn accept(&self) -> std::io::Result<TcpStream> {
        let (stream, _) = match &self.v6 {
            Some(v6) => tokio::select! {
                accepted = self.v4.accept() => accepted?,
                accepted = v6.accept() => accepted?,
            },
            None => self.v4.accept().await?,
        };
        Ok(stream)
    }

    /// Waits for the browser's redirect to `path` with `expected_state`.
    /// Requests that are not the callback are answered and ignored.
    pub async fn receive(&self, path: &str, expected_state: &str, what: &str) -> Result<Callback> {
        loop {
            let mut stream = self
                .accept()
                .await
                .with_context(|| format!("Accept {what} callback"))?;
            if let Some(callback) = answer(&mut stream, path, expected_state, what).await? {
                return Ok(callback);
            }
        }
    }
}

/// What the browser's redirect carried: the authorization code, and the
/// issuer that sent it when the server names one (RFC 9207).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callback {
    pub code: String,
    pub iss: Option<String>,
}

/// Waits for the browser's redirect with `expected_state` and returns its
/// authorization code. Requests that are not the callback are answered and
/// ignored.
pub async fn receive_code(
    listener: TcpListener,
    expected_state: &str,
    what: &str,
) -> Result<String> {
    Ok(receive_callback(listener, expected_state, what).await?.code)
}

/// `receive_code`, with the issuer the redirect named.
pub async fn receive_callback(
    listener: TcpListener,
    expected_state: &str,
    what: &str,
) -> Result<Callback> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .with_context(|| format!("Accept {what} callback"))?;
        if let Some(callback) = answer(&mut stream, CALLBACK, expected_state, what).await? {
            return Ok(callback);
        }
    }
}

/// Reads one request on `stream` and answers it: the callback, a refused
/// sign-in, or nothing worth keeping (`None`).
async fn answer(
    stream: &mut TcpStream,
    path: &str,
    expected_state: &str,
    what: &str,
) -> Result<Option<Callback>> {
    tokio::time::timeout(
        Duration::from_secs(2),
        read_callback(stream, path, expected_state, what),
    )
    .await
    .unwrap_or(Ok(None))
}

async fn read_callback(
    stream: &mut TcpStream,
    path: &str,
    expected_state: &str,
    what: &str,
) -> Result<Option<Callback>> {
    let mut request = Vec::new();
    let target = loop {
        let mut chunk = [0; 1024];
        let count = match stream.read(&mut chunk).await {
            Ok(count) => count,
            Err(_) => return Ok(None),
        };
        if count == 0 || request.len() + count > 16_384 {
            return Ok(None);
        }
        request.extend_from_slice(&chunk[..count]);
        if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            let text = String::from_utf8_lossy(&request);
            let mut parts = text.lines().next().unwrap_or_default().split_whitespace();
            if parts.next() != Some("GET") {
                return Ok(None);
            }
            break parts.next().unwrap_or_default().to_string();
        }
    };
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Ok(None);
    };
    let parameters = url.query_pairs().collect::<Vec<_>>();
    let values = |key: &str| {
        parameters
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.as_ref())
            .collect::<Vec<_>>()
    };
    let valid = url.path() == path && values("state") == [expected_state];
    let code = values("code");
    let iss = values("iss");
    let failed = !values("error").is_empty();
    let accepted = valid && (failed || (code.len() == 1 && !code[0].is_empty() && iss.len() <= 1));
    let (status, body) = if accepted && failed {
        (
            "200 OK",
            page(
                "Sign-in not approved",
                &format!("{what} was not approved. Return to River Pilot to try again."),
            ),
        )
    } else if accepted {
        (
            "200 OK",
            page(
                "Return to River Pilot",
                &format!("{what} received. River Pilot finishes signing in and shows the result."),
            ),
        )
    } else {
        (
            "400 Bad Request",
            page(
                "Sign-in didn't go through",
                "This address isn't the one River Pilot is waiting on. Return to the browser tab where you started signing in.",
            ),
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    if valid && failed {
        bail!("{what} was not approved. Try again.");
    }
    Ok(accepted.then(|| Callback {
        code: code[0].to_string(),
        iss: iss.first().map(|iss| (*iss).to_owned()),
    }))
}

/// The page the browser lands on: `heading` over `text`, with River Pilot's
/// mark, in the look of the hosted sign-in's own pages.
fn page(heading: &str, text: &str) -> String {
    const TEMPLATE: &str = include_str!("loopback_page.html");
    const MARK: &str =
        include_str!("../../../apps/desktop/src-tauri/icons/Pilot.icon/Assets/Mark.svg");
    TEMPLATE
        .replace("{{MARK}}", MARK.trim())
        .replace("{{TITLE}}", &format!("{} · River Pilot", escape(heading)))
        .replace("{{HEADING}}", &escape(heading))
        .replace("{{TEXT}}", &escape(text))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 32 random bytes, URL-safe: a PKCE verifier or a `state`.
pub fn random_secret() -> String {
    let mut bytes = [0; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The S256 PKCE challenge for `verifier`.
pub fn challenge(verifier: &str) -> String {
    use sha2::Digest;
    URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answer(target: &str) -> (Option<Callback>, String) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let request = format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let browser = tokio::spawn(async move {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            reply
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        let callback = read_callback(&mut stream, CALLBACK, "s", "Test sign-in")
            .await
            .ok()
            .flatten();
        drop(stream);
        (callback, browser.await.unwrap())
    }

    #[tokio::test]
    async fn the_browser_lands_on_a_page_saying_how_the_sign_in_went() {
        let (callback, reply) = answer("/auth/callback?code=c&state=s").await;
        assert_eq!(callback.unwrap().code, "c");
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(reply.contains("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(reply.contains("Content-Security-Policy: default-src 'none'"));
        // The page comes before the code is exchanged, so it never says the
        // sign-in worked: River Pilot shows that.
        assert!(reply.contains("<h1>Return to River Pilot</h1>"));
        assert!(reply.contains(
            "Test sign-in received. River Pilot finishes signing in and shows the result."
        ));
        assert!(!reply.contains("signed in<") && !reply.contains("complete"));
        assert!(reply.contains("<svg"));
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(head.contains(&format!("Content-Length: {}\r\n", body.len())));

        let (callback, reply) = answer("/auth/callback?error=access_denied&state=s").await;
        assert!(callback.is_none());
        assert!(reply.contains("<h1>Sign-in not approved</h1>"));

        let (callback, reply) = answer("/auth/callback?code=c&state=other").await;
        assert!(callback.is_none());
        assert!(reply.starts_with("HTTP/1.1 400 Bad Request\r\n"));
        assert!(reply.contains("<h1>Sign-in didn't go through</h1>"));
    }
}
