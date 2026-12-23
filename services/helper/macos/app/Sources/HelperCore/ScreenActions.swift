import Foundation
import ApplicationServices

struct ScreenWindow {
    let id: UInt32
    let title: String?
    let address: String?
    /// nil when the browser gives no mark to tell by.
    let isPrivate: Bool?
    let frame: CGRect
    let root: any AccessibilityElement
}

struct ScreenDependencies: Sendable {
    var now: @Sendable () -> TimeInterval
    var sleep: @Sendable (TimeInterval) -> Void
    var idle: @Sendable () -> TimeInterval
    var keyIdle: @Sendable () -> TimeInterval
    var keyPresses: @Sendable () -> UInt32
    var locked: @Sendable () -> Bool
    var secureInput: @Sendable () -> Bool
    /// Cheap enough to ask several times a second; reads no title and no content.
    var frontKey: @Sendable (ActionContext) throws -> ScreenWatch.Front
    var front: @Sendable (ActionContext) throws -> (app: RunningApp, window: ScreenWindow?)
    var recognize: @Sendable (UInt32, ActionContext) throws -> [String]
}

/// Settles and typing, from the timing of input alone. It outlives one request, so a
/// change between two requests still settles the second one.
struct ScreenWatch: Sendable {
    struct Front: Equatable, Sendable { let pid: pid_t; let window: UInt32? }
    struct Sample: Sendable {
        let now: TimeInterval
        let idle: TimeInterval
        let keyIdle: TimeInterval
        let keyPresses: UInt32
        let front: Front?
    }
    static let pause: TimeInterval = 2
    private var front: Front?
    private var settledInput: TimeInterval?
    private var keyPresses: UInt32?
    private var pressTimes: [TimeInterval] = []

    func typesHard(at now: TimeInterval) -> Bool {
        Set(pressTimes.map { Int(now - $0) }.filter { (0..<10).contains($0) }).count >= 8
    }

    mutating func observe(_ sample: Sample) -> String? {
        if let keyPresses, keyPresses != sample.keyPresses { pressTimes.append(sample.now - sample.keyIdle) }
        keyPresses = sample.keyPresses
        pressTimes.removeAll { sample.now - $0 >= 10 }

        let input = sample.now - sample.idle
        let previous = front
        front = sample.front
        guard let settledInput else {
            // A pause that was over before the first request is not news.
            self.settledInput = sample.idle >= Self.pause ? input : -.infinity
            return nil
        }
        if previous != sample.front { return "window" }
        // Input after a settle is at least one pause later, so 1 s separates it from clock jitter.
        guard sample.idle >= Self.pause, input - settledInput > 1 else { return nil }
        self.settledInput = input
        return "input"
    }
}

final class ScreenActions: Sendable {
    private struct Outline {
        let window: UInt32
        let address: String?
        let elements: [String: any AccessibilityElement]
    }
    private static let wait: TimeInterval = 25
    private static let poll: TimeInterval = 0.25
    private static let valueLimit = 20_000
    private let probe: @Sendable () -> [String: JSONValue]
    private let deps: ScreenDependencies
    private let watch = Locked(ScreenWatch())
    private let latest = Locked<Outline?>(nil)

    init(probe: @escaping @Sendable () -> [String: JSONValue], dependencies: ScreenDependencies) {
        self.probe = probe; deps = dependencies
    }

