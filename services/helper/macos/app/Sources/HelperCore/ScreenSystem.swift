import Foundation
import AppKit
import ApplicationServices
import Carbon
import Vision

enum Browser {
    /// How the title of a normal window ends. A private window adds a mark after this in the browser's
    /// language, so only this ending shows a normal window. Not finding a mark we know shows nothing.
    private static let normalEnding = [
        "com.google.Chrome": " - Google Chrome", "com.google.Chrome.beta": " - Google Chrome Beta",
        "com.google.Chrome.dev": " - Google Chrome Dev", "com.google.Chrome.canary": " - Google Chrome Canary",
    ]
    private static let others: Set<String> = [
        "com.apple.Safari", "com.apple.SafariTechnologyPreview", "company.thebrowser.Browser", "company.thebrowser.dia",
        "com.naver.Whale", "com.operasoftware.Opera", "com.vivaldi.Vivaldi", "com.kagi.kagimacOS", "org.chromium.Chromium",
        "com.microsoft.edgemac", "com.brave.Browser", "org.mozilla.firefox", "org.mozilla.firefoxdeveloperedition",
        "org.torproject.torbrowser", "com.duckduckgo.macos.browser",
    ]
    private static let marks = ["incognito", "inprivate", "private browsing", "(private)", "시크릿", "사생활 보호", "개인정보 보호"]

    static func isBrowser(_ bundleID: String, opensWebLinks: Bool) -> Bool {
        // A website installed as an app has an id made from the browser's: com.google.Chrome.app.<id>.
        let browser = bundleID.components(separatedBy: ".app.")[0]
        return opensWebLinks || normalEnding[browser] != nil || others.contains(browser) || bundleID.hasPrefix("com.apple.Safari.WebApp")
    }
    /// No list names every browser, but each one registers for web links.
    static func opensWebLinks(_ bundleID: String) -> Bool {
        let openers = Set(NSWorkspace.shared.urlsForApplications(toOpen: URL(string: "https://example.com")!))
        return !openers.isDisjoint(with: NSWorkspace.shared.urlsForApplications(withBundleIdentifier: bundleID))
    }
    /// nil means it cannot be told; the caller must not take that for a normal window.
    static func isPrivate(bundleID: String?, title: String?, address: String?, opensWebLinks: Bool) -> Bool? {
        guard let bundleID else { return nil }
        guard isBrowser(bundleID, opensWebLinks: opensWebLinks) || address != nil else { return false }
        guard let title else { return nil }
        if marks.contains(where: { title.localizedCaseInsensitiveContains($0) }) { return true }
        return normalEnding[bundleID].map(title.hasSuffix) == true ? false : nil
    }
    static func address(_ text: String?) -> String? {
        guard let text, let scheme = URL(string: text)?.scheme?.lowercased(), ["http", "https"].contains(scheme) else { return nil }
        return text
    }
}

