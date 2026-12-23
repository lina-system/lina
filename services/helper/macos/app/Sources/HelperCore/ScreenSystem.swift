import Foundation
import ApplicationServices
import Carbon
import Vision

enum Browser {
    /// These put a mark in the title of every private window, so a title without one is a normal window.
    private static let marking: Set<String> = [
        "com.google.Chrome", "com.google.Chrome.beta", "com.google.Chrome.dev", "com.google.Chrome.canary",
        "com.microsoft.edgemac", "com.brave.Browser", "org.mozilla.firefox",
    ]
    private static let others: Set<String> = [
        "com.apple.Safari", "com.apple.SafariTechnologyPreview", "company.thebrowser.Browser", "company.thebrowser.dia",
        "com.naver.Whale", "com.operasoftware.Opera", "com.vivaldi.Vivaldi", "com.kagi.kagimacOS", "org.chromium.Chromium",
    ]
    private static let marks = ["incognito", "inprivate", "private browsing", "(private)", "시크릿", "사생활 보호", "개인정보 보호"]

    static func isKnown(_ bundleID: String?) -> Bool {
        bundleID.map { marking.contains($0) || others.contains($0) } ?? false
    }
    /// nil means it cannot be told; the caller must not take that for a normal window.
    static func isPrivate(bundleID: String?, title: String?, address: String?) -> Bool? {
        guard isKnown(bundleID) || address != nil else { return false }
        guard let title else { return nil }
        if marks.contains(where: { title.localizedCaseInsensitiveContains($0) }) { return true }
        return bundleID.map(marking.contains) == true ? false : nil
    }
    static func address(_ text: String?) -> String? {
        guard let text, let scheme = URL(string: text)?.scheme?.lowercased(), ["http", "https"].contains(scheme) else { return nil }
        return text
    }
}

extension ScreenDependencies {
    static func system(probe: @escaping @Sendable () -> [String: JSONValue]) -> Self {
        // The hardware state leaves out input that cua-driver posts, which is not the person's.
        let source = CGEventSourceStateID.hidSystemState
        let anyInput = CGEventType(rawValue: ~0)! // kCGAnyInputEventType, a macro Swift does not import
        return Self(
            now: { ProcessInfo.processInfo.systemUptime }, sleep: { Thread.sleep(forTimeInterval: $0) },
            idle: { CGEventSource.secondsSinceLastEventType(source, eventType: anyInput) },
            keyIdle: { CGEventSource.secondsSinceLastEventType(source, eventType: .keyDown) },
            keyPresses: { CGEventSource.counterForEventType(source, eventType: .keyDown) },
            locked: { (CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? Bool ?? false },
            secureInput: { IsSecureEventInputEnabled() },
            frontKey: { context in
                let app = try SystemAccessibilityElement.running("frontmost", context: context)
                return .init(pid: app.pid, window: windows(of: app.pid).first { $0.layer == 0 }?.id)
            },
            front: { context in
                let app = try SystemAccessibilityElement.running("frontmost", context: context)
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
              let id = windows(of: app.pid).first(where: { matches($0.frame, frame) })?.id else { return nil }
        var address = Browser.address(try root.attribute(kAXDocumentAttribute) as? String)
        if address == nil, Browser.isKnown(app.bundleID) {
            _ = try AccessibilityTree.walk(root, depth: 16, maxNodes: 400, context: context) { element, snapshot, _, _ in
                guard address == nil else { return false }
                guard snapshot["role"] == .string("AXWebArea"), let page = element as? SystemAccessibilityElement else { return true }
                address = Browser.address((try page.attribute(kAXURLAttribute) as? URL)?.absoluteString)
                return false
            }
        }
        let title = snapshot["title"]?.string
        return ScreenWindow(id: id, title: title, address: address,
                            isPrivate: Browser.isPrivate(bundleID: app.bundleID, title: title, address: address),
                            frame: frame, root: root)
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
