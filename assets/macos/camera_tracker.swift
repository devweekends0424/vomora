import AppKit
import AVFoundation
import CoreVideo
import Foundation
import ImageIO
import Vision

private let outputLock = NSLock()

private func emit(_ value: [String: Any]) {
    guard JSONSerialization.isValidJSONObject(value),
          let data = try? JSONSerialization.data(withJSONObject: value, options: [.fragmentsAllowed])
    else { return }
    outputLock.lock()
    defer { outputLock.unlock() }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([0x0a]))
}

private func aspectRatio(_ points: [CGPoint]?) -> Double? {
    guard let points, points.count >= 4 else { return nil }
    let minX = points.map(\.x).min() ?? 0
    let maxX = points.map(\.x).max() ?? 0
    let minY = points.map(\.y).min() ?? 0
    let maxY = points.map(\.y).max() ?? 0
    let width = Double(maxX - minX)
    let height = Double(maxY - minY)
    guard width.isFinite, height.isFinite, width > 0.0001 else { return nil }
    return height / width
}

private func bounded(_ value: Double, lower: Double = 0, upper: Double = 1) -> Double {
    guard value.isFinite else { return lower }
    return min(max(value, lower), upper)
}

// A lightweight geometry cue for a mouth-corner smile shape, not an emotion
// classifier. Only the normalized scalar leaves the frame-processing callback.
private func smileCue(_ points: [CGPoint]?, mouthOpen: Double) -> Double? {
    guard let points, points.count >= 8,
          let minX = points.map(\.x).min(),
          let maxX = points.map(\.x).max(),
          let minY = points.map(\.y).min()
    else { return nil }
    let width = Double(maxX - minX)
    guard width > 0.0001 else { return nil }
    let middleX = (minX + maxX) / 2
    let centerBand = points.filter { abs(Double($0.x - middleX)) <= width * 0.18 }
    guard centerBand.count >= 2 else { return nil }
    let lowerCenterY = centerBand.map(\.y).min() ?? minY
    let cornerBand = width * 0.08
    let corners = points.filter {
        Double($0.x - minX) <= cornerBand || Double(maxX - $0.x) <= cornerBand
    }
    guard corners.count >= 2 else { return nil }
    let cornerMeanY = corners.map(\.y).reduce(0.0) { $0 + Double($1) } / Double(corners.count)
    let upwardCurve = (cornerMeanY - Double(lowerCenterY)) / width
    let geometryCue = bounded((upwardCurve - 0.015) / 0.12)
    return bounded(geometryCue * (1.0 - 0.45 * bounded(mouthOpen)))
}

private func armLandmarks(
    _ observation: VNHumanBodyPoseObservation,
    shoulder: VNHumanBodyPoseObservation.JointName,
    elbow: VNHumanBodyPoseObservation.JointName,
    wrist: VNHumanBodyPoseObservation.JointName
) -> [String: Any]? {
    func point(_ joint: VNHumanBodyPoseObservation.JointName) -> [String: Any]? {
        guard let recognized = try? observation.recognizedPoint(joint),
              recognized.confidence >= 0.6,
              recognized.location.x.isFinite,
              recognized.location.y.isFinite,
              (0.0...1.0).contains(recognized.location.x),
              (0.0...1.0).contains(recognized.location.y)
        else { return nil }
        return [
            "x": Double(recognized.location.x),
            "y": Double(recognized.location.y),
            "confidence": Double(recognized.confidence),
        ]
    }

    guard let shoulderPoint = point(shoulder),
          let elbowPoint = point(elbow),
          let wristPoint = point(wrist)
    else { return nil }
    return ["shoulder": shoulderPoint, "elbow": elbowPoint, "wrist": wristPoint]
}

private func armPose(_ observation: VNHumanBodyPoseObservation) -> [String: Any]? {
    var arms: [String: Any] = [:]
    if let left = armLandmarks(
        observation,
        shoulder: .leftShoulder,
        elbow: .leftElbow,
        wrist: .leftWrist
    ) {
        arms["left"] = left
    }
    if let right = armLandmarks(
        observation,
        shoulder: .rightShoulder,
        elbow: .rightElbow,
        wrist: .rightWrist
    ) {
        arms["right"] = right
    }
    return arms.isEmpty ? nil : arms
}

