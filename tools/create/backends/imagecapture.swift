// Local macOS scanner helper for the Create scan verb.
//
// Uses ImageCaptureCore scanner APIs (ICScannerDevice and its functional
// units), not the camera API. The helper is staged into a private temporary
// directory by the Rust adapter and invoked with an explicit argv. It never
// uses the network and prints a line protocol on stdout:
//   DEVICE|<persistent-id>|<name>
//   SETTING|key=value
//   PAGE|<path>
// Physical scanning is a manual release gate: this helper is syntax-checked
// on macOS CI, but no CI runner has a scanner attached.

import Foundation
import ImageCaptureCore

final class CreateScanDelegate: NSObject, ICDeviceBrowserDelegate, ICScannerDeviceDelegate {
    var scanners: [ICScannerDevice] = []
    var byID: [String: ICScannerDevice] = [:]
    var outputDirectory: URL?
    var wantedPages = 1
    var multipage = true
    var duplex = false
    var color = "color"
    var dpi = 300
    var pageSize = "a4"
    var pages: [URL] = []
    var done = false
    var failure: String?

    func stableID(_ device: ICDevice) -> String {
        if let id = device.persistentIDString, !id.isEmpty { return id }
        if let id = device.uuidString, !id.isEmpty { return id }
        if let id = device.serialNumberString, !id.isEmpty { return id }
        return device.name ?? "unknown"
    }

    // MARK: ICDeviceBrowserDelegate

    func deviceBrowser(_ browser: ICDeviceBrowser, didAdd device: ICDevice, moreComing: Bool) {
        guard let scanner = device as? ICScannerDevice else { return }
        scanners.append(scanner)
        byID[stableID(scanner)] = scanner
    }

    func deviceBrowser(_ browser: ICDeviceBrowser, didRemove device: ICDevice, moreGoing: Bool) {
        let id = stableID(device)
        scanners.removeAll { stableID($0) == id }
        byID.removeValue(forKey: id)
    }

    // MARK: ICDeviceDelegate

    func device(_ device: ICDevice, didEncounterError error: Error) {
        failure = "device error: \(error.localizedDescription)"
        done = true
    }

    // MARK: ICScannerDeviceDelegate

    func scannerDeviceDidBecomeAvailable(_ scanner: ICScannerDevice) {}

    func scannerDevice(
        _ scanner: ICScannerDevice,
        didSelect functionalUnit: ICScannerFunctionalUnit,
        error: Error?
    ) {
        if let error {
            failure = "functional unit error: \(error.localizedDescription)"
            done = true
            return
        }
        configure(functionalUnit)
        if let directory = outputDirectory {
            scanner.downloadsDirectory = directory
        }
        scanner.documentName = "page"
        scanner.transferMode = .fileBased
        scanner.requestScan()
    }

    func scannerDevice(_ scanner: ICScannerDevice, didScanTo url: URL) {
        pages.append(url)
        print("PAGE|\(url.path)")
        if pages.count >= wantedPages {
            done = true
        } else if multipage {
            scanner.requestScan()
        } else {
            done = true
        }
    }

    func scannerDevice(_ scanner: ICScannerDevice, didCompleteScanWithError error: Error?) {
        if let error {
            failure = "scan error: \(error.localizedDescription)"
            done = true
        }
    }

    func configure(_ unit: ICScannerFunctionalUnit) {
        if unit.supportedResolutions.contains(dpi) {
            unit.resolution = dpi
        } else {
            print("SETTING|resolution=unsupported;using=\(unit.resolution)")
        }
        switch color {
        case "grayscale": unit.pixelDataType = .gray
        case "monochrome": unit.pixelDataType = .BW
        default: unit.pixelDataType = .RGB
        }
        print("SETTING|color=\(color)|dpi=\(dpi)")
        guard let feeder = unit as? ICScannerFunctionalUnitDocumentFeeder else {
            if duplex { print("SETTING|duplex=unsupported_on_flatbed") }
            return
        }
        feeder.duplexScanningEnabled = duplex && feeder.supportsDuplexScanning
        print("SETTING|duplex=\(feeder.duplexScanningEnabled)")
        switch pageSize.lowercased() {
        case "a4", "isoa4":
            let type = Int(ICScannerDocumentType.typeA4.rawValue)
            if feeder.supportedDocumentTypes.contains(type) { feeder.documentType = .typeA4 }
        case "letter", "usletter":
            let type = Int(ICScannerDocumentType.typeUSLetter.rawValue)
            if feeder.supportedDocumentTypes.contains(type) { feeder.documentType = .typeUSLetter }
        default:
            print("SETTING|page_size=applied_to_pdf_layout_only")
        }
    }
}

let arguments = CommandLine.arguments
guard arguments.count >= 2 else {
    FileHandle.standardError.write("usage: imagecapture.swift list|acquire ...\n".data(using: .utf8)!)
    exit(2)
}
let mode = arguments[1]
let delegate = CreateScanDelegate()
let browser = ICDeviceBrowser()
browser.delegate = delegate
browser.browsedDeviceTypeMask = [.scanner]
browser.start()
RunLoop.current.run(until: Date().addingTimeInterval(2.0))

if mode == "list" {
    for scanner in delegate.scanners {
        print("DEVICE|\(delegate.stableID(scanner))|\(scanner.name ?? "Local scanner")")
    }
    browser.stop()
    exit(0)
}

guard arguments.count >= 9 else {
    FileHandle.standardError.write(
        "acquire needs device, output dir, dpi, color, duplex, page size, multipage, max pages\n".data(using: .utf8)!
    )
    exit(2)
}
let deviceID = arguments[2]
delegate.outputDirectory = URL(fileURLWithPath: arguments[3], isDirectory: true)
delegate.dpi = Int(arguments[4]) ?? 300
delegate.color = arguments[5].lowercased()
delegate.duplex = (arguments[6] as NSString).boolValue
delegate.pageSize = arguments[7].lowercased()
delegate.multipage = (arguments[8] as NSString).boolValue
delegate.wantedPages = max(1, min(Int(arguments[9]) ?? 1, 100))

guard let scanner = delegate.byID[deviceID] else {
    FileHandle.standardError.write("unknown scanner device '\(deviceID)'\n".data(using: .utf8)!)
    exit(5)
}
scanner.delegate = delegate
scanner.requestOpenSession()
let deadline = Date().addingTimeInterval(120.0)
while !delegate.done && Date() < deadline {
    RunLoop.current.run(until: Date().addingTimeInterval(0.2))
}
scanner.requestCloseSession()
browser.stop()
if let failure = delegate.failure {
    FileHandle.standardError.write("\(failure)\n".data(using: .utf8)!)
    exit(1)
}
if delegate.pages.isEmpty {
    FileHandle.standardError.write("the scanner produced no pages\n".data(using: .utf8)!)
    exit(1)
}
exit(0)
