//! Public observer bootstrap on real localhost UDP/TLS. Host identity and local
//! catalog are fixtures; these ordinary cases do not claim a native decoder.
use super::*;
use crate::session_startup::{
    Configuration, Host, Peer,
    running::{HostSession, tests::run},
    tests::support,
};
use fr_core::{authority::AuthorityPolicy, ids::*, limits::ProtocolLimits};
use fr_wire::{
    display,
    negotiation::{Capability, ControlBinding, Offer, Role},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

fn capabilities() -> Vec<Capability> {
    let mut caps: Vec<_> = [
        display::CAPABILITY,
        fr_wire::decoder::CAPABILITY,
        attachment::CAPABILITY,
        attachment::DELIVERY_CAPABILITY,
        fr_wire::clock::CAPABILITY,
    ]
    .into_iter()
    .map(|name| Capability {
        name: name.into(),
        version: 1,
        required: true,
    })
    .collect();
    caps.sort_by(|a, b| a.name.cmp(&b.name));
    caps
}
async fn initial(c: &Cx, h: &Cx, approval: bool) -> (Host, Viewer) {
    let cfg = Configuration {
        offer: Offer {
            versions: vec![0],
            profile: 1,
            profile_version: 0,
            role: Role::Observe,
            limits: ProtocolLimits::ABSOLUTE,
            capabilities: capabilities(),
        },
        binding: ControlBinding {
            id: 7,
            host_boot: HostBootId::from_raw(11),
            os_session: OsSessionId::from_raw(12),
            remote_session: RemoteSessionId::from_raw(13),
        },
        require_approval: approval,
        startup_timeout: Duration::from_secs(2),
        authority: AuthorityPolicy::plan_defaults(),
        transport: quic::Policy::default(),
    };
    let (client, host) = support::native_pair(c, "localhost", quic::ALPN).await;
    let viewer = Viewer::new(
        c.clone(),
        client.unwrap(),
        cfg.offer.clone(),
        cfg.transport,
        cfg.startup_timeout,
    )
    .unwrap();
    let host = Host::start(
        h.clone(),
        host.unwrap(),
        Peer::Fixture {
            alive: Arc::new(AtomicBool::new(true)),
            until: now(h).unwrap() + 30_000_000,
            control: false,
        },
        cfg,
    )
    .unwrap();
    (host, viewer)
}
fn no_launch() -> Launch {
    Launch::new(
        std::path::Path::new("/usr/bin/false"),
        ":0",
        None,
        fr_media::worker::Role::Present,
        81,
    )
    .unwrap()
}
fn catalog() -> Catalog {
    Catalog::new(
        1,
        &[Display {
            handle: 9,
            geometry: DisplayGeometryGeneration::INITIAL,
            x: -320,
            y: 0,
            pixel_width: 320,
            pixel_height: 240,
            logical_width: 320,
            logical_height: 240,
            scale_numerator: 1,
            scale_denominator: 1,
            rotation: 0,
        }],
        &ProtocolLimits::ABSOLUTE,
    )
    .unwrap()
}
async fn ready_host(mut host: Host) -> HostSession {
    while !host.is_complete() {
        host.drive(Duration::from_millis(1)).await.unwrap();
    }
    let mut host = host.finish().unwrap().into_running().unwrap();
    host.enable_clock_sync().unwrap();
    host
}
async fn host_turn(host: &mut HostSession, n: &mut u128) -> Result<(), super::super::Error> {
    host.drive(
        Duration::from_millis(2),
        || {
            *n += 1;
            Ok(*n)
        },
        retain,
    )
    .await
}
async fn selected_host(host: &mut HostSession, n: &mut u128) -> SelectedDisplay {
    let mut choice = host
        .select_display(catalog(), Duration::from_secs(5))
        .unwrap();
    loop {
        choice.transmit(host.io().unwrap().0).unwrap();
        choice.dispatch(host.io().unwrap().0).unwrap();
        if choice.is_complete() {
            return choice.finish(host.io().unwrap().0).unwrap();
        }
        host_turn(host, n).await.unwrap();
    }
}
#[test]
fn invalid_and_unpolled_attempts_cancel_only_their_original_viewer_scope() {
    for invalid in [false, true] {
        run(|c, h| async move {
            let (_host, viewer) = initial(&c, &h, false).await;
            let policy = if invalid {
                Policy {
                    timeout: Duration::ZERO,
                    ..Policy::default()
                }
            } else {
                Policy::default()
            };
            let attempt = viewer.observe(
                no_launch(),
                policy,
                |_| panic!("not reached"),
                |_| panic!("not reached"),
            );
            if invalid {
                assert!(matches!(attempt.await, Err(Error::InvalidConfiguration)));
            } else {
                drop(attempt);
            }
            assert!(c.checkpoint().is_err());
            assert!(h.checkpoint().is_ok());
        });
    }
}
#[test]
fn parked_attempt_uses_its_call_time_deadline_before_any_network_or_native_work() {
    run(|c, h| async move {
        let (_host, viewer) = initial(&c, &h, false).await;
        let attempt = viewer.observe(
            no_launch(),
            Policy {
                timeout: Duration::from_millis(10),
                ..Policy::default()
            },
            |_| panic!("not reached"),
            |_| panic!("not reached"),
        );
        asupersync::time::sleep(c.now(), Duration::from_millis(20)).await;
        assert!(matches!(attempt.await, Err(Error::Expired)));
        assert!(c.checkpoint().is_err());
        assert!(h.checkpoint().is_ok());
    });
}
#[test]
fn approval_notice_does_not_approve_or_open_the_display_catalog() {
    run(|c, h| async move {
        let (mut host, viewer) = initial(&c, &h, true).await;
        let notices = Arc::new(AtomicUsize::new(0));
        let seen = notices.clone();
        let attempt = viewer.observe(
            no_launch(),
            Policy {
                timeout: Duration::from_millis(120),
                ..Policy::default()
            },
            |_| panic!("catalog before approval"),
            move |_| {
                seen.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
        );
        let drive = async {
            while c.checkpoint().is_ok() {
                if host.drive(Duration::from_millis(2)).await.is_err() {
                    break;
                }
                assert!(!host.is_complete());
                assert!(host.observation_until.is_none());
            }
        };
        let (result, ()) = Box::pin(support::both(attempt, drive)).await;
        assert!(result.is_err());
        assert_eq!(notices.load(Ordering::Relaxed), 1);
    });
}
#[test]
fn pending_local_display_choice_services_renewal_without_implicit_selection() {
    run(|c, h| async move {
        let (host, viewer) = initial(&c, &h, false).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let attempt = viewer.observe(
            no_launch(),
            Policy {
                timeout: Duration::from_millis(3200),
                ..Policy::default()
            },
            move |_| {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(None)
            },
            |_| Ok(()),
        );
        let serve = async {
            let mut host = Box::pin(ready_host(host)).await;
            let control = host.observation().unwrap();
            let initial = control.deadline(Duration::from_secs(3)).unwrap().time();
            let mut selection = host
                .select_display(catalog(), Duration::from_secs(5))
                .unwrap();
            let mut n = 4000;
            let mut renewed = false;
            while c.checkpoint().is_ok() {
                if selection.transmit(host.io().unwrap().0).is_err() {
                    break;
                }
                if selection.dispatch(host.io().unwrap().0).is_err() {
                    break;
                }
                assert!(!selection.is_complete());
                renewed |= control.deadline(Duration::from_secs(3)).unwrap().time() != initial;
                if host_turn(&mut host, &mut n).await.is_err() {
                    break;
                }
            }
            renewed
        };
        let (result, renewed) = Box::pin(support::both(attempt, serve)).await;
        assert!(result.is_err());
        assert!(renewed);
        assert!(calls.load(Ordering::Relaxed) > 1);
    });
}
#[test]
fn foreign_display_binding_is_rejected_before_attaching_or_launching_decoder() {
    run(|c, h| async move {
        let (host, viewer) = initial(&c, &h, false).await;
        let attempt = viewer.observe(no_launch(), Policy::default(), |_| Ok(Some(9)), |_| Ok(()));
        let serve = async {
            let mut host = Box::pin(ready_host(host)).await;
            let mut n = 5000;
            let selected = selected_host(&mut host, &mut n).await;
            let mut binding = selected.binding(host.io().unwrap().0, 18).unwrap();
            binding.display = 10;
            let mut channel = host
                .offer_media_role(
                    quic::ChannelRequest {
                        binding,
                        ticket: attachment::Ticket(1018),
                        timeout: Duration::from_secs(2),
                    },
                    MediaRole::Configuration,
                )
                .unwrap();
            while c.checkpoint().is_ok() {
                if channel.transmit(host.io().unwrap().0, &h, || true).is_err() {
                    break;
                }
                if host_turn(&mut host, &mut n).await.is_err() {
                    break;
                }
            }
            assert!(!channel.is_complete());
        };
        let (result, ()) = Box::pin(support::both(attempt, serve)).await;
        assert!(matches!(result, Err(Error::Display(_))), "{result:?}");
        assert!(c.checkpoint().is_err());
    });
}
#[test]
fn bounded_slot_cannot_replace_or_grow_for_second_control_record() {
    use fr_transport::quic::StreamRoute;
    let route = Route::Stream(StreamRoute {
        stream: asupersync::net::StreamId(3),
        binding: 7,
        maximum: 128,
        messages: quic::Messages::SessionControl,
        priority: quic::Priority::Critical,
        outbound: false,
    });
    let mut slot = RecordSlot::new(16, route, Kind::StreamBinding).unwrap();
    let mut a = [0_u8; 16];
    a[6..8].copy_from_slice(&(Kind::StreamBinding as u16).to_be_bytes());
    assert_eq!(slot.receive(route, &a), Ok(Disposition::Consumed));
    let mut b = a;
    b[15] = 3;
    assert_eq!(slot.receive(route, &b), Ok(Disposition::Blocked));
    assert_eq!(&slot.bytes[..slot.len], &a);
    assert_eq!(slot.bytes.len(), 16);
}

#[test]
fn successful_native_completion_cannot_cancel_the_inflight_network_turn() {
    run(|c, h| async move {
        let (mut host, mut viewer) =
            crate::session_startup::running::tests::pair_initialized(&c, &h, vec![], |_| {}).await;
        let original = viewer.io().unwrap().0.binding();
        let budget = Budget::new(
            c.clone(),
            Policy {
                timeout: Duration::from_millis(200),
                network_turn: Duration::from_millis(20),
            },
        )
        .unwrap();
        let mut n = 9000;
        let native = async {
            asupersync::time::sleep(c.now(), Duration::from_millis(1)).await;
            Ok(7_u8)
        };
        let (result, network) = Box::pin(support::both(
            during(&mut viewer, &budget, native),
            host.drive(
                Duration::from_millis(30),
                || {
                    n += 1;
                    Ok(n)
                },
                retain,
            ),
        ))
        .await;
        assert_eq!(result, Ok(7));
        network.unwrap();
        assert!(
            !viewer.is_closed(),
            "healthy decoder completion dropped session drive"
        );
        assert!(viewer.io().unwrap().0.is_bound_to(&original));
        viewer.check().unwrap();
    });
}
#[test]
fn total_bootstrap_expiry_fences_before_dropping_pending_foreign_work() {
    struct ForeignWait {
        cx: Cx,
        fenced: Arc<AtomicBool>,
    }
    impl Future for ForeignWait {
        type Output = Result<u8, decoder_startup::Error>;
        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }
    impl Drop for ForeignWait {
        fn drop(&mut self) {
            self.fenced
                .store(self.cx.checkpoint().is_err(), Ordering::Release);
        }
    }
    run(|c, h| async move {
        let (mut host, mut viewer) =
            crate::session_startup::running::tests::pair_initialized(&c, &h, vec![], |_| {}).await;
        let fenced = Arc::new(AtomicBool::new(false));
        let budget = Budget::new(
            c.clone(),
            Policy {
                timeout: Duration::from_millis(25),
                ..Policy::default()
            },
        )
        .unwrap();
        let mut n = 10_000;
        let serve = async {
            while c.checkpoint().is_ok() {
                if host_turn(&mut host, &mut n).await.is_err() {
                    break;
                }
            }
        };
        let (result, ()) = Box::pin(support::both(
            during(
                &mut viewer,
                &budget,
                ForeignWait {
                    cx: c.clone(),
                    fenced: fenced.clone(),
                },
            ),
            serve,
        ))
        .await;
        assert!(matches!(result, Err(Error::Expired)));
        assert!(
            fenced.load(Ordering::Acquire),
            "foreign work dropped before scope was fenced"
        );
        // The fence is immediate even between healthy network turns. The
        // borrowed session must reject access and materialize terminal state;
        // public observe owns and drops this session on the same error.
        assert!(viewer.io().is_err());
        assert!(viewer.is_closed());
    });
}
#[test]
fn abandoning_an_already_open_sessions_observer_cannot_leave_its_connection_live() {
    run(|c, h| async move {
        let (_host, viewer) = crate::session_startup::running::tests::pair_initialized(
            &c,
            &h,
            capabilities(),
            |_| {},
        )
        .await;
        drop(viewer.observe(no_launch(), Policy::default(), |_| {
            panic!("unpolled selection")
        }));
        assert!(c.checkpoint().is_err());
        assert!(h.checkpoint().is_ok());
    });
}

#[test]
fn deferred_renderer_is_one_use_gets_selected_geometry_and_keeps_renewal_alive() {
    run(|c, h| async move {
        let (host, viewer) = initial(&c, &h, false).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let original = viewer.control();
        let attempt = viewer.observe_with_renderer(
            move |display, stop| async move {
                assert_eq!(count.fetch_add(1, Ordering::Relaxed), 0);
                assert_eq!(display, catalog().displays()[0]);
                assert!(!stop.is_stopped());
                std::future::pending::<Result<Launch, ()>>().await
            },
            Policy {
                timeout: Duration::from_millis(3200),
                ..Policy::default()
            },
            None,
            |_| Ok(Some(9)),
            |_| Ok(()),
        );
        let serve = async {
            let mut host = Box::pin(ready_host(host)).await;
            let control = host.observation().unwrap();
            let initial = control.deadline(Duration::from_secs(3)).unwrap().time();
            let mut n = 7000;
            let _selected = selected_host(&mut host, &mut n).await;
            let mut renewed = false;
            while !original.is_stopped() {
                renewed |= control.deadline(Duration::from_secs(3)).unwrap().time() != initial;
                if host_turn(&mut host, &mut n).await.is_err() {
                    break;
                }
            }
            renewed
        };
        let (result, renewed) = Box::pin(support::both(attempt, serve)).await;
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(renewed);
        assert!(original.is_stopped());
    });
}

#[test]
fn queued_catalog_cannot_block_clock_reply_or_select_before_observation_is_measured() {
    run(|c, h| async move {
        let (mut host, viewer) = initial(&c, &h, false).await;
        let allowed = Arc::new(AtomicBool::new(false));
        let chosen = Arc::new(AtomicUsize::new(0));
        let rendered = Arc::new(AtomicUsize::new(0));
        let choose_allowed = allowed.clone();
        let render_allowed = allowed.clone();
        let choose_count = chosen.clone();
        let render_count = rendered.clone();
        let original = viewer.control();
        let attempt = viewer.observe_with_renderer(
            move |display, stop| async move {
                assert!(render_allowed.load(Ordering::Acquire));
                assert_eq!(display, catalog().displays()[0]);
                assert!(!stop.is_stopped());
                render_count.fetch_add(1, Ordering::AcqRel);
                Err(()) // Stop at the real factory boundary; no native codec fixture.
            },
            Policy::default(),
            None,
            move |_| {
                assert!(choose_allowed.load(Ordering::Acquire));
                choose_count.fetch_add(1, Ordering::AcqRel);
                Ok(Some(9))
            },
            |_| Ok(()),
        );
        let serve = async {
            while !host.is_complete() {
                host.drive(Duration::from_millis(1)).await.unwrap();
            }
            let mut host = host.finish().unwrap().into_running().unwrap();
            let control = host.observation().unwrap();
            let mut selection = host
                .select_display(catalog(), Duration::from_secs(2))
                .unwrap();
            let held_until = now(&h).unwrap() + 100_000;
            let mut queued = false;
            // Put the actual catalog onto the ordered wire before enabling
            // the host exchange. Only bounded native I/O runs in this phase.
            while now(&h).unwrap() < held_until {
                let (q, _) = host.io().unwrap();
                queued |= selection.transmit(q).unwrap();
                selection.dispatch(q).unwrap();
                assert!(!selection.is_complete());
                assert_eq!(chosen.load(Ordering::Acquire), 0);
                assert_eq!(rendered.load(Ordering::Acquire), 0);
                q.drive(&h, Duration::from_millis(1), || control.check().is_ok())
                    .await
                    .unwrap();
            }
            assert!(queued, "catalog never entered real transport custody");
            allowed.store(true, Ordering::Release);
            host.enable_clock_sync().unwrap();
            let mut nonce = 9000;
            while !original.is_stopped() {
                if selection.dispatch(host.io().unwrap().0).is_err() {
                    break;
                }
                if host_turn(&mut host, &mut nonce).await.is_err() {
                    break;
                }
            }
        };
        let (result, ()) = Box::pin(support::both(attempt, serve)).await;
        assert!(matches!(result, Err(Error::Application)), "{result:?}");
        assert_eq!(chosen.load(Ordering::Acquire), 1);
        assert_eq!(rendered.load(Ordering::Acquire), 1);
    });
}

#[test]
fn deferred_renderer_is_not_called_before_approval_or_by_an_unpolled_attempt() {
    for unpolled in [true, false] {
        run(|c, h| async move {
            let (host, viewer) = initial(&c, &h, true).await;
            let original = viewer.control();
            let attempt = viewer.observe_with_renderer(
                |_, _| async { panic!("renderer before local approval") },
                Policy {
                    timeout: Duration::from_millis(120),
                    ..Policy::default()
                },
                None,
                |_| panic!("selection before approval"),
                |_| Ok(()),
            );
            if unpolled {
                drop(attempt);
            } else {
                let serve = async {
                    let mut host = host;
                    while c.checkpoint().is_ok() {
                        if host.drive(Duration::from_millis(1)).await.is_err() {
                            break;
                        }
                    }
                };
                let (result, ()) = Box::pin(support::both(attempt, serve)).await;
                assert!(matches!(result, Err(Error::Expired)), "{result:?}");
            }
            assert!(original.is_stopped());
        });
    }
}

#[test]
fn deferred_renderer_expiry_fences_before_dropping_local_factory_state() {
    struct LocalState {
        original: streaming::StreamingViewerControl,
        checked: Arc<AtomicBool>,
    }
    impl Drop for LocalState {
        fn drop(&mut self) {
            self.checked
                .store(self.original.is_stopped(), Ordering::Release);
        }
    }
    run(|c, h| async move {
        let (host, viewer) = initial(&c, &h, false).await;
        let original = viewer.control();
        let checked = Arc::new(AtomicBool::new(false));
        // Deliberately pending foreign work retained until the common deadline.
        // This tests the real enclosing attempt's fence-before-drop ordering.
        let local = LocalState {
            original: original.clone(),
            checked: checked.clone(),
        };
        let entered = Arc::new(AtomicBool::new(false));
        let entered_factory = entered.clone();
        let attempt = viewer.observe_with_renderer(
            move |_, _| async move {
                let _local = local;
                entered_factory.store(true, Ordering::Release);
                std::future::pending::<Result<Launch, ()>>().await
            },
            Policy {
                timeout: Duration::from_millis(300),
                ..Policy::default()
            },
            None,
            |_| Ok(Some(9)),
            |_| Ok(()),
        );
        let serve = async {
            let mut host = Box::pin(ready_host(host)).await;
            let mut n = 8000;
            let _selected = selected_host(&mut host, &mut n).await;
            while c.checkpoint().is_ok() {
                if host_turn(&mut host, &mut n).await.is_err() {
                    break;
                }
            }
        };
        let (result, ()) = Box::pin(support::both(attempt, serve)).await;
        assert!(matches!(result, Err(Error::Expired)), "{result:?}");
        assert!(entered.load(Ordering::Acquire));
        assert!(checked.load(Ordering::Acquire));
        assert!(original.is_stopped());
    });
}

mod inventory;
