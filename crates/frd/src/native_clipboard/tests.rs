//! Application cause/cleanup ordering with an explicit already-retired endpoint.
//! A stopped seed runs a real worker thread; no native factory or OS effect runs.
use super::*;
use crate::test_support::{
    attachment, authority,
    transport_support::{clock, runtime},
};
use fr_core::clipboard::{Binding as Scope, Endpoint as Source, Publication, Receipt, Stamp};
use fr_transport::quic::clipboard::ClipboardChannel;
use fr_wire::attachment::MediaRole;

struct Retired {
    reason: Option<Error>,
    receipt: Option<Received>,
}
impl Endpoint for Retired {
    fn retire(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn retired(&self) -> bool {
        true
    }
    fn reason(&self) -> Option<Error> {
        self.reason
    }
    fn take_worker(&mut self) -> Option<WorkerSeed> {
        panic!("retired endpoint cannot open a worker")
    }
    fn switches(&self) -> Option<(ClipboardSwitch, ClipboardSwitch)> {
        None
    }
    fn received(&mut self) -> Result<Option<Received>, Error> {
        Ok(self.receipt.take())
    }
}

fn application(cleanup: Result<(), Error>) -> Application {
    let mut app = Application::new(Configuration {
        timeout: Duration::from_secs(2),
        consent: true,
        launch: None,
        before_native: None,
    });
    app.started = true;
    // Exact externally visible state after collect_cleanup collected the
    // original worker, before turn observes the endpoint's retired tombstone.
    {
        let mut state = app.control.lock();
        state.status.phase = Phase::Running;
        state.status.cleanup = Cleanup::Finished(cleanup);
        state.status.reason = cleanup.err();
    }
    app
}

fn collect(app: &mut Application, reason: Option<Error>) {
    let receipt = Received::Consumed(Some(Receipt {
        stamp: Stamp {
            id: 901,
            source: Source::Host,
            sequence: 1,
        },
        publication: Publication::SubmittedToOs,
    }));
    let mut endpoint = Retired {
        reason,
        receipt: Some(receipt),
    };
    app.turn(&mut endpoint, |_, _, _| {
        panic!("original attachment must not restart")
    })
    .unwrap();
    assert_eq!(app.control.status().phase, Phase::Retired);
    assert_eq!(app.control.take_received(), Some(receipt));
    assert!(app.control.take_received().is_none());
    app.close();
}

#[test]
fn receive_expiry_precedes_collection_of_a_finished_fenced_worker() {
    runtime().block_on(Box::pin(async {
        let cx = Cx::current().unwrap();
        let mut link = attachment::Link::new(&cx).await;
        let _input = link.attach(&cx, 9, MediaRole::Input).await;
        let (h, _c) = link.attach(&cx, 10, MediaRole::Clipboard).await;
        let grant = authority::grant(&cx);
        let host = authority::host(grant);
        let lane = ClipboardChannel::new(
            &link.h,
            h,
            Scope {
                session: grant.request.parent.remote_session,
                lease: grant.lease,
            },
        )
        .unwrap();
        let (mut bridge, seed) =
            crate::clipboard_quic::Bridge::host(cx.clone(), &link.h, lane, &host, true).unwrap();
        seed.control().stop();
        let task = seed
            .spawn::<crate::clipboard_process::RemoteClipboard, _, _>(
                || panic!("fenced seed must never open a native clipboard"),
                || Ok(901),
            )
            .unwrap();
        let mut app = application(Ok(()));
        app.task = Some(task);
        app.control.lock().status.cleanup = Cleanup::Pending;
        let until = clock(&cx) + 1_000_000;
        while !app.task.as_ref().unwrap().is_finished() {
            assert!(clock(&cx) < until);
            asupersync::time::sleep(cx.now(), Duration::from_millis(1)).await;
        }
        // The actual thread has completed, but turn has not collected it yet.
        collect(&mut app, Some(Error::ReceiveExpired));
        let status = app.control.status();
        assert_eq!(status.reason, Some(Error::ReceiveExpired));
        assert_eq!(
            status.cleanup,
            Cleanup::Finished(Err(Error::Session(
                fr_wire::clipboard::session::SessionError::Clipboard(
                    fr_core::clipboard::Error::Closed
                )
            )))
        );
        assert!(app.task.is_none());
        bridge.retire(&mut link.h).unwrap();
    }));
}

#[test]
fn receive_expiry_does_not_replace_a_specific_earlier_native_or_authority_failure() {
    for earlier in [
        Error::Native,
        Error::NativeCleanup,
        Error::NativeSetup(PlatformError::Unavailable),
        Error::HandoffExpired,
        Error::SwitchChanged,
        Error::Controller(fr_client::clipboard::Error::Expired),
    ] {
        let mut app = application(Err(earlier));
        collect(&mut app, Some(Error::ReceiveExpired));
        let status = app.control.status();
        assert_eq!(status.reason, Some(earlier));
        assert_eq!(status.cleanup, Cleanup::Finished(Err(earlier)));
    }
}

#[test]
fn an_ordinary_retirement_cannot_replace_a_collected_worker_failure() {
    for reason in [None, Some(Error::Closed), Some(Error::SwitchChanged)] {
        let mut app = application(Err(Error::Native));
        collect(&mut app, reason);
        assert_eq!(app.control.status().reason, Some(Error::Native));
    }
}

fn shutdown_reasons() -> [Error; 7] {
    use fr_client::{clipboard::Error as Controller, input::presentation::Error as Presentation};
    use fr_wire::clipboard::session::SessionError;
    let closed = SessionError::Clipboard(fr_core::clipboard::Error::Closed);
    [
        Error::Closed,
        Error::Cancelled,
        Error::Session(closed),
        Error::Controller(Controller::Stopped),
        Error::Controller(Controller::Session(closed)),
        Error::Presentation(Presentation::Clipboard(Controller::Stopped)),
        Error::Presentation(Presentation::Clipboard(Controller::Session(closed))),
    ]
}

#[test]
fn privacy_stop_survives_session_cancellation_and_original_owner_cleanup() {
    for earlier in std::iter::once(None).chain(shutdown_reasons().map(Some)) {
        let mut app = application(Ok(()));
        let control = app.control();
        control.lock().status.reason = earlier;
        control.stop_for_privacy();
        assert_eq!(control.status().reason, Some(Error::SwitchChanged));
        assert!(!control.status().enabled);
        assert_eq!(control.set_enabled(true), Err(Error::Closed));
        control.stop();
        collect(&mut app, Some(Error::Cancelled));
        control.stop_for_privacy();
        assert_eq!(control.status().reason, Some(Error::SwitchChanged));
        assert_eq!(control.status().cleanup, Cleanup::Finished(Ok(())));
        assert_eq!(control.status().phase, Phase::Closed);
    }
}

#[test]
fn privacy_stop_keeps_specific_native_and_authority_failure_evidence() {
    for earlier in [
        Error::Native,
        Error::NativeCleanup,
        Error::Panicked,
        Error::NativeSetup(PlatformError::Unavailable),
        Error::Controller(fr_client::clipboard::Error::Expired),
    ] {
        let mut app = application(Err(earlier));
        let control = app.control();
        control.stop_for_privacy();
        collect(&mut app, Some(Error::Cancelled));
        assert_eq!(control.status().reason, Some(earlier));
        assert_eq!(control.status().cleanup, Cleanup::Finished(Err(earlier)));
        assert!(!control.status().enabled);
    }
}

#[test]
fn ordinary_session_stop_does_not_claim_a_user_privacy_choice() {
    for earlier in std::iter::once(None).chain(shutdown_reasons().map(Some)) {
        let mut app = application(Ok(()));
        let control = app.control();
        control.lock().status.reason = earlier;
        control.stop();
        assert_eq!(control.status().reason, earlier);
        collect(&mut app, Some(Error::Closed));
        assert_eq!(control.status().reason, Some(Error::Closed));
        assert_eq!(control.status().cleanup, Cleanup::Finished(Ok(())));
    }
}

#[test]
fn session_and_privacy_stops_fence_the_original_worker_without_losing_their_reason() {
    for privacy in [false, true] {
        runtime().block_on(Box::pin(async move {
            let cx = Cx::current().unwrap();
            let mut link = attachment::Link::new(&cx).await;
            let _input = link.attach(&cx, 9, MediaRole::Input).await;
            let (h, _c) = link.attach(&cx, 10, MediaRole::Clipboard).await;
            let grant = authority::grant(&cx);
            let host = authority::host(grant);
            let lane = ClipboardChannel::new(
                &link.h,
                h,
                Scope {
                    session: grant.request.parent.remote_session,
                    lease: grant.lease,
                },
            )
            .unwrap();
            let (mut bridge, seed) =
                crate::clipboard_quic::Bridge::host(cx.clone(), &link.h, lane, &host, true)
                    .unwrap();
            let local = bridge.switches().0;
            let mut app = application(Ok(()));
            let control = app.control();
            {
                let mut state = control.lock();
                state.status.phase = Phase::Negotiating;
                state.status.cleanup = Cleanup::Pending;
                state.switch = Some(local.clone());
                state.stop = Some(seed.control());
            }
            assert!(local.is_enabled());
            if privacy {
                control.stop_for_privacy();
            } else {
                control.stop();
            }
            assert!(!local.is_enabled());
            assert_eq!(control.set_enabled(true), Err(Error::Closed));
            app.task = Some(
                seed.spawn::<crate::clipboard_process::RemoteClipboard, _, _>(
                    || panic!("stopped owner must never open a native clipboard"),
                    || Ok(901),
                )
                .unwrap(),
            );
            let until = clock(&cx) + 1_000_000;
            while !app.task.as_ref().unwrap().is_finished() {
                assert!(clock(&cx) < until);
                asupersync::time::sleep(cx.now(), Duration::from_millis(1)).await;
            }
            collect(&mut app, privacy.then_some(Error::ReceiveExpired));
            if privacy {
                assert_eq!(control.status().reason, Some(Error::SwitchChanged));
            } else {
                assert!(control.status().reason.is_none_or(ordinary_shutdown));
            }
            let Cleanup::Finished(Err(error)) = control.status().cleanup else {
                panic!("the original pre-open fence has its own collected result");
            };
            assert!(ordinary_shutdown(error));
            assert!(app.task.is_none());
            assert!(!local.is_enabled());
            bridge.retire(&mut link.h).unwrap();
        }));
    }
}

#[test]
fn a_specific_retirement_refines_generic_worker_shutdown() {
    for earlier in shutdown_reasons() {
        let mut app = application(Err(earlier));
        collect(&mut app, Some(Error::ReceiveExpired));
        assert_eq!(app.control.status().reason, Some(Error::ReceiveExpired));
        assert_eq!(
            app.control.status().cleanup,
            Cleanup::Finished(Err(earlier))
        );
    }
}

#[test]
fn completed_native_failure_refines_generic_stop_without_rewriting_cleanup() {
    runtime().block_on(Box::pin(async {
        let cx = Cx::current().unwrap();
        let mut link = attachment::Link::new(&cx).await;
        let _input = link.attach(&cx, 9, MediaRole::Input).await;
        let (h, _c) = link.attach(&cx, 10, MediaRole::Clipboard).await;
        let grant = authority::grant(&cx);
        let host = authority::host(grant);
        let lane = ClipboardChannel::new(
            &link.h,
            h,
            Scope {
                session: grant.request.parent.remote_session,
                lease: grant.lease,
            },
        )
        .unwrap();
        let (mut bridge, seed) =
            crate::clipboard_quic::Bridge::host(cx.clone(), &link.h, lane, &host, true).unwrap();
        let mut app = application(Ok(()));
        let control = app.control();
        app.task = Some(
            seed.spawn::<crate::clipboard_process::RemoteClipboard, _, _>(
                || Err(PlatformError::Unavailable),
                || Ok(901),
            )
            .unwrap(),
        );
        {
            let mut state = control.lock();
            state.status.cleanup = Cleanup::Pending;
            // The endpoint's generic stop was observed before collecting the
            // original native factory's actual failure.
            state.status.reason = Some(Error::Controller(fr_client::clipboard::Error::Stopped));
        }
        let until = clock(&cx) + 1_000_000;
        while !app.task.as_ref().unwrap().is_finished() {
            assert!(clock(&cx) < until);
            asupersync::time::sleep(cx.now(), Duration::from_millis(1)).await;
        }
        app.close();
        let failure = Error::NativeSetup(PlatformError::Unavailable);
        assert_eq!(control.status().reason, Some(failure));
        assert_eq!(control.status().cleanup, Cleanup::Finished(Err(failure)));
        assert!(!ordinary_shutdown(failure));
        assert!(app.task.is_none());
        bridge.retire(&mut link.h).unwrap();
    }));
}