// Vision returns both geometries in normalized image coordinates. A single
// body result alone does not mean there is a single visible person: the
// detected body can belong to a different person than the detected face.
func cameraArmSourceMatches(
    faceCount: Int,
    bodyCount: Int,
    faceBounds: CGRect?,
    bodyNose: CGPoint?,
    noseConfidence: Float?
) -> Bool {
    guard faceCount == 1, bodyCount == 1,
          let bounds = faceBounds,
          let nose = bodyNose,
          let confidence = noseConfidence,
          (0.6...1.0).contains(confidence),
          (0.0...1.0).contains(nose.x), (0.0...1.0).contains(nose.y),
          bounds.width.isFinite, bounds.height.isFinite,
          bounds.width > 0, bounds.height > 0,
          (0.0...1.0).contains(bounds.minX), (0.0...1.0).contains(bounds.minY),
          (0.0...1.0).contains(bounds.maxX), (0.0...1.0).contains(bounds.maxY)
    else { return false }
    return bounds.contains(nose)
}

enum CameraArmAssociation: String {
    case matched, unmatched, ambiguous
    case noFace = "no_face"
    case noBody = "no_body"
}

// Face selection is independent: association can invalidate arms, never the
// chosen face. Only this fixed category accompanies optional pose data.
func cameraArmAssociation(
    faceCount: Int, bodyCount: Int, selectedFace: CGRect?, bodyNose: CGPoint?, noseConfidence: Float?
) -> CameraArmAssociation {
    guard selectedFace != nil else { return .noFace }
    guard bodyCount > 0 else { return .noBody }
    guard faceCount == 1, bodyCount == 1 else { return .ambiguous }
    if cameraArmSourceMatches(faceCount: faceCount, bodyCount: bodyCount,
                              faceBounds: selectedFace, bodyNose: bodyNose, noseConfidence: noseConfidence) {
        return .matched
    }
    return .unmatched
}

// The correction is applied once, before both Vision requests. No mirror
// operation is implied; joint names retain anatomical left/right.
func cameraImageOrientation(rotation: Int) -> CGImagePropertyOrientation {
    switch rotation {
    case 90: return .right
    case 180: return .down
    case 270: return .left
    default: return .up
    }
}

// Inspect at most 64 BGRA pixels using a read-only lock. The pointer never
// escapes, and the caller retains only a brightness category, not the frame.
func cameraSceneIsDark(_ buffer: CVPixelBuffer) -> Bool {
    guard CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA,
          CVPixelBufferLockBaseAddress(buffer, .readOnly) == kCVReturnSuccess
    else { return false }
    defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
    let width = CVPixelBufferGetWidth(buffer)
    let height = CVPixelBufferGetHeight(buffer)
    let stride = CVPixelBufferGetBytesPerRow(buffer)
    guard width > 0, height > 0, stride / 4 >= width,
          let base = CVPixelBufferGetBaseAddress(buffer)?.assumingMemoryBound(to: UInt8.self)
    else { return false }
    var sum = 0
    for y in 0..<8 {
        for x in 0..<8 {
            let pixel = base + (((2 * y + 1) * height) / 16) * stride + (((2 * x + 1) * width) / 16) * 4
            sum += (29 * Int(pixel[0]) + 150 * Int(pixel[1]) + 77 * Int(pixel[2])) / 256
        }
    }
    return sum < 28 * 64
}

func cameraMissingFaceStatus(_ buffer: CVPixelBuffer) -> String {
    cameraSceneIsDark(buffer) ? "scene_too_dark" : "face_not_detected"
}

enum CameraTrackingSide: String {
    case auto, left, right
}

