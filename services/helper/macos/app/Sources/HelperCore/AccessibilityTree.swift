import Foundation
import ApplicationServices
import AppKit

/// Children are fetched individually so a hostile or very large application
/// cannot defeat max_nodes by returning an array.
protocol AccessibilityElement {
    /// Everything but the value, so a secure field is known before its value could be read.
    /// A role or subrole that could not be read is left out; null means the element has none.
    func snapshot() throws -> [String: JSONValue]
    func value() throws -> String?
    func label(_ snapshot: [String: JSONValue]) throws -> String?
    /// nil when the page gives no web address.
    func pageAddress() throws -> String?
    /// nil when the children could not be counted, which is not the same as having none.
    func childCount() throws -> Int?
    func child(at index: Int) throws -> (any AccessibilityElement)?
}

enum AccessibilityTree {
    /// True as well when the role or subrole could not be read: the element may be a password field.
    static func isSecure(_ snapshot: [String: JSONValue]) -> Bool {
        // The application is no field, and nothing could be read at all if its subrole hid it.
        if snapshot["role"] == .string(kAXApplicationRole) { return false }
        guard let role = snapshot["role"], let subrole = snapshot["subrole"] else { return true }
        let secure = JSONValue.string(kAXSecureTextFieldSubrole)
        return role == secure || subrole == secure
    }

    /// The one path by which a value leaves the helper. A secure field's value is not even read.
    static func value(of element: any AccessibilityElement, snapshot: [String: JSONValue]) throws -> String? {
        isSecure(snapshot) ? nil : try element.value()
    }

    /// Visits elements in order; `visit` decides whether to go below an element.
    /// Returns false when part of the tree may be unvisited: at a limit, or where children could not be fetched.
    static func walk(_ root: any AccessibilityElement, depth: Int, maxNodes: Int, context: ActionContext,
                     visit: (any AccessibilityElement, [String: JSONValue], _ path: String, _ level: Int) throws -> Bool) throws -> Bool {
        var visited = 0, complete = true
        func step(_ element: any AccessibilityElement, path: String, level: Int) throws {
            try context.checkDeadline()
            visited += 1
            let snapshot = try element.snapshot()
            // Browsers expose the typed text again in the children of a password field.
            guard try visit(element, snapshot, path, level), !isSecure(snapshot) else { return }
            guard level < depth, let count = try element.childCount() else { complete = false; return }
            for index in 0..<max(0, count) {
                try context.checkDeadline()
                guard visited < maxNodes else { complete = false; return }
                guard let child = try element.child(at: index) else { complete = false; continue }
                try step(child, path: path + "/\(index)", level: level + 1)
            }
        }
        try step(root, path: "0", level: 0)
        return complete
    }

    // Root is the application at "0"; every suffix is a zero-based child index.
    static func read(_ root: any AccessibilityElement, depth: Int, maxNodes: Int,
                     context: ActionContext) throws -> [[String: JSONValue]] {
        var result: [[String: JSONValue]] = []
        _ = try walk(root, depth: depth, maxNodes: maxNodes, context: context) { element, snapshot, path, _ in
            var values = snapshot
            values["value"] = try value(of: element, snapshot: snapshot).map(JSONValue.string) ?? .null
            // An app can repeat the typed text in the title.
            if isSecure(snapshot) { values["title"] = .null }
            for key in ["role", "subrole", "title", "value"] {
                if let text = values[key]?.string { values[key] = .string(String(text.prefix(512))) }
                else if values[key] == nil { values[key] = .null }
            }
            values["frame"] = values["frame"] ?? .null
            values["enabled"] = values["enabled"] ?? .null
            values["path"] = .string(path)
            result.append(values)
            return true
        }
        return result
    }
}

/// How an AX read error is treated. Apps return kAXErrorFailure for attributes they cannot
/// produce right now (Finder does for several), so a failure means "no value" rather than
/// failing the whole tree; a disabled API or a dead element still surfaces.
enum AXReadOutcome: Equatable {
    case value, absent, error(ErrorCode)
    static func classify(_ error: AXError) -> AXReadOutcome {
        switch error {
        case .success: return .value
        case .attributeUnsupported, .noValue, .failure: return .absent
        case .apiDisabled: return .error(.permissionMissing)
        case .invalidUIElement, .cannotComplete, .illegalArgument: return .error(.targetNotFound)
        default: return .error(.internalError)
        }
    }
}

