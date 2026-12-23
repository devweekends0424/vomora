// Compile together with assets/macos/camera_tracker.swift and
// -D CAMERA_TRACKER_POLICY_TESTS. Only synthetic geometry is exercised.
import CoreImage
import CoreVideo
import Foundation

@main
struct CameraTrackerPolicyTests {
    static func main() {
        let face = CGRect(x: 0.35, y: 0.55, width: 0.2, height: 0.3)
        let matched = CGPoint(x: 0.45, y: 0.7)
        func matches(_ faces: Int = 1, _ bodies: Int = 1,
                     _ bounds: CGRect? = face, _ nose: CGPoint? = matched,
                     _ confidence: Float? = 0.9) -> Bool {
            cameraArmSourceMatches(faceCount: faces, bodyCount: bodies,
                                   faceBounds: bounds, bodyNose: nose,
                                   noseConfidence: confidence)
        }
        precondition(matches(), "one matched face and body should be eligible")
        precondition(!matches(0) && !matches(2) && !matches(1, 0) && !matches(1, 2),
                     "missing or ambiguous face or body must clear arms")
        precondition(!matches(1, 1, face, CGPoint(x: 0.7, y: 0.7)),
                     "unrelated single face and body must not be combined")
        precondition(!matches(1, 1, face, nil) && !matches(1, 1, face, matched, 0.59),
                     "occluded or uncertain nose must reject arm data")
        precondition(!matches(1, 1, face, matched, .nan) &&
                     !matches(1, 1, face, CGPoint(x: CGFloat.nan, y: 0.7)) &&
                     !matches(1, 1, .zero, matched), "invalid geometry must be rejected")
        precondition(matches(1, 1, face, matched, 0.6), "threshold belongs to accepted range")
        // Exercise the exact BGRA luma route with synthetic buffers, no capture.
        func solid(_ gray: UInt8) -> CVPixelBuffer {
            var optional: CVPixelBuffer?
            precondition(CVPixelBufferCreate(nil, 16, 12, kCVPixelFormatType_32BGRA,
                                             nil, &optional) == kCVReturnSuccess)
            let buffer = optional!
            precondition(CVPixelBufferLockBaseAddress(buffer, []) == kCVReturnSuccess)
            let address = CVPixelBufferGetBaseAddress(buffer)!.assumingMemoryBound(to: UInt8.self)
            let stride = CVPixelBufferGetBytesPerRow(buffer)
            for y in 0..<12 {
                for x in 0..<16 {
                    let pixel = address + y * stride + x * 4
                    pixel[0] = gray; pixel[1] = gray; pixel[2] = gray; pixel[3] = 255
                }
            }
            CVPixelBufferUnlockBaseAddress(buffer, [])
            return buffer
        }
        precondition(cameraMissingFaceStatus(solid(3)) == "scene_too_dark")
        precondition(cameraMissingFaceStatus(solid(210)) == "face_not_detected")
        precondition(cameraSceneIsDark(solid(27)) && !cameraSceneIsDark(solid(28)))
        // Inverse mounting transforms a non-square, asymmetric pattern.
        // Normalization must return both its size and pixels to the same state.
        let rect = CGRect(x: 0, y: 0, width: 8, height: 5)
        let pattern = CIImage(color: .black).cropped(to: rect)
        let marker = CIImage(color: .white).cropped(to: CGRect(x: 1, y: 2, width: 2, height: 1))
        let upright = marker.composited(over: pattern)
        let context = CIContext(options: [.useSoftwareRenderer: true])
        let color = CGColorSpaceCreateDeviceRGB()
        func pixels(_ image: CIImage) -> [UInt8] {
            precondition(image.extent.size == rect.size)
            let normalized = image.transformed(by: CGAffineTransform(
                translationX: -image.extent.minX, y: -image.extent.minY))
            var bytes = [UInt8](repeating: 0, count: 8 * 5 * 4)
            bytes.withUnsafeMutableBytes {
                context.render(normalized, toBitmap: $0.baseAddress!, rowBytes: 32,
                               bounds: rect, format: .RGBA8, colorSpace: color)
            }
            return bytes
        }
        let expected = pixels(upright)
        precondition(expected.contains(0) && expected.contains(255))
        for (degrees, inverseExif) in [(0, 1), (90, 8), (180, 3), (270, 6)] {
            let mounted = upright.oriented(forExifOrientation: Int32(inverseExif))
            let normalized = mounted.oriented(forExifOrientation:
                Int32(cameraImageOrientation(rotation: degrees).rawValue))
            precondition(pixels(normalized) == expected, "rotation \(degrees) failed")
        }
        // Largest face changes on frame 2; the existing geometric target stays.
        func box(_ center: CGFloat, _ width: CGFloat) -> CGRect {
            CGRect(x: center - width / 2, y: 0.5, width: width, height: 0.2)
        }
        var follow = CameraFaceSelector(side: .auto)
        precondition(follow.select([box(0.25, 0.24), box(0.75, 0.12)], at: 0) == 0)
        precondition(follow.select([box(0.72, 0.25), box(0.27, 0.12)], at: 0.1) == 1)
        precondition(follow.select([box(0.25, 0.2), box(0.29, 0.2)], at: 0.2) == nil)
        precondition(follow.select([box(0.30, 0.16)], at: 0.3) == 0)
        precondition(follow.select([box(0.75, 0.2)], at: 0.4) == nil)
        precondition(follow.select([box(0.75, 0.2)], at: 1.1) == 0)

        var right = CameraFaceSelector(side: .right)
        precondition(right.select([box(0.25, 0.2)], at: 0) == nil)
        precondition(right.select([box(0.25, 0.2), box(0.75, 0.2)], at: 0.1) == 1)
        precondition(right.select([box(0.50, 0.2)], at: 1.1) == nil)
        precondition(right.select([box(0.75, 0.2), box(0.25, 0.2)], at: 1.2) == 0)
        var actor = CameraFaceSelector(side: .left)
        let portraitA = box(0.25, 0.2)
        let noseB = CGPoint(x: 0.75, y: 0.59)
        let noseA = CGPoint(x: 0.25, y: 0.59)
        let portraits = [portraitA]
        let selectedA = actor.select(portraits, at: 0).map { portraits[$0] }
        precondition(selectedA == portraitA)
        func association(_ nose: CGPoint?, faces: Int = 1, bodies: Int = 1) -> CameraArmAssociation {
            cameraArmAssociation(faceCount: faces, bodyCount: bodies, selectedFace: selectedA,
                                 bodyNose: nose, noseConfidence: 0.9)
        }
        precondition(association(noseB) == .unmatched && association(noseA) == .matched)
        precondition(association(noseA, faces: 2) == .ambiguous)
        precondition(association(noseA, bodies: 0) == .noBody)
        precondition(selectedA == portraitA, "arm rejection must preserve the selected face")
        print("camera arm association: independent face A and rejected arms B passed")
        var probes: [CameraResolution] = []
        let fallback = cameraCaptureChoice(.hd720) { mode in
            probes.append(mode); return mode == .vga
        }
        precondition(probes == [.hd720, .vga] && fallback?.mode == .vga && fallback?.fallback == true)
        precondition(cameraCaptureChoice(.auto, supports: { $0 == .hd720 })?.mode == .hd720)
        precondition(cameraCaptureChoice(.vga, supports: { $0 == .hd720 }) == nil)
        precondition(cameraCaptureChoice(.auto, supports: { _ in false }) == nil)
        var pace = CameraFramePacer()
        var admitted: [Double] = []
        for n in 0..<300 {
            let time = Double(n) / 30
            if pace.admit(time) { admitted.append(time) }
        }
        precondition(admitted.count == 150)
        precondition(zip(admitted.dropFirst(), admitted).allSatisfy { $0.0 - $0.1 >= 1.0 / 15 - 1e-9 })
        precondition(!pace.admit(0) && !pace.admit(.nan), "reject backward/invalid input")
        var meter = CameraFrameAcceptanceMeter()
        for i in 0..<100 { meter.count(accepted: i >= 25) }
        precondition(meter.analyzed == 100 && meter.accepted == 75)
        meter.count(accepted: true)
        precondition(meter.analyzed == 100 && meter.accepted == 76, "the oldest analyzed result expires")
        let reset = CameraFrameAcceptanceMeter()
        precondition(reset.analyzed == 0 && reset.accepted == 0)
        print("camera capture policy: bounded fallback, 150/300 paced frames, 75/100 metering and reset passed")
        let latch = CameraStopLatch()
        precondition(latch.cause == nil)
        latch.stop(.suspended) // injected pre-sleep or wake fence; no workspace is accessed
        latch.stop(.requested)
        precondition(latch.cause == .suspended, "pending IPC cannot clear the sleep fence")
        let explicitlyRestarted = CameraStopLatch()
        precondition(explicitlyRestarted.cause == nil)
        print("camera sleep policy: terminal latch and explicit new session passed")
        print("camera face selection: size swap, ambiguity, expiry, and initial side passed")
        print("camera policy: 6 geometry groups, 3 synthetic light checks, 4 synthetic rotations passed (no camera opened)")
    }
}
