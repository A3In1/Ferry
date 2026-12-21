import AVFoundation
import FerryCore
import FerryLogic
import UIKit
import VideoToolbox

/// P11.1, iPhone and iPad: this device's camera on a paired computer while Ferry is open on screen
/// (iOS doesn't allow the camera in the background). AVCaptureSession into VideoToolbox (H.264,
/// or HEVC when asked), sent as Annex-B on the media channel. When Ferry leaves the screen the
/// app clears the camera source, which ends the session; the computer keeps the last frame.
final class PhoneCamera: NSObject, FfiCameraSource, AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {
    private let queue = DispatchQueue(label: "dev.ferry.camera")
    private var session: AVCaptureSession?
    private var encoder: VTCompressionSession?
    private var feed: CameraFeed?
    private var hevc = false
    private var forceKey = true
    private var start: CMTime?

    func start(peerId: String, lens: UInt8, width: UInt16, height: UInt16, fps: UInt8, codec: UInt8, feed: CameraFeed) -> String {
        guard AVCaptureDevice.authorizationStatus(for: .video) == .authorized else {
            return "Allow camera access for Ferry on the phone"
        }
        return queue.sync {
            guard session == nil else { return "The phone's camera is already in use by Ferry" }
            let position: AVCaptureDevice.Position = lens == 1 ? .front : .back
            let device = lens == 2
                ? AVCaptureDevice.DiscoverySession(deviceTypes: [.external], mediaType: .video, position: .unspecified).devices.first
                : AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: position)
            guard let device, let input = try? AVCaptureDeviceInput(device: device) else {
                return "The phone's camera couldn't start"
            }
            let s = AVCaptureSession()
            s.beginConfiguration()
            s.sessionPreset = Self.preset(width: Int(width), height: Int(height))
            guard s.canAddInput(input) else { return "The phone's camera is in use by another app" }
            s.addInput(input)
            let out = AVCaptureVideoDataOutput()
            out.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange]
            out.alwaysDiscardsLateVideoFrames = true
            out.setSampleBufferDelegate(self, queue: queue)
            guard s.canAddOutput(out) else { return "The phone's camera couldn't start" }
            s.addOutput(out)
            let rate = CMTime(value: 1, timescale: CMTimeScale(max(1, min(60, Int(fps)))))
            if (try? device.lockForConfiguration()) != nil {
                device.activeVideoMinFrameDuration = rate
                device.activeVideoMaxFrameDuration = rate
                device.unlockForConfiguration()
            }
            s.commitConfiguration()
            self.feed = feed
            hevc = codec == 2 // every iPhone and iPad on iOS 26 encodes HEVC in hardware
            forceKey = true
            start = nil
            session = s
            s.startRunning()
            return ""
        }
    }

    func stop() {
        queue.async { [self] in
            session?.stopRunning()
            session = nil
            if let e = encoder {
                VTCompressionSessionInvalidate(e)
            }
            encoder = nil
            feed = nil
        }
    }

    func keyframe() {
        queue.async { [self] in forceKey = true }
    }

    static func preset(width: Int, height: Int) -> AVCaptureSession.Preset {
        switch max(width, height) {
        case ...640: .vga640x480
        case ...1280: .hd1280x720
        case ...1920: .hd1920x1080
        default: .hd4K3840x2160
        }
    }

    // MARK: frames (on `queue`)

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let feed, let image = CMSampleBufferGetImageBuffer(sample) else { return }
        if feed.isClosed() { return stop() }
        let w = CVPixelBufferGetWidth(image), h = CVPixelBufferGetHeight(image)
        if encoder == nil {
            guard makeEncoder(width: w, height: h) else { return stop() }
            // the sensor is landscape; the computer turns it upright
            _ = feed.header(codec: hevc ? 2 : 1, width: UInt16(w), height: UInt16(h), fps: 30, rotation: 90)
        }
        guard let encoder else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sample)
        if start == nil { start = pts }
        let props: CFDictionary? = forceKey ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue!] as CFDictionary : nil
        forceKey = false
        VTCompressionSessionEncodeFrame(encoder, imageBuffer: image, presentationTimeStamp: pts, duration: .invalid,
                                        frameProperties: props, infoFlagsOut: nil) { [weak self] status, _, out in
            guard status == noErr, let out, let self else { return }
            self.queue.async { self.send(out) }
        }
    }

    private func makeEncoder(width: Int, height: Int) -> Bool {
        var e: VTCompressionSession?
        let type = hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264
        guard VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height), codecType: type,
                                         encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
                                         outputCallback: nil, refcon: nil, compressionSessionOut: &e) == noErr, let e else { return false }
        VTSessionSetProperty(e, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(e, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(e, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: 2 as CFNumber)
        VTSessionSetProperty(e, key: kVTCompressionPropertyKey_AverageBitRate, value: (width * height * 3) as CFNumber)
        VTCompressionSessionPrepareToEncodeFrames(e)
        encoder = e
        return true
    }

    private func send(_ sample: CMSampleBuffer) {
        guard let feed, let block = CMSampleBufferGetDataBuffer(sample) else { return }
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
        let key = !(attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool ?? false)
        let pts = CMSampleBufferGetPresentationTimeStamp(sample)
        let us = UInt64(max(0, CMTimeGetSeconds(CMTimeSubtract(pts, start ?? pts))) * 1_000_000)
        if key, let format = CMSampleBufferGetFormatDescription(sample) {
            let sets = parameterSets(format)
            if !sets.isEmpty, !feed.frame(ptsUs: us, flags: 2, data: AnnexB.withStartCodes(sets)) { return stop() }
        }
        var length = 0
        var pointer: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: &length,
                                          dataPointerOut: &pointer) == noErr, let pointer else { return }
        let avcc = Data(bytes: pointer, count: length)
        if !feed.frame(ptsUs: us, flags: key ? 1 : 0, data: AnnexB.fromAVCC(avcc)) { stop() }
    }

    /// SPS and PPS (and VPS for HEVC) from the encoder's format.
    private func parameterSets(_ format: CMFormatDescription) -> [Data] {
        var sets: [Data] = []
        var count = 0
        var index = 0
        while true {
            var ptr: UnsafePointer<UInt8>?
            var size = 0
            let status = hevc
                ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(format, parameterSetIndex: index, parameterSetPointerOut: &ptr,
                                                                     parameterSetSizeOut: &size, parameterSetCountOut: &count,
                                                                     nalUnitHeaderLengthOut: nil)
                : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, parameterSetIndex: index, parameterSetPointerOut: &ptr,
                                                                     parameterSetSizeOut: &size, parameterSetCountOut: &count,
                                                                     nalUnitHeaderLengthOut: nil)
            guard status == noErr, let ptr else { break }
            sets.append(Data(bytes: ptr, count: size))
            index += 1
            if index >= count { break }
        }
        return sets
    }
}
