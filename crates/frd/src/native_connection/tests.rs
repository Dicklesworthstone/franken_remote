//! Real UDP/TLS and production startup; ordinary tests use private peer fixtures.
//! The explicit namespace module exercises `Client::run` and actual `LocalAPI` reads.
use super::*;
use crate::session_startup::test_network as network;
use asupersync::types::Budget;
use fr_core::limits::ProtocolLimits;
use fr_wire::negotiation::Role;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    task::Waker,
};
mod client_abort;
mod machine_link_routes;
mod namespace;
pub(super) fn roots() -> Vec<Certificate> {
    vec![Certificate::from_der(
        std::fs::read(network::pki().join("ca.der")).unwrap(),
    )]
}
pub(super) fn offer() -> Offer {
    Offer {
        versions: vec![0],
        profile: 1,
        profile_version: 0,
        role: Role::Observe,
        limits: ProtocolLimits::ABSOLUTE,
        capabilities: vec![],
    }
}
#[test]
fn supplied_machine_link_is_not_an_authenticated_pin() {
    let name = HostName::parse("desktop.example.ts.net").unwrap();
    let route = HostPin::from_addresses(name, vec!["fd7a:115c:a1e0::17".parse().unwrap()]).unwrap();
    let client = Client::named_at(route.clone(), roots(), Duration::from_secs(3)).unwrap();
    let watch = client.pin_watch().unwrap();
    assert_eq!(client.pin(), Some(route.clone()));
    assert_eq!(watch.observed(), None);
    drop(client);
    assert_eq!(watch.get(), Some(route));
    assert_eq!(watch.observed(), None);
}

#[test]
fn explicit_local_trust_rejects_empty_or_peer_leaf_roots() {
    let api = LocalApi::installed();
    assert!(matches!(
        Client::new(api.clone(), vec![], Duration::from_secs(3)),
        Err(Error::Tailnet(fr_tailnet::Error::InvalidTrustStore))
    ));
    let leaf = Certificate::from_der(std::fs::read(network::pki().join("leaf.der")).unwrap());
    assert!(matches!(
        Client::new(api, vec![leaf], Duration::from_secs(3)),
        Err(Error::Tailnet(fr_tailnet::Error::InvalidTrustStore))
    ));
}
#[test]
fn address_family_selection_uses_only_exact_verified_sets_without_fallback() {
    let local = [
        "100.64.0.1".parse().unwrap(),
        "fd7a:115c:a1e0::1".parse().unwrap(),
    ];
    let peer = [
        "100.64.0.2".parse().unwrap(),
        "fd7a:115c:a1e0::2".parse().unwrap(),
    ];
    for (family, i) in [(AddressFamily::Ipv4, 0), (AddressFamily::Ipv6, 1)] {
        let cfg = Configuration {
            family,
            port: 9443,
            ..Configuration::default()
        };
        let route = select_route(&local, &peer, cfg).unwrap();
        assert_eq!(route.local, local[i]);
        assert_eq!(route.remote, SocketAddr::new(peer[i], 9443));
    }
    assert_eq!(
        select_route(
            &local[..1],
            &peer,
            Configuration {
                family: AddressFamily::Ipv6,
                ..Configuration::default()
            }
        ),
        Err(Error::AddressFamilyUnavailable)
    );
    assert_eq!(
        select_route(
            &local,
            &peer,
            Configuration {
                port: 0,
                ..Configuration::default()
            }
        ),
        Err(Error::InvalidConfiguration)
    );
}

