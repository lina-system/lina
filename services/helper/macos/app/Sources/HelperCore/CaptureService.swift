import Foundation

/// One focused text element. The same element keeps its `id` while it stays focused.
protocol CaptureFieldSource: Sendable {
    var id: Int { get }
    /// Nil when any part of it could not be read.
    func metadata() -> FieldMetadata?
    func content() -> FieldContent?
}

enum DeskChange: Sendable {
    case app(CaptureApp)
    case focus
    case value(field: Int)
}

/// Read-only view of the desktop. Nothing here can set an attribute of another app.
protocol CaptureDesk: AnyObject, Sendable {
    func start(_ changed: @escaping @Sendable (DeskChange, Date) -> Void)
    func stop()
    func frontmost() -> CaptureApp?
    func focusedWindow(of app: CaptureApp) -> Int?
    func title(of app: CaptureApp) -> CaptureTitle
    func focusedField(of app: CaptureApp) -> (any CaptureFieldSource)?
    /// The owner of the topmost window at a screen point.
    func app(at point: CGPoint) -> CaptureApp?
    func secureInputActive() -> Bool
    func watch(_ app: CaptureApp?, field: (any CaptureFieldSource)?)
}

protocol CaptureClipboard: Sendable {
    var changeCount: Int { get }
    /// Whether the source marked the content as concealed or transient.
    var isConcealed: Bool { get }
    func text() -> String?
}

public enum CaptureState: String, Sendable {
    case notGranted = "not_granted", off, notConnected = "not_connected"
    case permissionMissing = "permission_missing", paused
    /// LINA's own computer use holds this Mac's input.
    case drivenByLINA = "driven_by_lina"
    case on
}

/// Collects finished typed text, app and window changes, clicks and clipboard copies (lina#50).
/// Without decisions or a sink it reads nothing at all.
public final class CaptureService: @unchecked Sendable {
    public static let clipboardLimit = 1000
    static let burstPause: TimeInterval = 2
    static let screenFloor: TimeInterval = 1.5
    static let maximumFieldCharacters = 100_000
    static let tickInterval: TimeInterval = 0.5
    private static let maximumPendingEvents = 256

    struct Environment: Sendable {
        var policy: @Sendable () -> Policy
        var hasPermission: @Sendable (String) -> Bool
        var isDriven: @Sendable () -> Bool = { false }
        var now: @Sendable () -> Date = { Date() }
        var uptime: @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    }

    private struct Live {
        enum Input { case none, key, other(Date) }
        let source: any CaptureFieldSource
        let app: CaptureApp
        let title: CaptureTitle
        var field: CaptureField
        var tracker: TypedTextTracker
        var composition: FieldContent.Composition
        var input = Input.none
        var startedAt: Date?
        var lastKeyAt = Date.distantPast
    }
    private enum Reading { case content(CaptureField, FieldContent), gone, refused }

    private let environment: Environment
    private let control: CaptureControl
    private let desk: any CaptureDesk
    private let clipboard: any CaptureClipboard
    private let decisions: (any CaptureDecisions)?
    private let sink: (any CaptureSink)?
    private let screen: (any CaptureScreenSession)?
    let queue = DispatchQueue(label: "app.lina-os.helper.capture")
    let delivery = DispatchQueue(label: "app.lina-os.helper.capture.delivery")
    private let counts = Locked<[String: Int]>([:])
    private let pendingEvents = Locked(0)
    private var tap: InputTap!

    // Accessed only on queue.
    private var timer: DispatchSourceTimer?
    private var running = false
    private var active: Set<CaptureStream> = []
    private var app: CaptureApp?
    private var window: Int?
    private var live: Live?
    private var clipboardCount: Int?
    private var lastScreenRead = -TimeInterval.infinity

    init(environment: Environment, control: CaptureControl, desk: any CaptureDesk, clipboard: any CaptureClipboard,
         tapPort: any InputTapPort, decisions: (any CaptureDecisions)?, sink: (any CaptureSink)?,
         screen: (any CaptureScreenSession)? = nil) {
        self.environment = environment; self.control = control; self.desk = desk; self.clipboard = clipboard
        self.decisions = decisions; self.sink = sink; self.screen = screen
        tap = InputTap(port: tapPort, queue: queue, now: environment.now) { [weak self] in self?.receive($0, at: $1) }
    }

    // MARK: Control and state

    public func start() { start(ticking: true) }