    var next: Action {
        Action(timeout: Self.wait + 2) { [self] context in
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, [])
            // A tighter policy timeout shortens the wait, so the facts still arrive in time.
            let limit = min(Self.wait, context.deadline - ProcessInfo.processInfo.systemUptime - 1)
            let start = deps.now()
            while true {
                try context.checkDeadline()
                let locked = deps.locked()
                let sample = ScreenWatch.Sample(now: deps.now(), idle: deps.idle(), keyIdle: deps.keyIdle(),
                                                keyPresses: deps.keyPresses(), front: locked ? nil : try deps.frontKey(context))
                let (settle, typesHard) = watch.withLock { ($0.observe(sample), $0.typesHard(at: sample.now)) }
                let remaining = limit - (sample.now - start)
                guard settle != nil || remaining <= 0 else { deps.sleep(min(Self.poll, remaining)); continue }
                let front = locked ? nil : try deps.front(context)
                return ["settle": settle.map(JSONValue.string) ?? .null,
                        "app": front.map { .object(["bundle_id": Self.text($0.app.bundleID), "name": Self.text($0.app.name)]) } ?? .null,
                        "window": front?.window.map {
                            .object(["id": .number(Double($0.id)), "title": Self.text($0.title), "address": Self.text($0.address),
                                     "private": $0.isPrivate.map(JSONValue.bool) ?? .null])
                        } ?? .null,
                        "locked": .bool(locked), "secure_input": .bool(deps.secureInput()),
                        "idle_s": .number(sample.idle), "types_hard": .bool(typesHard)]
            }
        }
    }

    var outline: Action {
        Action { [self] context in
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, ["window"])
            // Web pages nest far deeper than ax.tree's default of 8.
            let depth = try ActionArguments.integer(context.limits["max_depth"] ?? .number(64), name: "max_depth", range: 0...64)
            let maxNodes = try ActionArguments.integer(context.limits["max_nodes"] ?? .number(2000), name: "max_nodes", range: 1...10000)
            let window = try frontWindow(context, expected: try Self.window(context))
            let prefix = String(UInt32.random(in: .min ... .max), radix: 16) + "-"
            var elements: [String: any AccessibilityElement] = [:]
            var nodes: [JSONValue] = []
            var clips: [CGRect] = []
            let complete = try AccessibilityTree.walk(window.root, depth: depth, maxNodes: maxNodes, context: context) { element, snapshot, _, level in
                clips.removeSubrange(level...)
                let clip = clips.last ?? window.frame
                let frame = Self.rect(snapshot["frame"])
                // What is scrolled out of a pane is not visible, even inside the window's frame.
                clips.append(snapshot["role"] == .string(kAXScrollAreaRole) ? clip.intersection(frame ?? clip) : clip)
                guard let frame, !frame.isEmpty else { return true }
                guard frame.intersects(clip) else { return false }
                let id = prefix + String(nodes.count)
                elements[id] = element
                nodes.append(.object(["id": .string(id), "role": snapshot["role"] ?? .null, "subrole": snapshot["subrole"] ?? .null,
                                      "label": Self.text(try element.label(snapshot).map { String($0.prefix(512)) }),
                                      "frame": snapshot["frame"] ?? .null]))
                return true
            }
            latest.withLock { $0 = Outline(window: window.id, address: window.address, elements: elements) }
            return ["window": .number(Double(window.id)), "address": Self.text(window.address),
                    "nodes": .array(nodes), "truncated": .bool(!complete)]
        }
    }

    var values: Action {
        Action { [self] context in
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, ["ids"])
            guard case .array(let ids) = context.args["ids"], !ids.isEmpty, ids.allSatisfy({ $0.string != nil }) else {
                throw HelperError(.badRequest, "ids must be a nonempty array of node ids")
            }
            let asked = latest.withLock { $0 }
            let elements = try ids.compactMap(\.string).map { id in
                guard let element = asked?.elements[id] else { throw HelperError(.targetNotFound, "node id is not from the latest outline") }
                return (id, element)
            }
            let window = try frontWindow(context, expected: asked?.window)
            guard window.address == asked?.address else { throw HelperError(.windowChanged, "page changed since the outline") }
            return ["values": .array(try elements.map { id, element in
                try context.checkDeadline()
                let snapshot = try element.snapshot()
                let value = try AccessibilityTree.value(of: element, snapshot: snapshot)
                return .object(["id": .string(id), "value": Self.text(value.map { String($0.prefix(Self.valueLimit)) }),
                                "protected": .bool(AccessibilityTree.isSecure(snapshot)),
                                "truncated": .bool((value?.count ?? 0) > Self.valueLimit)])
            })]
        }
    }

    var text: Action {
        Action(timeout: 15) { [self] context in
            try ActionArguments.grant("screen_recording", probe: probe)
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, ["window"])
            let window = try frontWindow(context, expected: try Self.window(context))
            try refuseSecureField(window, context)
            let lines = try deps.recognize(window.id, context)
            // The window could have changed between the check and the picture.
            let after = try frontWindow(context, expected: window.id)
            guard after.address == window.address else { throw HelperError(.windowChanged, "page changed during the read") }
            try refuseSecureField(after, context)
            return ["window": .number(Double(window.id)), "text": .string(lines.joined(separator: "\n"))]
        }
    }

    private func frontWindow(_ context: ActionContext, expected: UInt32?) throws -> ScreenWindow {
        guard !deps.locked(), let window = try deps.front(context).window else {
            throw HelperError(.targetNotFound, "no window in front")
        }
        guard expected == nil || expected == window.id else { throw HelperError(.windowChanged, "another window is in front") }
        return window
    }

    private func refuseSecureField(_ window: ScreenWindow, _ context: ActionContext) throws {
        let complete = try AccessibilityTree.walk(window.root, depth: 64, maxNodes: 10000, context: context) { _, snapshot, _, _ in
            guard !AccessibilityTree.isSecure(snapshot) else { throw HelperError(.protectedContent, "window has a secure field") }
            return true
        }
        guard complete else { throw HelperError(.protectedContent, "window is too large to check for secure fields") }
    }

    private static func window(_ context: ActionContext) throws -> UInt32? {
        try context.args["window"].map { UInt32(try ActionArguments.integer($0, name: "window", range: 1...Int(UInt32.max))) }
    }
    private static func text(_ value: String?) -> JSONValue { value.map(JSONValue.string) ?? .null }
    static func rect(_ value: JSONValue?) -> CGRect? {
        guard let frame = value?.object, case .number(let x) = frame["x"], case .number(let y) = frame["y"],
              case .number(let width) = frame["width"], case .number(let height) = frame["height"] else { return nil }
        return CGRect(x: x, y: y, width: width, height: height)
    }
}