#[test]
fn automatic_address_selection_prefers_ipv6_and_keeps_one_verified_ipv4_alternative() {
    let local = [
        "fd7a:115c:a1e0::1".parse().unwrap(),
        "100.64.0.1".parse().unwrap(),
    ];
    let peer = [
        "fd7a:115c:a1e0::2".parse().unwrap(),
        "100.64.0.2".parse().unwrap(),
    ];
    let cfg = Configuration::default();
    let (primary, alternate) = select_routes(&local, &peer, cfg).unwrap();
    assert_eq!(primary.local, local[0]);
    assert_eq!(primary.remote, SocketAddr::new(peer[0], cfg.port));
    assert_eq!(alternate.unwrap().local, local[1]);
    assert_eq!(
        alternate.unwrap().remote,
        SocketAddr::new(peer[1], cfg.port)
    );
    let (ipv6, alternate) = select_routes(&local[..1], &peer, cfg).unwrap();
    assert_eq!(ipv6.local, local[0]);
    assert!(alternate.is_none());
    let (ipv4, alternate) = select_routes(&local[1..], &peer, cfg).unwrap();
    assert_eq!(ipv4.local, local[1]);
    assert_eq!(ipv4.remote, SocketAddr::new(peer[1], cfg.port));
    assert!(alternate.is_none());
    assert_eq!(
        select_routes(&local[..1], &peer[1..], cfg),
        Err(Error::AddressFamilyUnavailable)
    );
    for family in [AddressFamily::Ipv4, AddressFamily::Ipv6] {
        let explicit = Configuration { family, ..cfg };
        let (route, alternate) = select_routes(&local, &peer, explicit).unwrap();
        assert_eq!(route, select_route(&local, &peer, explicit).unwrap());
        assert!(alternate.is_none(), "explicit family selection is binding");
    }
}
#[test]
fn real_tls_connection_keeps_its_guard_through_approval_and_running_viewer() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    let hc = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        let live = Arc::new(AtomicBool::new(true));
        let (native, host_native) =
            network::native_pair(&cx, "localhost", fr_transport::quic::ALPN).await;
        let check = live.clone();
        let mut viewer = join_viewer(
            &cx,
            native.unwrap(),
            Arc::new(move || check.load(Ordering::Acquire)),
            offer(),
            Configuration::default(),
        )
        .unwrap();
        let mut host = crate::session_startup::connection_test_host(
            hc.clone(),
            host_native.unwrap(),
            offer(),
            Policy::default(),
        );
        let mut approved = false;
        for _ in 0..500 {
            let (a, b) = Box::pin(network::both(
                host.drive(Duration::from_millis(1)),
                viewer.drive(Duration::from_millis(1)),
            ))
            .await;
            a.unwrap();
            b.unwrap();
            if !approved && viewer.approval().is_some() {
                assert!(!viewer.is_complete());
                host.approval().unwrap().decide(true).unwrap();
                approved = true;
            }
            if host.is_complete() && viewer.is_complete() {
                break;
            }
        }
        assert!(approved && host.is_complete() && viewer.is_complete());
        let mut running = viewer.finish().unwrap();
        let (q, _) = running.io().unwrap();
        live.store(false, Ordering::Release);
        assert_eq!(
            q.tick(&cx, || true),
            Err(fr_transport::quic::Error::Unauthorized)
        );
        assert!(q.is_closed());
    });
}
#[test]
fn unpolled_connector_run_cancels_only_its_dedicated_scope() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    let unrelated = runtime.request_cx_with_budget(Budget::INFINITE);
    let api = LocalApi::new("/tmp/fr-unpolled-must-not-contact.sock").unwrap();
    let mut client = Client::new(api, roots(), Duration::from_secs(3)).unwrap();
    let called = Arc::new(AtomicBool::new(false));
    let app_called = called.clone();
    drop(client.run(
        cx.clone(),
        PeerSelector::Name("unused.fixture.ts.net"),
        Configuration::default(),
        offer(),
        move |_| {
            app_called.store(true, Ordering::Release);
            async {}
        },
    ));
    assert!(cx.checkpoint().is_err());
    assert!(unrelated.checkpoint().is_ok());
    assert!(!called.load(Ordering::Acquire));
}
#[test]
fn incompatible_native_windows_are_rejected_before_localapi_or_socket_work() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        let api = LocalApi::new("/tmp/fr-invalid-policy-must-not-contact.sock").unwrap();
        let mut client = Client::new(api, roots(), Duration::from_secs(3)).unwrap();
        let cfg = Configuration {
            transport: Policy {
                stream_window: 16_384,
                ..Policy::default()
            },
            ..Configuration::default()
        };
        let result = client
            .run(
                cx,
                PeerSelector::Name("unused.fixture.ts.net"),
                cfg,
                offer(),
                |_| async { panic!("invalid configuration cannot start application") },
            )
            .await;
        assert!(matches!(result, Err(Error::InvalidConfiguration)));
    });
}
struct PendingApplication {
    cx: Cx,
    dropped: Arc<AtomicBool>,
}
impl Future for PendingApplication {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        Poll::Pending
    }
}
impl Drop for PendingApplication {
    fn drop(&mut self) {
        assert!(self.cx.checkpoint().is_err());
        self.dropped.store(true, Ordering::Release);
    }
}
#[test]
fn target_failure_fences_before_dropping_pending_application_work() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        let dropped = Arc::new(AtomicBool::new(false));
        let result = run_application(
            &cx,
            async { Err(fr_tailnet::Error::IdentityChanged) },
            PendingApplication {
                cx: cx.clone(),
                dropped: dropped.clone(),
            },
        )
        .await;
        assert_eq!(
            result,
            Err(Error::Tailnet(fr_tailnet::Error::IdentityChanged))
        );
        assert!(dropped.load(Ordering::Acquire));
    });
}
async fn ending_application(
    cx: &Cx,
    ended: Result<(), fr_tailnet::Error>,
    message: &'static str,
) -> Result<&'static str, Error> {
    let stopped = AtomicBool::new(false);
    let service = poll_fn(|_| {
        if stopped.load(Ordering::Acquire) {
            Poll::Ready(ended)
        } else {
            Poll::Pending
        }
    });
    let application = async {
        stopped.store(true, Ordering::Release);
        message
    };
    run_application(cx, service, application).await
}
#[test]
fn a_lease_the_application_stopped_while_finishing_is_the_reported_cause() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        // A real destination failure discovered by the ending application wins
        // over its less specific transport refusal.
        assert_eq!(
            ending_application(
                &cx,
                Err(fr_tailnet::Error::Expired),
                "transport unauthorized"
            )
            .await,
            Err(Error::Tailnet(fr_tailnet::Error::Expired))
        );
    });
}
#[test]
fn a_lease_cancelled_by_the_ending_session_leaves_the_session_cause() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        // Normal service completion or teardown cancellation is not a cause.
        for ended in [Err(fr_tailnet::Error::Cancelled), Ok(())] {
            assert_eq!(
                ending_application(&cx, ended, "view stale").await,
                Ok("view stale")
            );
        }
    });
}
#[test]
fn returning_a_value_ends_target_scope_and_abandoned_scope_fences_before_drop() {
    let runtime = network::runtime();
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    runtime.block_on(async {
        assert_eq!(
            run_application(&cx, std::future::pending(), async { 17 }).await,
            Ok(17)
        );
        assert!(cx.checkpoint().is_err());
    });
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    let dropped = Arc::new(AtomicBool::new(false));
    let work = PendingApplication {
        cx: cx.clone(),
        dropped: dropped.clone(),
    };
    let mut task = Context::from_waker(Waker::noop());
    let mut scope = Box::pin(Scoped {
        cx: cx.clone(),
        application: cx.clone(),
        inner: Box::pin(async move {
            work.await;
            Ok::<_, Error>(())
        }),
    });
    assert!(scope.as_mut().poll(&mut task).is_pending());
    drop(scope);
    assert!(dropped.load(Ordering::Acquire));
}
