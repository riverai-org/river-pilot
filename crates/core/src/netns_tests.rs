//! Phones and computers on networks of their own: the plan's nightly
//! network-namespace tests. Each test runs itself again under `bwrap`, in a
//! user and network namespace that needs no root, and builds there:
//!
//! - `wan`, the internet: a bridge on 11.1.0.0/24, with a relay of its
//!   own on 11.1.0.1 (`river-pilot-net`'s `test_relay` example, a process). A
//!   public range, as `miniupnpd` refuses to map on a reserved one such as
//!   TEST-NET; nothing outside these namespaces reaches it, and they have no
//!   route out;
//! - `natd` (11.1.0.2), the computer's router, with `daemon` behind it
//!   on 10.0.1.2;
//! - `natp` (11.1.0.3), the phone's router, with `phone` behind it on
//!   10.0.2.2, and `natc` (11.1.0.4), its second uplink, on 10.0.3.2,
//!   down until a test moves the phone to it.
//!
//! The daemon (`crate::phones::supervise`, with the settings a computer
//! would have) and the phone (`river-pilot-phone-client`) run in this process,
//! each on a runtime whose threads joined its namespace before the runtime
//! was built, so every socket each opens is on its own network. Both trust
//! the relay's test root, through test hooks that no shipping build has.
//!
//! Ignored by default: the nightly workflow runs them with
//! `RIVER_PILOT_TEST_RELAY` naming the relay and `RIVER_PILOT_MINIUPNPD` naming
//! `miniupnpd`, and `bwrap`, `ip`, `nft` and `tcpdump` on the path.

