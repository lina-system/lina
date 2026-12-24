import AppKit
import Foundation

/// Who owns a window, told by the process and its signature, never by a title.
struct WindowOwners: Sendable {
    /// The verified signing identifier. nil when the process is gone or its signature cannot be verified.
    var identifier: @Sendable (pid_t) -> String?
    var owner: @Sendable (UInt32) -> pid_t?
    /// The owner of the window in front, which takes input that names no target.
    var front: @Sendable () -> pid_t?

    static let system = Self(
        identifier: PeerAuthorization.identifier(of:),
        owner: { id in windows(.optionIncludingWindow, id).first?[kCGWindowOwnerPID as String] as? pid_t },
        front: {
            guard let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier else { return nil }
            let shown = windows([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
            return shown.contains { $0[kCGWindowOwnerPID as String] as? pid_t == pid && $0[kCGWindowLayer as String] as? Int == 0 } ? pid : nil
        })

    private static func windows(_ option: CGWindowListOption, _ id: CGWindowID) -> [[String: Any]] {
        CGWindowListCopyWindowInfo(option, id) as? [[String: Any]] ?? []
    }
}

/// Fixed sentences: the audit log writes them as they are, so they never quote the request.
enum CuaTargetRefusal: Error {
    case ownWindow, excludedApp, unknownTarget, freeCode, foreground, foregroundKeys, desktopKeys, lockedKeys, drag, browserDrag

    /// Not the lease's 75: trying again does not help.
    static let exitCode = 77
    var message: String {
        switch self {
        case .ownWindow: "hands.excluded_app: this window belongs to LINA; only the owner can act in it"
        case .excludedApp: "hands.excluded_app: this app is excluded from screen control"
        case .unknownTarget: "hands.excluded_app: the target window could not be determined"
        case .freeCode: "hands.excluded_app: this tool can reach any window and is not allowed"
        case .foreground: "hands.excluded_app: the pointer can hit any window in the foreground; leave delivery_mode out or use background, without foreground_fallback"
        case .foregroundKeys: "hands.excluded_app: keys can reach any app in the foreground; leave delivery_mode out or use background, without foreground_fallback"
        case .desktopKeys: "hands.excluded_app: keys and text for the whole desktop can reach any app; leave scope out and name a pid or window_id"
        case .lockedKeys: "hands.excluded_app: typing while the Mac is locked is not allowed, with or without locked_input"
        case .drag: "hands.excluded_app: drag is not available, because its end point cannot be checked"
        case .browserDrag: "hands.excluded_app: a drag in a web page works only with input_route \"dom_event\" and refs, as a single call"
        }
    }
    var auditError: String {
        switch self {
        case .ownWindow: "hands.excluded_app"
        case .excludedApp: "hands.excluded_app: excluded app"
        case .unknownTarget: "hands.excluded_app: unresolved"
        case .freeCode: "hands.excluded_app: free code"
        case .foreground: "hands.excluded_app: foreground pointer"
        case .foregroundKeys: "hands.excluded_app: foreground keys"
        case .desktopKeys: "hands.excluded_app: desktop keys"
        case .lockedKeys: "hands.excluded_app: locked keys"
        case .drag: "hands.excluded_app: drag"
        case .browserDrag: "hands.excluded_app: browser drag"
        }
    }
}

/// Refuses input aimed at an app of `excluded-apps.txt`. LINA's own apps are among them: in their windows an agent
/// could answer an approval card in the owner's place. LINA's web app in a browser is not covered (lina#654).
/// How the driver reads a call was taken from the source of the pinned release; check it again on an upgrade.
struct CuaTargetGuard: Sendable {
    let owners: WindowOwners
    let apps: AppLookup
    let locked: @Sendable () -> Bool

    /// Every other action of `page` runs code or changes a browser that is named by bundle id.
    private static let pageActions: Set<String> = ["get_text", "query_dom", "click_element", "insert_text", "type_keystrokes"]
    private static let pointerTools: Set<String> = ["click", "double_click", "right_click", "drag", "scroll", "move_cursor"]
    /// The driver takes a pid from `target` for these only.
    private static let targetTools: Set<String> = ["click", "drag", "scroll", "move_cursor", "type_text", "press_key", "hotkey"]
    /// The names a step may use, with the tool the driver runs for each.
    private static let stepTools: [String: String] = {
        var tools = ["set_value": "set_value", "type_text": "type_text", "press_key": "press_key", "hotkey": "hotkey",
                     "key": "press_key", "keypress": "press_key", "type": "type_text", "set": "set_value",
                     "hover": "move_cursor", "mouse_move": "move_cursor", "triple_click": "click"]
        for tool in pointerTools { tools[tool] = tool }
        for key in ["return", "enter", "tab", "escape", "esc", "space", "backspace", "up", "down", "left", "right",
                    "home", "end", "pageup", "pagedown"] { tools[key] = "press_key" }
        return tools
    }()
    /// The driver skips these in a batch, or runs them as the read at its end.
    private static let stepReads: Set<String> = [
        "get_window_state", "get_desktop_state", "get_accessibility_tree", "get_browser_state", "list_windows", "verify_state", "zoom",
    ]

    private struct Named {
        let process: Bool
        let any: Bool
        init(_ fields: [String: JSONValue], target: Bool) {
            let places = [fields, target ? fields["target"]?.object ?? [:] : [:]]
            process = places.contains { CuaTargetGuard.has($0, "pid") }
            any = process || places.contains { CuaTargetGuard.has($0, "window_id") }
        }
    }

    func check(_ name: String, _ args: [String: JSONValue]) throws {
        if Self.drags(name, args) { throw CuaTargetRefusal.drag }
        if Self.typesWhileLocked(.object(args)) { throw CuaTargetRefusal.lockedKeys }
        switch name {
        // Provisional: on its other route, also the default, the driver sends mouse events without intercepting the drag,
        // so the browser may start a system drag, and its drop follows the real pointer. No step may use this tool.
        case "browser_pointer" where args["action"] == .string("drag") && args["input_route"] != .string("dom_event"):
            throw CuaTargetRefusal.browserDrag
        case "clipboard_write", "launch_app": return // They put no input into a window.
        case "browser_prepare" where !["pid", "window_id", "target"].contains(where: { Self.has(args, $0) }):
            // Without a strategy it starts a browser of the driver's own. A strategy attaches to a browser that runs, so it must name it.
            guard !Self.has(args, "strategy") else { throw CuaTargetRefusal.unknownTarget }
            return
        case "run_script", "replay_trajectory": throw CuaTargetRefusal.freeCode
        case "page" where !Self.pageActions.contains(args["action"]?.string ?? ""): throw CuaTargetRefusal.freeCode
        default: break
        }
        var processes: Set<pid_t> = [], windows: Set<UInt32> = []
        try Self.collect(.object(args), &processes, &windows)
        for window in windows {
            guard let owner = owners.owner(window) else { throw CuaTargetRefusal.unknownTarget }
            processes.insert(owner)
        }
        for process in processes { try check(process) }
        let needsFront = ["run_steps", "run_actions"].contains(name)
            ? try Self.stepsNeedFront(args) : try Self.needsFront(name, args, Self.named(args, target: Self.targetTools.contains(name)))
        if needsFront { try check(owners.front()) }
        try refuseKeys(name, args)
    }

    /// In the foreground, or for the whole desktop, the driver posts keys to the queue of the whole Mac, which names no
    /// process. What holds the keyboard gets them, and that can be an open panel of another app than the one in front.
    /// In the foreground `type_text` is posted to the named process, except for Screen Sharing and the iOS Simulator.
    /// The driver looks for a locked screen only when a background call has a window, so the gate looks for every call.
    private func refuseKeys(_ name: String, _ args: [String: JSONValue]) throws {
        var calls = [(name, args)], batch: [String: JSONValue]?
        if ["run_steps", "run_actions"].contains(name), case .array(let steps) = args["steps"] {
            calls = try steps.compactMap { step in try Self.action(of: step.object ?? [:]) }
            batch = args
        }
        for (tool, args) in calls where ["press_key", "hotkey", "type_text"].contains(tool) {
            guard !Self.wholeDesktop(args) else { throw CuaTargetRefusal.desktopKeys }
            guard tool == "type_text" || Self.onlyBackground(args, batch: batch) else { throw CuaTargetRefusal.foregroundKeys }
            guard !locked() else { throw CuaTargetRefusal.lockedKeys }
        }
    }

    private static func wholeDesktop(_ args: [String: JSONValue]) -> Bool {
        args["scope"] == .string("desktop") || args["target"]?.object?["kind"] == .string("desktop")
    }

    private static func onlyBackground(_ args: [String: JSONValue], batch: [String: JSONValue]?) -> Bool {
        let modes = [args["delivery_mode"], args["dispatch"], batch?["delivery_mode"], batch?["dispatch"]]
        let fallback = batch?["foreground_fallback"]
        return modes.allSatisfy { $0 == nil || $0 == .string("background") } && (fallback == nil || fallback == .bool(false))
    }

    /// Provisional: the driver does not check that a drag ends in the named window, and macOS lets a drop follow the
    /// real pointer, also when the drag was sent in the background.
    private static func drags(_ name: String, _ args: [String: JSONValue]) -> Bool {
        guard ["run_steps", "run_actions"].contains(name), case .array(let steps) = args["steps"] else { return name == "drag" }
        return steps.contains { step in
            let step = step.object ?? [:]
            return step["tool"]?.string?.lowercased() == "drag" || step.keys.contains { $0.lowercased() == "drag" }
        }
    }

    private func check(_ process: pid_t?) throws {
        guard let process, let identifier = owners.identifier(process), let bundleID = apps.bundleID(process), !bundleID.isEmpty else {
            throw CuaTargetRefusal.unknownTarget
        }
        // The signature cannot be made up. The bundle id is what the list is written in, and the two can differ.
        for id in [identifier, bundleID] where ExcludedApps.contains(id) {
            throw ExcludedApps.isLINA(id) ? CuaTargetRefusal.ownWindow : .excludedApp
        }
    }

    /// Provisional: with `locked_input` the driver sends keys while the screen is locked. It also takes "true" as text, so
    /// only a plain false passes.
    private static func typesWhileLocked(_ value: JSONValue) -> Bool {
        switch value {
        case .array(let items): items.contains { typesWhileLocked($0) }
        case .object(let fields):
            fields.contains { key, field in (key == "locked_input" && field != .bool(false)) || typesWhileLocked(field) }
        default: false
        }
    }

    private static func collect(_ value: JSONValue, _ processes: inout Set<pid_t>, _ windows: inout Set<UInt32>) throws {
        switch value {
        case .array(let items): for item in items { try collect(item, &processes, &windows) }
        case .object(let fields):
            for (key, field) in fields where field != .null {
                switch key {
                case "pid": processes.insert(pid_t(try id(field, upTo: Int(Int32.max))))
                case "window_id": windows.insert(UInt32(try id(field, upTo: Int(UInt32.max))))
                default: try collect(field, &processes, &windows)
                }
            }
        default: return
        }
    }

    /// The driver also takes an id written as a string.
    private static func id(_ value: JSONValue, upTo largest: Int) throws -> Int {
        let number: Int? = switch value {
        case .number(let number): Int(exactly: number)
        case .string(let text): Int(text)
        default: nil
        }
        guard let number, (1...largest).contains(number) else { throw CuaTargetRefusal.unknownTarget }
        return number
    }

    private static func has(_ fields: [String: JSONValue], _ key: String) -> Bool { fields[key] ?? .null != .null }

    /// Whether the input goes to the window in front. Throws when it goes somewhere this process cannot tell.
    private static func needsFront(_ tool: String, _ args: [String: JSONValue], _ target: Named, batch: [String: JSONValue]? = nil) throws -> Bool {
        try refuseForeground(tool, args, batch: batch)
        let desktop = wholeDesktop(args)
        // The pointer acts on whatever window is at that point of the screen.
        if desktop, pointerTools.contains(tool) { throw CuaTargetRefusal.unknownTarget }
        // Without a pid the driver takes the one the token was made for, which only the driver knows.
        if has(args, "element_token"), !target.process { throw CuaTargetRefusal.unknownTarget }
        return desktop || !target.any
    }

    /// In the foreground the driver sends real pointer input to a point of the screen without checking that it lies in
    /// the named window, and another window can lie over it. `dispatch` is its old name for `delivery_mode`. A batch
    /// passes its mode on to its steps, and `foreground_fallback` repeats a step in the foreground.
    private static func refuseForeground(_ tool: String, _ args: [String: JSONValue], batch: [String: JSONValue]?) throws {
        if pointerTools.contains(tool) {
            guard onlyBackground(args, batch: batch) else { throw CuaTargetRefusal.foreground }
        } else if ["type_text", "type_text_chars", "press_key", "hotkey"].contains(tool), has(args, "x") || has(args, "y") {
            // With a point, the keyboard tools click there first.
            var modes: [JSONValue?] = [args["dispatch"], batch?["delivery_mode"], batch?["dispatch"]]
            if ![nil, .null, .bool(false)].contains(batch?["foreground_fallback"]) { modes.append(.string("foreground")) }
            if let own = args["delivery_mode"], batch == nil || own.string != nil { modes = [own] }
            if modes.contains(where: { $0?.string?.lowercased() == "foreground" }) { throw CuaTargetRefusal.foreground }
        }
    }

    private static func stepsNeedFront(_ batch: [String: JSONValue]) throws -> Bool {
        guard case .array(let steps) = batch["steps"] else { throw CuaTargetRefusal.unknownTarget }
        // The driver passes a target on from some steps and not from others, so only that of the batch counts here.
        let shared = try named(batch)
        var front = false
        for step in steps {
            guard let step = step.object else { throw CuaTargetRefusal.unknownTarget }
            if let (tool, args) = try action(of: step) {
                // An element given in words is looked for in the process of the flat pid, not of `target`.
                let inWords = ["role", "name", "label", "nth"].contains { has(args, $0) }
                let own = try named(args, target: !inWords && targetTools.contains(tool))
                let aim = own.any ? own : shared
                if inWords, !aim.process { throw CuaTargetRefusal.unknownTarget }
                if try needsFront(tool, args, aim, batch: batch) { front = true }
            }
            var checks: [JSONValue] = switch step["expect"] ?? .null {
            case .null: []
            case .array(let checks): checks
            case let check: [check]
            }
            if let check = step["wait_for"], check != .null { checks.append(check) }
            for check in checks {
                guard let fields = check.object else { throw CuaTargetRefusal.unknownTarget }
                _ = try named(fields)
            }
        }
        return front
    }

    /// In a step the driver looks up an app or a window title by itself, and the result replaces the pid. No single
    /// tool of the pinned release takes such a name; one that did must not pass as a call without a target.
    private static func named(_ fields: [String: JSONValue], target: Bool = false) throws -> Named {
        guard !["app", "window", "bundle_id", "title"].contains(where: { has(fields, $0) }) else { throw CuaTargetRefusal.unknownTarget }
        return Named(fields, target: target)
    }

    /// The tool and arguments of `{tool, args}` or `{<tool>: args}`. nil for a step that only reads or checks.
    private static func action(of step: [String: JSONValue]) throws -> (String, [String: JSONValue])? {
        let others = step.filter { !["tool", "args", "wait_for", "expect", "timeout_ms"].contains($0.key) && $0.value != .null }
        let name: String, given: JSONValue?
        if let tool = step["tool"] {
            guard let text = tool.string, others.isEmpty else { throw CuaTargetRefusal.unknownTarget }
            (name, given) = (text.lowercased(), step["args"])
        } else {
            guard step["args"] == nil, others.count <= 1 else { throw CuaTargetRefusal.unknownTarget }
            guard let (key, value) = others.first else { return nil }
            (name, given) = (key.lowercased(), value)
        }
        if stepReads.contains(name) || name.contains("screenshot") { return nil }
        guard let args = given ?? .null == .null ? [:] : given?.object else { throw CuaTargetRefusal.unknownTarget }
        // Without a key, "press" is a click.
        guard let tool = name == "press" ? (args["key"] == nil ? "click" : "press_key") : stepTools[name] else {
            throw CuaTargetRefusal.unknownTarget
        }
        return (tool, args)
    }
}
