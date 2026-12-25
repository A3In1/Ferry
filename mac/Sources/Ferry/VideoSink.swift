import AVFoundation
import CoreMedia
import FerryCore
import FerryLogic

/// Turns Annex-B frames from Rust into sample buffers for the layer (called on Rust's threads).
final class VideoSink: FfiRemoteVideo, @unchecked Sendable {
    private let layer: AVSampleBufferDisplayLayer
    private let lock = NSLock()
    private var format: CMVideoFormatDescription?
    private var parameterSets: [Data] = []
    private let askKeyframe: @Sendable () -> Void
    private(set) var size = CGSize.zero

    init(layer: AVSampleBufferDisplayLayer, askKeyframe: @escaping @Sendable () -> Void) {
        self.layer = layer
        self.askKeyframe = askKeyframe
    }

    func onHeader(codec: UInt8, width: UInt16, height: UInt16, rotation: UInt16) {
        lock.withLock { size = CGSize(width: Int(width), height: Int(height)) }
    }

    func onFrame(ptsUs: UInt64, flags: UInt8, data: Data) {
        lock.lock()
        defer { lock.unlock() }
        if flags & 2 != 0 {
            parameterSets = AnnexB.units(data).filter { [7, 8].contains(AnnexB.type($0)) }
            format = makeFormat()
            return
        }
        guard let format else { return }
        let avcc = AnnexB.avcc(data)
        guard !avcc.isEmpty, let sample = makeSample(avcc, format: format, pts: ptsUs) else { return }
        DispatchQueue.main.async { [layer, askKeyframe] in
            if layer.status == .failed {
                layer.flush()
                askKeyframe()
            }
            layer.enqueue(sample)
        }
    }

    private func makeFormat() -> CMVideoFormatDescription? {
        guard parameterSets.count >= 2 else { return nil }
        var fmt: CMVideoFormatDescription?
        let sets = parameterSets.map { [UInt8]($0) }
        let status: OSStatus = sets[0].withUnsafeBufferPointer { sps in
            sets[1].withUnsafeBufferPointer { pps in
                let ptrs = [sps.baseAddress!, pps.baseAddress!]
                let sizes = [sets[0].count, sets[1].count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: nil, parameterSetCount: 2, parameterSetPointers: ptrs, parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
            }
        }
        return status == noErr ? fmt : nil
    }

    private func makeSample(_ data: Data, format: CMVideoFormatDescription, pts: UInt64) -> CMSampleBuffer? {
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: data.count, blockAllocator: nil,
                                                 customBlockSource: nil, offsetToData: 0, dataLength: data.count, flags: 0,
                                                 blockBufferOut: &block) == noErr, let block else { return nil }
        let copied = data.withUnsafeBytes { CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0,
                                                                         dataLength: data.count) }
        guard copied == noErr else { return nil }
        var sample: CMSampleBuffer?
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMTime(value: CMTimeValue(pts), timescale: 1_000_000),
                                        decodeTimeStamp: .invalid)
        var size = data.count
        guard CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                        sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
                                        sampleSizeArray: &size, sampleBufferOut: &sample) == noErr, let sample else { return nil }
        // show as soon as it arrives: no clock, lowest latency
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary] {
            attachments.first?[kCMSampleAttachmentKey_DisplayImmediately] = true
        }
        return sample
    }
}