use std::{
    io::{BufRead, BufReader, Write},
    os::fd::AsRawFd,
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use river_pilot_phone_client::{
    DaemonAddress, Lookup, PathInfo, PathKind, PhoneClient, Session, SessionEvent,
};
use river_pilot_relay_protocol::direct::Platform;
use serde_json::{Value, json};
use tokio::{runtime::Runtime, time::timeout};

use crate::{
    app::Core,
    phone_endpoint::EndpointState,
    phone_pairing::PairedPhone,
    phone_pairing_tests::Phone,
    phone_server_tests::WAIT,
    phones_live_tests::{Statuses, answered_on_iroh, app, welcomed},
    projector_tests::core_with,
};

/// Set in the run inside the namespaces.
const INSIDE: &str = "RIVER_PILOT_NETNS_INSIDE";

/// How long a phone behind a symmetric NAT is watched for a direct path
/// that must not come. Test-only: hole punching between two easy NATs
/// reaches a direct path within a few seconds here (the hole-punching test
/// says how long it took), and iroh tries at the connection's start.
const NO_DIRECT_WINDOW: Duration = Duration::from_secs(15);

const RELAY_IP: &str = "11.1.0.1";
const COMPUTER_PUBLIC: &str = "11.1.0.2";
const PHONE_PUBLIC: &str = "11.1.0.3";
const PHONE_SECOND_PUBLIC: &str = "11.1.0.4";
const COMPUTER: &str = "10.0.1.2";
const ROUTER: &str = "10.0.1.1";
/// miniupnpd's UPnP HTTP port on the computer's router.
const UPNP_HTTP: u16 = 5000;

/// Runs `body` inside a user and network namespace of its own: this test
/// again, under `bwrap`, unless this is that run.
fn in_namespaces(test: &str, body: impl FnOnce() -> Result<()>) -> Result<()> {
    if std::env::var_os(INSIDE).is_some() {
        return body();
    }
    // A temporary folder of its own: a test build of core keeps its
    // settings in one named after its process id, which in bwrap's PID
    // namespace is the same small number every run, so runs would share
    // (and race on) one folder.
    let own = tempfile::tempdir()?;
    let status = Command::new("bwrap")
        .args([
            "--unshare-user",
            "--unshare-net",
            // Everything started inside ends with it.
            "--unshare-pid",
            "--uid",
            "0",
            "--gid",
            "0",
            "--cap-add",
            "ALL",
            "--dev-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            // Named network namespaces live here; the host's /run stays out.
            "--tmpfs",
            "/run",
            "--die-with-parent",
        ])
        .arg(std::env::current_exe()?)
        .args([
            "--exact",
            test,
            "--include-ignored",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(INSIDE, "1")
        .env("TMPDIR", own.path())
        // Nothing here goes through a proxy the host names.
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .status()
        .context("running bwrap")?;
    ensure!(
        status.success(),
        "{test} failed in its namespaces: {status}"
    );
    Ok(())
}

/// Runs a command to its end; its error output says why it failed.
fn run(args: &[&str]) -> Result<()> {
    let output = Command::new(args[0])
        .args(&args[1..])
        .output()
        .with_context(|| format!("running {args:?}"))?;
    ensure!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// Runs `args` in network namespace `ns`.
fn run_in(ns: &str, args: &[&str]) -> Result<()> {
    let mut all = vec!["ip", "netns", "exec", ns];
    all.extend_from_slice(args);
    run(&all)
}

/// Loads `rules` into `ns`'s nftables.
fn nft(ns: &str, rules: &str) -> Result<()> {
    let mut child = Command::new("ip")
        .args(["netns", "exec", ns, "nft", "-f", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("nft's input")?
        .write_all(rules.as_bytes())?;
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "nft in {ns}: {}\n{rules}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// How a router maps its inside to its one public address.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nat {
    /// Linux's masquerade: a flow keeps its port when it can, so its
    /// public address is the same toward every peer, and a reply is let in
    /// only from where the flow went. Hole punching gets through.
    Easy,
    /// A new random port for every flow: the address the relay sees is not
    /// the one a peer would see, so hole punching cannot get through.
    Symmetric,
}

/// One router: its public side on the internet's bridge, its inside on a
/// link to `host`'s `host_if`.
struct Router<'a> {
    ns: &'a str,
    public: &'a str,
    /// The inside network's first three octets.
    inside: &'a str,
    host: &'a str,
    host_if: &'a str,
    nat: Nat,
    /// Drops every UDP packet it would forward, as a network that blocks
    /// UDP does.
    drops_udp: bool,
}

impl Router<'_> {
    fn build(&self) -> Result<()> {
        let Self {
            ns,
            public,
            inside,
            host,
            host_if,
            nat,
            drops_udp,
        } = *self;
        let bridge_port = format!("{ns}w");
        run(&[
            "ip",
            "link",
            "add",
            "wan0",
            "netns",
            ns,
            "type",
            "veth",
            "peer",
            "name",
            &bridge_port,
            "netns",
            "wan",
        ])?;
        run(&[
            "ip",
            "-n",
            "wan",
            "link",
            "set",
            &bridge_port,
            "master",
            "br0",
        ])?;
        run(&["ip", "-n", "wan", "link", "set", &bridge_port, "up"])?;
        run(&[
            "ip",
            "-n",
            ns,
            "addr",
            "add",
            &format!("{public}/24"),
            "dev",
            "wan0",
        ])?;
        run(&["ip", "-n", ns, "link", "set", "wan0", "up"])?;
        run(&[
            "ip", "link", "add", "lan0", "netns", ns, "type", "veth", "peer", "name", host_if,
            "netns", host,
        ])?;
        run(&[
            "ip",
            "-n",
            ns,
            "addr",
            "add",
            &format!("{inside}.1/24"),
            "dev",
            "lan0",
        ])?;
        run(&["ip", "-n", ns, "link", "set", "lan0", "up"])?;
        run(&[
            "ip",
            "-n",
            host,
            "addr",
            "add",
            &format!("{inside}.2/24"),
            "dev",
            host_if,
        ])?;
        run_in(ns, &["sysctl", "-qw", "net.ipv4.ip_forward=1"])?;
        // The table and chains miniupnpd's nftables backend writes into, as
        // its own setup script makes them, around the router's NAT. Nothing
        // from the internet is for the router itself, as on a home router:
        // UDP to it is dropped before it leaves a connection-tracking
        // entry, which, kept for a peer's early hole punch, would take the
        // place of the reply to the computer's own punch and make the
        // masquerade map that punch to another port.
        let masquerade = match nat {
            Nat::Easy => "masquerade",
            Nat::Symmetric => "masquerade fully-random",
        };
        let udp = if drops_udp {
            "meta l4proto udp drop"
        } else {
            ""
        };
        nft(
            ns,
            &format!(
                "table inet filter {{
                    chain input {{
                        type filter hook input priority 0; policy accept;
                        iifname \"wan0\" meta l4proto udp drop
                    }}
                    chain forward {{
                        type filter hook forward priority 0; policy drop;
                        {udp}
                        ct state established,related accept
                        iifname \"lan0\" accept
                        jump miniupnpd
                    }}
                    chain miniupnpd {{ }}
                    chain prerouting {{
                        type nat hook prerouting priority -100; policy accept;
                        jump prerouting_miniupnpd
                    }}
                    chain postrouting {{
                        type nat hook postrouting priority 100; policy accept;
                        jump postrouting_miniupnpd
                        oifname \"wan0\" {masquerade}
                    }}
                    chain prerouting_miniupnpd {{ }}
                    chain postrouting_miniupnpd {{ }}
                }}"
            ),
        )
    }
}

/// The phone's network: which NAT it is behind, and whether its network
/// blocks UDP.
#[derive(Clone, Copy)]
struct PhoneNet {
    nat: Nat,
    drops_udp: bool,
}

const EASY_PHONE: PhoneNet = PhoneNet {
    nat: Nat::Easy,
    drops_udp: false,
};

/// The namespaces, the relay, and the processes a test started in them.
struct Net {
    dir: tempfile::TempDir,
    /// The relay's process; closing its input ends it.
    relay: Option<(Child, ChildStdin)>,
    relay_url: String,
    /// Other processes this test started: each is killed at the end.
    children: Vec<Child>,
}

impl Drop for Net {
    fn drop(&mut self) {
        if let Some((mut relay, input)) = self.relay.take() {
            drop(input);
            let _ = relay.wait();
        }
        for child in &mut self.children {
            // tcpdump's AppArmor profile refuses signals from inside the
            // namespaces; it dies with them as the test's process ends
            // (bwrap's own PID namespace), so it is waited for only when
            // the kill reached it.
            if child.kill().is_ok() {
                let _ = child.wait();
            }
        }
    }
}

impl Net {
    fn build(computer: Nat, phone: PhoneNet) -> Result<Self> {
        for ns in ["wan", "natd", "daemon", "natp", "natc", "phone"] {
            run(&["ip", "netns", "add", ns])?;
            run(&["ip", "-n", ns, "link", "set", "lo", "up"])?;
        }
        run(&["ip", "-n", "wan", "link", "add", "br0", "type", "bridge"])?;
        run(&[
            "ip",
            "-n",
            "wan",
            "addr",
            "add",
            &format!("{RELAY_IP}/24"),
            "dev",
            "br0",
        ])?;
        run(&["ip", "-n", "wan", "link", "set", "br0", "up"])?;
        Router {
            ns: "natd",
            public: COMPUTER_PUBLIC,
            inside: "10.0.1",
            host: "daemon",
            host_if: "eth0",
            nat: computer,
            drops_udp: false,
        }
        .build()?;
        Router {
            ns: "natp",
            public: PHONE_PUBLIC,
            inside: "10.0.2",
            host: "phone",
            host_if: "eth0",
            nat: phone.nat,
            drops_udp: phone.drops_udp,
        }
        .build()?;
        Router {
            ns: "natc",
            public: PHONE_SECOND_PUBLIC,
            inside: "10.0.3",
            host: "phone",
            host_if: "eth1",
            nat: Nat::Easy,
            drops_udp: false,
        }
        .build()?;
        run(&["ip", "-n", "daemon", "link", "set", "eth0", "up"])?;
        run(&[
            "ip", "-n", "daemon", "route", "add", "default", "via", ROUTER,
        ])?;
        run(&["ip", "-n", "phone", "link", "set", "eth0", "up"])?;
        run(&[
            "ip", "-n", "phone", "route", "add", "default", "via", "10.0.2.1",
        ])?;

        let dir = tempfile::tempdir()?;
        let (root, certificate, key) = relay_certificate()?;
        let certificate_file = dir.path().join("relay.der");
        let key_file = dir.path().join("relay.key.der");
        std::fs::write(&certificate_file, certificate)?;
        std::fs::write(&key_file, key)?;
        let relay = std::env::var_os("RIVER_PILOT_TEST_RELAY").context(
            "RIVER_PILOT_TEST_RELAY names the test relay (cargo build -p river-pilot-net --example test_relay)",
        )?;
        let mut child = Command::new("ip")
            .args(["netns", "exec", "wan"])
            .arg(relay)
            .args(["--ip", RELAY_IP, "--cert"])
            .arg(&certificate_file)
            .arg("--key")
            .arg(&key_file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("starting the relay")?;
        let input = child.stdin.take().context("the relay's input")?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().context("the relay's output")?).read_line(&mut line)?;
        let said: Value =
            serde_json::from_str(&line).with_context(|| format!("the relay said {line:?}"))?;
        let relay_url = said["https"]
            .as_str()
            .context("the relay named no HTTPS address")?
            .to_owned();
        let mut children = Vec::new();
        // With RIVER_PILOT_NETNS_DEBUG set, every UDP packet at both routers'
        // public sides goes to stderr as it passes.
        if std::env::var_os("RIVER_PILOT_NETNS_DEBUG").is_some() {
            for ns in ["natd", "natp"] {
                let mut child = Command::new("ip")
                    .args(["netns", "exec", ns, "tcpdump", "-i", "wan0", "-n", "-l"])
                    .args(["--immediate-mode", "-Z", "root", "udp"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()?;
                let lines = lines_of(child.stdout.take().context("tcpdump's output")?);
                std::thread::spawn(move || {
                    for line in lines {
                        eprintln!("[{ns}] {line}");
                    }
                });
                children.push(child);
            }
        }
        crate::phone_endpoint::TEST_RELAY_ROOT
            .lock()
            .replace(root.clone());
        river_pilot_phone_client::trust_test_relay_root(root.clone());
        Ok(Self {
            dir,
            relay: Some((child, input)),
            relay_url,
            children,
        })
    }

    /// The computer's settings, with this network's relay and no lookup,
    /// and `extra` over them.
    fn connections(&self, extra: Value) -> Value {
        let mut connections = json!({
            "phones": true,
            "relays": [self.relay_url],
            "lookup": "none",
            "listen": "all",
            "port": 0,
        });
        if let (Some(all), Some(extra)) = (connections.as_object_mut(), extra.as_object()) {
            all.extend(extra.clone());
        }
        connections
    }

    /// Starts `miniupnpd` on the computer's router, offering UPnP, NAT-PMP
    /// and PCP on its inside, and returns once it serves.
    fn start_miniupnpd(&mut self) -> Result<()> {
        let program = std::env::var_os("RIVER_PILOT_MINIUPNPD")
            .context("RIVER_PILOT_MINIUPNPD names miniupnpd (its nftables build)")?;
        let config = self.dir.path().join("miniupnpd.conf");
        let leases = self.leases().display().to_string();
        std::fs::write(
            &config,
            format!(
                "ext_ifname=wan0\n\
                 listening_ip=lan0\n\
                 http_port={UPNP_HTTP}\n\
                 enable_natpmp=yes\n\
                 enable_upnp=yes\n\
                 secure_mode=yes\n\
                 system_uptime=yes\n\
                 lease_file={leases}\n\
                 uuid=7d3a1c2e-5b9f-4e0a-9c1d-2f6b8a4e0d11\n\
                 allow 1024-65535 10.0.1.0/24 1024-65535\n\
                 deny 0-65535 0.0.0.0/0 0-65535\n"
            ),
        )?;
        let pid = self.dir.path().join("miniupnpd.pid");
        let mut child = Command::new("ip")
            .args(["netns", "exec", "natd"])
            .arg(program)
            .arg("-f")
            .arg(&config)
            .arg("-P")
            .arg(&pid)
            .arg("-d")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting miniupnpd")?;
        // It says so once it listens for NAT-PMP and PCP, the last of its
        // sockets, and says first if it will not map at all.
        let stderr = child.stderr.take().context("miniupnpd's output")?;
        self.children.push(child);
        let lines = lines_of(stderr);
        let ready = wait_line(&lines, WAIT, |line| {
            line.contains("Listening for NAT-PMP/PCP traffic")
                || line.contains("Port forwarding is impossible")
        })
        .context("miniupnpd never started")?;
        ensure!(!ready.contains("impossible"), "miniupnpd: {ready}");
        // Its later lines are read, so it never blocks on a full pipe, and
        // printed: a test that fails shows what the router did.
        std::thread::spawn(move || {
            for line in lines {
                eprintln!("[miniupnpd] {line}");
            }
        });
        Ok(())
    }

    /// Where miniupnpd keeps its mappings' leases: one line per mapping,
    /// `protocol:external port:address:port:expiry:description`, the
    /// expiry in Unix seconds.
    fn leases(&self) -> PathBuf {
        self.dir.path().join("miniupnpd.leases")
    }

    /// Watches the computer's router for packets to its port-mapping
    /// services (SSDP, NAT-PMP and PCP, and the UPnP HTTP port), from
    /// before anything is asked: a line per packet, each followed by its
    /// bytes (`-x`), a line of hex at a time.
    fn capture_port_mapping(&mut self) -> Result<mpsc::Receiver<String>> {
        let filter = format!("udp port 1900 or udp port 5351 or tcp port {UPNP_HTTP}");
        let mut child = Command::new("ip")
            .args([
                "netns", "exec", "natd", "tcpdump", "-i", "lan0", "-n", "-l", "-x",
            ])
            .args(["--immediate-mode", "-Z", "root", &filter])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting tcpdump")?;
        let stdout = child.stdout.take().context("tcpdump's output")?;
        let stderr = child.stderr.take().context("tcpdump's errors")?;
        self.children.push(child);
        // It says on stderr once it captures.
        let errors = lines_of(stderr);
        wait_line(&errors, WAIT, |line| line.contains("listening on"))
            .context("tcpdump never started")?;
        std::thread::spawn(move || for _ in errors {});
        Ok(lines_of(stdout))
    }

    /// Watches the computer's router's port mappings: miniupnpd's rules as
    /// they are added and deleted.
    fn watch_mappings(&mut self) -> Result<mpsc::Receiver<String>> {
        let mut child = Command::new("ip")
            .args([
                "netns", "exec", "natd", "nft", "--handle", "monitor", "rules",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .context("starting nft monitor")?;
        let stdout = child.stdout.take().context("nft's output")?;
        self.children.push(child);
        Ok(lines_of(stdout))
    }
}

/// The lines `stream` writes, as they come.
fn lines_of(stream: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    rx
}

/// A root, and a certificate it signed for the relay's address, with its
/// PKCS #8 key: all DER.
fn relay_certificate() -> Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let mut authority = rcgen::CertificateParams::new(Vec::<String>::new())?;
    authority.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    authority
        .distinguished_name
        .push(rcgen::DnType::CommonName, "River Pilot network test root");
    let authority_key = rcgen::KeyPair::generate()?;
    let root = authority.self_signed(&authority_key)?;
    let issuer = rcgen::Issuer::new(authority, authority_key);
    let relay = rcgen::CertificateParams::new(vec![RELAY_IP.to_owned()])?;
    let relay_key = rcgen::KeyPair::generate()?;
    let certificate = relay.signed_by(&relay_key, &issuer)?;
    Ok((
        root.der().to_vec(),
        certificate.der().to_vec(),
        relay_key.serialize_der(),
    ))
}

/// A runtime whose every thread is in network namespace `ns`: built on a
/// thread that joined it, so its workers and blocking threads start there.
/// Work for it goes through `spawn`, never `block_on`, which would run on
/// the caller's thread and network.
fn runtime_in(ns: &str) -> Result<Runtime> {
    let path = PathBuf::from(format!("/run/netns/{ns}"));
    std::thread::spawn(move || -> Result<Runtime> {
        let file = std::fs::File::open(&path)?;
        // SAFETY: `setns` takes an open namespace file and changes only the
        // calling thread, which builds the runtime and then ends.
        let joined = unsafe { libc::setns(file.as_raw_fd(), libc::CLONE_NEWNET) };
        ensure!(
            joined == 0,
            "joining {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        Ok(tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?)
    })
    .join()
    .map_err(|_| anyhow!("building the runtime for {ns} panicked"))?
}

/// Whether the calling thread is in network namespace `ns`.
fn is_in(ns: &str) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let mine = std::fs::metadata("/proc/thread-self/ns/net")?;
    let theirs = std::fs::metadata(format!("/run/netns/{ns}"))?;
    Ok(mine.ino() == theirs.ino() && mine.dev() == theirs.dev())
}

/// Runs `work` on `runtime` and waits for it here.
fn on<T: Send + 'static>(
    runtime: &Runtime,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let (done, result) = mpsc::channel();
    runtime.spawn(async move {
        let _ = done.send(work.await);
    });
    result
        .recv()
        .map_err(|_| anyhow!("the work ended without an answer"))?
}

/// A computer serving phones, running in `daemon`, and a phone app in
/// `phone`.
struct World {
    // Dropped first: their tasks end before the runtimes go.
    core: Core,
    /// The phones' status events Settings would hear, in order.
    statuses: Arc<Statuses>,
    _home: tempfile::TempDir,
    computer: Runtime,
    phone_side: Runtime,
}

impl World {
    /// Starts a computer with `connections` (and, with `phones_toml`, the
    /// older `phones.toml` a computer from before Iroh had, which it moves
    /// from at its start).
    fn start(connections: Option<Value>, phones_toml: Option<Value>) -> Result<Self> {
        let computer = runtime_in("daemon")?;
        let phone_side = runtime_in("phone")?;
        ensure!(on(&computer, async { is_in("daemon") })?, "not in daemon");
        ensure!(on(&phone_side, async { is_in("phone") })?, "not in phone");
        let (home, core, statuses) = on(&computer, async move {
            let home = tempfile::tempdir()?;
            let statuses = Arc::new(Statuses::default());
            let core = core_with(home.path(), statuses.clone())?;
            crate::phones::own_core_for_test(&core);
            if let Some(phones) = phones_toml {
                crate::config::patch(&core, json!({"phones": phones})).await?;
                crate::phones::migrate(&core, None).await;
            }
            if let Some(connections) = connections {
                crate::config::patch(&core, json!({"connections": connections})).await?;
            }
            tokio::spawn(crate::phones::supervise(core.clone()));
            Ok((home, core, statuses))
        })?;
        let (home, core, statuses) = (home, core, statuses);
        Ok(Self {
            core,
            statuses,
            _home: home,
            computer,
            phone_side,
        })
    }

    /// Waits for the endpoint to reach a state `want` takes.
    fn endpoint_until(
        &self,
        what: &str,
        want: impl Fn(&EndpointState) -> bool + Send + Sync + 'static,
    ) -> Result<EndpointState> {
        let what = what.to_owned();
        on(&self.computer, async move {
            let mut states = crate::phone_endpoint::states();
            let state = timeout(WAIT, states.wait_for(|state| want(state)))
                .await
                .with_context(|| format!("the endpoint never got {what}"))??
                .clone();
            Ok(state)
        })
    }

    /// The endpoint serving, connected to its relay.
    fn ready(&self) -> Result<(String, u16)> {
        match self.endpoint_until("ready, on its relay", |state| {
            matches!(
                state,
                EndpointState::Ready {
                    home_relay: Some(_),
                    ..
                }
            )
        })? {
            EndpointState::Ready { id, port, .. } => Ok((id, port)),
            other => bail!("the endpoint is {other:?}"),
        }
    }

    /// A paired phone, and its app with a session to this computer, dialled
    /// as the phone knows it: its endpoint id and relay, no address.
    fn connect(&self, net: &Net) -> Result<Connected> {
        let (id, _) = self.ready()?;
        let phone = Arc::new(Phone::new()?);
        let row = PairedPhone {
            id: phone.id(),
            name: "Ada's iPhone".into(),
            platform: Platform::Ios,
            public_key: URL_SAFE_NO_PAD.encode(phone.public_key()),
            paired_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            ..Default::default()
        };
        self.core.state.store.lock().pair_phone(&row)?;
        let address = DaemonAddress {
            endpoint_id: id,
            relays: vec![net.relay_url.clone()],
            lookup: Lookup::None,
            addrs: Vec::new(),
        };
        let (app, session) = on(&self.phone_side, {
            let phone = phone.clone();
            async move {
                let app = app(&phone)?;
                let (session, _) = welcomed(&app, address).await?;
                Ok((app, session))
            }
        })?;
        Ok(Connected {
            device: phone.id(),
            _phone: phone,
            app,
            session,
        })
    }

    /// A call from the phone, answered.
    fn call(&self, connected: &Connected, id: u64) -> Result<Value> {
        let call = json!({"type": "call", "host": self.core.state.host, "id": id, "call": "snapshot", "args": {}});
        let session = connected.session.clone();
        let answer = on(&self.phone_side, async move {
            answered_on_iroh(&session, call).await
        })?;
        ensure!(answer["type"] == "result", "{answer}");
        Ok(answer)
    }

    /// Waits until the phone's path is one `want` takes, reading its
    /// session's events.
    fn path_until(
        &self,
        connected: &Connected,
        within: Duration,
        want: impl Fn(&PathInfo) -> bool + Send + Sync + 'static,
    ) -> Result<Option<PathInfo>> {
        let session = connected.session.clone();
        on(&self.phone_side, async move {
            timeout(within, path_until(&session, want))
                .await
                .ok()
                .transpose()
        })
    }

    /// The computer's row for `device`, as its list of devices shows it.
    fn listed(&self, device: &str) -> Result<crate::phones::Phone> {
        crate::phones::phones(&self.core)?
            .into_iter()
            .find(|phone| phone.id == device)
            .context("the phone is not listed")
    }

    /// Waits until Settings has been told a row for `device` that `want`
    /// takes. Each side watches its own path: the computer writes a change
    /// to the row, then tells Settings, at its own pace after the phone has
    /// seen it.
    fn told_until(
        &self,
        device: &str,
        what: &str,
        want: impl Fn(&Value) -> bool + Send + Sync + 'static,
    ) -> Result<()> {
        let statuses = self.statuses.clone();
        let device = device.to_owned();
        let what = what.to_owned();
        on(&self.computer, async move {
            let mut told = statuses.0.subscribe();
            timeout(
                WAIT,
                told.wait_for(|statuses| {
                    statuses.last().is_some_and(|status| {
                        status["phones"].as_array().is_some_and(|phones| {
                            phones
                                .iter()
                                .any(|listed| listed["id"] == device.as_str() && want(listed))
                        })
                    })
                }),
            )
            .await
            .with_context(|| format!("Settings was never told {what}"))??;
            anyhow::Ok(())
        })
    }
}

/// A phone app's session.
struct Connected {
    device: String,
    _phone: Arc<Phone>,
    app: Arc<PhoneClient>,
    session: Arc<Session>,
}

/// Reads `session` until its path is one `want` takes.
async fn path_until(session: &Session, want: impl Fn(&PathInfo) -> bool) -> Result<PathInfo> {
    let now = session.path();
    if want(&now) {
        return Ok(now);
    }
    loop {
        match session.recv().await? {
            SessionEvent::PathChanged { path } if want(&path) => return Ok(path),
            _ => {}
        }
    }
}

fn direct(path: &PathInfo) -> bool {
    path.kind == PathKind::Direct
}

/// Two easy NATs: the phone reaches the computer through its relay, and
/// hole punching then gets a direct path to the computer's router's public
/// address, which both ends record.
#[test]
#[ignore = "nightly: network namespaces"]
fn two_nats_hole_punch_to_a_direct_path() -> Result<()> {
    in_namespaces("netns_tests::two_nats_hole_punch_to_a_direct_path", || {
        let net = Net::build(Nat::Easy, EASY_PHONE)?;
        let world = World::start(Some(net.connections(json!({}))), None)?;
        let phone = world.connect(&net)?;
        let started = std::time::Instant::now();
        let path = world.path_until(&phone, WAIT, direct)?.with_context(|| {
            format!(
                "hole punching never reached a direct path: the computer {:?}, the phone {:?}",
                crate::phone_endpoint::state(),
                phone.app.diagnostics()
            )
        })?;
        eprintln!(
            "hole punching reached a direct path in {:?}",
            started.elapsed()
        );
        ensure!(
            path.remote.starts_with(&format!("{COMPUTER_PUBLIC}:")),
            "direct, but to {}",
            path.remote
        );
        world.call(&phone, 1)?;
        world.told_until(&phone.device, "the direct path", |listed| {
            listed["connected"] == true && listed["path"] == "direct"
        })?;
        let listed = world.listed(&phone.device)?;
        ensure!(listed.connected, "{listed:?}");
        ensure!(listed.path.as_deref() == Some("direct"), "{listed:?}");
        ensure!(listed.ip.as_deref() == Some(PHONE_PUBLIC), "{listed:?}");
        phone.app.shutdown();
        Ok(())
    })
}

/// The address a computer with no relay listens on goes and comes back, as
/// a VPN's does when it restarts. iroh cannot bind its socket again there
/// and, with no other transport left, ends its endpoint for good. The
/// daemon says it cannot listen, and once the address is back it serves
/// again with the same key on the same port. (With a relay iroh keeps its
/// endpoint, on the relay alone, and binds the socket again by itself.)
#[test]
#[ignore = "nightly: network namespaces"]
fn a_computer_whose_address_went_and_came_back_serves_again() -> Result<()> {
    in_namespaces(
        "netns_tests::a_computer_whose_address_went_and_came_back_serves_again",
        || {
            let net = Net::build(Nat::Easy, EASY_PHONE)?;
            let connections = net.connections(json!({"listen": [COMPUTER], "relays": "none"}));
            let world = World::start(Some(connections), None)?;
            let serving = |state: &EndpointState| match state {
                EndpointState::Ready { id, port, .. } => Some((id.clone(), *port)),
                _ => None,
            };
            let before = world
                .endpoint_until("ready", move |state| serving(state).is_some())
                .map(|state| serving(&state))?;

            let address = format!("{COMPUTER}/24");
            run(&["ip", "-n", "daemon", "addr", "del", &address, "dev", "eth0"])?;
            world.endpoint_until("to say it cannot listen", |state| {
                matches!(state, EndpointState::Failed { .. })
            })?;

            run(&["ip", "-n", "daemon", "addr", "add", &address, "dev", "eth0"])?;
            let after = world
                .endpoint_until("ready again", move |state| serving(state).is_some())
                .map(|state| serving(&state))?;
            ensure!(after == before, "it came back as {after:?}, not {before:?}");
            Ok(())
        },
    )
}

/// A phone behind a symmetric NAT: hole punching cannot get through, so the
/// phone stays on the relay, and its calls are answered there.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_symmetric_nat_stays_relayed() -> Result<()> {
    in_namespaces("netns_tests::a_symmetric_nat_stays_relayed", || {
        let net = Net::build(
            Nat::Easy,
            PhoneNet {
                nat: Nat::Symmetric,
                drops_udp: false,
            },
        )?;
        let world = World::start(Some(net.connections(json!({}))), None)?;
        let phone = world.connect(&net)?;
        world.call(&phone, 1)?;
        let direct = world.path_until(&phone, NO_DIRECT_WINDOW, direct)?;
        ensure!(direct.is_none(), "a symmetric NAT went direct: {direct:?}");
        let path = phone.session.path();
        ensure!(path.kind == PathKind::Relayed, "{path:?}");
        ensure!(
            path.remote.contains(RELAY_IP),
            "relayed through {}",
            path.remote
        );
        world.call(&phone, 2)?;
        let listed = world.listed(&phone.device)?;
        ensure!(listed.path.as_deref() == Some("relayed"), "{listed:?}");
        phone.app.shutdown();
        Ok(())
    })
}

/// A network that drops every UDP packet: the phone still reaches the
/// computer, through its relay over HTTPS.
#[test]
#[ignore = "nightly: network namespaces"]
fn dropped_udp_falls_back_to_the_relay_over_https() -> Result<()> {
    in_namespaces(
        "netns_tests::dropped_udp_falls_back_to_the_relay_over_https",
        || {
            let net = Net::build(
                Nat::Easy,
                PhoneNet {
                    nat: Nat::Easy,
                    drops_udp: true,
                },
            )?;
            let world = World::start(Some(net.connections(json!({}))), None)?;
            let phone = world.connect(&net)?;
            world.call(&phone, 1)?;
            let path = phone.session.path();
            ensure!(path.kind == PathKind::Relayed, "{path:?}");
            ensure!(
                path.remote.starts_with(&format!("https://{RELAY_IP}:")),
                "relayed through {}",
                path.remote
            );
            let listed = world.listed(&phone.device)?;
            ensure!(listed.path.as_deref() == Some("relayed"), "{listed:?}");
            phone.app.shutdown();
            Ok(())
        },
    )
}

/// The phone moves from one uplink to another while its calls stream, as a
/// phone leaving Wi-Fi for cellular does: the session carries on, every
/// call is answered, and the computer, which saw the phone direct from its
/// first public address before the move, sees it direct from its second
/// after.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_path_change_mid_stream_keeps_the_session() -> Result<()> {
    in_namespaces(
        "netns_tests::a_path_change_mid_stream_keeps_the_session",
        || {
            let net = Net::build(Nat::Easy, EASY_PHONE)?;
            let world = World::start(Some(net.connections(json!({}))), None)?;
            let phone = world.connect(&net)?;
            world
                .path_until(&phone, WAIT, direct)?
                .context("no direct path before the move")?;
            // The computer sees it too, from the phone's first address,
            // before anything moves: what it says after the move is news.
            world.told_until(&phone.device, "the direct path before the move", |listed| {
                listed["connected"] == true
                    && listed["path"] == "direct"
                    && listed["ip"] == PHONE_PUBLIC
            })?;
            // Calls back to back, on one session, until told to stop.
            let (stop, stopped) = tokio::sync::watch::channel(false);
            let host = world.core.state.host.clone();
            let session = phone.session.clone();
            let (streamed, stream_result) = mpsc::channel();
            world.phone_side.spawn(async move {
            let _ = streamed.send(async move {
            let mut answered = 0u64;
            let mut id = 100;
            while !*stopped.borrow() {
                id += 1;
                let call = json!({"type": "call", "host": host, "id": id, "call": "snapshot", "args": {}});
                answered_on_iroh(&session, call)
                    .await
                    .with_context(|| format!("call {id}, after {answered} answered"))?;
                answered += 1;
            }
            anyhow::Ok(answered)
            }.await);
        });
            // The move: the second uplink comes up and takes the default route,
            // and the first goes down; the app hears of it as the OS tells it.
            run(&["ip", "-n", "phone", "link", "set", "eth1", "up"])?;
            run(&[
                "ip", "-n", "phone", "route", "replace", "default", "via", "10.0.3.1",
            ])?;
            run(&["ip", "-n", "phone", "link", "set", "eth0", "down"])?;
            phone.app.network_change();
            // Settings hears where the phone is now: directly, through its
            // second NAT, once hole punching gets through again. The calls
            // stream on until then.
            let moved =
                world.told_until(&phone.device, "the direct path after the move", |listed| {
                    listed["connected"] == true
                        && listed["path"] == "direct"
                        && listed["ip"] == PHONE_SECOND_PUBLIC
                });
            stop.send_replace(true);
            let answered = stream_result
                .recv()
                .map_err(|_| anyhow!("the stream of calls ended without an answer"))??;
            moved?;
            ensure!(answered > 0, "no call was answered");
            ensure!(!phone.session.is_closed(), "the session ended");
            world.call(&phone, 1)?;
            phone.app.shutdown();
            Ok(())
        },
    )
}

/// A router with UPnP, NAT-PMP and PCP (`miniupnpd`) in front of a
/// computer behind a symmetric NAT, where nothing but a mapping lets a
/// phone in: the computer asks for a lease of at most 2 hours, the phone
/// reaches it directly through the mapping, and once phones are off the
/// endpoint that ran iroh's port mapper is closed: nothing answers through
/// the mapping, the computer sends its router nothing, and the router drops
/// the mapping when its lease ends.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_router_mapping_lets_the_phone_in_and_lapses_once_phones_are_off() -> Result<()> {
    in_namespaces(
        "netns_tests::a_router_mapping_lets_the_phone_in_and_lapses_once_phones_are_off",
        || {
            let mut net = Net::build(Nat::Symmetric, EASY_PHONE)?;
            net.start_miniupnpd()?;
            let mappings = net.watch_mappings()?;
            let requests = net.capture_port_mapping()?;
            let world = World::start(Some(net.connections(json!({"portMapping": true}))), None)?;
            let (_, port) = world.ready()?;
            // The router's own word: a forward to the computer's port.
            let forward = format!("dnat ip to {COMPUTER}:{port}");
            let added = wait_line(&mappings, WAIT, |line| {
                line.starts_with("add rule") && line.contains(&forward)
            })
            .context("the router never mapped the computer's port")?;
            let external = added
                .split_whitespace()
                .skip_while(|word| *word != "dport")
                .nth(1)
                .context("the mapping names no port")?
                .to_owned();
            let mapped = format!("{COMPUTER_PUBLIC}:{external}");
            let phone = world.connect(&net)?;
            let path = world
                .path_until(&phone, WAIT, direct)?
                .context("the phone never went direct through the mapping")?;
            ensure!(
                path.remote == mapped,
                "direct to {}, mapped {mapped}",
                path.remote
            );
            world.call(&phone, 1)?;
            phone.app.shutdown();

            // The lease the computer asked for, as it asked: at most 2
            // hours (iroh's port mapper asks 1 hour over PCP, 2 over NAT-PMP
            // and UPnP; the router may grant another), read from its
            // requests on the wire, up to a packet of the test's own.
            let marker = on(&world.computer, async {
                let socket = std::net::UdpSocket::bind((COMPUTER, 0))?;
                socket.send_to(b"river-pilot network test", (ROUTER, 5351))?;
                Ok(socket.local_addr()?.port())
            })?;
            let mark = format!("{COMPUTER}.{marker} >");
            let mut asked_so_far = Vec::new();
            loop {
                let line = requests
                    .recv_timeout(WAIT)
                    .map_err(|_| anyhow!("the test's own packet was never captured"))?;
                if line.contains(&mark) {
                    break;
                }
                asked_so_far.push(line);
            }
            let leases = requested_leases(&asked_so_far);
            eprintln!("leases asked for: {leases:?}");
            ensure!(
                !leases.is_empty(),
                "no mapping request with a lease on the wire"
            );
            ensure!(
                leases
                    .iter()
                    .all(|(_, seconds)| (1..=2 * 60 * 60).contains(seconds)),
                "a lease not of at most 2 hours: {leases:?}"
            );

            // Phones off. iroh 1.5 never releases its mapping as its
            // endpoint closes: the router keeps it until its lease ends.
            // What must hold, with that endpoint closed: nothing answers
            // through the mapping, and the computer sends its router
            // nothing.
            on(&world.computer, {
                let core = world.core.clone();
                async move {
                    crate::config::patch(&core, json!({"connections": {"phones": false}})).await
                }
            })?;
            world.endpoint_until("off", |state| matches!(state, EndpointState::Off))?;
            let captured = net.capture_port_mapping()?;
            // The mapping still forwards, to a port nothing holds: the
            // computer's own answer, port unreachable, comes back through
            // it. Or, from an iroh that releases its mapping as it closes,
            // nothing comes back, and the router said it deleted the
            // mapping's rule.
            let refused = on(&world.phone_side, {
                let mapped = mapped.clone();
                async move {
                    let socket = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await?;
                    socket.connect(mapped.as_str()).await?;
                    socket.send(b"river-pilot network test").await?;
                    let mut buffer = [0u8; 64];
                    Ok(timeout(WAIT, socket.recv(&mut buffer)).await.ok())
                }
            })?;
            match refused {
                Some(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}
                None => {
                    let handle = added
                        .split("# handle ")
                        .nth(1)
                        .context("the mapping's rule names no handle")?
                        .trim()
                        .to_owned();
                    let deleted = mappings.try_iter().any(|line| {
                        line.starts_with("delete rule")
                            && line.ends_with(&format!("handle {handle}"))
                    });
                    ensure!(
                        deleted,
                        "nothing came back through the mapping, and the router never deleted it"
                    );
                }
                other => bail!("something answered through the mapping: {other:?}"),
            }
            let marker = on(&world.computer, async {
                let socket = std::net::UdpSocket::bind((COMPUTER, 0))?;
                socket.send_to(b"river-pilot network test", (ROUTER, 5351))?;
                Ok(socket.local_addr()?.port())
            })?;
            let mark = format!("{COMPUTER}.{marker} >");
            let mut asked = Vec::new();
            loop {
                let line = captured
                    .recv_timeout(WAIT)
                    .map_err(|_| anyhow!("the test's own packet was never captured"))?;
                if line.contains(&mark) {
                    break;
                }
                if line.contains(&format!(" IP {COMPUTER}.")) {
                    asked.push(line);
                }
            }
            ensure!(
                asked.is_empty(),
                "the computer asked its router after phones went off: {asked:?}"
            );
            Ok(())
        },
    )
}

/// The lease each mapping request from the computer to its router asked
/// for, in seconds, read from the captured packets
/// ([`Net::capture_port_mapping`]): PCP and NAT-PMP requests' lifetimes,
/// and UPnP's `NewLeaseDuration`. The requests themselves, as miniupnpd
/// logs no lease for PCP or for UPnP's `AddAnyPortMapping`.
fn requested_leases(captured: &[String]) -> Vec<(&'static str, u32)> {
    let mut leases = Vec::new();
    let mut upnp = Vec::new();
    let mut lines = captured.iter().peekable();
    while let Some(line) = lines.next() {
        let mut bytes = Vec::new();
        while let Some(hex) = lines.next_if(|next| next.trim_start().starts_with("0x")) {
            for word in hex.split_whitespace().skip(1) {
                for pair in word.as_bytes().chunks(2) {
                    if let Some(byte) = std::str::from_utf8(pair)
                        .ok()
                        .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                    {
                        bytes.push(byte);
                    }
                }
            }
        }
        if !line.contains(&format!(" IP {COMPUTER}.")) {
            continue;
        }
        // Past the IP header (its length in its first byte), then UDP's 8
        // bytes or TCP's own length.
        let Some(&first) = bytes.first() else {
            continue;
        };
        let ip = usize::from(first & 0x0f) * 4;
        let payload = match bytes.get(9) {
            Some(17) => bytes.get(ip + 8..),
            Some(6) => bytes
                .get(ip + 12)
                .and_then(|offset| bytes.get(ip + usize::from(offset >> 4) * 4..)),
            _ => None,
        };
        let Some(payload) = payload else { continue };
        if line.contains(&format!("> {ROUTER}.{UPNP_HTTP}:")) {
            upnp.extend_from_slice(payload);
            continue;
        }
        if !line.contains(&format!("> {ROUTER}.5351:")) {
            continue;
        }
        let lifetime = |at: usize| {
            payload
                .get(at..at + 4)
                .map(|field| u32::from_be_bytes([field[0], field[1], field[2], field[3]]))
        };
        match payload {
            // PCP version 2, MAP request: its lifetime after the header's
            // first word.
            [2, 1, ..] => leases.extend(lifetime(4).map(|seconds| ("PCP", seconds))),
            // NAT-PMP, a UDP or TCP mapping request: its lifetime last.
            [0, 1 | 2, ..] => leases.extend(lifetime(8).map(|seconds| ("NAT-PMP", seconds))),
            _ => {}
        }
    }
    // UPnP's SOAP requests, in the order they were sent.
    let text = String::from_utf8_lossy(&upnp);
    for after in text.split("<NewLeaseDuration>").skip(1) {
        if let Some(seconds) = after
            .split('<')
            .next()
            .and_then(|seconds| seconds.trim().parse().ok())
        {
            leases.push(("UPnP", seconds));
        }
    }
    leases
}

/// Waits for a line `want` takes, at most `within`.
fn wait_line(
    lines: &mpsc::Receiver<String>,
    within: Duration,
    want: impl Fn(&str) -> bool,
) -> Result<String> {
    let deadline = std::time::Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let line = lines
            .recv_timeout(left)
            .map_err(|_| anyhow!("no such line within {within:?}"))?;
        if want(&line) {
            return Ok(line);
        }
    }
}

