//! Real UDP/TLS and the production observation/clock owners. Identity, short
//! authority policy and entropy are private fixtures, not live-tailnet or native
//! display qualification.
use super::*;
use crate::{
    media::renewal::ObservationRenewal,
    session_startup::{OpenedSession, StreamingViewerControl},
};
use fr_core::time::HostDuration;
use fr_wire::negotiation::Capability;

struct Clocked {
    host: OpenedSession,
    host_clock: ClockSync,
    viewer: ViewerSession,
    early: StreamingViewerControl,
}

async fn configured(c: &Cx, h: &Cx) -> Clocked {
    let mut configuration = config(false);
    configuration.offer.role = Role::Observe;
    configuration.offer.capabilities = vec![Capability {
        name: fr_wire::clock::CAPABILITY.into(),
        version: fr_wire::clock::VERSION,
        required: true,
    }];
    // A shorter genuine host grant makes expiry regressions quick without
    // changing a deadline after issuance or manufacturing a correlation.
    configuration.authority.authorization_lifetime =
        HostDuration::from_millis_checked(1_000).unwrap();
    let (client, host) = network::native_pair(c, "localhost", quic::ALPN).await;
    let peer = Peer::Fixture {
        alive: Arc::new(AtomicBool::new(true)),
        until: now(h).unwrap() + 30_000_000,
        control: false,
    };
    let mut viewer = Viewer::new(
        c.clone(),
        client.unwrap(),
        configuration.offer.clone(),
        configuration.transport,
        Duration::from_secs(2),
    )
    .unwrap();
    let early = viewer.control();
    let mut host = Host::start(h.clone(), host.unwrap(), peer, configuration).unwrap();
    ready(&mut host, &mut viewer, false).await;
    let mut host = host.finish().unwrap();
    let host_clock = ClockSync::from_opened(&mut host).unwrap();
    let mut viewer = viewer.finish().unwrap();
    viewer.enable_clock_sync(ClockPolicy::default()).unwrap();
    Clocked {
        host,
        host_clock,
        viewer,
        early,
    }
}

impl Clocked {
    async fn round(&mut self) {
        let (transport, _) = self.host.io().unwrap();
        self.host_clock.receive(transport, no_other).unwrap();
        self.host_clock.service(transport).unwrap();
        let (a, b) = Box::pin(network::both(
            self.host_clock.drive(transport, Duration::from_millis(1)),
            self.viewer.drive(Duration::from_millis(1), no_other),
        ))
        .await;
        a.unwrap();
        b.unwrap();
    }

    async fn measure(&mut self, c: &Cx) {
        let end = now(c).unwrap() + 500_000;
        while self.viewer.clock_correlation().unwrap().is_none() {
            assert!(now(c).unwrap() < end, "actual clock reply was not measured");
            Box::pin(self.round()).await;
        }
        assert!(self.viewer.observation.local_deadline_us().is_some());
        // Flush original clock-reply/ACK custody before the expiry scenarios.
        for _ in 0..8 {
            Box::pin(self.round()).await;
        }
    }
}

async fn past(cx: &Cx, until: u64) {
    let delay = until.saturating_sub(now(cx).unwrap()) + 2_000;
    asupersync::time::sleep(cx.now(), Duration::from_micros(delay)).await;
}

#[test]
fn original_startup_bound_survives_finish_without_clock_evidence() {
    run(|c, h| async move {
        let (mut host, mut viewer) = pair(&c, &h, false).await;
        let original = viewer.startup.as_ref().unwrap().deadline_us();
        let early = viewer.control();
        ready(&mut host, &mut viewer, false).await;
        let mut host = host.finish().unwrap();
        let control = host.observation().unwrap();
        let mut viewer = viewer.finish().unwrap();
        assert_eq!(viewer.startup_until, original);
        assert_eq!(viewer.deadline(), original);
        assert!(viewer.heard_until > original);
        assert!(!early.is_stopped());

        past(&c, original).await;
        // No viewer turn is needed to expire its original native handle.
        assert!(early.is_stopped());
        assert_eq!(viewer.check(), Err(Error::Expired));
        assert!(viewer.is_closed());
        assert!(
            control.check().is_ok(),
            "the independent 3s host grant remains live"
        );
    });
}

