// Local macOS scanner helper for the Create scan verb.
//
// Uses ImageCaptureCore scanner APIs (ICScannerDevice and its functional
// units), not the camera API. The helper is staged into a private temporary
// directory by the Rust adapter and invoked with an explicit argv. It never
// uses the network and prints a line protocol on stdout:
//   DEVICE|<persistent-id>|<name>
//   SETTING|key=value
//   PAGE|<path>
// Physical scanning is a manual release gate: this helper is type-checked on
// macOS CI, but no CI runner has a scanner attached.

import Foundation
import ImageCaptureCore

final class CreateScanDelegate: NSObject, ICDeviceBrowserDelegate, ICScannerDeviceDelegate {
    var scanners: [ICScannerDevice] = []
    var byID: [String: ICScannerDevice] = [:]
    var outputDirectory: URL?
    var wantedPages = 1
    var multipage = true
    var duplex = false
    var duplexMode = "single"
    var hasFeeder = false
    var color = "color"
    var dpi = 300
    var pageSize = "a4"
    var pages: [URL] = []
    var pagesAtRequestStart = 0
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

    func device(_ device: ICDevice, didEncounterError error: (any Error)?) {
        failure = "device error: \(error.map { $0.localizedDescription } ?? "unknown")"
        done = true
    }

    func device(_ device: ICDevice, didOpenSessionWithError error: (any Error)?) {
        if let error {
            failure = "session error: \(error.localizedDescription)"
            done = true
            return
        }
        guard let scanner = device as? ICScannerDevice else {
            failure = "the selected device is not a scanner"
            done = true
            return
        }
        selectUnit(scanner)
    }

    func device(_ device: ICDevice, didCloseSessionWithError error: (any Error)?) {
        if let error, failure == nil {
            failure = "session close error: \(error.localizedDescription)"
        }
    }

    func didRemove(_ device: ICDevice) {
        if !done {
            failure = "scanner disconnected during capture"
            done = true
        }
    }

    /// Ask ImageCaptureCore to select the target functional unit. The
    /// `didSelect` delegate callback is the *result* of this request; without
    /// calling it configuration and `requestScan()` are unreachable.
    func selectUnit(_ scanner: ICScannerDevice) {
        let available = scanner.availableFunctionalUnitTypes
        func reports(_ type: ICScannerFunctionalUnitType) -> Bool {
            available.contains(NSNumber(value: type.rawValue))
        }
        let wantsFeeder = multipage || duplex
        if wantsFeeder && reports(.documentFeeder) {
            scanner.requestSelect(.documentFeeder)
        } else if reports(.flatbed) {
            if wantsFeeder {
                print("SETTING|feeder=unsupported;using=flatbed")
                if multipage {
                    print("SETTING|multipage=unsupported_on_flatbed;captured=1")
                }
            }
            scanner.requestSelect(.flatbed)
        } else {
            failure = "the scanner reports no usable functional unit"
            done = true
        }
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
        scanner.documentName = "page-001"
        scanner.transferMode = .fileBased
        pagesAtRequestStart = pages.count
        scanner.requestScan()
    }

    func scannerDevice(_ scanner: ICScannerDevice, didScanTo url: URL) {
        pages.append(url)
        print("PAGE|\(url.path)")
    }

    func scannerDevice(_ scanner: ICScannerDevice, didCompleteScanWithError error: Error?) {
        if let error {
            failure = "scan error: \(error.localizedDescription)"
            done = true
            return
        }
        // ImageCaptureCore completes each request after its file callback.
        // Request the next page only after that lifecycle callback; issuing a
        // request from didScanTo races the outstanding transfer.
        if pages.count >= wantedPages || !multipage || !hasFeeder {
            done = true
        } else if pages.count == pagesAtRequestStart {
            done = true
        } else {
            pagesAtRequestStart = pages.count
            scanner.documentName = String(format: "page-%03d", pages.count + 1)
            scanner.requestScan()
        }
    }

    func configure(_ unit: ICScannerFunctionalUnit) {
        hasFeeder = unit is ICScannerFunctionalUnitDocumentFeeder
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
        guard let feeder = unit as? ICScannerFunctionalUnitDocumentFeeder else {
            if duplex { print("SETTING|duplex=unsupported_on_flatbed") }
            if pageSize.lowercased() == "a4" || pageSize.lowercased() == "letter" {
                print("SETTING|page_size=unsupported_on_flatbed;using=PDF_layout")
            }
            return
        }
        feeder.duplexScanningEnabled = duplex && feeder.supportsDuplexScanning
        if duplex && !feeder.supportsDuplexScanning {
            print("SETTING|duplex=unsupported;using=single")
        }
        if duplex && duplexMode == "short-edge" {
            print("SETTING|duplex_edge=unsupported_by_ImageCapture;using=driver_default")
        }
        switch pageSize.lowercased() {
        case "a4", "isoa4":
            let type = Int(ICScannerDocumentType.typeA4.rawValue)
            if feeder.supportedDocumentTypes.contains(type) {
                feeder.documentType = .typeA4
            } else {
                print("SETTING|page_size=a4_unsupported;using=driver_default")
            }
        case "letter", "usletter":
            let type = Int(ICScannerDocumentType.typeUSLetter.rawValue)
            if feeder.supportedDocumentTypes.contains(type) {
                feeder.documentType = .typeUSLetter
            } else {
                print("SETTING|page_size=letter_unsupported;using=driver_default")
            }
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
browser.browsedDeviceTypeMask = ICDeviceTypeMask.scanner
browser.start()
RunLoop.current.run(until: Date().addingTimeInterval(2.0))

if mode == "list" {
    for scanner in delegate.scanners {
        print("DEVICE|\(delegate.stableID(scanner))|\(scanner.name ?? "Local scanner")")
    }
    browser.stop()
    exit(0)
}

guard arguments.count == 10 else {
    FileHandle.standardError.write(
        "acquire needs device, output dir, dpi, color, duplex, page size, multipage, max pages\n".data(using: .utf8)!
    )
    exit(2)
}
let deviceID = arguments[2]
delegate.outputDirectory = URL(fileURLWithPath: arguments[3], isDirectory: true)
delegate.dpi = Int(arguments[4]) ?? 300
delegate.color = arguments[5].lowercased()
delegate.duplexMode = arguments[6].lowercased()
delegate.duplex = delegate.duplexMode != "single"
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
