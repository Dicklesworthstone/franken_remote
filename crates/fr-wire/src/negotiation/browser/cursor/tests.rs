use super::*;
use crate::{
    cursor::{POSITION_FLAG_VISIBLE, encode_cursor_position},
    negotiation::{Capability, Role, browser},
};
use fr_core::ids::{
    CodecConfigurationGeneration, DisplayGeometryGeneration, HostBootId, OsSessionId,
    RecoveryGeneration, RemoteSessionId, ViewportMappingGeneration,
};

fn binding() -> (ControlBinding, decoder::Binding) {
    let parent = ControlBinding {
        id: 7,
        host_boot: HostBootId::from_raw(11),
        os_session: OsSessionId::from_raw(12),
        remote_session: RemoteSessionId::from_raw(13),
    };
    let view = decoder::Binding {
        parent: ControlBinding { id: 9, ..parent },
        display: 14,
        geometry: DisplayGeometryGeneration::from_raw(15),
        configuration: CodecConfigurationGeneration::from_raw(16),
        recovery: RecoveryGeneration::from_raw(17),
        viewport: ViewportMappingGeneration::from_raw(18),
    };
    (parent, view)
}

fn position(view: decoder::Binding) -> TimedPosition {
    TimedPosition {
        sampled_host_us: 300_000,
        position: CursorPosition {
            shape_id: 42,
            x: -27,
            y: 123,
            geometry_generation: view.geometry.as_raw(),
            sequence: 5,
            flags: POSITION_FLAG_VISIBLE,
        },
    }
}

#[test]
fn optional_cursor_requires_selected_full_display_wss_observation() {
    let mut offer = browser::offer(browser::limits());
    // The codec can land before the complete runtime advertises the capability.
    if !offer.capabilities.iter().any(|c| c.name == CAPABILITY) {
        offer.capabilities.push(Capability {
            name: CAPABILITY.to_owned(),
            version: VERSION,
            required: false,
        });
    }
    offer.capabilities.sort_by(|a, b| a.name.cmp(&b.name));
    let selection = browser::select(&offer).unwrap();
    assert!(selected(&selection));
    assert!(
        !selection
            .capabilities
            .iter()
            .find(|c| c.name == CAPABILITY)
            .unwrap()
            .required
    );

    let mut absent = selection.clone();
    absent.capabilities.retain(|c| c.name != CAPABILITY);
    assert!(!selected(&absent));
    let mut no_display = selection.clone();
    no_display
        .capabilities
        .retain(|c| c.name != crate::display::CAPABILITY);
    assert!(!selected(&no_display));
    let mut unknown = selection.clone();
    unknown
        .capabilities
        .iter_mut()
        .find(|c| c.name == CAPABILITY)
        .unwrap()
        .version += 1;
    assert!(!selected(&unknown));
    let mut control = selection.clone();
    control.role = Role::RequestControl;
    assert!(!selected(&control));
    let mut native = selection;
    native.profile = 1;
    assert!(!selected(&native));

    let mut legacy = offer.clone();
    legacy.capabilities.retain(|c| c.name != CAPABILITY);
    let intersection = browser::intersect(&offer, &legacy).unwrap();
    assert!(!selected(&browser::select(&intersection).unwrap()));
}

#[test]
fn position_and_consumption_ack_bind_control_header_and_complete_original_view() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let value = position(view);
    let mut bytes = [0; POSITION_BYTES];
    assert_eq!(POSITION_BYTES, 161);
    assert_eq!(
        encode_position(value, parent, view, &limits, &mut bytes),
        Ok(POSITION_BYTES)
    );
    assert_eq!(
        browser::record_kind(&bytes, MAX_RECORD_BYTES, parent.id),
        Ok(Kind::CursorPosition)
    );
    assert_eq!(decode_position(&bytes, parent, view, &limits), Ok(value));

    let mut ack = [0; ACK_BYTES];
    assert_eq!(ACK_BYTES, 132);
    assert_eq!(
        encode_ack(value.position.sequence, parent, view, &limits, &mut ack),
        Ok(ACK_BYTES)
    );
    assert_eq!(
        browser::record_kind(&ack, MAX_RECORD_BYTES, parent.id),
        Ok(Kind::CursorAcknowledged)
    );
    assert_eq!(
        decode_ack(&ack, parent, view, &limits),
        Ok(value.position.sequence)
    );
    assert!(
        Record::decode_bounded(&ack, MAX_RECORD_BYTES, parent.id, Some(Channel::Video)).is_err()
    );
    assert!(
        Record::decode_bounded(&bytes, MAX_RECORD_BYTES, parent.id, Some(Channel::Control))
            .is_err()
    );

    let mut changed = [view; 9];
    changed[0].parent.id += 1;
    changed[1].parent.host_boot = HostBootId::from_raw(21);
    changed[2].parent.os_session = OsSessionId::from_raw(22);
    changed[3].parent.remote_session = RemoteSessionId::from_raw(23);
    changed[4].display += 1;
    changed[5].geometry = DisplayGeometryGeneration::from_raw(25);
    changed[6].configuration = CodecConfigurationGeneration::from_raw(26);
    changed[7].recovery = RecoveryGeneration::from_raw(27);
    changed[8].viewport = ViewportMappingGeneration::from_raw(28);
    for foreign in changed {
        assert!(decode_position(&bytes, parent, foreign, &limits).is_err());
        assert!(decode_ack(&ack, parent, foreign, &limits).is_err());
    }
    let foreign_parent = ControlBinding {
        id: parent.id + 1,
        ..parent
    };
    assert!(decode_position(&bytes, foreign_parent, view, &limits).is_err());
    assert!(decode_ack(&ack, foreign_parent, view, &limits).is_err());
}

