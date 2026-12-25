import SwiftUI

/// What the phone-camera window shows over the picture.
@MainActor @Observable final class PhoneCameraState {
    enum Phase: Equatable {
        case starting, live
        case stopped(String)
    }

    var phase = Phase.starting
    var front = false
}

/// Over the video: one flip button where a phone's camera has it, and what's happening when there's no live picture.
struct PhoneCameraOverlay: View {
    let state: PhoneCameraState
    let flip: () -> Void
    let restart: () -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            switch state.phase {
            case .live:
                EmptyView()
            case .starting:
                VStack(spacing: 12) {
                    ProgressView().controlSize(.small)
                    Text(state.front ? "Starting the front camera…" : "Starting the back camera…")
                }
            case let .stopped(why):
                Color.black.opacity(0.65)
                VStack(spacing: 16) {
                    Text(why).font(.title3.weight(.semibold)).multilineTextAlignment(.center)
                        .fixedSize(horizontal: false, vertical: true)
                    Button(action: restart) {
                        Text("Start again").fontWeight(.medium).foregroundStyle(.black)
                            .padding(.horizontal, 18).padding(.vertical, 8)
                            .background(.white, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .keyboardShortcut(.defaultAction)
                }
                .frame(maxWidth: 260)
                .padding(24)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay(alignment: .bottom) { flipButton.padding(.bottom, 24) }
        .foregroundStyle(.white)
        .ignoresSafeArea()
    }

    private var flipButton: some View {
        let name = state.front ? "Switch to the back camera" : "Switch to the front camera"
        return Button(action: flip) {
            Image(systemName: "arrow.triangle.2.circlepath")
                .font(.system(size: 19, weight: .medium))
                .rotationEffect(.degrees(state.front ? 180 : 0))
                .animation(reduceMotion ? nil : .spring(duration: 0.45), value: state.front)
                .frame(width: 48, height: 48)
                .background(.black.opacity(0.45), in: Circle())
                .overlay(Circle().strokeBorder(.white.opacity(0.25)))
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .disabled(state.phase == .starting)
        .opacity(state.phase == .starting ? 0.5 : 1)
        .keyboardShortcut("f", modifiers: [])
        .help("\(name) (F)")
        .accessibilityLabel(name)
    }
}
