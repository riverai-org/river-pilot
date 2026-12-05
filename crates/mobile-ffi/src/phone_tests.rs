use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::{
    DaemonAddress, DeviceInfo, DeviceSigner, EndpointConfig, Lookup, PairingLink, PhoneClient,
    PhoneError, Platform, SignerError, new_transport_secret, parse_pairing_link,
};

/// A device key that is never asked to sign in these tests, and counts it
/// if it is.
#[derive(Default)]
struct NeverSigns(AtomicUsize);

impl DeviceSigner for NeverSigns {
    fn public_key(&self) -> Result<Vec<u8>, SignerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(SignerError::KeyUnavailable {
            reason: "test".into(),
        })
    }

    fn sign(&self, _message: Vec<u8>) -> Result<Vec<u8>, SignerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(SignerError::Failed {
            reason: "test".into(),
        })
    }
}

fn device() -> DeviceInfo {
    DeviceInfo {
        platform: Platform::Android,
        model: "Pixel 11".into(),
        os: "Android 17".into(),
        app_version: "1.5".into(),
    }
}

#[test]
fn the_free_functions_answer_without_a_runtime_of_the_callers() {
    assert_eq!(new_transport_secret().len(), 32);
    assert!(matches!(
        parse_pairing_link("river-pilot://pair?v=9&code=c&host=h&name=n".into()),
        Err(PhoneError::InvalidInput { .. })
    ));
    let node = river_pilot_net::SecretKey::generate().public().to_string();
    match parse_pairing_link(format!(
        "river-pilot://pair?v=2&node={node}&code=c&host=h&name=n"
    )) {
        Ok(PairingLink::V2 { daemon, .. }) => assert_eq!(daemon.endpoint_id, node),
        other => panic!("expected version 2, got {other:?}"),
    }
}

#[test]
fn a_dial_through_the_binding_ends_at_once_when_cancelled_or_dropped() {
    let signer = Arc::new(NeverSigns::default());
    let client = PhoneClient::new(
        new_transport_secret(),
        signer.clone(),
        device(),
        EndpointConfig {
            port_mapping: false,
        },
    )
    .unwrap();
    // A UDP port nothing answers on, held for the test.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let nowhere = DaemonAddress {
        endpoint_id: river_pilot_net::SecretKey::generate().public().to_string(),
        relays: Vec::new(),
        lookup: Lookup::None,
        addrs: vec![silent.local_addr().unwrap().to_string()],
    };
    let waiting = tokio::runtime::Runtime::new().unwrap();
    let dial = client.connect(nowhere.clone(), None);
    dial.cancel();
    assert!(matches!(
        waiting.block_on(dial.next()),
        Err(PhoneError::Cancelled)
    ));
    drop(client.connect(nowhere, None));
    client.shutdown();
    waiting.block_on(client.closed());
    assert_eq!(
        signer.0.load(Ordering::SeqCst),
        0,
        "the device key was never asked"
    );
}

#[test]
fn a_wrong_transport_secret_is_refused() {
    assert!(matches!(
        PhoneClient::new(
            vec![1; 16],
            Arc::new(NeverSigns::default()),
            device(),
            EndpointConfig { port_mapping: true },
        ),
        Err(PhoneError::InvalidInput { .. })
    ));
}

#[test]
fn a_pairing_link_never_prints_its_code() {
    let node = river_pilot_net::SecretKey::generate().public().to_string();
    let code = "c2VjcmV0LWNvZGUtdGhhdC1pcy10aGlydHktdHdvLWI";
    let pin = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
    for link in [
        format!("river-pilot://pair?v=2&node={node}&code={code}&host=h&name=n"),
        format!(
            "river-pilot://pair?v=1&url=wss%3A%2F%2Fh%3A1%2Fclient&pin={pin}&code={code}&host=h&name=n"
        ),
    ] {
        let read = parse_pairing_link(link).unwrap();
        assert!(!format!("{read:?}").contains(code), "{read:?}");
    }
}

/// The binding's welcome hands the app the fallback apart from `wss`, each
/// as the phone read it.
#[test]
fn the_binding_s_welcome_carries_the_fallback_apart_from_wss() {
    let welcome = crate::phone::Welcome::from(river_pilot_phone_client::Welcome {
        device: "d1".into(),
        host_id: "h1".into(),
        host_name: "Ada's Mac".into(),
        relays: Vec::new(),
        lookup: river_pilot_phone_client::Lookup::None,
        addrs: Vec::new(),
        wss: Some(river_pilot_phone_client::WssAddress {
            url: "wss://192.168.1.5:8722/client".into(),
            pin: vec![1; 32],
        }),
        fallback: Some(river_pilot_phone_client::WssAddress {
            url: "wss://ada.tail1234.ts.net:7843/client".into(),
            pin: vec![2; 32],
        }),
    });
    assert_eq!(
        welcome.wss,
        Some(crate::phone::WssAddress {
            url: "wss://192.168.1.5:8722/client".into(),
            pin: vec![1; 32],
        })
    );
    assert_eq!(
        welcome.fallback,
        Some(crate::phone::WssAddress {
            url: "wss://ada.tail1234.ts.net:7843/client".into(),
            pin: vec![2; 32],
        })
    );
}

/// Polls `future` to its end on this thread, with no tokio runtime here:
/// as a Swift or Kotlin executor polls the binding's futures.
fn poll_outside_tokio<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "no tokio runtime on this thread"
    );
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::park();
    }
}

/// The apps poll the binding's futures on executors of their own, with no
/// tokio runtime: each one still resolves, and none panics for want of one.
#[test]
fn the_bindings_futures_resolve_on_an_executor_that_is_not_tokio() {
    let client = PhoneClient::new(
        new_transport_secret(),
        Arc::new(NeverSigns::default()),
        device(),
        EndpointConfig {
            port_mapping: false,
        },
    )
    .unwrap();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let nowhere = DaemonAddress {
        endpoint_id: river_pilot_net::SecretKey::generate().public().to_string(),
        relays: Vec::new(),
        lookup: Lookup::None,
        addrs: vec![silent.local_addr().unwrap().to_string()],
    };
    let dial = client.connect(nowhere, None);
    dial.cancel();
    assert!(matches!(
        poll_outside_tokio(dial.next()),
        Err(PhoneError::Cancelled)
    ));
    client.shutdown();
    poll_outside_tokio(client.closed());
}