// A short-lived lock to screen geometry, not face recognition. Ambiguous
// crossings produce no sample rather than immediately switching actors.
struct CameraFaceSelector {
    let side: CameraTrackingSide
    private var previous: CGRect?
    private var lastSeen: TimeInterval = -.infinity

    init(side: CameraTrackingSide) {
        self.side = side
    }

    mutating func select(_ bounds: [CGRect], at now: TimeInterval) -> Int? {
        if now - lastSeen > 0.75 { previous = nil }
        guard bounds.count <= 12 else { return nil }
        let eligible = bounds.indices.filter { index in
            let box = bounds[index]
            return box.width > 0 && box.height > 0 &&
                (0.0...1.0).contains(box.minX) && (0.0...1.0).contains(box.maxX) &&
                (0.0...1.0).contains(box.minY) && (0.0...1.0).contains(box.maxY)
        }
        let selected: Int
        if let previous {
            let ranked = eligible.map { index -> (Int, CGFloat) in
                let box = bounds[index]
                let dx = box.midX - previous.midX
                let dy = box.midY - previous.midY
                let distance = (dx * dx + dy * dy).squareRoot()
                return (index, distance)
            }.filter { $0.1 <= 0.16 }.sorted { $0.1 < $1.1 }
            guard let match = ranked.first,
                  ranked.count == 1 || ranked[1].1 - match.1 >= 0.025
            else { return nil }
            selected = match.0
        } else {
            // All coordinates are from Vision after rotation correction.
            let ranked = eligible.filter { index in
                switch side {
                case .auto: return true
                case .left: return bounds[index].midX < 0.5
                case .right: return bounds[index].midX > 0.5
                }
            }.map { index in
                (index, bounds[index].width * bounds[index].height)
            }.sorted { $0.1 > $1.1 }
            guard let initial = ranked.first,
                  ranked.count == 1 || ranked[1].1 < initial.1 * 0.9
            else { return nil }
            selected = initial.0
        }
        previous = bounds[selected]
        lastSeen = now
        return selected
    }
}

enum CameraResolution: String {
    case auto, hd720, vga

    var preset: AVCaptureSession.Preset? {
        switch self {
        case .auto: return nil
        case .hd720: return .hd1280x720
        case .vga: return .vga640x480
        }
    }
}

func cameraCaptureChoice(_ requested: CameraResolution,
                         supports: (CameraResolution) -> Bool) -> (mode: CameraResolution, fallback: Bool)? {
    let candidates: [CameraResolution] = requested == .vga ? [.vga] : [.hd720, .vga]
    guard let mode = candidates.first(where: supports) else { return nil }
    return (mode, requested != .auto && mode != requested)
}

struct CameraFramePacer {
    private var last: TimeInterval?
    mutating func admit(_ now: TimeInterval) -> Bool {
        guard now.isFinite else { return false }
        if let last, now - last + 1e-9 < 1.0 / 15.0 { return false }
        last = now
        return true
    }
}

// Counts only frames that made it through the pacing gate. Retains booleans,
// never image data or landmarks. One instance is owned by each helper.
struct CameraFrameAcceptanceMeter {
    private var history = [Bool](repeating: false, count: 100)
    private var next = 0
    private(set) var analyzed = 0
    private(set) var accepted = 0

    mutating func count(accepted newValue: Bool) {
        if analyzed == history.count {
            if history[next] { accepted -= 1 }
        } else { analyzed += 1 }
        history[next] = newValue
        if newValue { accepted += 1 }
        next = (next + 1) % history.count
    }
}

