//! Unit tests for `iroh-hosts.toml`, `host_iroh_*` backend RPCs, unified
//! `phone_endpoint` lifecycle invariants (C4 fresh install, phone protocol
//! non-leakage, warm pool teardown), actor authorization (`Actor::User` only),
//! and `Link` automatic direct-SSH fallback.

use std::{
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use anyhow::{Result, bail};
use river_pilot_net::{
    Close, Endpoint, EndpointAddr, Options, SecretKey,
    settings::{Connections, Listen, Lookup, Relays},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

use crate::{
    action::Actor,
    app::{Core, Events, NoopPlatform},
    config::{Host, Hosts},
    iroh_hosts::{
        AllowedHost, DEFAULT_SSH_PORT, DialHost, HostReacher, IrohHosts, METHODS, RemoteAllowed,
    },
    link::{IrohProxy, Link, Side, Transport},
    phone_endpoint::{EndpointState, host_endpoint_status, open_ssh_stream, ssh_peer_path},
    session::{Request, handle_in},
    ssh_iroh::{ALPN as SSH_ALPN, AllowedHosts, SshLines, SshProtocol},
};

const WAIT: Duration = Duration::from_secs(15);

fn test_core(root: &Path) -> Result<Core> {
    let core = crate::projector_tests::core(root)?;
    crate::phones::own_core_for_test(&core);
    Ok(core)
}

fn spawn_supervised(core: Core) -> Supervised {
    let handle = tokio::spawn(crate::phones::supervise(core));
    crate::phones::track_test_task(handle.abort_handle());
    Supervised(handle)
}

struct Supervised(tokio::task::JoinHandle<()>);

impl Drop for Supervised {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[test]
fn iroh_hosts_round_trip_normalizes_and_removes_file_when_empty() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("iroh-hosts.toml");
    let hosts_path = dir.path().join("hosts.toml");
    let initial_hosts = Hosts {
        default_host: "vm-box".into(),
        hosts: vec![Host {
            name: "vm-box".into(),
            workspace: "/home/user".into(),
            command: Vec::new(),
            shared: false,
        }],
    };
    initial_hosts.save_to(&hosts_path)?;
    let hosts_bytes_before = fs_err::read(&hosts_path)?;

    let ep_a = SecretKey::generate().public().to_string();
    let ep_b = SecretKey::generate().public().to_string();
    let cfg = IrohHosts {
        ssh_port: 2222,
        allow: vec![AllowedHost {
            endpoint: ep_a.clone(),
            name: "  my\u{202E}laptop\t\n ".into(),
            added_at: "2026-12-02T10:00:00Z".into(),
        }],
        dial: vec![DialHost {
            host: "vm-box".into(),
            endpoint: ep_b.clone(),
            relays: vec![
                "https://relay.example.com".into(),
                "https://relay.example.com/".into(),
            ],
            addrs: vec!["127.0.0.1:4433".into(), "127.0.0.1:4433".into()],
            fallback_ssh: true,
        }],
    };
    cfg.save_to(&path)?;
    assert!(path.exists());

    // `hosts.toml` must remain byte-for-byte identical (rollback safe!).
    assert_eq!(fs_err::read(&hosts_path)?, hosts_bytes_before);
    assert_eq!(Hosts::load_from(&hosts_path)?, initial_hosts);

    let loaded = IrohHosts::load_from(&path)?;
    assert_eq!(loaded.ssh_port, 2222);
    assert_eq!(loaded.allow.len(), 1);
    assert_eq!(loaded.allow[0].endpoint, ep_a);
    assert_eq!(loaded.allow[0].name, "mylaptop");
    assert_eq!(loaded.dial.len(), 1);
    assert_eq!(loaded.dial[0].host, "vm-box");
    assert_eq!(loaded.dial[0].endpoint, ep_b);
    assert_eq!(loaded.dial[0].relays.len(), 1);
    assert_eq!(loaded.dial[0].addrs, vec!["127.0.0.1:4433"]);
    assert!(loaded.dial[0].fallback_ssh);

    // Clearing all entries and returning ssh_port to default deletes the file.
    IrohHosts::default().save_to(&path)?;
    assert!(
        !path.exists(),
        "empty iroh-hosts.toml must be removed on save"
    );
    assert_eq!(IrohHosts::load_from(&path)?, IrohHosts::default());
    Ok(())
}

#[test]
fn full_reset_removes_iroh_hosts_toml() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let root = home.join(".local/share/river-pilot");
    let settings = home.join(".config/river-pilot");
    fs_err::create_dir_all(&root)?;
    fs_err::create_dir_all(&settings)?;

    let iroh_path = settings.join(crate::iroh_hosts::FILE);
    IrohHosts {
        ssh_port: 2222,
        allow: vec![AllowedHost {
            endpoint: SecretKey::generate().public().to_string(),
            name: "laptop".into(),
            added_at: "2026-12-02T10:00:00Z".into(),
        }],
        dial: Vec::new(),
    }
    .save_to(&iroh_path)?;
    assert!(iroh_path.exists());
    let links_path = crate::iroh_hosts::links_path_beside(&iroh_path);
    let mut links = crate::iroh_hosts::IrohLinks::default();
    links.grant(
        SecretKey::generate().public(),
        "2026-12-02T10:00:00Z",
        "laptop-host",
    );
    links.save_to(&links_path)?;
    assert!(links_path.exists());

    let resolved = fs_err::canonicalize(&settings)?;
    crate::local_history::clear_settings_for_test(&resolved, &root, &home)?;
    assert!(
        !iroh_path.exists(),
        "full reset must remove iroh-hosts.toml"
    );
    assert!(
        !links_path.exists(),
        "full reset must remove iroh-links.toml"
    );
    Ok(())
}

#[test]
fn iroh_hosts_validation_rejects_invalid_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("iroh-hosts.toml");
    let valid_ep = SecretKey::generate().public().to_string();

    let bad_cases = [
        IrohHosts {
            ssh_port: 0,
            ..Default::default()
        },
        IrohHosts {
            allow: vec![AllowedHost {
                endpoint: "not-an-endpoint-id".into(),
                name: "x".into(),
                added_at: String::new(),
            }],
            ..Default::default()
        },
        IrohHosts {
            allow: vec![
                AllowedHost {
                    endpoint: valid_ep.clone(),
                    name: "a".into(),
                    added_at: String::new(),
                },
                AllowedHost {
                    endpoint: valid_ep.clone(),
                    name: "b".into(),
                    added_at: String::new(),
                },
            ],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "-oProxyCommand=bad".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: Vec::new(),
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "vm%h".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: Vec::new(),
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "vm;id".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: Vec::new(),
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: r"vm\box".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: Vec::new(),
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "vm-box".into(),
                endpoint: valid_ep.clone(),
                relays: vec!["http://insecure.example.com".into()],
                addrs: Vec::new(),
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "vm-box".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: vec!["0.0.0.0:4433".into()],
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![DialHost {
                host: "vm-box".into(),
                endpoint: valid_ep.clone(),
                relays: Vec::new(),
                addrs: vec!["127.0.0.1:0".into()],
                fallback_ssh: true,
            }],
            ..Default::default()
        },
        IrohHosts {
            dial: vec![
                DialHost {
                    host: "vm-box".into(),
                    endpoint: valid_ep.clone(),
                    relays: Vec::new(),
                    addrs: Vec::new(),
                    fallback_ssh: true,
                },
                DialHost {
                    host: "vm-box".into(),
                    endpoint: SecretKey::generate().public().to_string(),
                    relays: Vec::new(),
                    addrs: Vec::new(),
                    fallback_ssh: true,
                },
            ],
            ..Default::default()
        },
    ];
    for case in bad_cases {
        assert!(case.save_to(&path).is_err(), "must reject {case:?}");
        assert!(!path.exists(), "rejected save must write nothing");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_start_refuses_every_iroh_hosts_mutation_with_zero_disk_writes() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    let cfg_path = dir.path().join("config.toml");
    fs_err::write(&cfg_path, "not valid toml {{{")?;
    crate::config::degrade(&core, &cfg_path, &anyhow::anyhow!("broken settings"));
    assert!(crate::config::is_closed(&core));

    let iroh_path = dir.path().join("iroh-hosts.toml");
    let seed = IrohHosts {
        ssh_port: 2222,
        ..Default::default()
    };
    seed.save_to(&iroh_path)?;
    let before = fs_err::read(&iroh_path)?;

    let ep = SecretKey::generate().public().to_string();
    assert!(
        IrohHosts::update_at(&core, &iroh_path, |hosts| {
            hosts.allow.push(AllowedHost {
                endpoint: ep.clone(),
                name: "x".into(),
                added_at: String::new(),
            });
            Ok((true, ()))
        })
        .is_err()
    );
    assert_eq!(
        fs_err::read(&iroh_path)?,
        before,
        "closed-start update must write zero bytes"
    );

    // Every mutating RPC and probe must refuse when closed.
    for (method, params) in [
        ("host_iroh_allow", json!({"endpoint": ep})),
        ("host_iroh_disallow", json!({"endpoint": ep})),
        ("host_iroh_enable", json!({"host": "vm", "endpoint": ep})),
        ("host_iroh_disable", json!({"host": "vm"})),
        ("host_iroh_probe", json!({"endpoint": ep})),
        ("host_iroh_reach", json!({"host": "vm"})),
    ] {
        let err = handle_in(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("closed"),
            "{method} must refuse when closed: {err:#}"
        );
    }
    assert_eq!(host_endpoint_status().state, "off");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_host_iroh_rpc_refuses_peer_and_remote_control_actors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;
    for method in METHODS {
        for actor in [Actor::Peer("other-host".into()), Actor::RemoteControl] {
            let err = handle_in(
                &core,
                actor.clone(),
                Request::Backend {
                    method: (*method).into(),
                    params: json!({}),
                },
                None,
            )
            .await
            .unwrap_err();
            assert!(
                format!("{err:#}").contains("Only this computer's user"),
                "{method} with {actor:?} must be refused as User-only, got: {err:#}"
            );
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fresh_install_keeps_endpoint_off_and_ssh_allow_never_exposes_phone_alpn() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    let _sup = spawn_supervised(core.clone());

    // C4 fresh install: phones off, allow empty, dial empty -> endpoint stays Off,
    // no iroh.key created.
    crate::phones::configure(&core);
    assert_eq!(host_endpoint_status().state, "off");
    assert_eq!(crate::phone_endpoint::state(), EndpointState::Off);
    assert!(!crate::iroh_key::path(dir.path()).exists());
    let phone_status = crate::phones::status(&core)?;
    assert_eq!(phone_status["endpoint"]["state"], "off");

    // Loopback-only connections.toml with phones = false so no external network
    // is ever touched and phones remain off.
    let connections = Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port: 0,
        port_mapping: Some(false),
    };
    core.state.config.lock().connections = Some(connections);

    // Allow a client computer via RPC -> starts endpoint serving river-pilot/ssh/1 ONLY.
    let client = Endpoint::bind(Options::new(
        Connections {
            phones: false,
            relays: Relays::None,
            lookup: Some(Lookup::None),
            listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
            port: 0,
            port_mapping: Some(false),
        },
        SecretKey::generate(),
    ))
    .await?;

    let allowed = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_allow".into(),
            params: json!({ "endpoint": client.id().to_string(), "name": "macbook" }),
        },
        None,
    )
    .await?;
    assert_eq!(allowed["endpoint"]["state"], "ready");
    let server_id: river_pilot_net::EndpointId =
        allowed["endpoint"]["id"].as_str().unwrap().parse()?;
    let server_port = allowed["endpoint"]["port"].as_u64().unwrap() as u16;
    let server_addr = EndpointAddr::new(server_id)
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, server_port)));

    // `phones::status` MUST still report endpoint Off and pairing unavailable!
    let phone_status = crate::phones::status(&core)?;
    assert_eq!(
        phone_status["endpoint"]["state"], "off",
        "phones::status must stay Off while phones == false"
    );
    assert!(crate::phone_endpoint::ready_for_pairing().is_none());

    // Dialing `river-pilot/phone/1` MUST be refused because PhoneProtocol is NOT registered!
    assert!(
        timeout(
            WAIT,
            client.connect(server_addr.clone(), river_pilot_relay_protocol::phone::ALPN)
        )
        .await?
        .is_err(),
        "river-pilot/phone/1 must not be registered when phones == false"
    );

    // Dialing `river-pilot/ssh/1` from the allowed computer succeeds!
    let ssh_conn = timeout(WAIT, client.connect(server_addr, SSH_ALPN)).await??;
    let deadline = tokio::time::Instant::now() + WAIT;
    while crate::ssh_iroh::lines().live_count(&client.id()) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "river-pilot/ssh/1 connection was never registered in SshLines"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ssh_conn.close_reason().is_none());

    // Disallow removes the peer and stops the endpoint back to Off.
    let disallowed = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_disallow".into(),
            params: json!({ "endpoint": client.id().to_string() }),
        },
        None,
    )
    .await?;
    assert_eq!(disallowed["removed"], true);
    let closed_err = timeout(WAIT, ssh_conn.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&closed_err),
        Some(river_pilot_net::CloseCode::REVOKED)
    );

    // Wait until endpoint settles back to Off.
    let deadline = tokio::time::Instant::now() + WAIT;
    while host_endpoint_status().state != "off" {
        assert!(
            tokio::time::Instant::now() < deadline,
            "endpoint never returned to Off: {:?}",
            host_endpoint_status()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn endpoint_shut_drops_pooled_outbound_connections_and_frees_port_on_restart() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;

    // Pick a dedicated UDP port for the daemon endpoint so we can verify it
    // releases cleanly on shutdown.
    let probe_udp = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let daemon_port = probe_udp.local_addr()?.port();
    drop(probe_udp);

    core.state.config.lock().connections = Some(Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port: daemon_port,
        port_mapping: Some(false),
    });
    let _sup = spawn_supervised(core.clone());

    // Start a mock remote SSH server emitting an SSH-2.0 banner.
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            tokio::spawn(async move {
                let _ = stream.write_all(b"SSH-2.0-OpenSSH_Test\r\n").await;
                let mut buf = [0u8; 64];
                while let Ok(n @ 1..) = stream.read(&mut buf).await {
                    if stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    // Enable outbound dial route to our mock remote endpoint.
    let allowed = Arc::new(AllowedHosts::new(
        std::collections::HashSet::new(),
        tcp_port,
    ));
    let lines = Arc::new(SshLines::default());
    let remote = Endpoint::bind(
        Options::new(
            Connections {
                phones: false,
                relays: Relays::None,
                lookup: Some(Lookup::None),
                listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
                port: 0,
                port_mapping: Some(false),
            },
            SecretKey::generate(),
        )
        .protocol(SshProtocol::new(allowed.clone(), lines)),
    )
    .await?;
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));

    let enabled = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_enable".into(),
            params: json!({
                "host": "peer-box",
                "endpoint": remote.id().to_string(),
                "addrs": [remote_addr.to_string()],
            }),
        },
        None,
    )
    .await?;
    assert_eq!(enabled["endpoint"]["state"], "ready");
    let daemon_ep_id: river_pilot_net::EndpointId =
        enabled["endpoint"]["id"].as_str().unwrap().parse()?;
    allowed.insert(daemon_ep_id);

    // Open a warm pooled stream, send client SSH banner to materialize the QUIC
    // stream on the wire, and read the server's SSH banner.
    let mut stream = open_ssh_stream(remote.id(), &[], &[remote_addr]).await?;
    stream
        .send
        .write_all(b"SSH-2.0-River_Pilot_Test\r\n")
        .await?;
    let banner = crate::iroh_hosts::read_ssh_banner(&mut stream.recv).await?;
    assert_eq!(banner, "SSH-2.0-OpenSSH_Test");
    let _ = stream.send.finish();
    drop(stream);

    // Verify the live path is recorded in the warm pool.
    let peer_path = ssh_peer_path(remote.id()).expect("warm peer path recorded");
    assert_eq!(peer_path.path, "direct");

    // Disable the route -> endpoint shuts down and MUST drop all pooled
    // connections before `endpoint.shut()` so `daemon_port` is free at once.
    handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_disable".into(),
            params: json!({ "host": "peer-box" }),
        },
        None,
    )
    .await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    while host_endpoint_status().state != "off" {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let free = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, daemon_port));
    assert!(
        free.is_ok(),
        "daemon UDP port {daemon_port} leaked after shutdown with warm pool: {free:?}"
    );
    drop(free);
    tcp_task.abort();
    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn host_iroh_reach_leaves_config_untouched_when_probe_fails() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port: 0,
        port_mapping: Some(false),
    });
    let _sup = spawn_supervised(core.clone());

    // Remote endpoint that serves `river-pilot/ssh/1` pointing at a closed TCP port
    // so the QUIC handshake succeeds or banner read fails immediately.
    let closed_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await?
        .local_addr()?
        .port();
    let remote_allowed = Arc::new(AllowedHosts::new(
        std::collections::HashSet::new(),
        closed_port,
    ));
    let remote = Endpoint::bind(
        Options::new(
            Connections {
                phones: false,
                relays: Relays::None,
                lookup: Some(Lookup::None),
                listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
                port: 0,
                port_mapping: Some(false),
            },
            SecretKey::generate(),
        )
        .protocol(SshProtocol::new(remote_allowed.clone(), Arc::default())),
    )
    .await?;
    let remote_id = remote.id();
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));

    struct FakeReacher {
        remote_allowed: Arc<AllowedHosts>,
        remote_id: river_pilot_net::EndpointId,
        remote_addr: SocketAddr,
    }
    impl HostReacher for FakeReacher {
        fn allow_on_remote(
            &self,
            _host: &str,
            my_endpoint: &str,
            _my_name: &str,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<RemoteAllowed>> + Send>> {
            let allowed = self.remote_allowed.clone();
            let my_id = my_endpoint.parse::<river_pilot_net::EndpointId>();
            let remote_id = self.remote_id;
            let remote_addr = self.remote_addr;
            Box::pin(async move {
                let Ok(my_id) = my_id else {
                    bail!("bad id");
                };
                allowed.insert(my_id);
                Ok(RemoteAllowed {
                    endpoint: remote_id,
                    relays: Vec::new(),
                    addrs: vec![remote_addr],
                    ssh_port: DEFAULT_SSH_PORT,
                })
            })
        }
    }
    crate::iroh_hosts::register_reacher(
        &core,
        Arc::new(FakeReacher {
            remote_allowed,
            remote_id,
            remote_addr,
        }),
    );

    let err = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_reach".into(),
            params: json!({ "host": "vm-test" }),
        },
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("existing SSH link left untouched"),
        "expected probe failure diagnostic: {err:#}"
    );
    assert!(
        !crate::iroh_hosts::file().exists(),
        "failed probe must not create or mutate iroh-hosts.toml"
    );

    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn host_iroh_reach_leaves_config_and_pool_clean_when_ssh_verification_fails() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    let _sup = spawn_supervised(core.clone());

    // Local TCP listener serving a valid SSH-2.0 banner so Step 3a (banner
    // probe) succeeds while Step 3b (full SSH auth verification) fails —
    // matching a Tailscale SSH host whose loopback sshd sends a banner and
    // rejects auth.
    let banner_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let banner_port = banner_listener.local_addr()?.port();
    let banner_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = banner_listener.accept().await {
            tokio::spawn(async move {
                let _ = stream
                    .write_all(b"SSH-2.0-OpenSSH_9.6p1 Ubuntu-test\r\n")
                    .await;
                let _ = stream.shutdown().await;
                let mut drain = [0u8; 256];
                while matches!(stream.read(&mut drain).await, Ok(n) if n > 0) {}
            });
        }
    });

    let remote_allowed = Arc::new(AllowedHosts::new(
        std::collections::HashSet::new(),
        banner_port,
    ));
    let remote = Endpoint::bind(
        Options::new(
            Connections {
                phones: false,
                relays: Relays::None,
                lookup: Some(Lookup::None),
                listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
                port: 0,
                port_mapping: Some(false),
            },
            SecretKey::generate(),
        )
        .protocol(SshProtocol::new(remote_allowed.clone(), Arc::default())),
    )
    .await?;
    let remote_id = remote.id();
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));

    struct RejectingSshReacher {
        remote_allowed: Arc<AllowedHosts>,
        remote_id: river_pilot_net::EndpointId,
        remote_addr: SocketAddr,
        ssh_port: u16,
        saw_pending_route: Arc<std::sync::atomic::AtomicBool>,
    }
    impl HostReacher for RejectingSshReacher {
        fn allow_on_remote(
            &self,
            _host: &str,
            my_endpoint: &str,
            _my_name: &str,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<RemoteAllowed>> + Send>> {
            let allowed = self.remote_allowed.clone();
            let my_id = my_endpoint.parse::<river_pilot_net::EndpointId>();
            let remote_id = self.remote_id;
            let remote_addr = self.remote_addr;
            let ssh_port = self.ssh_port;
            Box::pin(async move {
                let Ok(my_id) = my_id else {
                    bail!("bad id");
                };
                allowed.insert(my_id);
                Ok(RemoteAllowed {
                    endpoint: remote_id,
                    relays: Vec::new(),
                    addrs: vec![remote_addr],
                    ssh_port,
                })
            })
        }

        fn verify_ssh_over_iroh(
            &self,
            host: &str,
            endpoint: &str,
            _control_socket: Option<&Path>,
            banner: &str,
            remote_ssh_port: u16,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
            let host = host.to_owned();
            let endpoint = endpoint.to_owned();
            let banner = banner.to_owned();
            let saw_pending = self.saw_pending_route.clone();
            let remote_id = self.remote_id;
            Box::pin(async move {
                let parsed = endpoint.parse::<river_pilot_net::EndpointId>()?;
                assert_eq!(parsed, remote_id);
                assert_eq!(banner, "SSH-2.0-OpenSSH_9.6p1 Ubuntu-test");
                // Pending reach route MUST be active during verification and
                // strictly scoped to (host, endpoint).
                let found = crate::iroh_hosts::pending_reach_for(&host, parsed);
                assert!(found.is_some(), "pending reach route must be active");
                assert!(
                    crate::iroh_hosts::pending_reach_for("wrong-host", parsed).is_none(),
                    "pending reach route must not match another host"
                );
                saw_pending.store(true, Ordering::SeqCst);
                // Open an unpooled stream (matching `serve_iroh_proxy` for
                // pending reaches) so verification never pollutes
                // `ActiveEndpoint::pool` or races config-reload eviction.
                let (relays, addrs) = found.unwrap();
                let stream =
                    crate::phone_endpoint::open_ssh_stream_unpooled(parsed, &relays, &addrs)
                        .await?;
                drop(stream);
                assert!(
                    ssh_peer_path(parsed).is_none(),
                    "unpooled verification must never insert into ActiveEndpoint::pool"
                );
                bail!(
                    "Iroh reached {host}'s local SSH server (127.0.0.1:{remote_ssh_port}, {banner}), but SSH authentication failed (Permission denied (publickey).). Existing SSH link left untouched."
                );
            })
        }
    }

    let saw_pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::iroh_hosts::register_reacher(
        &core,
        Arc::new(RejectingSshReacher {
            remote_allowed: remote_allowed.clone(),
            remote_id,
            remote_addr,
            ssh_port: banner_port,
            saw_pending_route: saw_pending.clone(),
        }),
    );

    let err = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_reach".into(),
            params: json!({ "host": "vm-tailscale" }),
        },
        None,
    )
    .await
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        saw_pending.load(Ordering::SeqCst),
        "verify_ssh_over_iroh was not reached; host_iroh_reach returned: {msg}"
    );
    assert!(
        msg.contains("Permission denied")
            && msg
                .to_ascii_lowercase()
                .contains("existing ssh link left untouched"),
        "expected actionable SSH auth refusal diagnostic: {msg}"
    );
    assert!(
        !crate::iroh_hosts::file().exists(),
        "failed SSH verification must not create or mutate iroh-hosts.toml"
    );
    assert!(
        crate::iroh_hosts::pending_reach_for("vm-tailscale", remote_id).is_none(),
        "pending reach route must be removed after failure"
    );
    assert!(
        ssh_peer_path(remote_id).is_none(),
        "unconfigured peer must not remain in ActiveEndpoint::pool after verification fails"
    );

    // Cancelling/dropping `host_iroh_reach` mid-verification must ALSO clean up
    // `PENDING_REACHES` and leave `ActiveEndpoint::pool` clean.
    struct HangingSshReacher {
        remote_allowed: Arc<AllowedHosts>,
        remote_id: river_pilot_net::EndpointId,
        remote_addr: SocketAddr,
        ssh_port: u16,
        entered: Arc<tokio::sync::Notify>,
    }
    impl HostReacher for HangingSshReacher {
        fn allow_on_remote(
            &self,
            _host: &str,
            my_endpoint: &str,
            _my_name: &str,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<RemoteAllowed>> + Send>> {
            let allowed = self.remote_allowed.clone();
            let my_id = my_endpoint.parse::<river_pilot_net::EndpointId>();
            let remote_id = self.remote_id;
            let remote_addr = self.remote_addr;
            let ssh_port = self.ssh_port;
            Box::pin(async move {
                let Ok(my_id) = my_id else {
                    bail!("bad id");
                };
                allowed.insert(my_id);
                Ok(RemoteAllowed {
                    endpoint: remote_id,
                    relays: Vec::new(),
                    addrs: vec![remote_addr],
                    ssh_port,
                })
            })
        }

        fn verify_ssh_over_iroh(
            &self,
            _host: &str,
            _endpoint: &str,
            _control_socket: Option<&Path>,
            _banner: &str,
            _remote_ssh_port: u16,
        ) -> Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>> {
            let entered = self.entered.clone();
            Box::pin(async move {
                entered.notify_one();
                std::future::pending::<Result<()>>().await
            })
        }
    }
    let entered = Arc::new(tokio::sync::Notify::new());
    crate::iroh_hosts::register_reacher(
        &core,
        Arc::new(HangingSshReacher {
            remote_allowed,
            remote_id,
            remote_addr,
            ssh_port: banner_port,
            entered: entered.clone(),
        }),
    );
    let reach_core = core.clone();
    let (early_err_tx, early_err_rx) = tokio::sync::oneshot::channel::<String>();
    let cancel_task = tokio::spawn(async move {
        let res = handle_in(
            &reach_core,
            Actor::User,
            Request::Backend {
                method: "host_iroh_reach".into(),
                params: json!({ "host": "vm-cancelled" }),
            },
            None,
        )
        .await;
        if let Err(error) = res {
            let _ = early_err_tx.send(format!("{error:#}"));
        }
    });
    tokio::select! {
        res = timeout(WAIT, entered.notified()) => {
            res?;
        }
        Ok(err) = early_err_rx => {
            bail!("host_iroh_reach failed before verify_ssh_over_iroh: {err}");
        }
    }
    assert!(
        crate::iroh_hosts::pending_reach_for("vm-cancelled", remote_id).is_some(),
        "pending reach must be registered while verify_ssh_over_iroh is in flight"
    );
    cancel_task.abort();
    let _ = cancel_task.await;
    assert!(
        crate::iroh_hosts::pending_reach_for("vm-cancelled", remote_id).is_none(),
        "cancelling host_iroh_reach must drop its PendingReachGuard cleanly"
    );
    assert!(ssh_peer_path(remote_id).is_none());
    assert!(!crate::iroh_hosts::file().exists());

    banner_task.abort();
    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_daemon_disables_outbound_iroh_dial() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().shared_daemon.enabled = true;
    let ep = SecretKey::generate().public().to_string();

    for (method, params) in [
        ("host_iroh_enable", json!({"host": "vm", "endpoint": ep})),
        ("host_iroh_reach", json!({"host": "vm"})),
        ("host_iroh_probe", json!({"endpoint": ep})),
    ] {
        let err = handle_in(
            &core,
            Actor::User,
            Request::Backend {
                method: method.into(),
                params,
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("shared mode"),
            "{method} must be refused in shared mode: {err:#}"
        );
    }

    // Even if iroh-hosts.toml already has a [[dial]] entry, shared_daemon must
    // NOT start the endpoint for outbound dialing.
    IrohHosts {
        ssh_port: DEFAULT_SSH_PORT,
        allow: Vec::new(),
        dial: vec![DialHost {
            host: "vm".into(),
            endpoint: ep,
            relays: Vec::new(),
            addrs: Vec::new(),
            fallback_ssh: true,
        }],
    }
    .save_to(&crate::iroh_hosts::file())?;
    let _sup = spawn_supervised(core.clone());
    crate::phones::configure(&core);
    assert_eq!(host_endpoint_status().state, "off");
    Ok(())
}

/// Writes an executable fake `ssh` script that fails before `RIVER_PILOT_READY`
/// whenever `-o ProxyCommand=...` is passed, and runs a minimal River Pilot link
/// hello responder when invoked directly without `ProxyCommand`. Logs every
/// invocation (`iroh` or `direct`) into `log_file`.
fn write_fallback_fake_ssh(dir: &Path, log_file: &Path) -> Result<PathBuf> {
    let script = dir.join("fake-ssh");
    let body = format!(
        r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  echo "iroh" >> '{log}'
  echo "iroh-proxy: simulated peer disallowed" >&2
  exit 255
fi
echo "direct" >> '{log}'
printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{{"hello":{{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role"
while IFS= read -r req; do
  case "$req" in
    *'"ping":'*)
      seq=$(printf '%s' "$req" | sed -n 's/.*"ping":{{"seq":\([0-9]*\)}}.*/\1/p')
      if [ -n "$seq" ]; then
        printf '{{"pong":{{"seq":%s}}}}\n' "$seq"
      fi
      ;;
  esac
done
"#,
        log = log_file.display(),
    );
    fs_err::write(&script, body)?;
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

struct NoopEvents;
impl Events for NoopEvents {
    fn emit(&self, _event: &str, _payload: Value) -> Result<()> {
        Ok(())
    }
}

fn test_side() -> Side {
    Side {
        host: "local-host".into(),
        name: "local-box".into(),
        capabilities: vec!["hosts".into()],
        events: Arc::new(NoopEvents),
        platform: Arc::new(NoopPlatform),
        handler: None,
        broadcast: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn link_falls_back_to_direct_ssh_when_iroh_fails_before_ready_and_retries_iroh_on_reconnect()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let log_file = dir.path().join("calls.log");
    let fake_ssh = write_fallback_fake_ssh(dir.path(), &log_file)?;
    let ep = SecretKey::generate().public().to_string();

    let link = Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: fake_ssh.into_os_string(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: ep,
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
            native: false,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    );

    // Must connect via automatic direct SSH fallback within seconds!
    let deadline = tokio::time::Instant::now() + WAIT;
    while !link.connected() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "link never fell back to direct SSH: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state = link.state();
    assert_eq!(state["state"], "connected");
    assert_eq!(state["transport"], "ssh_fallback");
    assert!(
        state["irohError"].as_str().is_some(),
        "expected irohError in fallback state: {state}"
    );

    let log_before = fs_err::read_to_string(&log_file)?;
    assert!(log_before.lines().any(|l| l == "iroh"), "{log_before}");
    assert!(log_before.lines().any(|l| l == "direct"), "{log_before}");
    let iroh_count_before = log_before.lines().filter(|l| *l == "iroh").count();

    // `reconnect_now()` must retry Iroh first (to heal back to Iroh!).
    link.reconnect_now();
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let now = fs_err::read_to_string(&log_file).unwrap_or_default();
        if now.lines().filter(|l| *l == "iroh").count() > iroh_count_before {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reconnect_now never retried Iroh: {now}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    link.stop();
    link.ended().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn link_never_falls_back_to_direct_ssh_when_fallback_ssh_is_false() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log_file = dir.path().join("calls-no-fallback.log");
    let fake_ssh = write_fallback_fake_ssh(dir.path(), &log_file)?;
    let ep = SecretKey::generate().public().to_string();

    let link = Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: fake_ssh.into_os_string(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: ep,
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: false,
            }),
            native: false,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    );

    // Wait for at least 2 Iroh retry attempts.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let now = fs_err::read_to_string(&log_file).unwrap_or_default();
        if now.lines().filter(|l| *l == "iroh").count() >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected Iroh attempts: {now}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(!link.connected(), "must stay disconnected without fallback");
    let log = fs_err::read_to_string(&log_file)?;
    assert_eq!(
        log.lines().filter(|l| *l == "direct").count(),
        0,
        "fallback_ssh = false must never invoke direct SSH: {log}"
    );
    assert_eq!(link.state()["transport"], "iroh");

    link.stop();
    link.ended().await;
    Ok(())
}

#[test]
fn validate_ssh_banner_enforces_rfc_4253_printable_ascii_and_lf_bound() {
    use crate::iroh_hosts::validate_ssh_banner_bytes;

    assert_eq!(
        validate_ssh_banner_bytes(b"SSH-2.0-OpenSSH_9.6p1 Ubuntu-3\r\n").unwrap(),
        "SSH-2.0-OpenSSH_9.6p1 Ubuntu-3"
    );
    assert_eq!(
        validate_ssh_banner_bytes(b"SSH-2.0-Test\n").unwrap(),
        "SSH-2.0-Test"
    );
    // Missing LF terminator.
    assert!(validate_ssh_banner_bytes(b"SSH-2.0-NoNewline").is_err());
    // Over 256 bytes.
    let mut too_long = b"SSH-2.0-".to_vec();
    too_long.resize(260, b'A');
    too_long.push(b'\n');
    assert!(validate_ssh_banner_bytes(&too_long).is_err());
    // ANSI ESC sequence.
    assert!(validate_ssh_banner_bytes(b"SSH-2.0-OpenSSH\x1b[31m\r\n").is_err());
    // Embedded CR.
    assert!(validate_ssh_banner_bytes(b"SSH-2.0-OpenSSH\rfake\r\n").is_err());
    // Embedded NUL.
    assert!(validate_ssh_banner_bytes(b"SSH-2.0-OpenSSH\0\r\n").is_err());
    // Bidi override / non-ASCII.
    assert!(validate_ssh_banner_bytes("SSH-2.0-OpenSSH\u{202E}\r\n".as_bytes()).is_err());
    // Wrong prefix.
    assert!(validate_ssh_banner_bytes(b"HTTP/1.1 200 OK\r\n").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn hosts_rpc_and_host_iroh_rpcs_enforce_actor_and_shared_client_boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let core = crate::projector_tests::core(dir.path())?;

    let user_resp = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "hosts".into(),
            params: json!({}),
        },
        None,
    )
    .await?;
    assert!(
        user_resp.get("irohHosts").is_some(),
        "Actor::User must receive irohHosts: {user_resp}"
    );
    assert!(
        user_resp["self"]
            .as_object()
            .unwrap()
            .contains_key("irohEndpoint"),
        "Actor::User must receive self.irohEndpoint: {user_resp}"
    );

    // Under #628's strict Actor::Peer allowlist, `hosts` itself is refused for
    // both Actor::Peer and Actor::RemoteControl.
    for actor in [Actor::Peer("other-host".into()), Actor::RemoteControl] {
        let err = handle_in(
            &core,
            actor.clone(),
            Request::Backend {
                method: "hosts".into(),
                params: json!({}),
            },
            None,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("Only this computer's user"),
            "{actor:?} must be refused on `hosts`: {err:#}"
        );
    }

    // Isolated SHARED_CLIENT windows (`Actor::User`, `shared_client = true`)
    // must NOT see Iroh host-link config/endpoint on `hosts` and must be
    // refused on every `host_iroh_*` RPC.
    let shared_hosts = crate::session::handle_in_with_session_policy(
        &core,
        Actor::User,
        Request::Backend {
            method: "hosts".into(),
            params: json!({}),
        },
        None,
        crate::session::CallPolicy::default(),
        true,
    )
    .await?;
    assert!(
        shared_hosts.get("irohHosts").is_none(),
        "shared_client must not receive irohHosts: {shared_hosts}"
    );
    assert!(
        !shared_hosts["self"]
            .as_object()
            .unwrap()
            .contains_key("irohEndpoint"),
        "shared_client must not receive self.irohEndpoint: {shared_hosts}"
    );
    for method in METHODS {
        let err = crate::session::handle_in_with_session_policy(
            &core,
            Actor::User,
            Request::Backend {
                method: (*method).into(),
                params: json!({}),
            },
            None,
            crate::session::CallPolicy::default(),
            true,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("shared-daemon client"),
            "shared_client must be refused on {method}: {err:#}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn endpoint_restarts_cleanly_on_fixed_port_while_outbound_ssh_stream_is_live() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;

    let probe_udp = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let daemon_port = probe_udp.local_addr()?.port();
    drop(probe_udp);

    core.state.config.lock().connections = Some(Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port: daemon_port,
        port_mapping: Some(false),
    });
    let _sup = spawn_supervised(core.clone());

    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                while let Ok(n @ 1..) = stream.read(&mut buf).await {
                    if stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let remote_allowed = Arc::new(AllowedHosts::new(
        std::collections::HashSet::new(),
        tcp_port,
    ));
    let remote = Endpoint::bind(
        Options::new(
            Connections {
                phones: false,
                relays: Relays::None,
                lookup: Some(Lookup::None),
                listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
                port: 0,
                port_mapping: Some(false),
            },
            SecretKey::generate(),
        )
        .protocol(SshProtocol::new(remote_allowed.clone(), Arc::default())),
    )
    .await?;
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));

    let enabled = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_enable".into(),
            params: json!({
                "host": "peer-box",
                "endpoint": remote.id().to_string(),
                "addrs": [remote_addr.to_string()],
            }),
        },
        None,
    )
    .await?;
    assert_eq!(enabled["endpoint"]["state"], "ready");
    assert_eq!(enabled["endpoint"]["port"], daemon_port);
    let daemon_id: river_pilot_net::EndpointId =
        enabled["endpoint"]["id"].as_str().unwrap().parse()?;
    remote_allowed.insert(daemon_id);

    // Open a LIVE outbound stream and keep it held in a task mimicking
    // `serve_iroh_proxy` (waiting on the level-triggered shutdown signal).
    let mut stream = open_ssh_stream(remote.id(), &[], &[remote_addr]).await?;
    stream.send.write_all(b"ping").await?;
    let mut got = [0u8; 4];
    timeout(WAIT, stream.recv.read_exact(&mut got)).await??;
    assert_eq!(&got, b"ping");

    let holder = tokio::spawn(async move {
        let mut shutdown = stream.shutdown.clone();
        shutdown.wait().await;
        drop(stream);
    });

    // Trigger an endpoint restart on the EXACT SAME fixed UDP port by turning
    // `ssh_inbound` from false -> true (`host_iroh_allow`).
    let other_ep = SecretKey::generate().public().to_string();
    let restarted = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_allow".into(),
            params: json!({ "endpoint": other_ep, "name": "laptop" }),
        },
        None,
    )
    .await?;
    timeout(WAIT, holder).await??;
    assert_eq!(
        restarted["endpoint"]["state"], "ready",
        "fixed-port restart while outbound stream was live must not EADDRINUSE: {restarted}"
    );
    assert_eq!(restarted["endpoint"]["port"], daemon_port);

    tcp_task.abort();
    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_allowed_from_disk_revokes_removed_peer_and_failed_save_preserves_memory() -> Result<()>
{
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port: 0,
        port_mapping: Some(false),
    });
    let _sup = spawn_supervised(core.clone());

    let client = Endpoint::bind(Options::new(
        Connections {
            phones: false,
            relays: Relays::None,
            lookup: Some(Lookup::None),
            listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
            port: 0,
            port_mapping: Some(false),
        },
        SecretKey::generate(),
    ))
    .await?;
    let second_ep = SecretKey::generate().public();

    // Allow BOTH client and second_ep so removing client leaves the endpoint
    // running and proves `sync_allowed_from_disk` itself revokes `client`.
    let allowed = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_allow".into(),
            params: json!({ "endpoint": client.id().to_string(), "name": "c1" }),
        },
        None,
    )
    .await?;
    handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_allow".into(),
            params: json!({ "endpoint": second_ep.to_string(), "name": "c2" }),
        },
        None,
    )
    .await?;
    let server_id: river_pilot_net::EndpointId =
        allowed["endpoint"]["id"].as_str().unwrap().parse()?;
    let server_port = allowed["endpoint"]["port"].as_u64().unwrap() as u16;
    let server_addr = EndpointAddr::new(server_id)
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, server_port)));

    let conn = timeout(WAIT, client.connect(server_addr, SSH_ALPN)).await??;
    let deadline = tokio::time::Instant::now() + WAIT;
    while crate::ssh_iroh::lines().live_count(&client.id()) == 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Externally edit `iroh-hosts.toml` removing `client` (keeping `second_ep`)
    // and call `sync_allowed_from_disk()` — must immediately revoke live `conn`!
    IrohHosts {
        ssh_port: DEFAULT_SSH_PORT,
        allow: vec![AllowedHost {
            endpoint: second_ep.to_string(),
            name: "c2".into(),
            added_at: String::new(),
        }],
        dial: Vec::new(),
    }
    .save_to(&crate::iroh_hosts::file())?;
    crate::iroh_hosts::sync_allowed_from_disk();
    let closed_err = timeout(WAIT, conn.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&closed_err),
        Some(river_pilot_net::CloseCode::REVOKED)
    );

    // Failed save (e.g. invalid entry injected in edit) must NOT mutate in-memory allowlist.
    assert!(crate::ssh_iroh::allowed().contains(&second_ep));
    let third_ep = SecretKey::generate().public();
    let save_err = IrohHosts::update_for(&core, |hosts| {
        hosts.allow.push(AllowedHost {
            endpoint: third_ep.to_string(),
            name: "c3".into(),
            added_at: String::new(),
        });
        hosts.ssh_port = 0; // triggers save_to validation failure
        Ok((true, ()))
    });
    assert!(save_err.is_err());
    assert!(
        !crate::ssh_iroh::allowed().contains(&third_ep),
        "failed disk save must never mutate in-memory AllowedHosts"
    );
    assert!(crate::ssh_iroh::allowed().contains(&second_ep));

    client.shut(Close::restarting()).await;
    Ok(())
}

