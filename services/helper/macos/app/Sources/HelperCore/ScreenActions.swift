import Foundation
import ApplicationServices

struct ScreenWindow {
    let id: UInt32
    let title: String?
    let address: String?
    /// nil when the browser gives no mark to tell by.
    let isPrivate: Bool?
    /// A browser without an address shows a page that cannot be told from another one.
    let isBrowser: Bool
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
        /// Every element of the walk with the index of its parent, the ones without a node too.
        let visited: [(element: any AccessibilityElement, parent: Int?)]
        let ids: [String: Int]
        /// The address the outline named for each page, by the index of its element.
        let pages: [Int: JSONValue]
    }
    /// A settle stays unreported until a request has answered with it.
    private struct Settles {
        var watch = ScreenWatch()
        var last: String?
        var count = 0
        var reported = 0
    }
    private static let wait: TimeInterval = 25
    private static let poll: TimeInterval = 0.25
    private static let valueLimit = 20_000
    private let probe: @Sendable () -> [String: JSONValue]
    private let deps: ScreenDependencies
    private let settles = Locked(Settles())
    private let latest = Locked<Outline?>(nil)

    init(probe: @escaping @Sendable () -> [String: JSONValue], dependencies: ScreenDependencies) {
        self.probe = probe; deps = dependencies
    }

    var next: Action {
        Action(timeout: Self.wait + 2, slots: .waiting) { [self] context in
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, [])
            // A tighter policy timeout shortens the wait, so the facts still arrive in time.
            let limit = min(Self.wait, context.deadline - ProcessInfo.processInfo.systemUptime - 1)
            let start = deps.now()
            // Requests that wait at the same time each answer with the same settle.
            let seen = settles.withLock { $0.reported }
            while true {
                try context.checkDeadline()
                guard !context.abandoned() else { throw HelperError(.timeout, "the client is gone") }
                let locked = deps.locked()
                // Sampled under the lock, so that two requests cannot record the front window out of order.
                let (sample, typesHard, count, settle) = try settles.withLock { settles in
                    let sample = ScreenWatch.Sample(now: deps.now(), idle: deps.idle(), keyIdle: deps.keyIdle(),
                                                    keyPresses: deps.keyPresses(), front: locked ? nil : try deps.frontKey(context))
                    if let settle = settles.watch.observe(sample) { settles.last = settle; settles.count += 1 }
                    return (sample, settles.watch.typesHard(at: sample.now), settles.count, settles.count > seen ? settles.last : nil)
                }
                let remaining = limit - (sample.now - start)
                guard settle != nil || remaining <= 0 else { deps.sleep(min(Self.poll, remaining)); continue }
                let front: (app: RunningApp, window: ScreenWindow?)?
                do { front = locked ? nil : try deps.front(context) }
                // As on a locked screen: the facts do not tell which excluded app is in front. An error would come back at
                // once on every request, because the settle would stay unreported.
                catch let error as HelperError where error.code == .notAllowed { front = nil }
                try context.checkDeadline()
                if !context.abandoned() { settles.withLock { $0.reported = max($0.reported, count) } }
                return ["settle": settle.map(JSONValue.string) ?? .null,
                        "app": front.map { .object(["bundle_id": Self.text($0.app.bundleID), "name": Self.text($0.app.name)]) } ?? .null,
                        "window": front?.window.map {
                            .object(["id": .number(Double($0.id)), "title": Self.text($0.title.map { String($0.prefix(512)) }), "address": Self.text($0.address),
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
            try ActionArguments.keys(context, ["window", "address"])
            // Web pages nest far deeper than ax.tree's default of 8.
            let depth = try ActionArguments.integer(context.limits["max_depth"] ?? .number(64), name: "max_depth", range: 0...64)
            let maxNodes = try ActionArguments.integer(context.limits["max_nodes"] ?? .number(2000), name: "max_nodes", range: 1...10000)
            let window = try approvedWindow(context)
            let prefix = String(UInt32.random(in: .min ... .max), radix: 16) + "-"
            var visited: [(element: any AccessibilityElement, parent: Int?)] = []
            var ids: [String: Int] = [:]
            var nodes: [JSONValue] = []
            var branch: [Int] = []
            var clips: [CGRect] = []
            var pages = Pages()
            var addresses: [Int: JSONValue] = [:]
            let complete = try AccessibilityTree.walk(window.root, depth: depth, maxNodes: maxNodes, context: context) { element, snapshot, _, level in
                addresses[visited.count] = try pages.visit(element, snapshot, level: level, in: window)
                branch.removeSubrange(level...)
                visited.append((element, branch.last))
                branch.append(visited.count - 1)
                clips.removeSubrange(level...)
                let clip = clips.last ?? window.frame
                let frame = Self.rect(snapshot["frame"])
                // What is scrolled out of a pane is not visible, even inside the window's frame.
                clips.append(snapshot["role"] == .string(kAXScrollAreaRole) ? clip.intersection(frame ?? clip) : clip)
                guard let frame, !frame.isEmpty else { return true }
                guard frame.intersects(clip) else { return false }
                let id = prefix + String(nodes.count)
                ids[id] = visited.count - 1
                // An app can repeat the typed text in the label. The subrole already names the field.
                let label = AccessibilityTree.isSecure(snapshot) ? nil : try element.label(snapshot)
                nodes.append(.object(["id": .string(id), "role": snapshot["role"] ?? .null, "subrole": snapshot["subrole"] ?? .null,
                                      "label": Self.text(label.map { String($0.prefix(512)) }),
                                      "frame": snapshot["frame"] ?? .null]))
                return true
            }
            // The page could have changed during the walk.
            try checkPages(addresses.map { (visited[$0.key].element, $0.value) }, window: window.id, address: window.address, context)
            latest.withLock { $0 = Outline(window: window.id, address: window.address, visited: visited, ids: ids, pages: addresses) }
            return ["window": .number(Double(window.id)), "address": Self.text(window.address), "pages": .array(pages.list),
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
            let names = ids.compactMap(\.string)
            guard let asked = latest.withLock({ $0 }), names.allSatisfy({ asked.ids[$0] != nil }) else {
                throw HelperError(.targetNotFound, "node id is not from the latest outline")
            }
            // The window has one address, but the nodes can be in a page beside the first one or inside it.
            let around = Set(names.flatMap { sequence(first: asked.ids[$0]!) { asked.visited[$0].parent } })
            let pages = around.compactMap { index in asked.pages[index].map { (asked.visited[index].element, $0) } }
            try checkPages(pages, window: asked.window, address: asked.address, context)
            // A field can become secure after the outline, and the text below it then repeats the password.
            var checked: [Int: Bool] = [:]
            func isSecure(_ index: Int) throws -> Bool {
                if let known = checked[index] { return known }
                try context.checkDeadline()
                let (element, parent) = asked.visited[index]
                let secure = try parent.map(isSecure) == true || AccessibilityTree.isSecure(try element.snapshot())
                checked[index] = secure
                return secure
            }
            let values: [JSONValue] = try names.map { id in
                try context.checkDeadline()
                let (element, parent) = asked.visited[asked.ids[id]!]
                let below = try parent.map(isSecure) == true
                let snapshot = try element.snapshot()
                let value = below ? nil : try AccessibilityTree.value(of: element, snapshot: snapshot)
                return .object(["id": .string(id), "value": Self.text(value.map { String($0.prefix(Self.valueLimit)) }),
                                "protected": .bool(below || AccessibilityTree.isSecure(snapshot)),
                                "truncated": .bool((value?.count ?? 0) > Self.valueLimit)])
            }
            try checkPages(pages, window: asked.window, address: asked.address, context)
            return ["values": .array(values)]
        }
    }

    var text: Action {
        Action(timeout: 15, slots: .capture) { [self] context in
            try ActionArguments.grant("screen_recording", probe: probe)
            try ActionArguments.grant("accessibility", probe: probe)
            try ActionArguments.keys(context, ["window", "address"])
            let window = try approvedWindow(context)
            let before = try pagesUnlessSecure(window, context)
            let lines = try deps.recognize(window.id, context)
            // The window could have changed between the check and the picture.
            let after = try frontWindow(context, id: window.id, address: window.address)
            let pages = before + (try pagesUnlessSecure(after, context)).filter { !before.contains($0) }
            return ["window": .number(Double(window.id)), "pages": .array(pages), "text": .string(lines.joined(separator: "\n"))]
        }
    }

    /// The window and page the caller decided on, from the facts of `screen.next`.
    private func approvedWindow(_ context: ActionContext) throws -> ScreenWindow {
        let id = try context.args["window"].map { UInt32(try ActionArguments.integer($0, name: "window", range: 1...Int(UInt32.max))) }
        let address = context.args["address"] ?? .null
        guard address == .null || address.string != nil else { throw HelperError(.badRequest, "address must be a string or null") }
        return try frontWindow(context, id: id, address: address.string)
    }

    private func frontWindow(_ context: ActionContext, id: UInt32?, address: String?) throws -> ScreenWindow {
        guard !deps.locked(), let window = try deps.front(context).window else {
            throw HelperError(.targetNotFound, "no window in front")
        }
        guard id == nil || id == window.id else { throw HelperError(.windowChanged, "another window is in front") }
        guard address == window.address else {
            throw HelperError(.windowChanged, "another page is in front, or its address was not given")
        }
        guard window.address != nil || !window.isBrowser else {
            throw HelperError(.protectedContent, "the address of the page cannot be read")
        }
        return window
    }

    /// Refuses when the window, its page or one of `pages` is no longer the one whose address was named.
    private func checkPages(_ pages: [(element: any AccessibilityElement, address: JSONValue)], window: UInt32, address: String?,
                            _ context: ActionContext) throws {
        _ = try frontWindow(context, id: window, address: address)
        for page in pages {
            try context.checkDeadline()
            guard Self.text(try page.element.pageAddress()) == page.address else {
                throw HelperError(.windowChanged, "a page in the window changed")
            }
        }
    }

    /// The caller decided on one address. A window can show a second page beside it, which the caller must see.
    private struct Pages {
        private(set) var list: [JSONValue] = []
        /// The level of the page the walk is in. Pages below it are frames embedded in it.
        private var outer: Int?

        /// Returns the address it listed, or nil when the element is no page.
        @discardableResult
        mutating func visit(_ element: any AccessibilityElement, _ snapshot: [String: JSONValue], level: Int, in window: ScreenWindow) throws -> JSONValue? {
            if let page = outer, level <= page { outer = nil }
            guard ScreenActions.isPage(snapshot, in: window.frame) else { return nil }
            let address = ScreenActions.text(try element.pageAddress())
            list.append(.object(["address": address, "embedded": .bool(outer != nil)]))
            outer = outer ?? level
            return address
        }
    }

    private func pagesUnlessSecure(_ window: ScreenWindow, _ context: ActionContext) throws -> [JSONValue] {
        var pages = Pages()
        let complete = try AccessibilityTree.walk(window.root, depth: 64, maxNodes: 10000, context: context) { element, snapshot, _, level in
            try pages.visit(element, snapshot, level: level, in: window)
            guard !AccessibilityTree.isSecure(snapshot) else { throw HelperError(.protectedContent, "window has a secure field, or a field that cannot be checked") }
            return true
        }
        guard complete else { throw HelperError(.protectedContent, "window could not be fully checked for secure fields") }
        return pages.list
    }

    private static func text(_ value: String?) -> JSONValue { value.map(JSONValue.string) ?? .null }
    /// A page without a frame, or with an empty one, counts too: what is in it could be visible.
    static func isPage(_ snapshot: [String: JSONValue], in window: CGRect) -> Bool {
        snapshot["role"] == .string("AXWebArea") && rect(snapshot["frame"]).map { $0.isEmpty || $0.intersects(window) } ?? true
    }
    static func rect(_ value: JSONValue?) -> CGRect? {
        guard let frame = value?.object, case .number(let x) = frame["x"], case .number(let y) = frame["y"],
              case .number(let width) = frame["width"], case .number(let height) = frame["height"] else { return nil }
        return CGRect(x: x, y: y, width: width, height: height)
    }
}