private final class FaceFrameProcessor: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private let request = VNDetectFaceLandmarksRequest()
    private let bodyRequest = VNDetectHumanBodyPoseRequest()
    private let armTrackingEnabled: Bool
    private let orientation: CGImagePropertyOrientation
    private var faceSelector: CameraFaceSelector
    private var lastFrameStatus: String?
    private var pacer = CameraFramePacer()
    private var frameMeter = CameraFrameAcceptanceMeter()
    private var lastMeterAt: TimeInterval = -.infinity

    init(armTrackingEnabled: Bool, orientation: CGImagePropertyOrientation, side: CameraTrackingSide) {
        self.armTrackingEnabled = armTrackingEnabled
        self.orientation = orientation
        self.faceSelector = CameraFaceSelector(side: side)
    }

    private func publishFrameStatus(_ status: String) {
        guard lastFrameStatus != status else { return }
        lastFrameStatus = status
        emit(["type": "status", "status": status])
    }

    func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        let now = ProcessInfo.processInfo.systemUptime
        guard pacer.admit(now), let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        var accepted = false
        defer {
            frameMeter.count(accepted: accepted)
            if now - lastMeterAt >= 1 {
                lastMeterAt = now
                emit(["type": "frame_meter", "analyzed": frameMeter.analyzed, "accepted": frameMeter.accepted])
            }
        }

        do {
            let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, orientation: orientation, options: [:])
            var requests: [VNRequest] = [request]
            if armTrackingEnabled {
                requests.append(bodyRequest)
            }
            try handler.perform(requests)
            let faces = request.results ?? []
            let usableFaces = faces.prefix(13).filter { $0.landmarks != nil }
            let face = faces.count <= 12
                ? faceSelector.select(usableFaces.map(\.boundingBox), at: now).map { usableFaces[$0] }
                : nil
            if armTrackingEnabled {
                let bodies = bodyRequest.results ?? []
                let body = bodies.count == 1 ? bodies.first : nil
                let nose = body.flatMap { try? $0.recognizedPoint(.nose) }
                let association = cameraArmAssociation(
                    faceCount: faces.count, bodyCount: bodies.count, selectedFace: face?.boundingBox,
                    bodyNose: nose?.location, noseConfidence: nose?.confidence
                )
                let arms = association == .matched ? body.flatMap(armPose) : nil
                emit(["type": "arm_tracking", "association": association.rawValue,
                      "arms": arms.map { $0 as Any } ?? NSNull()])
            }
            guard let face,
                  let landmarks = face.landmarks else {
                emit(["type": "tracking", "detected": false])
                publishFrameStatus(cameraMissingFaceStatus(pixelBuffer))
                return
            }

            let mouthRatio = aspectRatio(landmarks.outerLips?.normalizedPoints)
                ?? aspectRatio(landmarks.innerLips?.normalizedPoints)
                ?? 0
            let leftEyeRatio = aspectRatio(landmarks.leftEye?.normalizedPoints) ?? 0.20
            let rightEyeRatio = aspectRatio(landmarks.rightEye?.normalizedPoints) ?? 0.20
            let eyeRatio = min(leftEyeRatio, rightEyeRatio)
            let mouthOpen = bounded((mouthRatio - 0.10) / 0.42)
            let blink = bounded(1.0 - eyeRatio / 0.22)
            let smileCue = smileCue(landmarks.outerLips?.normalizedPoints, mouthOpen: mouthOpen)

            var tracking: [String: Any] = [
                "type": "tracking",
                "detected": true,
                "yaw": face.yaw?.doubleValue ?? 0,
                "pitch": face.pitch?.doubleValue ?? 0,
                "roll": face.roll?.doubleValue ?? 0,
                "mouth_open": mouthOpen,
                "blink": blink,
            ]
            if let smileCue {
                tracking["smile_cue"] = smileCue
            }
            accepted = true
            emit(tracking)
            publishFrameStatus("running")
        } catch {
            if armTrackingEnabled {
                emit(["type": "arm_tracking", "association": "no_face", "arms": NSNull()])
            }
            emit(["type": "tracking", "detected": false])
            publishFrameStatus("vision_failed")
        }
    }
}

enum CameraStopCause: Equatable { case requested, suspended }

final class CameraStopLatch: @unchecked Sendable {
    private let lock = NSLock()
    private var pending: CameraStopCause?

    func stop(_ cause: CameraStopCause) {
        lock.lock()
        defer { lock.unlock() }
        if pending == nil || cause == .suspended { pending = cause }
    }

