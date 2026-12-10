//! Whether a local server an agent announced is one this computer's browser
//! should open (`devServer.ts`): the agent ran here, and the address still
//! answers once the command that started it has ended.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use crate::app::Hub;

/// How long one connection attempt to the announced port may take.
const CONNECT: Duration = Duration::from_millis(300);

/// The loopback addresses `url` names, when it names only this computer:
/// `localhost` and its subdomains, `127.x.x.x`, or `[::1]`. Anything else,
/// or a URL that is not http(s), names none.
fn loopback(url: &str) -> Vec<SocketAddr> {
    let Ok(url) = tauri::Url::parse(url) else {
        return Vec::new();
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Vec::new();
    }
    let Some(port) = url.port_or_known_default() else {
        return Vec::new();
    };
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return Vec::new();
    };
    let ips: Vec<IpAddr> = if host == "localhost" || host.ends_with(".localhost") {
        vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]
    } else {
        // An address host: `127.0.0.1`, or `[::1]` as the URL writes it.
        match host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
        {
            Ok(ip) if ip.is_loopback() => vec![ip],
            _ => Vec::new(),
        }
    };
    ips.into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect()
}

/// Whether the window's daemon runs on this computer: not a client-only
/// window, and not a link carried over SSH or Iroh (`Link::state`'s
/// `transport`), whose loopback is another machine's.
fn daemon_here(state: &serde_json::Value) -> bool {
    !crate::hub::client_only() && state.get("transport").is_none()
}

/// Whether `url`, a loopback address an agent's command announced, is a
/// server running on this computer for an agent on this computer. The
/// command's shell kills what it left running when it ends, so a server that
/// did not outlive it answers nothing and is not opened.
#[tauri::command]
pub async fn dev_server_here(url: String, hub: tauri::State<'_, Hub>) -> Result<bool, String> {
    Ok(daemon_here(&hub.0.state()) && answers(&url).await)
}

/// Whether something accepts a connection at a loopback address `url` names.
async fn answers(url: &str) -> bool {
    for address in loopback(url) {
        if tokio::time::timeout(CONNECT, tokio::net::TcpStream::connect(address))
            .await
            .is_ok_and(|connected| connected.is_ok())
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_are_probed() {
        let v4 = |port| SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
        let v6 = |port| SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port);
        assert_eq!(loopback("http://localhost:5175/"), vec![v4(5175), v6(5175)]);
        assert_eq!(
            loopback("http://app.localhost:3000"),
            vec![v4(3000), v6(3000)]
        );
        assert_eq!(loopback("http://127.0.0.1"), vec![v4(80)]);
        assert_eq!(loopback("https://[::1]:8443/x"), vec![v6(8443)]);
        for elsewhere in [
            "http://localhost.example.com:5175/",
            "http://192.168.1.4:5175/",
            "http://0.0.0.0:8000/",
            "file:///etc/hosts",
            "not a url",
        ] {
            assert_eq!(loopback(elsewhere), Vec::new(), "{elsewhere}");
        }
    }

    #[test]
    fn a_daemon_reached_over_a_network_is_not_here() {
        assert!(daemon_here(&serde_json::json!({"state": "connected"})));
        assert!(!daemon_here(
            &serde_json::json!({"state": "connected", "transport": "ssh"})
        ));
        assert!(!daemon_here(
            &serde_json::json!({"state": "connected", "transport": "iroh"})
        ));
    }

    #[tokio::test]
    async fn a_listening_port_answers_and_a_closed_one_does_not() -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let url = format!("http://127.0.0.1:{port}/");
        assert!(answers(&url).await);
        drop(listener);
        assert!(!answers(&url).await);
        Ok(())
    }
}