#[test]
fn timed_browser_positions_never_parse_as_native_cursor_v1_or_reverse() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let value = position(view);
    let mut browser_bytes = [0; POSITION_BYTES];
    encode_position(value, parent, view, &limits, &mut browser_bytes).unwrap();
    // Even with matching compact binding and logical channel, the payloads
    // cannot be confused. Native v1 remains exactly its original 53 bytes.
    assert!(
        crate::cursor::decode_position_record(&browser_bytes, parent.id, MAX_RECORD_BYTES).is_err()
    );
    let mut native = [0; crate::cursor::CURSOR_POSITION_RECORD_BYTES];
    assert_eq!(
        encode_cursor_position(&value.position, parent.id, MAX_RECORD_BYTES, &mut native),
        Ok(53)
    );
    assert!(decode_position(&native, parent, view, &limits).is_err());
    assert!(decode_ack(&browser_bytes, parent, view, &limits).is_err());
}

#[test]
fn malformed_times_sequences_flags_lengths_and_channel_headers_refuse() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let value = position(view);
    let mut bytes = [0; POSITION_BYTES];
    encode_position(value, parent, view, &limits, &mut bytes).unwrap();
    for length in 0..bytes.len() {
        assert!(decode_position(&bytes[..length], parent, view, &limits).is_err());
    }
    let mut trailing = bytes.to_vec();
    trailing.push(0);
    assert!(decode_position(&trailing, parent, view, &limits).is_err());

    let mut no_time = bytes;
    no_time[HEADER_BYTES + VIEW_BYTES..HEADER_BYTES + VIEW_BYTES + 8].fill(0);
    assert!(decode_position(&no_time, parent, view, &limits).is_err());
    let mut no_sequence = bytes;
    no_sequence[POSITION_BYTES - 9..POSITION_BYTES - 1].fill(0);
    assert!(decode_position(&no_sequence, parent, view, &limits).is_err());
    let mut bad_flags = bytes;
    bad_flags[POSITION_BYTES - 1] = 0x80;
    assert!(decode_position(&bad_flags, parent, view, &limits).is_err());
    let mut wrong_geometry = bytes;
    let geometry = HEADER_BYTES + VIEW_BYTES + 8 + 12;
    wrong_geometry[geometry..geometry + 8].fill(0);
    assert!(decode_position(&wrong_geometry, parent, view, &limits).is_err());
    let mut wrong_channel = bytes;
    wrong_channel[6..8].copy_from_slice(&(Kind::Repair as u16).to_be_bytes());
    assert!(decode_position(&wrong_channel, parent, view, &limits).is_err());

    let mut invalid = value;
    invalid.sampled_host_us = 0;
    assert!(encode_position(invalid, parent, view, &limits, &mut bytes).is_err());
    invalid = value;
    invalid.position.geometry_generation += 1;
    assert!(encode_position(invalid, parent, view, &limits, &mut bytes).is_err());
    invalid = value;
    invalid.position.flags = 0x80;
    assert!(encode_position(invalid, parent, view, &limits, &mut bytes).is_err());

    let mut ack = [0; ACK_BYTES];
    assert!(encode_ack(0, parent, view, &limits, &mut ack).is_err());
    encode_ack(5, parent, view, &limits, &mut ack).unwrap();
    for length in 0..ack.len() {
        assert!(decode_ack(&ack[..length], parent, view, &limits).is_err());
    }
    ack[ACK_BYTES - 8..].fill(0);
    assert!(decode_ack(&ack, parent, view, &limits).is_err());
}
