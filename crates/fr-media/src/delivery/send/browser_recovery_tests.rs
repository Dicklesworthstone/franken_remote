use super::*;
use fr_core::{ids::*, limits::ProtocolLimits};
use fr_wire::{
    FrameDescriptor, PipelineState, SourceObservation,
    decoder::Binding,
    input::{InputDelivery, InputDirection},
    negotiation::ControlBinding,
    recovery_request,
};

fn cache(wss: bool) -> SendCache {
    SendCache::new(
        MediaLimits::new(ProtocolLimits::ABSOLUTE, 1150, 16_384, 64).unwrap(),
        if wss {
            MediaBindings::browser_wss(2).unwrap()
        } else {
            MediaBindings::new(1, 2, 3, 4).unwrap()
        },
        MediaEpoch {
            configuration: CodecConfigurationGeneration::INITIAL,
            recovery: RecoveryGeneration::INITIAL,
        },
        SendPolicy {
            max_recoveries_per_window: 2,
            recovery_window_micros: 1_000_000,
            ..SendPolicy::default()
        },
    )
    .unwrap()
}
fn binding(cache: &SendCache) -> Binding {
    Binding {
        parent: ControlBinding {
            id: 2,
            host_boot: HostBootId::from_raw(1),
            os_session: OsSessionId::from_raw(2),
            remote_session: RemoteSessionId::from_raw(3),
        },
        display: 4,
        geometry: DisplayGeometryGeneration::INITIAL,
        configuration: cache.epoch.configuration,
        recovery: cache.epoch.recovery,
        viewport: ViewportMappingGeneration::INITIAL,
    }
}
fn request(cache: &mut SendCache, now: u64) -> Result<RecoveryDisposition, SendError> {
    let binding = binding(cache);
    let mut bytes = [0; recovery_request::REQUEST_BYTES];
    recovery_request::encode(
        recovery_request::Request {
            reason: recovery_request::Reason::DecodeFailed,
            last_useful_frame: None,
        },
        binding,
        &ProtocolLimits::ABSOLUTE,
        &mut bytes,
        InputDirection::ViewerToHost,
        InputDelivery::Reliable,
    )
    .unwrap();
    cache.request_recovery(&bytes, binding, now)
}
fn successor(cache: &SendCache) -> MediaEpoch {
    MediaEpoch {
        recovery: cache.epoch.recovery.next().unwrap(),
        ..cache.epoch
    }
}

#[test]
fn ordered_wss_recovery_requires_an_admitted_request_and_exact_successor() {
    let mut cache = cache(true);
    let next = successor(&cache);
    assert!(cache.recover_browser_wss(next, 2, 0).is_err());
    drop(request(&mut cache, 1).unwrap());
    assert!(cache.recover_browser_wss(next, 3, 2).is_err());
    assert!(cache.recover_browser_wss(cache.epoch, 2, 3).is_err());
    assert!(
        cache
            .recover_browser_wss(
                MediaEpoch {
                    recovery: next.recovery.next().unwrap(),
                    ..next
                },
                2,
                4
            )
            .is_err()
    );
    assert!(
        cache
            .recover_browser_wss(
                MediaEpoch {
                    configuration: next.configuration.next().unwrap(),
                    ..next
                },
                2,
                5
            )
            .is_err()
    );
    // The ordinary native API still forbids compact binding reuse.
    assert!(
        cache
            .replace(next, MediaBindings::browser_wss(2).unwrap(), 6)
            .is_err()
    );
    cache.recover_browser_wss(next, 2, 7).unwrap();
    assert_eq!(cache.epoch, next);
    assert_eq!(cache.bindings, MediaBindings::browser_wss(2).unwrap());
    assert!(!cache.needs_recovery());
    assert_eq!((cache.cached_bytes(), cache.cached_pictures()), (0, 0));
}

#[test]
fn native_layout_cannot_select_the_in_place_browser_exception() {
    let mut cache = cache(false);
    drop(request(&mut cache, 0).unwrap());
    assert!(cache.recover_browser_wss(successor(&cache), 2, 1).is_err());
    assert!(cache.needs_recovery());
    assert_eq!(cache.epoch.recovery, RecoveryGeneration::INITIAL);
}

#[test]
fn recovery_does_not_refill_rate_allowance_or_authorize_an_old_packet_offer() {
    let mut cache = cache(true);
    cache
        .push(
            Progress {
                descriptor: FrameDescriptor {
                    frame: 0,
                    reference: None,
                    total_bytes: 128,
                    stride: cache.limits.fragment_stride(),
                    capture_micros: 0,
                },
                observed_micros: 0,
                observation: SourceObservation::Captured,
                pipeline: PipelineState::Running,
            },
            vec![7; 128],
            DeliveryMode::Recovery,
            0,
        )
        .unwrap();
    let mut bytes = [0; 1150];
    let old = cache.next_packet(0, &mut bytes).unwrap().unwrap();
    cache.authorize_write(&old, 0).unwrap();
    drop(request(&mut cache, 1).unwrap());
    let until = cache.next_deadline();
    for now in 2..20 {
        assert!(matches!(
            request(&mut cache, now),
            Ok(RecoveryDisposition::Coalesced)
        ));
        assert_eq!(cache.next_deadline(), until);
    }
    cache.recover_browser_wss(successor(&cache), 2, 20).unwrap();
    assert!(cache.authorize_write(&old, 21).is_err());
    assert_eq!(cache.recoveries.iter().flatten().count(), 1);
    drop(request(&mut cache, 22).unwrap());
    cache.recover_browser_wss(successor(&cache), 2, 23).unwrap();
    assert_eq!(cache.recoveries.iter().flatten().count(), 2);
    assert!(matches!(
        request(&mut cache, 24),
        Err(SendError::RecoveryLimitExceeded)
    ));
    assert_eq!(cache.tick(25), Err(SendError::Closed));
}

#[test]
fn expired_failed_chain_cannot_gain_a_new_browser_recovery_horizon() {
    let mut cache = cache(true);
    drop(request(&mut cache, 0).unwrap());
    let until = cache.next_deadline().unwrap();
    assert!(matches!(
        cache.recover_browser_wss(successor(&cache), 2, until),
        Err(SendError::Delivery(DeliveryError::RecoveryExpired))
    ));
    assert_eq!(cache.tick(until), Err(SendError::Closed));
}
