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
        struct Key { let at: Date, isReturn: Bool }
        /// Input besides the pending keys that may still change or empty the field.
        enum Doubt: Equatable {
            case none
            /// A shortcut or click. Until the next letter, no change of the field was typed. `isBehind` when
            /// input before it was still in doubt, which one more shortcut or click does not settle.
            case other(Date, isBehind: Bool)
            /// The same with a letter after it. The letter was typed, but nobody knows into what. `isSplit`
            /// when a new title has ended the burst since.
            case typedAfter(Date, isSplit: Bool)
            /// Keys that were given up before the field had answered them.
            case skipped(Date)
            var since: Date? {
                switch self {
                case .none: return nil
                case .other(let at, _), .typedAfter(let at, _), .skipped(let at): return at
                }
            }
        }
        let source: any CaptureFieldSource
        let app: CaptureApp
        /// The title the window had when the burst began.
        var title: CaptureTitle
        /// The title it had at the last look, and since when.
        var shown: CaptureTitle
        var renamedAt = Date.distantPast
        /// When something other than keys last changed the text. This and a new title, in either order,
        /// are the two halves of a move to another document.
        var replacedAt = Date.distantPast
        /// Whether the typed text still stands, and no key came, since the first of the two. Later
        /// keys may already belong to the other document.
        var isWhole = true
        var field: CaptureField
        var tracker: TypedTextTracker
        var composition: FieldContent.Composition
        var doubt = Doubt.none
        /// Whether Return was the last key.
        var returned = false
        /// The keys that have not changed the field yet. Their times never leave the service: some
        /// may belong to the next field, whose focus the app has not reported yet.
        var keys: [Key] = []
        /// The first and the last key that changed the field.
        var burst: (startedAt: Date, endedAt: Date)?
        var lastKeyAt = Date.distantPast
        /// The last shortcut or click that came before the pause was over.
        var lastOtherInPause = Date.distantPast
        var isOpen: Bool { burst != nil || !keys.isEmpty }
        /// Whether the text may have changed or been erased since the last look. Return alone sends it.
        var isUnsettled: Bool {
            doubt != .none || keys.count > (returned ? 1 : 0)
        }
        /// Whether input may be erasing the text although it still shows. Only a shortcut or click with
        /// nothing in doubt before it and nothing after it is trusted, because leaving by one looks the same.
        var mayBeErasing: Bool {
            switch doubt {
            case .none: return false
            case .other(_, let isBehind): return isBehind || !keys.isEmpty
            case .typedAfter, .skipped: return true
            }
        }
        /// The doubt that remains when the pending keys are given up now. It is never a weaker one.
        var doubtWithoutKeys: Doubt {
            guard isUnsettled, let since = [doubt.since, keys.last?.at].compactMap({ $0 }).max() else { return .none }
            switch doubt {
            case .other: return .other(since, isBehind: mayBeErasing)
            case .typedAfter(_, let isSplit): return .typedAfter(since, isSplit: isSplit)
            case .none, .skipped: return .skipped(since)
            }
        }
        func isRecent(_ half: Date, _ now: Date) -> Bool { now.timeIntervalSince(half) < CaptureService.burstPause }
        /// Notes one half of a move. The text is whole again if the other half is not recent.
        mutating func noteHalf(_ half: WritableKeyPath<Live, Date>, _ now: Date) {
            if !isRecent(max(renamedAt, replacedAt), now) { isWhole = true }
            self[keyPath: half] = now
        }
        /// Nil without a Return among the keys.
        var keysAfterReturn: [Key]? { keys.lastIndex(where: \.isReturn).map { Array(keys[($0 + 1)...]) } }
        mutating func press(isReturn: Bool, at: Date) {
            if !isOpen { title = shown }
            returned = isReturn
            isWhole = false
            lastKeyAt = at
            keys.append(Key(at: at, isReturn: isReturn))
        }
    }
    private enum Reading {
        case content(CaptureTitle, CaptureField, FieldContent)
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
    private var lastSplit = Date.distantPast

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
            // An app that came forward around a lease may be one LINA brought forward.
            let isOwners = environment.leases() == leases
            reconcile()
            guard next.pid != app?.pid else { return focusMoved(at: at) }
            // A copy made just before the switch belongs to the app it was made in.
            pollClipboard(at: at)
            finishBurst(leaving: true)
            dropLive()
            app = next
            window = focusedWindow(of: next)
            if isOwners { emitWindow(.appSwitch, at: at) }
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
        live = Live(source: source, app: app, title: title, shown: title, field: field,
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
    private func read(_ source: any CaptureFieldSource, app: CaptureApp) -> Reading {
        guard mayReadText, allows(.stream(.typedText), .beforeRead, app, .notRead) else { return .refused }
        for _ in 0..<2 {
            let title = source.title()
            guard case .known = title else { return .gone }
            guard allows(.stream(.typedText), .beforeRead, app, title) else { return .refused }
            guard let metadata = source.metadata() else { return .gone }
            guard case .eligible(let field) = metadata.kind,
                  allows(.stream(.typedText), .beforeRead, app, title, field) else { return .refused }
            guard let content = source.content(), content.isConsistent else { return .gone }
            // The content may already belong to a title nobody was asked about, so ask about that one.
            guard source.title() == title else { continue }
            guard content.value.utf16.count <= Self.maximumFieldCharacters else {
                count("field_too_large")
                return .refused
            }
            return .content(title, field, content)
        }
        return .gone
    }

    /// Looks at the field when the window got another title while the field kept the focus.
    private func followTitle() {
        guard let current = live, mayReadText,
              allows(.stream(.typedText), .beforeRead, current.app, .notRead) else { return }
        let title = current.source.title()
        if case .known = title, title != current.shown { syncField() }
    }

    /// Whether a new title over the same text ends the burst. It may not cut a number in two, which the
    /// mask could not recognize then, nor cut again and again. With input in doubt the burst is dropped
    /// and not cut, so neither counts then. A letter typed since a shortcut or click may belong to
    /// either document, whatever the title says and whatever shortcut or click came after it. Once a
    /// title has split the two, one that only follows the text does not: in a window named after its
    /// text each split would give up keys, whose late letters then pass for the answer to newer keys.
    private func splits(_ title: CaptureTitle, _ current: Live, _ content: FieldContent) -> Bool {
        guard title != current.title else { return false }
        switch current.doubt {
        case .typedAfter(_, isSplit: true): return !title.follows(content.value, after: current.shown)
        case .typedAfter, .other(_, isBehind: true): return true
        default: break
        }
        return title.isAnotherDocument(after: current.shown, text: content.value)
            && (current.doubt != .none || (!current.tracker.endsInNumber
                && environment.now().timeIntervalSince(lastSplit) >= Self.burstPause))
    }

    /// Returns false when the field could not be read again, or the burst ended with its title.
    @discardableResult
    private func syncField() -> Bool {
        guard var current = live else { return false }
        switch read(current.source, app: current.app) {
        case .refused:
            dropLive()
            return false
        case .gone: return false
        case .content(let title, let field, let content):
            let renamed = title != current.shown, now = environment.now()
            // Only Return sends. A field emptied in any other way was erased.
            let next = current.keysAfterReturn
            if current.tracker.hasText, next != nil || current.returned,
               current.tracker.isGone(from: content, keys: next?.count ?? 0) {
                // Its title came too late to say where it was typed.
                let moved = renamed && current.isRecent(current.replacedAt, now)
                messageLeft(current, title: title, field: field, next: next ?? [], moved: moved)
                return content.value.isEmpty || syncField()
            }
            var keys = current.keys.count
            if case .other = current.doubt { keys = 0 }
            let continues = current.tracker.continues(in: content, keys: keys)
            if current.isOpen {
                // Other text and a new title, in either order or at once, mean another document.
                let moved = renamed ? !continues || current.isRecent(current.replacedAt, now)
                    : !continues && title != current.title && current.isRecent(current.renamedAt, now)
                let splits = !moved && renamed && self.splits(title, current, content)
                if splits { lastSplit = now }
                if moved || splits {
                    let first = !current.isRecent(max(current.renamedAt, current.replacedAt), now)
                    endBurst(readAgain: false, isMixed: moved && !first && !current.isWhole)
                    dropLive()
                    attachField()
                    live?.doubt = current.doubtWithoutKeys
                    if case .typedAfter(let since, _) = live?.doubt { live?.doubt = .typedAfter(since, isSplit: true) }
                    return false
                }
            }
            if renamed {
                current.shown = title
                current.noteHalf(\.renamedAt, now)
            }
            // Nothing typed under the first title is left.
            if content.value.isEmpty { current.title = title }
            current.field = field
            current.composition = content.composition
            let lines = current.tracker.characters.count(where: \.isNewline)
            let change = current.tracker.update(content, keys: keys)
            // Return made a line break, so it sent nothing.
            if current.tracker.characters.count(where: \.isNewline) > lines { current.returned = false }
            if !continues {
                current.noteHalf(\.replacedAt, now)
                if change.cut { current.isWhole = false }
            }
            if change.isOtherText {
                count("text_unverified")
                current.burst = nil
            }
            if let used = change.keys, let first = current.keys.first {
                let last = current.keys[max(1, used) - 1]
                current.burst = (current.burst?.startedAt ?? first.at, last.at)
                current.keys.removeFirst(used)
            } else if change.keys == nil, change.committed {
                // The app wrote this, so these keys vouch for nothing that follows either. What they
                // do may still be to come.
                current.doubt = current.doubtWithoutKeys
                current.keys = []
            }
            live = current
            if change.committed, change.keys != nil { requestScreenRead(app: current.app, title: title) }
            return true
        }
    }

    /// The text is gone after Return. It was sent if nothing else can have emptied or changed the field
    /// since the last look. Otherwise it is dropped and counted: it may have been erased, or its last
    /// letters were never seen. The same holds if it may have been typed under another title than its
    /// own (`moved`). `next` are the keys of the message after it.
    private func messageLeft(_ message: Live, title: CaptureTitle, field: CaptureField, next: [Live.Key], moved: Bool) {
        var message = message
        let isUnverified = message.isUnsettled || moved
        if isUnverified {
            count("text_unverified")
        } else if let text = message.tracker.takeSentText() {
            deliverText(text)
        }
        // Not a sent message, then perhaps a move to an empty document whose title is still to come.
        live = Live(source: message.source, app: message.app, title: title, shown: title,
                    replacedAt: isUnverified ? environment.now() : .distantPast, isWhole: next.isEmpty, field: field,
                    tracker: TypedTextTracker(FieldContent(value: "", composition: .none)), composition: .none,
                    doubt: message.doubt, keys: next, lastKeyAt: message.lastKeyAt)
        requestScreenRead(app: message.app, title: title)
    }

    private func finishBurst(leaving: Bool) {
        guard live?.isOpen == true else { return }
        let readAgain = syncField()
        guard let current = live, current.isOpen else { return }
        // Leaving a field commits what is being composed, so only then can an app that does not
        // report composition be trusted to hold finished text.
        if !leaving {
            if current.composition != .none || !readAgain { return }
            // A cut late in the pause may not show yet. The next tick looks again. Input after the pause
            // does not count: the text had stood long enough by then.
            if environment.now().timeIntervalSince(current.lastOtherInPause) < Self.tickInterval { return }
            // The text has stood for a whole pause since the last key. A shortcut or click after the pause
            // may still open another document, so its own doubt stays for what is typed next.
            if current.keys.isEmpty {
                if case .other(let at, _) = current.doubt, environment.now().timeIntervalSince(at) < Self.tickInterval {
                    live?.doubt = .other(at, isBehind: false)
                } else {
                    live?.doubt = .none
                }
            }
        }
        endBurst(readAgain: readAgain)
    }

    /// Hands over the finished text. Without a last look at the field it is the text of the look
    /// before, unless input since then may have changed or erased it, or it may be unfinished. Text of
    /// two documents (`isMixed`) is dropped as well. Only typed text that had been seen is counted.
    private func endBurst(readAgain: Bool, isMixed: Bool = false) {
        guard var current = live, current.isOpen else { return }
        if isMixed || current.mayBeErasing || (!readAgain && (current.composition == .unknown || current.isUnsettled)) {
            if current.burst != nil { count("text_unverified") }
            return
        }
        let text = current.tracker.takeText()
        current.keys = []
        current.returned = false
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
        case .key(let field): pressed(isReturn: false, field: field, at: at)
        case .returnKey(let field): pressed(isReturn: true, field: field, at: at)
        case .otherInput(let field):
            guard live?.source.id == field else { return }
            // Settle the keys before it: the last letter before a switch by shortcut was still typed.
            // The doubt stands for a key without an answer as well, and keeps what was in doubt before.
            let isRead = live?.keys.isEmpty == false && syncField()
            let isBehind = live?.mayBeErasing == true
            if isRead { live?.keys = [] }
            live?.doubt = .other(at, isBehind: isBehind)
            if let key = live?.lastKeyAt, at.timeIntervalSince(key) < Self.burstPause { live?.lastOtherInPause = at }
        case .click(let point, let window):
            // Around a lease that came and went, it may be LINA's own click.
            guard state(of: .clicks) == .on, environment.leases() == leases, let app = desk.app(at: point, window: window),
                  allows(.stream(.clicks), .beforeRead, app, .unavailable) else { return }
            deliver(.click, at: at, app: app, title: .unavailable)
        }
    }

    private func pressed(isReturn: Bool, field: Int, at: Date) {
        guard let current = live, current.source.id == field else { return }
        if isReturn {
            // Noted before any look: the field may be empty by now, and only then does that mean "sent".
            live?.press(isReturn: true, at: at)
            return followTitle()
        }
        // Settle what came before this key: a paste, a sent message, or another title.
        var isOther = false
        if case .other = current.doubt { isOther = true }
        if isOther || current.returned { syncField() } else { followTitle() }
        guard live?.source.id == field else { return }
        // The letter is typed, but the shortcut or click may still show, and use up this key.
        if case .other(let since, _) = live?.doubt { live?.doubt = .typedAfter(since, isSplit: false) }
        live?.press(isReturn: false, at: at)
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

    /// Input that changed nothing by now does not explain what the app writes later, and this look
    /// settles the doubt about it.
    private func settleInput(before: Date) {
        guard let doubt = live?.doubt, let keys = live?.keys else { return }
        let isOld = doubt.since.map { $0 <= before } ?? false
        guard isOld || keys.contains(where: { $0.at <= before }), syncField(), var current = live else { return }
        if current.returned, current.isUnsettled, current.tracker.hasText {
            // A field that empties after this Return was sent or erased, and no time tells which.
            if current.doubt == .none { current.doubt = .skipped(before) }
            if case .other(let at, _) = current.doubt { current.doubt = .other(at, isBehind: current.mayBeErasing) }
            current.keys.removeAll { $0.at <= before }
        } else {
            current.keys.removeAll { $0.at <= before }
            // Newer keys without an answer mean that the app is behind, so the doubt stays.
            if isOld, current.doubt == doubt, current.keys.isEmpty { current.doubt = .none }
        }
        live = current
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
