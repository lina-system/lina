import Foundation

/// One focused text element. The same element keeps its `id` while it stays focused.
protocol CaptureFieldSource: Sendable {
    var id: Int { get }
    /// The title its window has right now. An app can change it while the field keeps the focus.
    func title() -> CaptureTitle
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
    /// The owner of the clicked window, or of the topmost one at that point when its number is 0.
    func app(at point: CGPoint, window: UInt32) -> CaptureApp?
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
        /// How often LINA's computer use took the input lease so far.
        var leases: @Sendable () -> Int = { 0 }
        var now: @Sendable () -> Date = { Date() }
        var uptime: @Sendable () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    }

    private struct Live {
        enum Input: Equatable { case key, returnKey, other(Date) }
        let source: any CaptureFieldSource
        let app: CaptureApp
        let title: CaptureTitle
        var field: CaptureField
        var tracker: TypedTextTracker
        var composition: FieldContent.Composition
        var lastInput = Input.key
        /// When the keys went down that have not changed the field yet. They never leave the service:
        /// some may belong to the next field, whose focus the app has not reported yet.
        var keys: [Date] = []
        /// The first and the last key that changed the field.
        var burst: (startedAt: Date, endedAt: Date)?
        var lastKeyAt = Date.distantPast
        var isOpen: Bool { burst != nil || !keys.isEmpty }
        /// Whether the text may have changed or been erased since the last look. Return alone sends it.
        var isUnsettled: Bool {
            if case .other = lastInput { return true }
            return keys.count > (lastInput == .returnKey ? 1 : 0)
        }
    }
    private enum Reading {
        case content(CaptureTitle, CaptureField, FieldContent)
        /// The window has another title than the text was typed under. The field was not looked at.
        case renamed
        case gone, refused
    }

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
    private(set) var tap: InputTap!

    // Accessed only on queue.
    private var timer: DispatchSourceTimer?
    private var running = false
    private var active: Set<CaptureStream> = []
    private var app: CaptureApp?
    private var window: Int?
    private var live: Live?
    private var clipboardCount: Int?
    private var leases = 0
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
                self?.queue.async { [weak self] in self?.changed(change, at: at) }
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

    /// A caller's pause. A shorter one than the owner's changes nothing, so it cannot end the owner's early.
    func pauseForCaller(for seconds: TimeInterval?) throws {
        defer { queue.sync { reconcile() } }
        try control.extendPause(until: seconds.map { environment.now().addingTimeInterval($0) } ?? .distantFuture)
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
        // A lease that came and went since the last check hides what happened then, like any other.
        let leases = environment.leases(), interrupted = leases != self.leases
        self.leases = leases
        let next = Set(CaptureStream.allCases.filter { state(of: $0) == .on })
        let started = next.subtracting(interrupted ? [] : active), stopped = active.subtracting(interrupted ? [] : next)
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
            // A pause or lease may have ended since the last tick, and what was copied in it stays out.
            reconcile()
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
        case .focus:
            reconcile()
            focusMoved(at: at)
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
        } else { followTitle() }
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
        guard active.contains(.typedText), let app, allows(.stream(.typedText), .beforeRead, app, .notRead),
              let source = desk.focusedField(of: app),
              case .content(let title, let field, let content) = read(source, app: app) else { return }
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

    private var mayReadText: Bool {
        state(of: .typedText) == .on && environment.leases() == leases && !desk.secureInputActive()
    }

    /// Decides on the title the window has now, before anything else of the field is read.
    /// `expected` is the title that stood when the text in it was typed.
    private func read(_ source: any CaptureFieldSource, app: CaptureApp, expected: CaptureTitle? = nil) -> Reading {
        guard mayReadText, allows(.stream(.typedText), .beforeRead, app, .notRead) else { return .refused }
        let title = source.title()
        guard case .known = title else { return .gone }
        if let expected, title != expected { return .renamed }
        guard allows(.stream(.typedText), .beforeRead, app, title) else { return .refused }
        guard let metadata = source.metadata() else { return .gone }
        guard case .eligible(let field) = metadata.kind,
              allows(.stream(.typedText), .beforeRead, app, title, field) else { return .refused }
        guard let content = source.content() else { return .gone }
        // The content may already belong to a title nobody was asked about.
        guard source.title() == title else { return .renamed }
        guard content.value.utf16.count <= Self.maximumFieldCharacters else {
            count("field_too_large")
            return .refused
        }
        return .content(title, field, content)
    }

    /// Settles the burst when the window got another title while the field kept the focus.
    private func followTitle() {
        guard let current = live, mayReadText,
              allows(.stream(.typedText), .beforeRead, current.app, .notRead) else { return }
        let title = current.source.title()
        if case .known = title, title != current.title { syncField() }
    }

    /// Returns false when the field could not be read again.
    @discardableResult
    private func syncField() -> Bool {
        guard var current = live else { return false }
        switch read(current.source, app: current.app, expected: current.title) {
        case .refused:
            dropLive()
            return false
        case .gone: return false
        case .renamed:
            endBurst(readAgain: false)
            dropLive()
            attachField()
            return false
        case .content(_, let field, let content):
            current.field = field
            current.composition = content.composition
            // Only Return sends. A field emptied in any other way was erased.
            let sent = current.lastInput == .returnKey && content.value.isEmpty ? current.tracker.takeSentText() : nil
            var keys = current.keys.count
            if case .other = current.lastInput { keys = 0 }
            let change = current.tracker.update(content, keys: keys)
            if let used = change.keys, let first = current.keys.first {
                let last = current.keys[max(1, used) - 1]
                current.burst = (current.burst?.startedAt ?? first, last)
                current.keys.removeFirst(used)
            } else if change.keys == nil, change.committed {
                // The app wrote this, so these keys vouch for nothing that follows either.
                current.keys = []
            }
            live = current
            if let sent {
                live?.lastInput = .key
                deliverText(sent)
            }
            if change.committed, change.keys != nil { requestScreenRead(app: current.app, title: current.title) }
            return true
        }
    }

    private func finishBurst(leaving: Bool) {
        guard live?.isOpen == true else { return }
        let readAgain = syncField()
        guard let current = live, current.isOpen else { return }
        // Leaving a field commits what is being composed, so only then can an app that does not
        // report composition be trusted to hold finished text.
        if !leaving, current.composition != .none || !readAgain { return }
        endBurst(readAgain: readAgain)
    }

    /// Hands over the finished text. Without a last look at the field it is the text of the look
    /// before, unless input since then may have changed or erased it, or it may be unfinished.
    private func endBurst(readAgain: Bool) {
        guard var current = live, current.isOpen else { return }
        if !readAgain, current.composition == .unknown || current.isUnsettled {
            count("text_unverified")
            return
        }
        let text = current.tracker.takeText()
        current.keys = []
        current.lastInput = .key
        live = current
        if let text { deliverText(text) } else { live?.burst = nil }
    }

    private func deliverText(_ text: String) {
        guard let current = live, let burst = current.burst else { return }
        live?.burst = nil
        deliver(.typedText(text: text, field: current.field, endedAt: burst.endedAt),
                at: burst.startedAt, app: current.app, title: current.title, source: current.source)
    }

    private func receive(_ signal: InputSignal, at: Date) {
        guard running else { return }
        switch signal {
        case .key(let field): pressed(.key, field: field, at: at)
        case .returnKey(let field): pressed(.returnKey, field: field, at: at)
        case .otherInput(let field):
            guard live?.source.id == field else { return }
            // Settle the keys before it: the last letter before a switch by shortcut was still typed.
            if live?.keys.isEmpty == false, syncField() { live?.keys = [] }
            live?.lastInput = .other(at)
        case .click(let point, let window):
            guard state(of: .clicks) == .on, let app = desk.app(at: point, window: window),
                  allows(.stream(.clicks), .beforeRead, app, .unavailable) else { return }
            deliver(.click, at: at, app: app, title: .unavailable)
        }
    }

    private func pressed(_ input: Live.Input, field: Int, at: Date) {
        guard live?.source.id == field else { return }
        // Settle what came before this key: a paste, a sent message, or another title. Not before
        // Return: the field may be empty by now, and only with Return noted does that mean "sent".
        if input == .returnKey || live?.lastInput == .key { followTitle() } else { syncField() }
        guard live?.source.id == field else { return }
        live?.lastInput = input
        live?.lastKeyAt = at
        live?.keys.append(at)
    }

    // MARK: Clock

    func tick() {
        guard running else { return }
        reconcile()
        tap.check()
        let now = environment.now(), settled = now.addingTimeInterval(-Self.tickInterval)
        followTitle()
        settleInput(before: settled)
        if let current = live, current.isOpen, now.timeIntervalSince(current.lastKeyAt) >= Self.burstPause {
            finishBurst(leaving: false)
        }
        if active.contains(.typedText), live == nil { attachField(); watch() }
        pollClipboard(at: now)
    }

    /// A shortcut or key that changed nothing by now does not explain what the app writes later.
    private func settleInput(before: Date) {
        guard let current = live else { return }
        var otherIsOld = false
        if case .other(let at) = current.lastInput { otherIsOld = at <= before }
        guard otherIsOld || current.keys.contains(where: { $0 <= before }), syncField() else { return }
        live?.keys.removeAll { $0 <= before }
        if otherIsOld { live?.lastInput = .key }
    }

    private func pollClipboard(at: Date) {
        guard active.contains(.clipboard), state(of: .clipboard) == .on, let last = clipboardCount else { return }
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

    private func deliver(_ content: CaptureEvent.Content, at: Date, app: CaptureApp, title: CaptureTitle,
                         source: (any CaptureFieldSource)? = nil) {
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
            // The window of typed text may have another title by now. A rule against that one counts too.
            if let current = source?.title(), case .known = current, current != title,
               !allows(.stream(event.stream), .beforeHandOver, app, current, field) { return }
            do { try sink.accept(event) } catch { count("delivery_failed") }
        }
    }

    private func count(_ reason: String) { counts.withLock { $0[reason, default: 0] += 1 } }
}