/// Writes an executable fake `ssh` that fails Iroh attempts with a custom
/// stderr error message and logs every `iroh`/`direct` invocation.
fn write_custom_error_fake_ssh(
    dir: &Path,
    log_file: &Path,
    iroh_stderr: &str,
    direct_succeeds: bool,
) -> Result<PathBuf> {
    let script = dir.join("fake-ssh-custom");
    let direct_body = if direct_succeeds {
        r#"printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{"hello":{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}\n' "$role"
while IFS= read -r req; do :; done"#
    } else {
        r#"echo "ssh: connect to host peer-box port 22: Connection refused" >&2
exit 255"#
    };
    let body = format!(
        r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  echo "iroh" >> '{log}'
  printf '%s\n' '{err}' >&2
  exit 255
fi
echo "direct" >> '{log}'
{direct_body}
"#,
        log = log_file.display(),
        err = iroh_stderr.replace('\'', r"'\''"),
    );
    fs_err::write(&script, body)?;
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

#[tokio::test(flavor = "multi_thread")]
async fn link_falls_back_to_trusted_direct_ssh_and_holds_iroh_refused_on_host_key_or_auth_failure()
-> Result<()> {
    // Include a >5 KiB trailing verbose stderr case to verify `keep_stderr`
    // records auth/host-key errors before the 4 KiB stderr buffer truncates them.
    let verbose_host_key = format!(
        "Host key verification failed.\n{}",
        "debug3: verbose ssh diagnostic trailing noise line\n".repeat(120)
    );
    for (stderr_case, expected_tag, expected_detail) in [
        (
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\nWARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.",
            "host-key",
            "REMOTE HOST IDENTIFICATION HAS CHANGED",
        ),
        (
            "Permission denied (publickey).",
            "authentication",
            "Permission denied (publickey).",
        ),
        (
            "Load key \"/home/user/.ssh/other\": Permission denied\nHost key verification failed.",
            "host-key",
            "Host key verification failed.",
        ),
        (
            verbose_host_key.as_str(),
            "host-key",
            "Host key verification failed.",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let log_file = dir.path().join("calls.log");
        let fake_ssh = write_custom_error_fake_ssh(dir.path(), &log_file, stderr_case, true)?;
        let ep = SecretKey::generate().public().to_string();
        let link = Link::start(
            "peer-box".into(),
            Transport::Ssh {
                program: fake_ssh.into_os_string(),
                destination: "peer-box".into(),
                link: "river-pilot-daemon link".into(),
                attach: "river-pilot-daemon attach".into(),
                iroh_proxy: Some(IrohProxy {
                    endpoint: ep,
                    command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                    fallback_ssh: true,
                }),
                native: false,
            },
            test_side(),
            &tokio::runtime::Handle::current(),
        );

        // Must immediately fall back to the trusted direct SSH path rather than
        // looping on the refused Iroh path!
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let state = link.state();
            if state["state"] == "connected"
                && state["data"] == "up"
                && state["transport"] == "ssh_fallback"
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "host-key/auth refusal on Iroh must fall back to trusted direct SSH: {state}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let state = link.state();
        assert_eq!(state["transport"], "ssh_fallback", "{state}");
        let iroh_error = state["irohError"]
            .as_str()
            .expect("refused Iroh path must report clear irohError");
        assert!(
            iroh_error.contains(expected_tag) && iroh_error.contains(expected_detail),
            "expected {expected_tag:?} + {expected_detail:?} in irohError, got: {iroh_error:?}"
        );

        let log_before_heal = fs_err::read_to_string(&log_file)?;
        let iroh_before_heal = log_before_heal.lines().filter(|l| *l == "iroh").count();
        let direct_before_heal = log_before_heal.lines().filter(|l| *l == "direct").count();
        assert!(direct_before_heal >= 2, "{log_before_heal}");

        // Automatic endpoint-ready healing MUST NOT silently retry the
        // hard-refused Iroh path.
        link.heal_iroh_if_fallback();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let log_after_heal = fs_err::read_to_string(&log_file)?;
        assert_eq!(
            log_after_heal.lines().filter(|l| *l == "iroh").count(),
            iroh_before_heal,
            "automatic heal_iroh_if_fallback must not retry a hard-refused Iroh path: {log_after_heal}"
        );
        assert_eq!(link.state()["transport"], "ssh_fallback");

        // A direct-SSH drop while Iroh is hard-refused MUST reconnect on the
        // trusted direct path without retrying the refused Iroh path or losing
        // `irohError`.
        link.restart(crate::link::wire::Role::Control);
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let now = fs_err::read_to_string(&log_file).unwrap_or_default();
            if now.lines().filter(|l| *l == "direct").count() > direct_before_heal
                && link.connected()
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{now}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let log_after_drop = fs_err::read_to_string(&log_file)?;
        assert_eq!(
            log_after_drop.lines().filter(|l| *l == "iroh").count(),
            iroh_before_heal,
            "direct-SSH reconnect must keep the refused Iroh path refused: {log_after_drop}"
        );
        assert!(
            link.state()["irohError"]
                .as_str()
                .is_some_and(|e| e.contains(expected_detail)),
            "irohError must persist across direct-SSH reconnects: {}",
            link.state()
        );

        // Explicit user Reconnect (`reconnect_now`) clears the refusal and
        // retries Iroh (which fails again and cleanly re-enters fallback).
        link.reconnect_now();
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let now = fs_err::read_to_string(&log_file).unwrap_or_default();
            if now.lines().filter(|l| *l == "iroh").count() > iroh_before_heal && link.connected() {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{now}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(link.state()["transport"], "ssh_fallback");

        link.stop();
        link.ended().await;
    }

    // With `fallback_ssh: false`, a host-key/auth failure on Iroh stays on Iroh
    // and surfaces the exact refusal line in `state["error"]` (even past >5 KiB
    // of trailing verbose stderr).
    {
        let dir = tempfile::tempdir()?;
        let log_file = dir.path().join("no-fallback.log");
        let fake_ssh = write_custom_error_fake_ssh(dir.path(), &log_file, &verbose_host_key, true)?;
        let ep = SecretKey::generate().public().to_string();
        let link = Link::start(
            "peer-box".into(),
            Transport::Ssh {
                program: fake_ssh.into_os_string(),
                destination: "peer-box".into(),
                link: "river-pilot-daemon link".into(),
                attach: "river-pilot-daemon attach".into(),
                iroh_proxy: Some(IrohProxy {
                    endpoint: ep,
                    command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                    fallback_ssh: false,
                }),
                native: false,
            },
            test_side(),
            &tokio::runtime::Handle::current(),
        );

        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let state = link.state();
            if state["state"] == "reconnecting" && state["error"].as_str().is_some() {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{state}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let state = link.state();
        assert_eq!(state["transport"], "iroh", "{state}");
        assert!(
            state["error"]
                .as_str()
                .is_some_and(|e| e.contains("Host key verification failed.")),
            "expected preserved host-key refusal in link error: {state}"
        );
        let log = fs_err::read_to_string(&log_file)?;
        assert_eq!(log.lines().filter(|l| *l == "direct").count(), 0, "{log}");

        link.stop();
        link.ended().await;
    }

    // Cancelled `connect_with` (via `restart`) after printing `Permission denied`
    // must NEVER leak stale stderr into the replacement attempt's transient error
    // or falsely latch `iroh_refused` (so `heal_iroh_if_fallback` still heals).
    // Uses explicit phase marker files (never `wc -l` string comparison) so the
    // script is 100% race-free on Linux and BSD/macOS.
    {
        let dir = tempfile::tempdir()?;
        let marker = dir.path().join("first-printed");
        let phase2 = dir.path().join("phase2");
        let phase3 = dir.path().join("phase3");
        let script = dir.path().join("fake-ssh-cancel-stderr");
        let body = format!(
            r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  if [ ! -e '{phase2}' ]; then
    echo "Permission denied (publickey)." >&2
    : > '{marker}'
    sleep 30
    exit 255
  fi
  if [ ! -e '{phase3}' ]; then
    # Transient failure with zero stderr: must NOT inherit stale Permission denied.
    exit 255
  fi
fi
printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{{"hello":{{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role"
while IFS= read -r req; do :; done
"#,
            phase2 = phase2.display(),
            phase3 = phase3.display(),
            marker = marker.display(),
        );
        fs_err::write(&script, body)?;
        fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        let ep = SecretKey::generate().public().to_string();
        let link = Link::start(
            "peer-box".into(),
            Transport::Ssh {
                program: script.into_os_string(),
                destination: "peer-box".into(),
                link: "river-pilot-daemon link".into(),
                attach: "river-pilot-daemon attach".into(),
                iroh_proxy: Some(IrohProxy {
                    endpoint: ep,
                    command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                    fallback_ssh: true,
                }),
                native: false,
            },
            test_side(),
            &tokio::runtime::Handle::current(),
        );
        let deadline = tokio::time::Instant::now() + WAIT;
        while !marker.exists() {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Let keep_stderr buffer the line before advancing to phase 2 and
        // cancelling both in-flight attempts.
        tokio::time::sleep(Duration::from_millis(100)).await;
        fs_err::write(&phase2, "")?;
        link.restart(crate::link::wire::Role::Control);
        link.restart(crate::link::wire::Role::Data);
        // Replacement attempts fail transiently (no stderr) and enter ssh_fallback.
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let state = link.state();
            if state["state"] == "connected" && state["transport"] == "ssh_fallback" {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{state}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let fb_state = link.state();
        assert!(
            !fb_state["irohError"]
                .as_str()
                .unwrap_or_default()
                .contains("Permission denied"),
            "stale stderr from cancelled attempt must not leak into replacement attempt: {fb_state}"
        );
        // Because the replacement failure was transient (not refused), automatic
        // `heal_iroh_if_fallback` MUST heal back onto Iroh once Phase 3 succeeds!
        fs_err::write(&phase3, "")?;
        link.heal_iroh_if_fallback();
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let state = link.state();
            if state["state"] == "connected" && state["transport"] == "iroh" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "transient fallback must still heal back to Iroh: {state}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        link.stop();
        link.ended().await;
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_link_drains_stderr_after_stdout_eof_for_legacy_attach_fallback() -> Result<()> {
    // Regression: when stdout closes BEFORE stderr finishes flushing an older
    // daemon's `unrecognized subcommand` diagnostic, `connect_with` must drain
    // stderr with a bounded wait rather than aborting `keep_stderr` early so
    // the link transitions cleanly to legacy `attach` mode.
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("fake-legacy-ssh");
    let body = r#"#!/bin/sh
mode="link"
for arg in "$@"; do
  case "$arg" in
    -G) exit 1 ;;
    *attach*) mode="attach" ;;
  esac
done
if [ "$mode" = "link" ]; then
  exec 1>&-
  sleep 0.05
  echo "error: unrecognized subcommand 'link'" >&2
  exit 2
fi
printf '\nRIVER_PILOT_READY\n'
IFS= read -r _attach_line || exit 0
printf '{"event":"river-pilot-attached","payload":{"host":"legacy-1","name":"legacy-box","version":"0.1","capabilities":[]}}\n'
while IFS= read -r req; do :; done
"#;
    fs_err::write(&script, body)?;
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;

    let link = Link::start(
        "legacy-box".into(),
        Transport::Ssh {
            program: script.into_os_string(),
            destination: "legacy-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: None,
            native: false,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    );

    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if link.connected() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "direct link must drain stderr after stdout EOF and fall back to legacy attach: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(link.daemon_host(), "legacy-1");

    link.stop();
    link.ended().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn link_fallback_preserves_exponential_backoff_when_both_paths_fail() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log_file = dir.path().join("both-fail.log");
    let fake_ssh = write_custom_error_fake_ssh(
        dir.path(),
        &log_file,
        "iroh-proxy: remote endpoint unreachable",
        false,
    )?;
    let ep = SecretKey::generate().public().to_string();
    let link = Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: fake_ssh.into_os_string(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: ep,
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
            native: false,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    );

    // Let retries run for 2.2 seconds: with exponential backoff (0.5s, 1s, 2s)
    // across 2 halves, total attempts stay bounded, whereas resetting to
    // 500 ms every cycle would thrash much faster. Also verify both `iroh` and
    // `direct` were tried.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    link.stop();
    link.ended().await;

    let log = fs_err::read_to_string(&log_file)?;
    let total = log.lines().count();
    assert!(log.lines().any(|l| l == "iroh"), "{log}");
    assert!(log.lines().any(|l| l == "direct"), "{log}");
    assert!(
        total <= 10,
        "expected exponential backoff when both paths fail, got {total} attempts in 2.2s:\n{log}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn link_coordinates_fallback_across_control_and_data_halves() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let log_file = dir.path().join("split-lanes.log");
    let fake_ssh = dir.path().join("fake-ssh-split");
    // Fail Iroh ONLY for `data` role (or allow `control` to connect over Iroh
    // while `data` fails before `RIVER_PILOT_READY` with an Iroh error): the link
    // must coordinate BOTH halves onto direct SSH so control & data never
    // remain permanently split across different transports!
    let body = format!(
        r#"#!/bin/sh
has_proxy=0
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) has_proxy=1 ;;
    -G) exit 1 ;;
  esac
done
if [ "$has_proxy" = "1" ]; then
  # In real SSH, data's Iroh proxy fails before READY. Use POSIX noclobber
  # (`O_CREAT|O_EXCL` directly inside `/bin/sh`) rather than `mkdir`, because
  # uutils coreutils 0.8.0's non-recursive `mkdir` exits 0 on concurrent
  # `EEXIST` (uutils/coreutils#13970), letting both halves win `iroh-ok`.
  if (set -C; : > '{log}.first') 2>/dev/null; then
    echo "iroh-ok" >> '{log}'
  else
    echo "iroh-fail" >> '{log}'
    echo "iroh-proxy: peer reset" >&2
    exit 255
  fi
else
  echo "direct-ok" >> '{log}'
fi
printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{{"hello":{{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role"
while IFS= read -r req; do :; done
"#,
        log = log_file.display(),
    );
    fs_err::write(&fake_ssh, body)?;
    fs_err::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755))?;

    struct NotifyEvents(Arc<tokio::sync::Notify>);
    impl Events for NotifyEvents {
        fn emit(&self, event: &str, _payload: Value) -> Result<()> {
            if event == "river-pilot-attach" {
                self.0.notify_waiters();
            }
            Ok(())
        }
    }
    let state_notify = Arc::new(tokio::sync::Notify::new());
    let mut side = test_side();
    side.events = Arc::new(NotifyEvents(Arc::clone(&state_notify)));

    let ep = SecretKey::generate().public().to_string();
    let link = Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: fake_ssh.into_os_string(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: ep,
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
            native: false,
        },
        side,
        &tokio::runtime::Handle::current(),
    );

    // Wait until BOTH halves have connected over coordinated direct-SSH fallback.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let notified = state_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let state = link.state();
        let log = fs_err::read_to_string(&log_file).unwrap_or_default();
        if state["state"] == "connected"
            && state["data"] == "up"
            && state["transport"] == "ssh_fallback"
            && log.lines().filter(|l| *l == "direct-ok").count() >= 2
        {
            break;
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            let state = link.state();
            let log = fs_err::read_to_string(&log_file).unwrap_or_default();
            panic!(
                "control & data did not coordinate onto direct-SSH fallback: state={state}, log={log}"
            );
        }
    }

    let log = fs_err::read_to_string(&log_file)?;
    assert_eq!(
        log.lines().filter(|l| *l == "iroh-ok").count(),
        1,
        "exactly one half must win the initial Iroh attempt: {log}"
    );
    assert!(
        log.lines().any(|l| l == "iroh-fail"),
        "the other half must fail Iroh before READY to trigger coordinated fallback: {log}"
    );

    link.stop();
    link.ended().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_sync_allowed_from_disk_cannot_restore_a_disallowed_peer() -> Result<()> {
    let _guard = crate::phones::lock_for_test().await;
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;

    let peer = SecretKey::generate().public();
    let peer_str = peer.to_string();
    crate::iroh_hosts::backend(
        &core,
        "host_iroh_allow",
        &json!({ "endpoint": peer_str, "name": "work-laptop" }),
    )
    .await?;
    assert!(crate::ssh_iroh::allowed().contains(&peer));

    // Arrange for `sync_allowed_from_disk()` to pause right after reading the
    // on-disk file (which still contains `peer`) while a concurrent
    // `host_iroh_disallow` attempts to remove and revoke `peer`. Because
    // `IROH_HOSTS_SAVES` stays held across both load and apply, `disallow`
    // must serialize AFTER `sync_allowed_from_disk` completes and the stale
    // reload can never reinsert `peer`.
    let (loaded_tx, loaded_rx) = std::sync::mpsc::channel();
    let (disallow_started_tx, disallow_started_rx) = std::sync::mpsc::channel();
    *crate::iroh_hosts::SYNC_AFTER_LOAD_HOOK.lock() = Some(Box::new(move || {
        let _ = loaded_tx.send(());
        let _ = disallow_started_rx.recv_timeout(Duration::from_secs(5));
        // Hold the window open so any unserialized disallow would complete first.
        std::thread::sleep(Duration::from_millis(80));
    }));

    let sync_task = tokio::task::spawn_blocking(crate::iroh_hosts::sync_allowed_from_disk);
    loaded_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("sync_allowed_from_disk reached post-load hook");

    let core_for_disallow = core.clone();
    let peer_for_disallow = peer_str.clone();
    let disallow_task = tokio::spawn(async move {
        let _ = disallow_started_tx.send(());
        crate::iroh_hosts::backend(
            &core_for_disallow,
            "host_iroh_disallow",
            &json!({ "endpoint": peer_for_disallow }),
        )
        .await
    });

    let _ = sync_task.await?;
    let disallowed = disallow_task.await??;
    assert_eq!(disallowed["removed"], true);
    assert!(
        !crate::ssh_iroh::allowed().contains(&peer),
        "stale sync_allowed_from_disk must never restore a peer revoked by concurrent host_iroh_disallow"
    );
    let on_disk = IrohHosts::load()?;
    assert!(on_disk.allow.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn local_permission_denied_spawn_error_does_not_latch_iroh_refused() -> Result<()> {
    // Regression: an OS-level `Permission denied` (EACCES) error returned from
    // spawning `ssh` (zero SSH stderr!) must be treated as a transient failure
    // rather than latching `iroh_refused`, so `heal_iroh_if_fallback` heals
    // back onto Iroh once the executable permissions are restored.
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("fake-ssh-eacces");
    let body = r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    -G) exit 1 ;;
  esac
done
printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{"hello":{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}\n' "$role"
while IFS= read -r req; do :; done
"#;
    fs_err::write(&script, body)?;
    // Non-executable -> `spawn` fails locally with EACCES ("Permission denied").
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o644))?;

    let ep = SecretKey::generate().public().to_string();
    let link = Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: script.clone().into_os_string(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: ep,
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
            native: false,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    );

    // Wait for EACCES to push the link into direct-SSH fallback, verifying it
    // was NOT misclassified as an SSH auth/host-key refusal.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let state = link.state();
        if state["transport"] == "ssh_fallback"
            && let Some(iroh_error) = state["irohError"].as_str()
        {
            assert!(
                !iroh_error.starts_with("Iroh path refused"),
                "local EACCES must not be classified as an SSH refusal: {iroh_error}"
            );
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{state}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Restore executable bit: direct fallback connects first, and because
    // `iroh_refused` was NOT falsely latched from local EACCES, automatic
    // `heal_iroh_if_fallback()` heals cleanly back onto Iroh!
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if link.connected() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "{}", link.state());
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    link.heal_iroh_if_fallback();
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let state = link.state();
        if state["state"] == "connected" && state["transport"] == "iroh" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "local EACCES must not falsely latch iroh_refused and block auto-heal: {state}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    link.stop();
    link.ended().await;
    Ok(())
}

/// An ssh that logs `iroh` (with a `ProxyCommand`) or `direct` to
/// `log_file` and then serves the link as a daemon's bridge would.
fn write_link_fake_ssh(dir: &Path, log_file: &Path) -> Result<PathBuf> {
    let script = dir.join("fake-link-ssh");
    let body = format!(
        r#"#!/bin/sh
how=direct
for arg in "$@"; do
  case "$arg" in
    ProxyCommand=*) how=iroh ;;
    -G) exit 1 ;;
  esac
done
echo "$how" >> '{log}'
printf '\nRIVER_PILOT_READY\n'
IFS= read -r line || exit 0
case "$line" in
  *'"role":"data"'*) role="data" ;;
  *) role="control" ;;
esac
printf '{{"hello":{{"role":"%s","client":"c","protocol":1,"host":"peer-1","name":"peer-box","version":"test","instance":"inst-1","capabilities":["hosts"],"link_level":2,"shared":false}}}}\n' "$role"
while IFS= read -r req; do
  case "$req" in
    *'"ping":'*)
      seq=$(printf '%s' "$req" | sed -n 's/.*"ping":{{"seq":\([0-9]*\)}}.*/\1/p')
      if [ -n "$seq" ]; then
        printf '{{"pong":{{"seq":%s}}}}\n' "$seq"
      fi
      ;;
  esac
done
"#,
        log = log_file.display(),
    );
    fs_err::write(&script, body)?;
    fs_err::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

fn loopback_only(port: u16) -> Connections {
    Connections {
        phones: false,
        relays: Relays::None,
        lookup: Some(Lookup::None),
        listen: Listen::Addresses(vec![Ipv4Addr::LOCALHOST.into()]),
        port,
        port_mapping: Some(false),
    }
}

/// Routes `host` to `endpoint` (at `addrs`) with `host_iroh_enable`, which
/// starts this daemon's endpoint, and returns the endpoint's id.
async fn route(
    core: &Core,
    host: &str,
    endpoint: river_pilot_net::EndpointId,
    addrs: &[SocketAddr],
) -> Result<river_pilot_net::EndpointId> {
    let addrs: Vec<String> = addrs.iter().map(ToString::to_string).collect();
    let enabled = handle_in(
        core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_enable".into(),
            params: json!({ "host": host, "endpoint": endpoint.to_string(), "addrs": addrs }),
        },
        None,
    )
    .await?;
    assert_eq!(enabled["endpoint"]["state"], "ready", "{enabled}");
    Ok(enabled["endpoint"]["id"].as_str().unwrap().parse()?)
}

/// A link to `host` routed over Iroh to `endpoint`, trying
/// `river-pilot/link/1` first, through the fake `ssh`.
fn routed_link(ssh: &Path, endpoint: river_pilot_net::EndpointId) -> Arc<Link> {
    Link::start(
        "peer-box".into(),
        Transport::Ssh {
            program: ssh.as_os_str().to_owned(),
            destination: "peer-box".into(),
            link: "river-pilot-daemon link".into(),
            attach: "river-pilot-daemon attach".into(),
            iroh_proxy: Some(IrohProxy {
                endpoint: endpoint.to_string(),
                command: "'river-pilot-daemon' iroh-proxy --endpoint fake".into(),
                fallback_ssh: true,
            }),
            native: true,
        },
        test_side(),
        &tokio::runtime::Handle::current(),
    )
}

/// Waits until both of `link`'s connections are up.
async fn both_up(link: &Link) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !(link.up(crate::link::wire::Role::Control) && link.up(crate::link::wire::Role::Data)) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the link never came up: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn logged(log_file: &Path) -> Vec<String> {
    fs_err::read_to_string(log_file)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_link_runs_control_and_data_natively_on_one_quic_connection_without_ssh()
-> Result<()> {
    use crate::ssh_iroh_tests::link::{client_hello, fake_daemon};
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let _sup = spawn_supervised(core.clone());

    let daemon = fake_daemon()?;
    let remote_allowed = Arc::new(AllowedHosts::default());
    let remote_lines = Arc::new(SshLines::default());
    let remote = Endpoint::bind(
        Options::new(loopback_only(0), SecretKey::generate())
            .protocol(SshProtocol::new(
                remote_allowed.clone(),
                remote_lines.clone(),
            ))
            .protocol(crate::ssh_iroh::LinkProtocol::new(
                remote_allowed.clone(),
                remote_lines.clone(),
                {
                    let socket = daemon.socket.clone();
                    move || Some(socket.clone())
                },
            )),
    )
    .await?;
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));
    let daemon_id = route(&core, "peer-box", remote.id(), &[remote_addr]).await?;
    remote_allowed.insert(daemon_id);
    remote_allowed.grant_link(daemon_id, "local-host");

    let log_file = dir.path().join("ssh.log");
    let ssh = write_link_fake_ssh(dir.path(), &log_file)?;
    let started = std::time::Instant::now();
    let link = routed_link(&ssh, remote.id());
    both_up(&link).await;
    let took = started.elapsed();
    eprintln!(
        "river-pilot/link/1 link-up (control + data, loopback, cold QUIC dial): {:.1} ms",
        took.as_secs_f64() * 1e3
    );

    let state = link.state();
    assert_eq!(state["transport"], "iroh", "{state}");
    assert_eq!(state["irohProtocol"], "river-pilot/link/1", "{state}");
    assert!(
        logged(&log_file).is_empty(),
        "no ssh runs: {:?}",
        logged(&log_file)
    );
    assert_eq!(
        remote_lines.live_count(&daemon_id),
        1,
        "control and data share one QUIC connection"
    );
    assert_eq!(daemon.accepted(), 2);
    let mut roles: Vec<String> = daemon
        .first_lines
        .lock()
        .iter()
        .map(|line| {
            assert!(line.starts_with(r#"{"hello":"#), "{line}");
            serde_json::from_str::<Value>(line).unwrap()["hello"]["role"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    roles.sort();
    assert_eq!(roles, ["control", "data"]);
    // The fake daemon's helper hello is the same shape the link sends.
    assert!(client_hello("control").starts_with(r#"{"hello":"#));

    // Pings flow on both streams for a few rounds.
    let (before, _) = link.pongs();
    let deadline = tokio::time::Instant::now() + WAIT;
    while link.pongs().0 < before + 2 {
        assert!(tokio::time::Instant::now() < deadline, "no pongs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Revoking this computer on the far end closes both at once; with the
    // far end refusing, the link falls back to direct SSH.
    remote_allowed.remove(&daemon_id);
    remote_lines.revoke(
        &daemon_id,
        &Close::new(river_pilot_net::CloseCode::REVOKED, "computer disallowed"),
    );
    let deadline = tokio::time::Instant::now() + WAIT;
    while link.state()["transport"] != "ssh_fallback" || !link.connected() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never fell back: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(logged(&log_file).iter().all(|how| how == "direct"));

    link.stop();
    link.ended().await;
    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_link_goes_through_river_pilot_ssh_to_an_older_daemon_and_natively_once_updated()
-> Result<()> {
    use crate::ssh_iroh_tests::link::fake_daemon;
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let _sup = spawn_supervised(core.clone());

    // An older daemon serves `river-pilot/ssh/1` alone.
    let remote_key = SecretKey::generate();
    let remote_allowed = Arc::new(AllowedHosts::default());
    let remote = Endpoint::bind(
        Options::new(loopback_only(0), remote_key.clone())
            .protocol(SshProtocol::new(remote_allowed.clone(), Arc::default())),
    )
    .await?;
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));
    let daemon_id = route(&core, "peer-box", remote.id(), &[remote_addr]).await?;
    remote_allowed.insert(daemon_id);
    remote_allowed.grant_link(daemon_id, "local-host");

    let log_file = dir.path().join("ssh.log");
    let ssh = write_link_fake_ssh(dir.path(), &log_file)?;
    let started = std::time::Instant::now();
    let link = routed_link(&ssh, remote.id());
    both_up(&link).await;
    eprintln!(
        "river-pilot/ssh/1 fallback link-up (stand-in ssh, after the native refusal): {:.1} ms",
        started.elapsed().as_secs_f64() * 1e3
    );
    let state = link.state();
    assert_eq!(state["transport"], "iroh", "{state}");
    assert_eq!(state["irohProtocol"], "river-pilot/ssh/1", "{state}");
    assert_eq!(
        logged(&log_file),
        ["iroh", "iroh"],
        "both through iroh-proxy"
    );

    // The far end is updated in place: same key, same port, now serving
    // native links. Reconnect moves both connections onto one at once.
    let port = remote.port();
    remote.shut(Close::restarting()).await;
    let daemon = fake_daemon()?;
    let lines = Arc::new(SshLines::default());
    let updated_options = || {
        let socket = daemon.socket.clone();
        Options::new(loopback_only(port), remote_key.clone())
            .protocol(SshProtocol::new(remote_allowed.clone(), lines.clone()))
            .protocol(crate::ssh_iroh::LinkProtocol::new(
                remote_allowed.clone(),
                lines.clone(),
                move || Some(socket.clone()),
            ))
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    let updated = loop {
        match Endpoint::bind(updated_options()).await {
            Ok(updated) => break updated,
            Err(error) if tokio::time::Instant::now() < deadline => {
                tracing::debug!(error = %format!("{error:#}"), "rebinding the updated far end");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => return Err(error),
        }
    };
    link.reconnect_now();
    daemon.accepted_reaches(2).await?;
    let deadline = tokio::time::Instant::now() + WAIT;
    while link.state()["irohProtocol"] != "river-pilot/link/1"
        || !link.up(crate::link::wire::Role::Data)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never moved onto the native link: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lines.live_count(&daemon_id), 1, "one QUIC connection");
    assert_eq!(
        logged(&log_file),
        ["iroh", "iroh"],
        "no ssh runs after the update"
    );

    link.stop();
    link.ended().await;
    updated.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_link_a_daemon_grants_no_native_link_goes_through_river_pilot_ssh() -> Result<()> {
    use crate::ssh_iroh_tests::link::fake_daemon;
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let _sup = spawn_supervised(core.clone());

    // An updated daemon that allows this computer as an older build did:
    // `river-pilot/ssh/1` alone.
    let daemon = fake_daemon()?;
    let remote_allowed = Arc::new(AllowedHosts::default());
    let remote = Endpoint::bind(
        Options::new(loopback_only(0), SecretKey::generate())
            .protocol(SshProtocol::new(remote_allowed.clone(), Arc::default()))
            .protocol(crate::ssh_iroh::LinkProtocol::new(
                remote_allowed.clone(),
                Arc::default(),
                {
                    let socket = daemon.socket.clone();
                    move || Some(socket.clone())
                },
            )),
    )
    .await?;
    let remote_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, remote.port()));
    let daemon_id = route(&core, "peer-box", remote.id(), &[remote_addr]).await?;
    remote_allowed.insert(daemon_id);

    let log_file = dir.path().join("ssh.log");
    let ssh = write_link_fake_ssh(dir.path(), &log_file)?;
    let link = routed_link(&ssh, remote.id());
    both_up(&link).await;
    let state = link.state();
    assert_eq!(state["transport"], "iroh", "{state}");
    assert_eq!(state["irohProtocol"], "river-pilot/ssh/1", "{state}");
    assert_eq!(
        logged(&log_file),
        ["iroh", "iroh"],
        "both through iroh-proxy"
    );
    assert_eq!(daemon.accepted(), 0, "nothing reached the daemon natively");

    link.stop();
    link.ended().await;
    remote.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_link_iroh_cannot_reach_falls_back_to_direct_ssh_without_iroh_proxy() -> Result<()>
{
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let _sup = spawn_supervised(core.clone());

    // Routed to an endpoint nobody runs, with no address to find it at.
    let nowhere = SecretKey::generate().public();
    route(&core, "peer-box", nowhere, &[]).await?;

    let log_file = dir.path().join("ssh.log");
    let ssh = write_link_fake_ssh(dir.path(), &log_file)?;
    let link = routed_link(&ssh, nowhere);
    let deadline = tokio::time::Instant::now() + WAIT;
    while !link.connected() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never fell back: {}",
            link.state()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let state = link.state();
    assert_eq!(state["transport"], "ssh_fallback", "{state}");
    assert!(state["irohError"].as_str().is_some(), "{state}");
    let log = logged(&log_file);
    assert!(log.iter().any(|how| how == "direct"), "{log:?}");
    assert!(
        !log.iter().any(|how| how == "iroh"),
        "a peer Iroh cannot reach is not dialed again through iroh-proxy: {log:?}"
    );

    link.stop();
    link.ended().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_native_grant_links_natively_and_host_iroh_disallow_withdraws_both() -> Result<()> {
    use crate::ssh_iroh_tests::link::{client_hello, fake_daemon, read_line};
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let daemon = fake_daemon()?;
    *core.state.control_socket.lock() = Some(daemon.socket.clone());
    let _sup = spawn_supervised(core.clone());

    let client = Endpoint::bind(Options::new(loopback_only(0), SecretKey::generate())).await?;
    let allow = |native: bool| {
        handle_in(
            &core,
            Actor::User,
            Request::Backend {
                method: "host_iroh_allow".into(),
                params: json!({
                    "endpoint": client.id().to_string(),
                    "name": "laptop",
                    "native": native,
                    "linkHost": "hub-1",
                }),
            },
            None,
        )
    };
    // Allowed as before native links: `river-pilot/ssh/1` alone.
    let allowed = allow(false).await?;
    assert_eq!(allowed["endpoint"]["state"], "ready", "{allowed}");
    assert_eq!(allowed["linked"], false, "{allowed}");
    assert!(!crate::iroh_hosts::links_file().exists());
    let server_id: river_pilot_net::EndpointId =
        allowed["endpoint"]["id"].as_str().unwrap().parse()?;
    let server_port = allowed["endpoint"]["port"].as_u64().unwrap() as u16;
    let server_addr = EndpointAddr::new(server_id)
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, server_port)));

    let refused = timeout(
        WAIT,
        client.connect(server_addr.clone(), crate::ssh_iroh::LINK_ALPN),
    )
    .await??;
    let err = timeout(WAIT, refused.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&err),
        Some(river_pilot_net::CloseCode::NOT_LINKED),
        "{err:?}"
    );
    assert_eq!(daemon.accepted(), 0);

    // Granted native links, it links natively.
    let granted = allow(true).await?;
    assert_eq!(granted["linked"], true, "{granted}");
    assert!(crate::iroh_hosts::links_file().exists());
    let conn = timeout(
        WAIT,
        client.connect(server_addr, crate::ssh_iroh::LINK_ALPN),
    )
    .await??;
    let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
    send.write_all(format!("{}\n", client_hello("control")).as_bytes())
        .await?;
    let hello: Value = serde_json::from_str(&read_line(&mut recv).await?)?;
    assert_eq!(hello["hello"]["role"], "control");
    assert_eq!(daemon.accepted(), 1);

    handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_disallow".into(),
            params: json!({ "endpoint": client.id().to_string() }),
        },
        None,
    )
    .await?;
    let err = timeout(WAIT, conn.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&err),
        Some(river_pilot_net::CloseCode::REVOKED),
        "{err:?}"
    );
    assert!(
        !crate::iroh_hosts::links_file().exists(),
        "disallowing withdraws the native grant too"
    );

    drop((send, recv, conn, refused));
    client.shut(Close::restarting()).await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn host_iroh_probe_asks_for_a_native_link_and_falls_back_to_the_ssh_banner() -> Result<()> {
    use crate::ssh_iroh_tests::link::fake_daemon;
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let _sup = spawn_supervised(core.clone());
    // The key the probe's endpoint will run with, made now to allow it.
    crate::iroh_key::load_or_create(&core.state.root, &core.state.store.lock().host.clone())?;
    let daemon_id: river_pilot_net::EndpointId = crate::iroh_hosts::existing_endpoint_id(&core)
        .expect("the key exists")
        .parse()?;

    let probe = |endpoint: river_pilot_net::EndpointId, addr: SocketAddr| {
        let core = core.clone();
        async move {
            handle_in(
                &core,
                Actor::User,
                Request::Backend {
                    method: "host_iroh_probe".into(),
                    params: json!({
                        "endpoint": endpoint.to_string(),
                        "addrs": [addr.to_string()],
                    }),
                },
                None,
            )
            .await
        }
    };

    // A daemon serving native links answers the probe on `river-pilot/link/1`.
    let daemon = fake_daemon()?;
    let allowed = Arc::new(AllowedHosts::new(
        std::collections::HashSet::from([daemon_id]),
        DEFAULT_SSH_PORT,
    ));
    allowed.grant_link(daemon_id, "local-host");
    let native = Endpoint::bind(
        Options::new(loopback_only(0), SecretKey::generate())
            .protocol(SshProtocol::new(allowed.clone(), Arc::default()))
            .protocol(crate::ssh_iroh::LinkProtocol::new(
                allowed,
                Arc::default(),
                {
                    let socket = daemon.socket.clone();
                    move || Some(socket.clone())
                },
            )),
    )
    .await?;
    let answer = probe(
        native.id(),
        SocketAddr::from((Ipv4Addr::LOCALHOST, native.port())),
    )
    .await?;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["protocol"], "river-pilot/link/1", "{answer}");
    assert_eq!(answer["path"], "direct", "{answer}");
    assert_eq!(answer["banner"], "", "no SSH server answered: {answer}");

    // An older daemon serves `river-pilot/ssh/1` alone: its sshd's banner.
    let tcp_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let tcp_port = tcp_listener.local_addr()?.port();
    let tcp_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = tcp_listener.accept().await {
            let _ = stream.write_all(b"SSH-2.0-OpenSSH_9.6 probe\r\n").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let older = Endpoint::bind(
        Options::new(loopback_only(0), SecretKey::generate()).protocol(SshProtocol::new(
            Arc::new(AllowedHosts::new(
                std::collections::HashSet::from([daemon_id]),
                tcp_port,
            )),
            Arc::default(),
        )),
    )
    .await?;
    let answer = probe(
        older.id(),
        SocketAddr::from((Ipv4Addr::LOCALHOST, older.port())),
    )
    .await?;
    assert_eq!(answer["protocol"], "river-pilot/ssh/1", "{answer}");
    assert_eq!(answer["banner"], "SSH-2.0-OpenSSH_9.6 probe", "{answer}");

    // A daemon serving native links that grants this computer none: its
    // sshd's banner too.
    let ssh_only = Arc::new(AllowedHosts::new(
        std::collections::HashSet::from([daemon_id]),
        tcp_port,
    ));
    let ungranted = Endpoint::bind(
        Options::new(loopback_only(0), SecretKey::generate())
            .protocol(SshProtocol::new(ssh_only.clone(), Arc::default()))
            .protocol(crate::ssh_iroh::LinkProtocol::new(
                ssh_only,
                Arc::default(),
                {
                    let socket = daemon.socket.clone();
                    move || Some(socket.clone())
                },
            )),
    )
    .await?;
    let answer = probe(
        ungranted.id(),
        SocketAddr::from((Ipv4Addr::LOCALHOST, ungranted.port())),
    )
    .await?;
    assert_eq!(answer["protocol"], "river-pilot/ssh/1", "{answer}");
    assert_eq!(answer["banner"], "SSH-2.0-OpenSSH_9.6 probe", "{answer}");
    assert_eq!(daemon.accepted(), 1, "only the granted probe reached it");

    tcp_task.abort();
    native.shut(Close::restarting()).await;
    older.shut(Close::restarting()).await;
    ungranted.shut(Close::restarting()).await;
    Ok(())
}

#[test]
fn iroh_links_round_trips_rejects_unknown_fields_and_leaves_iroh_hosts_alone() -> Result<()> {
    use crate::iroh_hosts::{IrohLinks, LINKS_FILE, links_path_beside};
    let dir = tempfile::tempdir()?;
    let hosts_path = dir.path().join(crate::iroh_hosts::FILE);
    let links_path = links_path_beside(&hosts_path);
    assert_eq!(links_path.file_name().unwrap(), LINKS_FILE);

    let id = SecretKey::generate().public();
    let allowed_at = "2026-12-07T20:00:00.123456789+00:00";
    let hosts = IrohHosts {
        allow: vec![AllowedHost {
            endpoint: id.to_string(),
            name: "laptop".into(),
            added_at: allowed_at.into(),
        }],
        ..IrohHosts::default()
    };
    let mut links = IrohLinks::default();
    assert!(links.grant(id, allowed_at, "laptop-host"));
    assert!(!links.grant(id, allowed_at, "laptop-host"), "granted once");
    links.save_to(&links_path)?;
    assert!(
        !hosts_path.exists(),
        "a native grant never writes iroh-hosts.toml"
    );
    let loaded = IrohLinks::load_from(&links_path)?;
    assert_eq!(
        loaded.grants_in(&hosts),
        std::collections::HashMap::from([(id, "laptop-host".to_owned())])
    );

    // Bound to that very authorization: the same computer allowed again
    // (by any build) holds no native grant.
    let mut again = hosts.clone();
    again.allow[0].added_at = "2026-12-08T09:00:00.000000001+00:00".into();
    assert!(loaded.grants_in(&again).is_empty());
    assert!(loaded.grants_in(&IrohHosts::default()).is_empty());

    fs_err::write(
        &links_path,
        format!(
            "[[allow]]\nendpoint = \"{id}\"\nallowedAt = \"{allowed_at}\"\nhost = \"h\"\nscope = \"all\"\n"
        ),
    )?;
    assert!(IrohLinks::load_from(&links_path).is_err(), "unknown field");
    fs_err::write(&links_path, format!("[[allow]]\nendpoint = \"{id}\"\n"))?;
    assert!(IrohLinks::load_from(&links_path).is_err(), "unbound grant");
    fs_err::write(
        &links_path,
        format!("[[allow]]\nendpoint = \"{id}\"\nallowedAt = \"{allowed_at}\"\nhost = \" \"\n"),
    )?;
    assert!(
        IrohLinks::load_from(&links_path).is_err(),
        "a grant for no host"
    );
    fs_err::write(
        &links_path,
        format!(
            "[[allow]]\nendpoint = \"{id}\"\nallowedAt = \"{allowed_at}\"\nhost = \"h\"\n[[allow]]\nendpoint = \"{id}\"\nallowedAt = \"{allowed_at}\"\nhost = \"h\"\n"
        ),
    )?;
    assert!(IrohLinks::load_from(&links_path).is_err(), "listed twice");

    IrohLinks::default().save_to(&links_path)?;
    assert!(!links_path.exists(), "no grants, no file");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_grant_does_not_survive_a_disallow_and_allow_by_an_older_build() -> Result<()> {
    use crate::ssh_iroh_tests::link::{client_hello, fake_daemon, read_line};
    let _guard = crate::phones::lock_for_test().await;
    crate::phone_endpoint::DIRECT_ONLY.store(true, Ordering::SeqCst);
    let dir = tempfile::tempdir()?;
    let core = test_core(dir.path())?;
    core.state.config.lock().connections = Some(loopback_only(0));
    let daemon = fake_daemon()?;
    *core.state.control_socket.lock() = Some(daemon.socket.clone());
    let _sup = spawn_supervised(core.clone());

    let client = Endpoint::bind(Options::new(loopback_only(0), SecretKey::generate())).await?;
    let granted = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_allow".into(),
            params: json!({
                "endpoint": client.id().to_string(),
                "native": true,
                "linkHost": "hub-1",
            }),
        },
        None,
    )
    .await?;
    assert_eq!(granted["linked"], true, "{granted}");
    let server_id: river_pilot_net::EndpointId =
        granted["endpoint"]["id"].as_str().unwrap().parse()?;
    let server_port = granted["endpoint"]["port"].as_u64().unwrap() as u16;
    let server_addr = EndpointAddr::new(server_id)
        .with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, server_port)));
    let conn = timeout(
        WAIT,
        client.connect(server_addr.clone(), crate::ssh_iroh::LINK_ALPN),
    )
    .await??;
    let (mut send, mut recv) = timeout(WAIT, conn.open_bi()).await??;
    send.write_all(format!("{}\n", client_hello("control")).as_bytes())
        .await?;
    read_line(&mut recv).await?;

    // Rolled back, an older build disallows the computer and allows it
    // again: a new `[[allow]]` entry, and `iroh-links.toml` untouched, as
    // that build never reads it. Back on this build, the file is read again.
    let path = crate::iroh_hosts::file();
    let mut hosts = IrohHosts::load_from(&path)?;
    hosts.allow[0].added_at = chrono::Utc::now().to_rfc3339();
    hosts.save_to(&path)?;
    assert!(crate::iroh_hosts::links_file().exists());
    crate::iroh_hosts::sync_allowed_from_disk();

    // The SSH-only authorization is the one that holds: the native link
    // closes as not linked, and a new one is refused.
    let err = timeout(WAIT, conn.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&err),
        Some(river_pilot_net::CloseCode::NOT_LINKED),
        "{err:?}"
    );
    let again = timeout(
        WAIT,
        client.connect(server_addr, crate::ssh_iroh::LINK_ALPN),
    )
    .await??;
    let err = timeout(WAIT, again.closed()).await?;
    assert_eq!(
        river_pilot_net::CloseCode::of(&err),
        Some(river_pilot_net::CloseCode::NOT_LINKED),
        "{err:?}"
    );
    let status = handle_in(
        &core,
        Actor::User,
        Request::Backend {
            method: "host_iroh_status".into(),
            params: json!({}),
        },
        None,
    )
    .await?;
    assert_eq!(status["linked"], json!([]), "{status}");

    drop((send, recv, conn, again));
    client.shut(Close::restarting()).await;
    Ok(())
}