    func start(ticking: Bool) {
        guard decisions != nil, sink != nil else { return }
        queue.sync {
            guard !running else { return }
            running = true
            desk.start { [weak self] change, at in
                self?.queue.async { self?.changed(change, at: at) }
            }
            app = desk.frontmost()
            reconcile()
            guard ticking else { return }
            let timer = DispatchSource.makeTimerSource(queue: queue)
            timer.schedule(deadline: .now() + Self.tickInterval, repeating: Self.tickInterval, leeway: .milliseconds(100))
            timer.setEventHandler { [weak self] in self?.tick() }
            self.timer = timer
            timer.resume()
        }
    }

    public func stop() {
        queue.sync {
            guard running else { return }
            running = false
            timer?.cancel(); timer = nil
            active = []
            dropLive()
            tap.setInstalled(false)
            desk.watch(nil, field: nil)
            desk.stop()
        }
    }

    public func set(_ stream: CaptureStream, on: Bool) throws {
        defer { queue.sync { reconcile() } }
        try control.set(stream, on: on)
    }

    /// Nil pauses until `resume()`.
    public func pause(for seconds: TimeInterval?) throws {
        defer { queue.sync { reconcile() } }
        try control.pause(until: seconds.map { environment.now().addingTimeInterval($0) } ?? .distantFuture)
    }

    public func resume() throws {
        defer { queue.sync { reconcile() } }
        try control.pause(until: nil)
    }

    static func permissions(for stream: CaptureStream) -> [String] {
        switch stream {
        case .typedText: return ["accessibility", "input_monitoring"]
        case .appSwitches: return []
        case .clicks: return ["input_monitoring"]
        case .clipboard: return ["pasteboard"]
        }
    }

    public func state(of stream: CaptureStream) -> CaptureState {
        guard environment.policy().allows(stream.rawValue) else { return .notGranted }
        guard control.isOn(stream) else { return .off }
        guard decisions != nil, sink != nil else { return .notConnected }
        guard Self.permissions(for: stream).allSatisfy(environment.hasPermission) else { return .permissionMissing }
        guard control.pausedUntil(now: environment.now()) == nil else { return .paused }
        return environment.isDriven() ? .drivenByLINA : .on
    }

    public var pausedUntil: Date? { control.pausedUntil(now: environment.now()) }

    /// State and counts only. A protected field changes nothing here.
    public func status() -> [String: JSONValue] {
        var streams: [String: JSONValue] = [:]
        for stream in CaptureStream.allCases {
            let missing = Self.permissions(for: stream).filter { !environment.hasPermission($0) }
            streams[stream.rawValue] = .object(["state": .string(state(of: stream).rawValue),
                                                "missing_permissions": .array(missing.map(JSONValue.string))])
        }
        let paused: JSONValue
        switch pausedUntil {
        case nil: paused = .null
        case .distantFuture?: paused = .string("until_resumed")
        case let until?: paused = .string(ISO8601DateFormatter().string(from: until))
        }
        var dropped = counts.withLock { $0 }
        if tap.dropped > 0 { dropped["input_queue_full"] = tap.dropped }
        return ["streams": .object(streams), "paused_until": paused,
                "event_tap": .object(["installed": .bool(tap.installed), "reenabled": .number(Double(tap.reenabled))]),
                "dropped": .object(dropped.mapValues { .number(Double($0)) })]
    }

    /// Starts and stops collection to match the current grants, switches, pause and permissions.
    private func reconcile() {
        guard running else { return }
        let next = Set(CaptureStream.allCases.filter { state(of: $0) == .on })
        let started = next.subtracting(active), stopped = active.subtracting(next)
        active = next
        tap.setInstalled(next.contains(.typedText) || next.contains(.clicks))
        if stopped.contains(.typedText) { dropLive() }
        if started.contains(.clipboard) { clipboardCount = clipboard.changeCount }
        if !started.isEmpty { window = app.flatMap(focusedWindow) }
        if started.contains(.typedText) { attachField() }
        shareFocus()
        watch()
    }

    // MARK: Changes on the desktop

    private func changed(_ change: DeskChange, at: Date) {
        guard running else { return }
        switch change {
        case .app(let next):
            guard next.pid != app?.pid else { return focusMoved(at: at) }
            // A copy made just before the switch belongs to the app it was made in.
            pollClipboard(at: at)
            finishBurst(leaving: true)
            dropLive()
            app = next
            window = focusedWindow(of: next)
            emitWindow(.appSwitch, at: at)
            attachField()
            watch()
        case .focus: focusMoved(at: at)
        case .value(let field):
            guard live?.source.id == field else { return }
            syncField()
        }
    }