struct RunningApp: Equatable, Sendable {
    let pid: pid_t
    let bundleID: String?
    let name: String?
}

/// The reads that can fail, so a test can answer with the errors a real app returns.
struct AXCalls: Sendable {
    var value: @Sendable (AXUIElement, String, inout CFTypeRef?) -> AXError = { AXUIElementCopyAttributeValue($0, $1 as CFString, &$2) }
    var childCount: @Sendable (AXUIElement, inout CFIndex) -> AXError = {
        AXUIElementGetAttributeValueCount($0, kAXChildrenAttribute as CFString, &$1)
    }
    var child: @Sendable (AXUIElement, CFIndex, inout CFArray?) -> AXError = {
        AXUIElementCopyAttributeValues($0, kAXChildrenAttribute as CFString, $1, 1, &$2)
    }
}

struct SystemAccessibilityElement: AccessibilityElement {
    let element: AXUIElement
    var calls = AXCalls()
    static func running(_ app: String, apps: AppLookup, context: ActionContext) throws -> RunningApp {
        let completion = ActionCompletion<RunningApp>()
        DispatchQueue.main.async {
            do {
                try context.checkDeadline()
                let pid = app == "frontmost" ? apps.frontmost()
                    : NSRunningApplication.runningApplications(withBundleIdentifier: app).first(where: { !$0.isTerminated })?.processIdentifier
                guard let pid else { throw HelperError(.targetNotFound, "application not running") }
                completion.finish(.success(RunningApp(pid: pid, bundleID: apps.bundleID(pid),
                                                      name: NSRunningApplication(processIdentifier: pid)?.localizedName)))
            } catch { completion.finish(.failure((error as? HelperError) ?? HelperError(.internalError, "application lookup failed"))) }
        }
        return try completion.wait(context)
    }
    static func application(_ app: String, apps: AppLookup, context: ActionContext) throws -> SystemAccessibilityElement {
        let found = try running(app, apps: apps, context: context)
        try ExcludedApps.check(found.bundleID)
        return application(found, context: context)
    }
    static func application(_ app: RunningApp, context: ActionContext) -> SystemAccessibilityElement {
        let root = AXUIElementCreateApplication(app.pid)
        // Bound each synchronous AX IPC as well as the dispatcher's total deadline.
        AXUIElementSetMessagingTimeout(root, Float(min(1, max(0.01, context.deadline - ProcessInfo.processInfo.systemUptime))))
        return Self(element: root)
    }
    func attribute(_ name: String) throws -> CFTypeRef? {
        var value: CFTypeRef?
        let error = calls.value(element, name, &value)
        if AXReadOutcome.classify(error) == .absent { return nil }
        try check(error)
        return value
    }
    private func check(_ error: AXError) throws {
        switch error {
        case .success: return
        case .apiDisabled: throw HelperError(.permissionMissing, "accessibility")
        case .invalidUIElement, .cannotComplete, .illegalArgument: throw HelperError(.targetNotFound, "AX target unavailable")
        default: throw HelperError(.internalError, "accessibility operation failed (AXError \(error.rawValue))")
        }
    }
    private func text(_ name: String) throws -> String? {
        let value = try attribute(name)
        return value as? String ?? (value as? NSNumber)?.stringValue
    }
    /// nil when the app failed to answer, which `text` would report as having no such attribute.
    private func kind(_ name: String) throws -> JSONValue? {
        var value: CFTypeRef?
        let error = calls.value(element, name, &value)
        if error == .failure { return nil }
        if AXReadOutcome.classify(error) == .absent { return .null }
        try check(error)
        return (value as? String).map(JSONValue.string)
    }
    func element(_ name: String) throws -> SystemAccessibilityElement? {
        guard let value = try attribute(name), CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return Self(element: value as! AXUIElement, calls: calls)
    }
    func value() throws -> String? { try text(kAXValueAttribute) }
    func pageAddress() throws -> String? { Browser.address((try attribute(kAXURLAttribute) as? URL)?.absoluteString) }
    func label(_ snapshot: [String: JSONValue]) throws -> String? {
        var parts = [snapshot["title"]?.string, try text(kAXDescriptionAttribute)]
        if let role = snapshot["role"]?.string, [kAXTextFieldRole, kAXTextAreaRole, kAXComboBoxRole].contains(role) {
            parts.append(try text(kAXPlaceholderValueAttribute))
            // A form often names a field only through a separate static text. Without it the
            // caller could not tell that a plain field asks for a password.
            if let title = try element(kAXTitleUIElementAttribute) {
                let snapshot = try title.snapshot()
                if snapshot["role"] == .string(kAXStaticTextRole), try !title.isBelowSecureFieldOrUnknown() {
                    parts.append(try AccessibilityTree.value(of: title, snapshot: snapshot))
                }
            }
        }
        var seen = Set<String>()
        let label = parts.compactMap { $0 }.filter { !$0.isEmpty && seen.insert($0).inserted }.joined(separator: " ")
        return label.isEmpty ? nil : label
    }
    /// Unknown when the way up to the application could not be checked, also because a parent is gone.
    private func isBelowSecureFieldOrUnknown() throws -> Bool {
        do { return try isBelowSecureField() } catch let error as HelperError where error.code == .targetNotFound { return true }
    }
    private func isBelowSecureField() throws -> Bool {
        var element = self
        // The parents an app reports could form a loop.
        for _ in 0..<100 {
            guard let parent = try element.element(kAXParentAttribute) else { return true }
            var kinds: [String: JSONValue] = [:]
            kinds["role"] = try parent.kind(kAXRoleAttribute)
            kinds["subrole"] = try parent.kind(kAXSubroleAttribute)
            if AccessibilityTree.isSecure(kinds) { return true }
            if kinds["role"] == .string(kAXApplicationRole) { return false }
            element = parent
        }
        return true
    }
    func snapshot() throws -> [String: JSONValue] {
        var result: [String: JSONValue] = [:]
        result["role"] = try kind(kAXRoleAttribute)
        result["subrole"] = try kind(kAXSubroleAttribute)
        // Whole: a browser puts the mark of a private window at the end.
        result["title"] = try text(kAXTitleAttribute).map(JSONValue.string) ?? .null
        result["enabled"] = (try attribute(kAXEnabledAttribute) as? NSNumber).map { .bool($0.boolValue) } ?? .null
        var point = CGPoint.zero, size = CGSize.zero
        if let position = try attribute(kAXPositionAttribute), CFGetTypeID(position) == AXValueGetTypeID(),
           let dimensions = try attribute(kAXSizeAttribute), CFGetTypeID(dimensions) == AXValueGetTypeID(),
           AXValueGetValue(position as! AXValue, .cgPoint, &point), AXValueGetValue(dimensions as! AXValue, .cgSize, &size),
           [point.x, point.y, size.width, size.height].allSatisfy({ $0.isFinite }) {
            result["frame"] = .object(["x": .number(point.x), "y": .number(point.y), "width": .number(size.width), "height": .number(size.height)])
        } else { result["frame"] = .null }
        return result
    }
    func childCount() throws -> Int? {
        var count = 0
        let error = calls.childCount(element, &count)
        if error == .failure { return nil }
        if AXReadOutcome.classify(error) == .absent { return 0 }
        try check(error)
        return count
    }
    func child(at index: Int) throws -> (any AccessibilityElement)? {
        guard index >= 0, let count = try childCount(), index < count else { return nil }
        var values: CFArray?
        let error = calls.child(element, index, &values)
        if error == .illegalArgument || error == .invalidUIElement || error == .failure { return nil }
        try check(error)
        guard let values, CFArrayGetCount(values) == 1 else { return nil }
        let value = unsafeBitCast(CFArrayGetValueAtIndex(values, 0), to: CFTypeRef.self)
        guard CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return Self(element: value as! AXUIElement, calls: calls)
    }
}
