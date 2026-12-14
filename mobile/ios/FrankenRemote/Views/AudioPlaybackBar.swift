import SwiftUI

/// Playback is independent of keyboard/pointer control. Off stops this owner;
/// only a fresh connection can enable it again.
struct AudioPlaybackBar: View {
    @ObservedObject var session: RemoteSession

    var body: some View {
        if session.playbackRequested,
           !session.phase.isEnded || !session.audioStatus.cleanupComplete {
            HStack(spacing: 10) {
                Button {
                    session.setAudioMuted(!session.audioStatus.muted)
                } label: {
                    Image(systemName: session.audioStatus.muted || session.audioStatus.volumePercent == 0
                          ? "speaker.slash.fill" : "speaker.wave.2.fill")
                }
                .disabled(!session.audioStatus.adjustable || session.phase.isEnded)
                .accessibilityLabel(session.audioStatus.muted ? "Unmute host audio" : "Mute host audio")
                Text(session.audioStatus.title(ended: session.phase.isEnded))
                    .font(.caption)
                    .lineLimit(2)
                if session.audioStatus.adjustable && !session.phase.isEnded {
                    Slider(value: Binding(get: { Double(session.audioStatus.volumePercent) },
                                          set: { session.setAudioVolume($0) }), in: 0...100, step: 1)
                        .frame(minWidth: 60, maxWidth: 120)
                        .accessibilityLabel("Host audio volume")
                        .accessibilityValue("\(session.audioStatus.volumePercent) percent")
                    Button("Off") { session.stopAudio() }
                        .accessibilityLabel("Stop host audio for this connection")
                }
            }
            .padding(.horizontal, 12).padding(.vertical, 8)
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 12))
        }
    }
}