    private func focusMoved(at: Date) {
        guard let app else { return }
        let nextWindow = focusedWindow(of: app)
        let windowChanged = nextWindow != window && nextWindow != nil
        let field = active.contains(.typedText) ? desk.focusedField(of: app) : nil
        if windowChanged || field?.id != live?.source.id {
            finishBurst(leaving: true)
            dropLive()
        }
        if windowChanged {
            window = nextWindow
            emitWindow(.windowFocus, at: at)
        }
        if live == nil { attachField() }
        watch()
    }

    private func focusedWindow(of app: CaptureApp) -> Int? {
        let wanted = active.intersection([.typedText, .appSwitches])
        return wanted.contains { allows(.stream($0), .beforeRead, app, .notRead) } ? desk.focusedWindow(of: app) : nil
    }

    private func emitWindow(_ content: CaptureEvent.Content, at: Date) {
        guard active.contains(.appSwitches), let app, let title = permittedTitle(.stream(.appSwitches), app) else { return }
        deliver(content, at: at, app: app, title: title)
    }

    // MARK: Typed text

    private func attachField() {
        defer { shareFocus() }
        guard active.contains(.typedText), let app, let title = permittedTitle(.stream(.typedText), app),
              case .known = title, let source = desk.focusedField(of: app),
              case .content(let field, let content) = read(source, app: app, title: title) else { return }
        live = Live(source: source, app: app, title: title, field: field,
                    tracker: TypedTextTracker(content), composition: content.composition)
    }

    private func dropLive() {
        live = nil
        shareFocus()
    }

    private func shareFocus() {
        tap.share(InputFocus(field: live?.source.id, clicks: active.contains(.clicks)))
    }

    private func watch() {
        let watched = !active.isDisjoint(with: [.typedText, .appSwitches])
        desk.watch(watched ? app : nil, field: live?.source)
    }

    private func read(_ source: any CaptureFieldSource, app: CaptureApp, title: CaptureTitle) -> Reading {
        guard state(of: .typedText) == .on, !desk.secureInputActive() else { return .refused }
        guard let metadata = source.metadata() else { return .gone }
        guard case .eligible(let field) = metadata.kind,
              allows(.stream(.typedText), .beforeRead, app, title, field) else { return .refused }
        guard let content = source.content() else { return .gone }
        guard content.value.utf16.count <= Self.maximumFieldCharacters else {
            count("field_too_large")
            return .refused
        }
        return .content(field, content)
    }

    /// Returns false when the field could not be read again.
    @discardableResult
    private func syncField() -> Bool {
        guard var current = live else { return false }
        switch read(current.source, app: current.app, title: current.title) {
        case .refused:
            dropLive()
            return false
        case .gone: return false
        case .content(let field, let content):
            current.field = field
            current.composition = content.composition
            let finished = current.tracker.takeText(clearedBy: content)
            var origin = TypedTextTracker.Origin.other
            if case .key = current.input { origin = .typed }
            let changed = current.tracker.update(content, origin: origin)
            live = current
            if let finished { deliverText(finished) }
            if changed, origin == .typed { requestScreenRead(app: current.app, title: current.title) }
            return true
        }
    }

    private func finishBurst(leaving: Bool) {
        guard live?.startedAt != nil else { return }
        let readAgain = syncField()
        guard var current = live, current.startedAt != nil else { return }
        // Leaving a field commits what is being composed, so only then can an app that does not
        // report composition be trusted to hold finished text.
        if !leaving, current.composition != .none { return }
        if leaving, !readAgain, current.composition == .unknown {
            count("composition_unverified")
            return
        }
        let text = current.tracker.takeText()
        current.input = .none
        live = current
        if let text { deliverText(text) } else { live?.startedAt = nil }
    }

    private func deliverText(_ text: String) {
        guard let current = live else { return }
        live?.startedAt = nil
        deliver(.typedText(text: text, field: current.field, endedAt: current.lastKeyAt),
                at: current.startedAt ?? current.lastKeyAt, app: current.app, title: current.title)
    }

    private func receive(_ signal: InputSignal, at: Date) {
        guard running else { return }
        switch signal {
        case .key(let field):
            guard live?.source.id == field else { return }
            // Settle what a shortcut just before this key changed, so a paste is not typed text.
            if case .other? = live?.input { syncField() }
            live?.input = .key
            live?.lastKeyAt = at
            if live?.startedAt == nil { live?.startedAt = at }
        case .otherInput(let field):
            guard live?.source.id == field else { return }
            live?.input = .other(at)
        case .click(let point):
            guard state(of: .clicks) == .on, let app = desk.app(at: point),
                  allows(.stream(.clicks), .beforeRead, app, .unavailable) else { return }
            deliver(.click, at: at, app: app, title: .unavailable)
        }
    }

