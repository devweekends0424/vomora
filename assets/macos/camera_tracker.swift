import AVFoundation
import CoreVideo
import Foundation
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

private final class FaceFrameProcessor: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private let request = VNDetectFaceLandmarksRequest()
    private let bodyRequest = VNDetectHumanBodyPoseRequest()
    private let armTrackingEnabled: Bool
    private var lastFrameTime = Date.distantPast

    init(armTrackingEnabled: Bool) {
        self.armTrackingEnabled = armTrackingEnabled
    }

    func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        let now = Date()
        guard now.timeIntervalSince(lastFrameTime) >= 1.0 / 15.0 else { return }
        lastFrameTime = now
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        do {
            let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, options: [:])
            var requests: [VNRequest] = [request]
            if armTrackingEnabled {
                requests.append(bodyRequest)
            }
            try handler.perform(requests)
            if armTrackingEnabled {
                let observations = bodyRequest.results ?? []
                let arms = observations.count == 1 ? observations.first.flatMap(armPose) : nil
                emit(["type": "arm_tracking", "arms": arms.map { $0 as Any } ?? NSNull()])
            }
            guard let face = request.results?.first,
                  let landmarks = face.landmarks else {
                emit(["type": "tracking", "detected": false])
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
            emit(tracking)
        } catch {
            if armTrackingEnabled {
                emit(["type": "arm_tracking", "arms": NSNull()])
            }
            emit(["type": "status", "status": "vision_failed"])
        }
    }
}

private func requestCameraAccess() -> Bool {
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
        semaphore.wait()
        return granted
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

@main
private struct CameraTracker {
    static func main() {
        let arguments = CommandLine.arguments
        if arguments.contains("--list-devices-json") {
            let devices = videoCaptureDevices().prefix(64).map { device in
                ["id": device.uniqueID, "label": device.localizedName]
            }
            emit(["devices": devices])
            return
        }

        let selectedDeviceID = arguments.firstIndex(of: "--device-id")
            .flatMap { index in arguments.indices.contains(index + 1) ? arguments[index + 1] : nil }
        let armTrackingEnabled = arguments.contains("--arm-cues")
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

        emit(["type": "status", "status": "authorizing"])
        guard requestCameraAccess() else {
            emit(["type": "status", "status": "permission_denied"])
            return
        }
        guard let device else {
            emit(["type": "status", "status": "camera_unavailable"])
            return
        }

        let session = AVCaptureSession()
        session.beginConfiguration()
        session.sessionPreset = .vga640x480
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
            let processor = FaceFrameProcessor(armTrackingEnabled: armTrackingEnabled)
            output.setSampleBufferDelegate(
                processor,
                queue: DispatchQueue(label: "org.example.aivtuberpreview.camera-vision")
            )
            session.addOutput(output)
            session.commitConfiguration()
            session.startRunning()
            emit(["type": "status", "status": "running"])

            while let command = readLine(), command == "stop" {
                session.stopRunning()
                emit(["type": "status", "status": "stopped"])
                return
            }
            session.stopRunning()
            emit(["type": "status", "status": "stopped"])
        } catch {
            session.commitConfiguration()
            emit(["type": "status", "status": "capture_configuration_failed"])
        }
    }
}