/// What the computer sent its router's port-mapping services, captured on
/// the router, from its start to its first network check: by then a
/// computer that maps has asked (it asks before each check starts), and
/// one that does not has had the same chance to. A last packet of the
/// test's own, captured after all of them, proves nothing earlier is still
/// unread. With it, whether the endpoint was built to map the router's port
/// at all: the cause of what the capture shows, which no window of time
/// decides.
fn asked_the_router(
    connections: Option<Value>,
    phones_toml: Option<Value>,
    net: &mut Net,
) -> Result<(Vec<String>, bool)> {
    net.start_miniupnpd()?;
    let captured = net.capture_port_mapping()?;
    let world = World::start(connections, phones_toml)?;
    world.endpoint_until("its first network check", |state| {
        matches!(
            state,
            EndpointState::Ready {
                network: Some(_),
                ..
            }
        )
    })?;
    // What the computer runs with, in the test's output.
    eprintln!(
        "connections.toml: {:?}",
        std::fs::read_to_string(crate::config::connections_path(&crate::config::file()))
    );
    let maps = crate::phone_endpoint::port_mapping()
        .borrow()
        .context("no endpoint started")?;
    let marker = on(&world.computer, async {
        let socket = std::net::UdpSocket::bind((COMPUTER, 0))?;
        socket.send_to(b"river-pilot network test", (ROUTER, 5351))?;
        Ok(socket.local_addr()?.port())
    })?;
    let mark = format!("{COMPUTER}.{marker} >");
    let mut asked = Vec::new();
    loop {
        let line = captured
            .recv_timeout(WAIT)
            .map_err(|_| anyhow!("the test's own packet was never captured"))?;
        if line.contains(&mark) {
            break;
        }
        // Only what the computer sent: the router's own announcements
        // (miniupnpd's SSDP notifies, from its inside address) are not the
        // computer asking.
        if line.contains(&format!(" IP {COMPUTER}.")) && !line.contains(&format!(".{marker}:")) {
            asked.push(line);
        }
    }
    drop(world);
    Ok((asked, maps))
}