    // MARK: Clock

    func tick() {
        guard running else { return }
        reconcile()
        let now = environment.now()
        if case .other(let at)? = live?.input, now.timeIntervalSince(at) >= Self.tickInterval {
            syncField()
            live?.input = .none
        }
        if let current = live, current.startedAt != nil, now.timeIntervalSince(current.lastKeyAt) >= Self.burstPause {
            finishBurst(leaving: false)
        }
        if active.contains(.typedText), live == nil { attachField(); watch() }
        pollClipboard(at: now)
    }

    private func pollClipboard(at: Date) {
        guard state(of: .clipboard) == .on, let last = clipboardCount else { return }
        let current = clipboard.changeCount
        guard current != last else { return }
        clipboardCount = current
        guard let app, !desk.secureInputActive(), !clipboard.isConcealed,
              let title = permittedTitle(.stream(.clipboard), app),
              let text = clipboard.text(), !text.isEmpty, clipboard.changeCount == current else { return }
        // Mask before the cut, so half a secret cannot pass unrecognized.
        let masked = CaptureMask.masked(text)
        let bounded = Self.bounded(masked)
        deliver(.clipboard(text: bounded, truncated: bounded != masked), at: at, app: app, title: title)
        requestScreenRead(app: app, title: title)
    }

    /// At most `clipboardLimit` Unicode scalars, the way the core's store counts characters,
    /// without splitting a visible character.
    static func bounded(_ text: String) -> String {
        var remaining = clipboardLimit
        return String(text.prefix { character in
            remaining -= character.unicodeScalars.count
            return remaining >= 0
        })
    }

    private func requestScreenRead(app: CaptureApp, title: CaptureTitle) {
        let uptime = environment.uptime()
        guard let screen, screen.isActive, uptime - lastScreenRead >= Self.screenFloor,
              allows(.screenRead, .beforeRead, app, title) else { return }
        lastScreenRead = uptime
        screen.requestRead(app: app)
    }

    // MARK: Decisions and hand-over

    private func allows(_ purpose: CaptureSubject.Purpose, _ stage: CaptureSubject.Stage, _ app: CaptureApp,
                        _ title: CaptureTitle, _ field: CaptureField? = nil) -> Bool {
        guard let decisions, !app.bundleID.isEmpty else { return false }
        return decisions.allows(CaptureSubject(purpose: purpose, stage: stage, app: app, windowTitle: title, field: field))
    }

    /// Asks before the title is read and again with the title. Nil means the window is excluded.
    private func permittedTitle(_ purpose: CaptureSubject.Purpose, _ app: CaptureApp) -> CaptureTitle? {
        guard allows(purpose, .beforeRead, app, .notRead) else { return nil }
        let title = desk.title(of: app)
        return allows(purpose, .beforeRead, app, title) ? title : nil
    }

    private func deliver(_ content: CaptureEvent.Content, at: Date, app: CaptureApp, title: CaptureTitle) {
        guard let sink else { return }
        guard pendingEvents.withLock({ pending in
            guard pending < Self.maximumPendingEvents else { return false }
            pending += 1
            return true
        }) else { return count("delivery_queue_full") }
        delivery.async { [self] in
            defer { pendingEvents.withLock { $0 -= 1 } }
            var field: CaptureField?
            if case .typedText(_, let typedIn, _) = content { field = typedIn }
            var maskedTitle = title, maskedContent = content
            if case .known(let text) = title { maskedTitle = .known(CaptureMask.masked(text)) }
            if case .typedText(let text, let typedIn, let endedAt) = content {
                maskedContent = .typedText(text: text, field: CaptureField(role: typedIn.role,
                    name: typedIn.name.map { CaptureMask.masked($0) }, site: typedIn.site), endedAt: endedAt)
            }
            let event = CaptureEvent(id: UUID(), at: at, app: app, windowTitle: maskedTitle, content: maskedContent)
            // Decided last, right before the hand-over: a pause or rule may have come meanwhile.
            guard [.on, .drivenByLINA].contains(state(of: event.stream)),
                  allows(.stream(event.stream), .beforeHandOver, app, title, field) else { return }
            do { try sink.accept(event) } catch { count("delivery_failed") }
        }
    }

    private func count(_ reason: String) { counts.withLock { $0[reason, default: 0] += 1 } }
}