    var cause: CameraStopCause? {
        lock.lock()
        defer { lock.unlock() }
        return pending
    }
}

private func requestCameraAccess(_ latch: CameraStopLatch) -> Bool {
    switch AVCaptureDevice.authorizationStatus(for: .video) {
    case .authorized:
        return true
    case .notDetermined:
        let semaphore = DispatchSemaphore(value: 0)
        var granted = false
        AVCaptureDevice.requestAccess(for: .video) { result in
            granted = result
            semaphore.signal()
        }
        while semaphore.wait(timeout: .now() + 0.02) != .success {
            if latch.cause != nil { return false }
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.01))
        }
        return granted && latch.cause == nil
    case .denied, .restricted:
        return false
    @unknown default:
        return false
    }
}

private func videoCaptureDevices() -> [AVCaptureDevice] {
    var deviceTypes: [AVCaptureDevice.DeviceType] = [.builtInWideAngleCamera]
    if #available(macOS 14.0, *) {
        deviceTypes.append(.external)
    } else {
        deviceTypes.append(.externalUnknown)
    }
    return AVCaptureDevice.DiscoverySession(
        deviceTypes: deviceTypes,
        mediaType: .video,
        position: .unspecified
    ).devices
        .filter {
            !$0.uniqueID.isEmpty
                && $0.uniqueID.utf8.count <= 256
                && !$0.uniqueID.contains(where: { $0.isNewline })
                && !$0.localizedName.isEmpty
                && $0.localizedName.utf8.count <= 128
                && !$0.localizedName.contains(where: { $0.isNewline })
        }
        .sorted {
            let order = $0.localizedName.localizedCaseInsensitiveCompare($1.localizedName)
            if order != .orderedSame {
                return order == .orderedAscending
            }
            if $0.localizedName != $1.localizedName {
                return $0.localizedName < $1.localizedName
            }
            return $0.uniqueID < $1.uniqueID
    }
}

private final class CameraConnectionStatus: @unchecked Sendable {
    private let lock = NSLock()
    private var disconnected = false

    func markDisconnected() {
        lock.lock()
        defer { lock.unlock() }
        guard !disconnected else { return }
        disconnected = true
        emit(["type": "status", "status": "camera_disconnected"])
    }

    func markRunning(_ running: Bool) {
        lock.lock()
        defer { lock.unlock() }
        guard !disconnected else { return }
        emit(["type": "status", "status": running ? "running" : "capture_configuration_failed"])
    }
}