/// A fresh computer listening everywhere, with port mapping left at its
/// default (off): it sends no UPnP, NAT-PMP or PCP packet to the router.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_fresh_computer_listening_everywhere_asks_the_router_nothing() -> Result<()> {
    in_namespaces(
        "netns_tests::a_fresh_computer_listening_everywhere_asks_the_router_nothing",
        || {
            let mut net = Net::build(Nat::Easy, EASY_PHONE)?;
            let connections = net.connections(json!({}));
            let (asked, maps) = asked_the_router(Some(connections), None, &mut net)?;
            ensure!(
                !maps,
                "a fresh computer's endpoint maps its port by default"
            );
            ensure!(
                asked.is_empty(),
                "a fresh computer with default portMapping=false asked the router: {asked:?}"
            );
            Ok(())
        },
    )
}

/// A computer moved from `phones.toml` (listening on 0.0.0.0, so on every
/// interface) keeps router port mapping off: it sends no UPnP, NAT-PMP or
/// PCP packet.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_moved_computer_asks_the_router_nothing() -> Result<()> {
    in_namespaces(
        "netns_tests::a_moved_computer_asks_the_router_nothing",
        || {
            let mut net = Net::build(Nat::Easy, EASY_PHONE)?;
            // The move takes public relays and lookup; this network's relay
            // stands in for them, chosen after the move, which keeps the rest of
            // what it wrote.
            let phones = json!({"enabled": true, "address": "0.0.0.0", "port": 7843});
            let after = json!({"relays": [net.relay_url], "lookup": "none"});
            let (asked, maps) = asked_the_router(Some(after), Some(phones), &mut net)?;
            ensure!(!maps, "a moved computer's endpoint maps its port");
            ensure!(
                asked.is_empty(),
                "a moved computer asked the router: {asked:?}"
            );
            Ok(())
        },
    )
}

/// A computer listening on chosen addresses never asks the router, even with
/// `portMapping = true`.
#[test]
#[ignore = "nightly: network namespaces"]
fn a_computer_on_chosen_addresses_asks_the_router_nothing() -> Result<()> {
    in_namespaces(
        "netns_tests::a_computer_on_chosen_addresses_asks_the_router_nothing",
        || {
            let mut net = Net::build(Nat::Easy, EASY_PHONE)?;
            let connections = net.connections(json!({"listen": [COMPUTER], "portMapping": true}));
            let (asked, maps) = asked_the_router(Some(connections), None, &mut net)?;
            ensure!(!maps, "an endpoint on chosen addresses maps its port");
            ensure!(
                asked.is_empty(),
                "a computer on chosen addresses asked the router: {asked:?}"
            );
            Ok(())
        },
    )
}
