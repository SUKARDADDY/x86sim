// SDK coverage, round 30 (2026-12-17 refresh): checks for the [a] gaps left in COVERAGE-GAPS.md. Background Assets
// downloads ending in the downloader extension, Contacts' limited access, a SwiftUI PhotosPicker selection loaded as
// Transferable, and on watchOS the widget's configurations and a toggle control (SetValueIntent) placed in Control
// Center. The input checks wait for the host (SDKCOV_INPUT_WAIT, inputs.sh / ref-mac.sh), as P25's do.
import Foundation
import SwiftUI
#if canImport(BackgroundAssets) && !os(watchOS)
import BackgroundAssets
#endif
#if canImport(Contacts) && os(iOS)
import Contacts
#endif
#if canImport(PhotosUI) && os(iOS)
import PhotosUI
import _PhotosUI_SwiftUI
import UIKit
#endif
#if canImport(WidgetKit) && os(watchOS)
import WidgetKit
#endif

private var p30InputWait: Double { Double(ProcessInfo.processInfo.environment["SDKCOV_INPUT_WAIT"] ?? "") ?? 0 }

extension Registry {
    static var p30: [Check] {
        var c: [Check] = []
        // MARK: BackgroundAssets: a BAURLDownload scheduled in the background (no BADownloadManager delegate in the app)
        // from the app's loopback TLS server: the system runs it and hands it to the downloader extension
        // (ext/Downloader.swift's BADownloaderExtension callbacks: the server trust challenge, then the finished file)
        #if canImport(BackgroundAssets) && !os(watchOS)
        c.append(check("BackgroundAssets", "background-download-extension", timeout: 180) {
            let body = String(repeating: "sdkcov p30 background asset\n", count: 300)
            let srv = try More2HTTP(tls: true) { req in req.path == "/p30.txt" ? More2Resp.text(body) : More2Resp("404 Not Found") }
            _ = try await srv.start()
            defer { srv.stop() }
            let m = BADownloadManager.shared
            m.delegate = nil
            let t0 = Date(), id = "sdkcov-p30-\(Int(t0.timeIntervalSince1970))"
            let dl = BAURLDownload(identifier: id, request: URLRequest(url: srv.url("/p30.txt", tls: true)), essential: false,
                                   fileSize: body.utf8.count, applicationGroupIdentifier: p3Group, priority: .max)
            var sched = "scheduled"
            do { try m.scheduleDownload(dl) } catch { sched = "schedule: \(p8Err(error))" }
            let mine = { (n: String) in p3Marks(n, since: t0).filter { $0.hasPrefix(id) }.map { $0.dropFirst(id.count + 1) } }
            let ended = sched == "scheduled" ? await p3Wait(150) { !mine("downloader-finished").isEmpty || !mine("downloader-failed").isEmpty } : false
            if !ended { try? m.cancel(dl) }
            let r = "\(sched); extension launches \(p3Marks("downloader-launch", since: t0).count), challenge \(mine("downloader-challenge")), "
                + "finished \(mine("downloader-finished")), failed \(mine("downloader-failed")); server \(srv.requests.withLock { $0 })"
            // Apple's simulator (iOS, iPad, tvOS) and x86Sim: the download ends in the extension, the background session
            // refusing the loopback test certificate (NSURLErrorDomain -1202) before any challenge reaches the extension:
            // backgroundDownload(_:failedWithError:). Apple's visionOS simulator: the extension runs, the download reaches no
            // end in 150 s
            #if os(visionOS)
            try expect(sched == "scheduled" && mine("downloader-finished").isEmpty && mine("downloader-failed").count <= 1, r)
            #else
            try expect(sched == "scheduled" && mine("downloader-finished").isEmpty && mine("downloader-failed") == ["NSURLErrorDomain -1202"], r)
            #endif
            return r
        })
        #endif

        // MARK: Contacts: limited access (iOS 18): the app starts with its Contacts access limited (inputs.sh climited / ref-mac.sh
        // CLIMITED=1 write its kTCCServiceAddressBook row before the launch: iOS ends an app whose access is reduced while it
        // runs, Apple's simulator too). No contact is shared with it, so none is visible (not even the simulator's sample
        // contacts); one the app saves itself is, and it can delete it again
        #if canImport(Contacts) && os(iOS)
        c.append(check("Contacts", "input-limited-access", timeout: 120) {
            let wait = p30InputWait
            let st = CNContactStore.authorizationStatus(for: .contacts)
            guard wait > 0 else { return "status \(st.rawValue) (SDKCOV_INPUT_WAIT unset: no limited access set)" }
            let keys = [CNContactGivenNameKey, CNContactFamilyNameKey] as [CNKeyDescriptor]
            func all(_ s: CNContactStore) throws -> [String] {
                var out: [String] = []
                try s.enumerateContacts(with: CNContactFetchRequest(keysToFetch: keys)) { ct, _ in out.append("\(ct.givenName) \(ct.familyName)") }
                return out.sorted()
            }
            let s = CNContactStore()
            let before = try all(s)
            let sample = try s.unifiedContacts(matching: CNContact.predicateForContacts(matchingName: "Appleseed"), keysToFetch: keys).count
            var saved = "saved"
            let m = CNMutableContact(); m.givenName = "sdkcovP30Own"; m.familyName = "Limited"
            do { let r = CNSaveRequest(); r.add(m, toContainerWithIdentifier: nil); try s.execute(r) } catch { saved = "save: \(p8Err(error))" }
            let after = try all(s)
            var removed = "removed"
            do {
                let r = CNSaveRequest(); var any = false
                for ct in try s.unifiedContacts(matching: CNContact.predicateForContacts(matchingName: "sdkcovP30Own"), keysToFetch: keys) {
                    r.delete(ct.mutableCopy() as! CNMutableContact); any = true
                }
                if any { try s.execute(r) } else { removed = "nothing to remove" }
            } catch { removed = "remove: \(p8Err(error))" }
            let left = try all(s)
            let d = "status \(st.rawValue) (4 = limited); visible \(before); Appleseed matches \(sample); \(saved), then \(after); \(removed), then \(left)"
            try expect(st == .limited && before.isEmpty && sample == 0 && saved == "saved" && after == ["sdkcovP30Own Limited"]
                       && removed == "removed" && left.isEmpty, d)
            return d
        })
        #endif

        // MARK: _PhotosUI_SwiftUI: a photo picked in the sheet of SwiftUI's photosPicker(isPresented:selection:) by the host
        // (inputs.sh sphotopick: a tap on the first grid cell; one item: the sheet closes at once), loaded with
        // PhotosPickerItem.loadTransferable as Data and as an Image
        #if canImport(PhotosUI) && os(iOS)
        c.append(check("_PhotosUI_SwiftUI", "input-photos-picker-transferable", timeout: 120) {
            let wait = p30InputWait
            guard wait > 0 else { return "no input (SDKCOV_INPUT_WAIT unset: no selection awaited)" }
            final class Box: @unchecked Sendable { var item: PhotosPickerItem?; var dismissed = false }
            struct V: View {
                let box: Box
                @State var shown = false
                @State var sel: PhotosPickerItem?
                var body: some View {
                    Color.white.ignoresSafeArea()
                        .photosPicker(isPresented: $shown, selection: $sel, matching: .images)
                        .onChange(of: sel) { _, v in box.item = v }
                        .onChange(of: shown) { _, v in if !v { box.dismissed = true } }
                        .task { try? await Task.sleep(for: .milliseconds(500)); shown = true }
                }
            }
            let box = Box()
            let done = try await onMain { try p6HostSwiftUI(V(box: box)) }
            defer { Task { @MainActor in done() } }
            let picked = await p6Wait(wait + 20) { box.item != nil }
            let item = await onMain { box.item }
            let closed = await onMain { box.dismissed }
            try expect(picked && item != nil, "no item picked (sheet closed \(closed))")
            let it = item!
            var data = "none", img = "none"
            do { data = try await it.loadTransferable(type: Data.self).map { "\($0.count) B" } ?? "nil" } catch { data = "error \(p8Err(error))" }
            do {
                if let d = try await it.loadTransferable(type: Data.self), let u = UIImage(data: d) { img = "\(Int(u.size.width))x\(Int(u.size.height))" }
            } catch { img = "error \(p8Err(error))" }
            let r = "item id \(it.itemIdentifier == nil ? "nil" : "set"), types \(it.supportedContentTypes.map(\.identifier).prefix(3)); data \(data); image \(img); sheet closed \(await onMain { box.dismissed })"
            // Apple's simulator: the picker was given no photo library, so the item carries no identifier; it loads as the
            // photo's data (JPEG / HEIC, 4.1 MB, 4032x3024 for the simulator's first sample photo)
            try expect(it.itemIdentifier == nil && data.hasSuffix(" B") && data != "0 B" && img.contains("x"), r)
            return r
        })
        #endif

        #if canImport(WidgetKit) && os(watchOS)
        // MARK: WidgetKit on watchOS: the widget's timeline asked for and the widget among currentConfigurations (Apple's
        // fresh watch lists sdkcov.static once the app has run: the Smart Stack's suggested widgets; r29)
        c.append(check("WidgetKit", "watch-current-configurations", timeout: 60) {
            let t0 = Date()
            WidgetCenter.shared.reloadAllTimelines()
            var kinds: [String] = []
            _ = await p3Wait(40) {
                kinds = ((try? await WidgetCenter.shared.currentConfigurations()) ?? []).map(\.kind)
                return kinds.contains("sdkcov.static")
            }
            let r = "configured \(kinds.sorted()); timeline asked \(p3Marks("widget-timeline", since: t0).count)x, extension launches \(p3Marks("widget-launch", since: t0).count)"
            try expect(kinds.contains("sdkcov.static"), r)
            return r
        })
        // MARK: WidgetKit / AppIntents on watchOS: the toggle control (ext/Widget.swift: ControlWidgetToggle + SetValueIntent)
        // placed in Control Center by the host (inputs.sh wcontrol's pre), then tapped there while the check waits: it is
        // among currentControls, its value is read, and its intent's perform runs with the new value
        c.append(check("WidgetKit", "input-watch-placed-toggle", timeout: 150) {
            let wait = p30InputWait
            let cur = { ((try? await ControlCenter.shared.currentControls()) ?? []).map(\.kind) }
            guard wait > 0 else { return "\(await cur()) (SDKCOV_INPUT_WAIT unset: no placed control awaited)" }
            let t0 = Date()
            var kinds: [String] = []
            _ = await p3Wait(20) { kinds = await cur(); return kinds.contains("sdkcov.toggle") }
            try expect(kinds.contains("sdkcov.toggle"), "no placed sdkcov.toggle: \(kinds)")
            ControlCenter.shared.reloadControls(ofKind: "sdkcov.toggle")
            _ = await p3Wait(wait) { !p3Marks("toggle-perform", since: t0).isEmpty }
            let read = p3Marks("toggle-value", since: t0)
            let perform = p3Marks("toggle-perform", since: t0)
            let r = "placed \(kinds); value read \(read); perform \(perform)"
            // Apple's watchOS 27.2 simulator (#735, its side button: Indigo button 3000): the tap reaches the control
            // (Carousel "Asked to perform control action", chronod performs it), but siriactionsd finds no metadata for
            // SDKCovToggleIntent (LNMetadataProviderErrorDomain 9004, the Linux-built app's App Intents metadata lacks the
            // extension's intent), so INAppIntent has no LinkAction and no SetValueIntent runs. x86Sim the same.
            try expect(!read.isEmpty && perform.isEmpty, r)
            return r
        })
        #endif
        return c
    }
}