#if !CAMERA_TRACKER_POLICY_TESTS
@main
#endif
private struct CameraTracker {
    static func main() {
        let arguments = CommandLine.arguments
        if arguments.contains("--list-devices-json") {
            let devices = videoCaptureDevices().prefix(64).map { device in
                ["id": device.uniqueID, "label": device.localizedName,
                 "kind": device.deviceType == .builtInWideAngleCamera ? "built_in" : "external"]
            }
            emit(["devices": devices])
            return
        }

        let selectedDeviceID = arguments.firstIndex(of: "--device-id")
            .flatMap { index in arguments.indices.contains(index + 1) ? arguments[index + 1] : nil }
        let armTrackingEnabled = arguments.contains("--arm-cues")
        let rotation = arguments.firstIndex(of: "--rotation")
            .flatMap { arguments.indices.contains($0 + 1) ? Int(arguments[$0 + 1]) : nil } ?? 0
        let side = arguments.firstIndex(of: "--tracking-side")
            .flatMap { arguments.indices.contains($0 + 1) ? CameraTrackingSide(rawValue: arguments[$0 + 1]) : nil } ?? .auto
        let requestedMode = arguments.firstIndex(of: "--resolution")
            .flatMap { arguments.indices.contains($0 + 1) ? CameraResolution(rawValue: arguments[$0 + 1]) : nil } ?? .auto
        let device: AVCaptureDevice?
        if let selectedDeviceID {
            device = videoCaptureDevices().first { $0.uniqueID == selectedDeviceID }
            guard device != nil else {
                emit(["type": "status", "status": "selected_camera_unavailable"])
                return
            }
        } else {
            device = AVCaptureDevice.default(for: .video)
        }

        guard let device else {
            emit(["type": "status", "status": "camera_unavailable"])
            return
        }
        // Notifications and session start/stop stay on the helper main run
        // loop. A separate reader only updates the latch; wake never starts.
        let latch = CameraStopLatch()
        let workspace = NSWorkspace.shared.notificationCenter
        let sleepObservers = [NSWorkspace.willSleepNotification, NSWorkspace.didWakeNotification].map { event in
            workspace.addObserver(forName: event, object: nil, queue: .main) { _ in
                latch.stop(.suspended)
            }
        }
        defer { for observer in sleepObservers { workspace.removeObserver(observer) } }
        let tick = Timer(timeInterval: 0.05, repeats: true) { _ in }
        RunLoop.current.add(tick, forMode: .default)
        defer { tick.invalidate() }
        DispatchQueue.global(qos: .utility).async {
            _ = readLine() // explicit stop, closed IPC, or unexpected input: fail closed
            latch.stop(.requested)
        }
        func finishWithoutCapture() {
            emit(["type": "status", "status": latch.cause == .suspended ? "system_suspended" : "stopped"])
        }
        emit(["type": "status", "status": "authorizing"])
        guard requestCameraAccess(latch) else {
            if latch.cause != nil { finishWithoutCapture() }
            else { emit(["type": "status", "status": "permission_denied"]) }
            return
        }
        guard latch.cause == nil else {
            finishWithoutCapture()
            return
        }

        let status = CameraConnectionStatus()
        let observer = NotificationCenter.default.addObserver(
            forName: AVCaptureDevice.wasDisconnectedNotification, object: device, queue: nil
        ) { _ in
            status.markDisconnected()
        }
        defer { NotificationCenter.default.removeObserver(observer) }
        guard device.isConnected else {
            status.markDisconnected()
            return
        }

        let session = AVCaptureSession()
        session.beginConfiguration()
        do {
            let input = try AVCaptureDeviceInput(device: device)
            guard session.canAddInput(input) else {
                emit(["type": "status", "status": "capture_configuration_failed"])
                session.commitConfiguration()
                return
            }
            session.addInput(input)

            let output = AVCaptureVideoDataOutput()
            output.alwaysDiscardsLateVideoFrames = true
            output.videoSettings = [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            ]
            guard session.canAddOutput(output) else {
                emit(["type": "status", "status": "capture_configuration_failed"])
                session.commitConfiguration()
                return
            }
            let processor = FaceFrameProcessor(armTrackingEnabled: armTrackingEnabled,
                                               orientation: cameraImageOrientation(rotation: rotation), side: side)
            output.setSampleBufferDelegate(
                processor,
                queue: DispatchQueue(label: "org.example.aivtuberpreview.camera-vision")
            )
            session.addOutput(output)
            guard let choice = cameraCaptureChoice(requestedMode, supports: { mode in
                mode.preset.map { session.canSetSessionPreset($0) } ?? false
            }), let preset = choice.mode.preset else {
                session.commitConfiguration()
                emit(["type": "status", "status": "resolution_unsupported"])
                return
            }
            session.sessionPreset = preset
            session.commitConfiguration()
            // Drain any sleep/stop queued while constructing the capture session.
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.001))
            guard latch.cause == nil else { finishWithoutCapture(); return }
            session.startRunning()
            guard session.isRunning else {
                if latch.cause != nil { finishWithoutCapture() }
                else { status.markRunning(false) }
                return
            }

            if latch.cause == nil {
                emit(["type": "capture_mode", "resolution": choice.mode.rawValue, "fallback": choice.fallback])
            }
            while latch.cause == nil {
                RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
            }
            session.stopRunning()
            finishWithoutCapture()
        } catch {
            session.commitConfiguration()
            if device.isConnected {
                status.markRunning(false)
            } else {
                status.markDisconnected()
            }
        }
    }
}