extension ScreenDependencies {
    static func screenIsLocked() -> Bool {
        (CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? Bool ?? false
    }

    static func system(apps: AppLookup, probe: @escaping @Sendable () -> [String: JSONValue]) -> Self {
        // The hardware state leaves out input that cua-driver posts, which is not the person's.
        let source = CGEventSourceStateID.hidSystemState
        let anyInput = CGEventType(rawValue: ~0)! // kCGAnyInputEventType, a macro Swift does not import
        return Self(
            now: { ProcessInfo.processInfo.systemUptime }, sleep: { Thread.sleep(forTimeInterval: $0) },
            idle: { CGEventSource.secondsSinceLastEventType(source, eventType: anyInput) },
            keyIdle: { CGEventSource.secondsSinceLastEventType(source, eventType: .keyDown) },
            keyPresses: { CGEventSource.counterForEventType(source, eventType: .keyDown) },
            locked: ScreenDependencies.screenIsLocked,
            secureInput: { IsSecureEventInputEnabled() },
            frontKey: { context in
                let app = try SystemAccessibilityElement.running("frontmost", apps: apps, context: context)
                return .init(pid: app.pid, window: windows(of: app.pid).first { $0.layer == 0 }?.id)
            },
            front: { context in
                let app = try SystemAccessibilityElement.running("frontmost", apps: apps, context: context)
                // Before the title is read. One code for both, so that `screen.next` can tell them from an app that went away.
                guard let id = app.bundleID, !ExcludedApps.contains(id) else {
                    throw HelperError(.notAllowed, "the app in front is excluded from screen control or cannot be identified")
                }
                return (app, try window(of: app, context: context))
            },
            recognize: { id, context in
                let image = try ScreenshotAction.capture(.window(id), probe: probe, context: context)
                let request = VNRecognizeTextRequest()
                request.recognitionLevel = .accurate
                request.recognitionLanguages = ["ko-KR", "en-US"]
                try VNImageRequestHandler(cgImage: image).perform([request])
                return (request.results ?? []).compactMap { $0.topCandidates(1).first?.string }
            })
    }

    private static func window(of app: RunningApp, context: ActionContext) throws -> ScreenWindow? {
        guard let root = try SystemAccessibilityElement.application(app, context: context).element(kAXFocusedWindowAttribute) else { return nil }
        let snapshot = try root.snapshot()
        // Accessibility has no public window id, so the window list is matched by owner and frame.
        guard let frame = ScreenActions.rect(snapshot["frame"]),
              let id = onlyWindow(at: frame, in: windows(of: app.pid)) else { return nil }
        let opensWebLinks = app.bundleID.map(Browser.opensWebLinks) ?? false
        let isBrowser = app.bundleID.map { Browser.isBrowser($0, opensWebLinks: opensWebLinks) } ?? true
        var address = Browser.address(try root.attribute(kAXDocumentAttribute) as? String)
        if address == nil, isBrowser { address = try pageAddress(below: root, in: frame, context: context) }
        let title = snapshot["title"]?.string
        return ScreenWindow(id: id, title: title, address: address,
                            isPrivate: Browser.isPrivate(bundleID: app.bundleID, title: title, address: address, opensWebLinks: opensWebLinks),
                            isBrowser: isBrowser, frame: frame, root: root)
    }

    /// The first page that gives an address. One with an empty frame is not what the person sees, so it does not name the window.
    static func pageAddress(below root: any AccessibilityElement, in window: CGRect, context: ActionContext) throws -> String? {
        var address: String?
        _ = try AccessibilityTree.walk(root, depth: 16, maxNodes: 400, context: context) { element, snapshot, _, _ in
            guard address == nil else { return false }
            guard ScreenActions.isPage(snapshot, in: window), ScreenActions.rect(snapshot["frame"])?.isEmpty != true else { return true }
            address = try element.pageAddress()
            return false
        }
        return address
    }

    /// nil when two windows share the frame: the picture could then be of the one that was not checked.
    static func onlyWindow(at frame: CGRect, in windows: [(id: UInt32, layer: Int, frame: CGRect)]) -> UInt32? {
        let found = windows.filter { matches($0.frame, frame) }
        return found.count == 1 ? found[0].id : nil
    }

    private static func matches(_ a: CGRect, _ b: CGRect) -> Bool {
        abs(a.minX - b.minX) <= 1 && abs(a.minY - b.minY) <= 1 && abs(a.width - b.width) <= 1 && abs(a.height - b.height) <= 1
    }

    /// Front to back. Window names are in this list too and are not read.
    private static func windows(of pid: pid_t) -> [(id: UInt32, layer: Int, frame: CGRect)] {
        let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
        return list.compactMap { info in
            guard info[kCGWindowOwnerPID as String] as? pid_t == pid, let id = info[kCGWindowNumber as String] as? UInt32,
                  let layer = info[kCGWindowLayer as String] as? Int, let bounds = info[kCGWindowBounds as String] as? NSDictionary,
                  let frame = CGRect(dictionaryRepresentation: bounds) else { return nil }
            return (id, layer, frame)
        }
    }
}
