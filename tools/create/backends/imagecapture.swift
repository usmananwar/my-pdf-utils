// Local macOS Image Capture helper for the scan verb.
//
// Compiled and run by the Rust backend with an explicit argv; it is not
// downloadable and uses only Apple's local ImageCaptureCore framework.
// Output uses the same line protocol as the WIA helper:
//   DEVICE|<id>|<name>
//   PAGE|<path>
//
// This helper is best-effort on macOS hosts that provide Swift and Image
// Capture hardware. Where those are absent the Rust adapter reports a clear
// unavailable diagnostic rather than inventing a scan.

import Foundation
import ImageCaptureCore

final class CreateDelegate: NSObject, ICDeviceBrowserDelegate, ICDeviceDelegate {
    var devices: [ICDevice] = []
    var pages: [String] = []
    var acquired = 0
    var wanted = 0
    var outputDir: URL?
    var done = false

    func deviceBrowser(_ browser: ICDeviceBrowser, didAdd device: ICDevice, moreComing: Bool) {
        devices.append(device)
    }

    func deviceBrowser(_ browser: ICDeviceBrowser, didRemove device: ICDevice, moreComing: Bool) {
        devices.removeAll { $0 === device }
    }

    func device(_ device: ICDevice, didEncounterError error: Error) {
        FileHandle.standardError.write("ImageCapture helper error: \(error)\n".data(using: .utf8)!)
        done = true
    }

    func device(_ device: ICDevice, didFinishSendingMessage message: ICDeviceMessage) {}

    func deviceDidBecomeReady(_ device: ICDevice) {
        guard let camera = device as? ICCameraDevice else { return }
        let items = camera.mediaItems ?? []
        for item in items {
            if acquired >= wanted { break }
            item.readImageData(nil) { [weak self] imageData, _, error in
                guard let self else { return }
                if let error {
                    FileHandle.standardError.write("page read error: \(error)\n".data(using: .utf8)!)
                } else if let data = imageData, let dir = self.outputDir {
                    self.acquired += 1
                    let path = dir.appendingPathComponent(String(format: "page-%03d.png", self.acquired))
                    // ImageCapture returns a platform image representation;
                    // write the original bytes and let the Rust decoder handle it.
                    try? data.write(to: path)
                    print("PAGE|\(path.path)")
                }
                if self.acquired >= self.wanted { self.done = true }
            }
        }
        if items.isEmpty { done = true }
    }
}

let args = CommandLine.arguments
guard args.count >= 2 else {
    FileHandle.standardError.write("usage: imagecapture.swift list|acquire [args]\n".data(using: .utf8)!)
    exit(2)
}
let mode = args[1]
let delegate = CreateDelegate()
let browser = ICDeviceBrowser()
browser.delegate = delegate
browser.browsedDeviceTypeMask = [.camera, .scanner]
browser.start()
RunLoop.current.run(until: Date().addingTimeInterval(2.0))

switch mode {
case "list":
    for (index, device) in delegate.devices.enumerated() {
        print("DEVICE|ic-\(index)|\(device.name ?? "Local scanner")")
    }
case "acquire":
    guard args.count >= 6 else {
        FileHandle.standardError.write("acquire needs device, output dir, dpi, multipage, max pages\n".data(using: .utf8)!)
        exit(2)
    }
    let wantedIndex = Int(args[2]) ?? 0
    delegate.outputDir = URL(fileURLWithPath: args[3], isDirectory: true)
    delegate.wanted = min(Int(args[5]) ?? 1, 100)
    let multipage = (args[4] as NSString).boolValue
    if !multipage { delegate.wanted = 1 }
    if wantedIndex < delegate.devices.count {
        let device = delegate.devices[wantedIndex]
        device.delegate = delegate
        device.requestOpenSession()
        RunLoop.current.run(until: Date().addingTimeInterval(5.0))
    }
default:
    FileHandle.standardError.write("unknown mode \(mode)\n".data(using: .utf8)!)
    exit(2)
}
browser.stop()
exit(delegate.pages.isEmpty && mode == "acquire" ? 1 : 0)
