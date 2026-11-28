use super::*;
use crate::{
    input::{InputDelivery, InputDirection},
    negotiation::{ControlBinding, browser},
    recovery_request,
};
use fr_core::ids::{
    CodecConfigurationGeneration, DisplayGeometryGeneration, HostBootId, OsSessionId,
    RecoveryGeneration, RemoteSessionId, ViewportMappingGeneration,
};

fn binding() -> decoder::Binding {
    decoder::Binding {
        parent: ControlBinding {
            id: 9,
            host_boot: HostBootId::from_raw(11),
            os_session: OsSessionId::from_raw(12),
            remote_session: RemoteSessionId::from_raw(13),
        },
        display: 14,
        geometry: DisplayGeometryGeneration::from_raw(15),
        configuration: CodecConfigurationGeneration::from_raw(16),
        recovery: RecoveryGeneration::from_raw(17),
        viewport: ViewportMappingGeneration::from_raw(18),
    }
}

#[test]
fn recovery_requires_its_exact_optional_capability_and_original_wss_profile() {
    let current = browser::offer(browser::limits());
    let offer = browser::intersect(&current, &current).unwrap();
    let original = browser::select(&offer).unwrap();
    assert!(selected(&original));
    assert!(
        original
            .capabilities
            .iter()
            .any(|capability| capability.name == CAPABILITY && !capability.required)
    );
    for name in [
        CAPABILITY,
        browser::VIDEO_CAPABILITY,
        crate::clock::CAPABILITY,
        decoder::CAPABILITY,
    ] {
        let mut missing = original.clone();
        missing
            .capabilities
            .retain(|capability| capability.name != name);
        assert!(!selected(&missing));
        let mut wrong_version = original.clone();
        wrong_version
            .capabilities
            .iter_mut()
            .find(|capability| capability.name == name)
            .unwrap()
            .version += 1;
        assert!(!selected(&wrong_version));
    }
    let mut wrong = original.clone();
    wrong.role = Role::RequestControl;
    assert!(!selected(&wrong));
    wrong = original.clone();
    wrong.profile = 1;
    assert!(!selected(&wrong));
    wrong = original;
    wrong.profile_version += 1;
    assert!(!selected(&wrong));
}

#[test]
fn either_legacy_peer_preserves_initial_viewing_without_recovery() {
    let current = browser::offer(browser::limits());
    let mut legacy = current.clone();
    legacy
        .capabilities
        .retain(|capability| capability.name != CAPABILITY);
    for (host, peer) in [(&current, &legacy), (&legacy, &current)] {
        let offer = browser::intersect(host, peer).unwrap();
        browser::check_host(peer, &offer).unwrap();
        let selection = browser::select(&offer).unwrap();
        browser::check_selection(&selection, &offer).unwrap();
        assert!(!selected(&selection));
        assert!(
            selection
                .capabilities
                .iter()
                .any(|capability| capability.name == browser::VIDEO_CAPABILITY)
        );
    }
}

#[test]
fn successor_preserves_every_original_scope_and_never_wraps() {
    let original = binding();
    let next = next_binding(original).unwrap();
    assert_eq!(
        next,
        decoder::Binding {
            recovery: RecoveryGeneration::from_raw(18),
            ..original
        }
    );
    assert_eq!(next_binding(next).unwrap().recovery.as_raw(), 19);
    let initial = decoder::Binding {
        recovery: RecoveryGeneration::INITIAL,
        ..original
    };
    assert_eq!(next_binding(initial).unwrap().recovery.as_raw(), 1);
    let exhausted = decoder::Binding {
        recovery: RecoveryGeneration::from_raw(u64::MAX),
        ..original
    };
    assert_eq!(next_binding(exhausted), Err(WireError::ArithmeticOverflow));
    let invalid = decoder::Binding {
        parent: ControlBinding {
            id: 0,
            ..original.parent
        },
        ..original
    };
    assert_eq!(next_binding(invalid), Err(WireError::InvalidBinding));
}

#[test]
fn canonical_request_and_decoder_receipts_cannot_cross_the_recovery_barrier() {
    let original = binding();
    let next = next_binding(original).unwrap();
    let limits = browser::limits();
    let request = recovery_request::Request {
        reason: recovery_request::Reason::DecodeFailed,
        last_useful_frame: Some(42),
    };
    let mut bytes = [0; recovery_request::REQUEST_BYTES];
    let len = recovery_request::encode(
        request,
        original,
        &limits,
        &mut bytes,
        InputDirection::ViewerToHost,
        InputDelivery::Reliable,
    )
    .unwrap();
    assert_eq!(len, bytes.len());
    assert_eq!(
        recovery_request::decode(
            &bytes,
            original,
            &limits,
            InputDirection::ViewerToHost,
            InputDelivery::Reliable,
        ),
        Ok(request)
    );
    assert_eq!(
        recovery_request::decode(
            &bytes,
            next,
            &limits,
            InputDirection::ViewerToHost,
            InputDelivery::Reliable,
        ),
        Err(WireError::InvalidBinding)
    );
    for message in [
        decoder::Message::Configured,
        decoder::Message::FirstDecoded {
            frame: 43,
            decoder_micros: 100,
        },
    ] {
        let mut ack = [0; decoder::FIRST_DECODED_BYTES];
        let len = decoder::encode(
            message,
            original,
            &limits,
            &mut ack,
            InputDirection::ViewerToHost,
            InputDelivery::Reliable,
        )
        .unwrap();
        assert_eq!(
            decoder::decode(
                &ack[..len],
                next,
                &limits,
                InputDirection::ViewerToHost,
                InputDelivery::Reliable,
            ),
            Err(WireError::InvalidBinding)
        );
    }
}