#[test]
fn delayed_wire_offer_and_queued_response_do_not_renew_observation() {
    run(|c, h| async move {
        let mut pair = Box::pin(configured(&c, &h)).await;
        Box::pin(pair.measure(&c)).await;
        let original_local = pair.viewer.deadline();
        let control = pair.host.observation().unwrap();
        let original_host = control.observation_until().unwrap();
        let binding = pair.host.binding();
        let limits = pair.host.selection().limits;
        let (transport, routes) = pair.host.io().unwrap();
        let mut renewal =
            ObservationRenewal::new(control.clone(), transport, routes, limits).unwrap();

        while now(&c).unwrap() < original_local.saturating_sub(200_000) {
            Box::pin(pair.round()).await;
        }
        let mut response_seen = false;
        while !response_seen {
            assert!(
                now(&c).unwrap() < original_local,
                "delayed challenge did not arrive"
            );
            let (transport, _) = pair.host.io().unwrap();
            renewal
                .service(transport, || {
                    Ok(crate::session_startup::tests::unique_nonce())
                })
                .unwrap();
            pair.host_clock
                .receive(transport, |route, bytes| {
                    assert_eq!(route, Route::Stream(routes.inbound));
                    assert!(matches!(
                        authority::decode(
                            bytes,
                            authority::Binding {
                                channel: binding.id,
                                session: binding.remote_session,
                            },
                            &limits,
                            InputDirection::ViewerToHost,
                            InputDelivery::Reliable,
                        ),
                        Ok(Message::Response {
                            scope: Scope::Observation,
                            ..
                        })
                    ));
                    response_seen = true;
                    // The actual response reached the host, but its canonical
                    // renewal owner deliberately has NOT consumed it.
                    Ok(Disposition::Blocked)
                })
                .unwrap();
            pair.host_clock.service(transport).unwrap();
            if !response_seen {
                let (a, b) = Box::pin(network::both(
                    pair.host_clock.drive(transport, Duration::from_millis(1)),
                    pair.viewer.drive(Duration::from_millis(1), no_other),
                ))
                .await;
                a.unwrap();
                b.unwrap();
            }
        }

        assert_eq!(renewal.renewed_until(), None);
        assert_eq!(control.observation_until().unwrap(), original_host);
        assert!(pair.viewer.responder.response_deadline().is_none());
        assert!(pair.viewer.heard_until > original_local);
        assert!(pair.viewer.deadline() <= original_local);
        let until = pair.viewer.deadline();
        past(&c, until).await;
        assert!(
            pair.early.is_stopped(),
            "retained native work must expire without polling"
        );
        assert_eq!(pair.viewer.check(), Err(Error::Expired));
        assert!(pair.viewer.is_closed());
    });
}

#[test]
fn measured_clock_survives_handoff_to_the_original_external_dispatcher() {
    run(|c, h| async move {
        let mut pair = Box::pin(configured(&c, &h)).await;
        assert_eq!(pair.viewer.clock_correlation().unwrap(), None);
        let mut external = pair.viewer.clock.take().unwrap();
        pair.viewer.retain_clock(&external).unwrap();
        let end = now(&c).unwrap() + 500_000;
        while pair.viewer.clock_correlation().unwrap().is_none() {
            assert!(
                now(&c).unwrap() < end,
                "handoff lost the original clock reader"
            );
            external.service(&mut pair.viewer.transport).unwrap();
            let (transport, _) = pair.host.io().unwrap();
            pair.host_clock.receive(transport, no_other).unwrap();
            pair.host_clock.service(transport).unwrap();
            let (a, b) = Box::pin(network::both(
                pair.host_clock.drive(transport, Duration::from_millis(1)),
                pair.viewer.drive(Duration::from_millis(1), |route, bytes| {
                    external
                        .dispatch_record(route, bytes)
                        .map_err(|_| ())?
                        .ok_or(())
                }),
            ))
            .await;
            a.unwrap();
            b.unwrap();
        }
        let sample = pair.viewer.clock_correlation().unwrap().unwrap();
        assert_eq!(
            external.correlation(&mut pair.viewer.transport).unwrap(),
            Some(sample)
        );
        assert!(pair.viewer.observation.local_deadline_us().is_some());
        assert!(!pair.early.is_stopped());
        external.stop();
        assert!(pair.early.is_stopped());
        assert!(pair.viewer.check().is_err());
        assert!(pair.viewer.is_closed());
    });
}

#[test]
fn confirmed_expiry_fences_native_send_receive_drive_and_channel_admission() {
    for entry in 0..4 {
        run(move |c, h| async move {
            let mut pair = Box::pin(configured(&c, &h)).await;
            Box::pin(pair.measure(&c)).await;
            let until = pair.viewer.deadline();
            past(&c, until).await;
            let mut dispatched = false;
            let result = match entry {
                0 => pair.viewer.tick(|_, _| {
                    dispatched = true;
                    Ok(Disposition::Consumed)
                }),
                1 => pair.viewer.send_response(),
                2 => {
                    Box::pin(pair.viewer.drive(Duration::from_millis(1), |_, _| {
                        dispatched = true;
                        Ok(Disposition::Consumed)
                    }))
                    .await
                }
                _ => pair
                    .viewer
                    .accept_media_channel(&[], Duration::from_millis(1))
                    .map(|_| ()),
            };
            assert_eq!(result, Err(Error::Expired));
            assert!(!dispatched);
            assert!(pair.viewer.is_closed());
            assert!(pair.early.is_stopped());
            assert_eq!(pair.viewer.check(), Err(Error::Expired));
        });
    }
}
