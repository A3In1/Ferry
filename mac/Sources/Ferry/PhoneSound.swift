import AVFoundation
import FerryCore

/// An Android phone's music and video sound, played on this Mac (Sound turned on for this Mac in
/// Ferry on the phone; Android asks there before it shares). Plain 16-bit PCM from the core, into
/// an AVAudioPlayerNode. More than ~300 ms queued means it fell behind, so chunks are skipped.
final class PhoneSoundPlayer: FfiAudioSink, @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let player = AVAudioPlayerNode()
    private let lock = NSLock()
    private var format: AVAudioFormat?
    private var queued = 0
    private let ended: @Sendable (String) -> Void

    init(ended: @escaping @Sendable (String) -> Void) {
        self.ended = ended
        engine.attach(player)
    }

    func onFormat(sampleRate: UInt32, channels: UInt8) {
        guard let f = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: Double(sampleRate),
                                    channels: AVAudioChannelCount(max(1, min(2, channels))), interleaved: false)
        else { return }
        player.stop()
        engine.stop()
        engine.disconnectNodeOutput(player)
        engine.connect(player, to: engine.mainMixerNode, format: f)
        do {
            try engine.start()
            player.play()
        } catch {
            logger.error("phone sound: \(error, privacy: .public)")
            return
        }
        lock.lock()
        format = f
        queued = 0
        lock.unlock()
    }

    func onChunk(ptsUs: UInt64, data: Data) {
        lock.lock()
        guard let f = format, queued < 30 else { return lock.unlock() }
        queued += 1
        lock.unlock()
        let ch = Int(f.channelCount)
        let frames = data.count / 2 / ch
        guard frames > 0, let buf = AVAudioPCMBuffer(pcmFormat: f, frameCapacity: AVAudioFrameCount(frames)),
              let out = buf.floatChannelData
        else { return done() }
        buf.frameLength = AVAudioFrameCount(frames)
        data.withUnsafeBytes { raw in
            for c in 0..<ch {
                for i in 0..<frames {
                    out[c][i] = Float(Int16(littleEndian: raw.loadUnaligned(fromByteOffset: (i * ch + c) * 2, as: Int16.self))) / 32768
                }
            }
        }
        player.scheduleBuffer(buf) { [weak self] in self?.done() }
    }

    private func done() {
        lock.lock()
        queued = max(0, queued - 1)
        lock.unlock()
    }

    func onEnd(reason: String) {
        close()
        ended(reason)
    }

    func close() {
        player.stop()
        engine.stop()
    }
}

/// A phone's sound playing here: the player and the core's session.
struct PhoneSound {
    let player: PhoneSoundPlayer
    let session: AudioSession
}

extension AppModel {
    /// Menu "Play Phone Sound" / "Stop Phone Sound".
    func togglePhoneSound(_ peer: FfiPeer) {
        if let s = phoneSounds.removeValue(forKey: peer.id) {
            s.player.close()
            Task.detached { await s.session.stop() }
            return onChange()
        }
        let player = PhoneSoundPlayer { [weak self] why in
            Task { @MainActor in
                guard let self, self.phoneSounds.removeValue(forKey: peer.id) != nil else { return }
                self.onChange()
                self.notify("\(peer.name)'s sound stopped", why) { $0.threadIdentifier = "sound" }
            }
        }
        Task {
            await ready()
            guard let node else { return showNotRunning() }
            notify("Allow it on \(peer.name)", "Android asks on the phone before it shares its sound.") { $0.threadIdentifier = "sound" }
            do {
                let session = try await node.openAudio(peerId: peer.id, sink: player)
                phoneSounds[peer.id] = PhoneSound(player: player, session: session)
                onChange()
            } catch {
                player.close()
                showAlert("\(peer.name)'s sound can't play here", "\(error)")
            }
        }
    }
}
