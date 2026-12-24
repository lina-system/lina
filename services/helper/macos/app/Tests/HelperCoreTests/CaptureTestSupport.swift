import XCTest
import CoreGraphics
@testable import HelperCore

let editor = CaptureApp(pid: 101, bundleID: "test.editor", name: "Editor")
let browser = CaptureApp(pid: 102, bundleID: "test.browser", name: "Browser")

final class FakeField: CaptureFieldSource {
    struct State {
        var metadata: FieldMetadata?
        var content: FieldContent?
        var title = CaptureTitle.known("notes.txt")
        var titleReads = 0
        var contentReads = 0
        /// The title the window gets while the content is being read.
        var renamedByRead: CaptureTitle?
    }
    let id: Int
    let state: Locked<State>
    init(_ id: Int, role: String = "AXTextArea", subrole: String? = nil, labels: [String] = ["Body"],
         site: CaptureSite = .notWeb, value: String = "") {
        self.id = id
        state = Locked(State(metadata: FieldMetadata(role: role, subrole: subrole, labels: labels, site: site),
                             content: FieldContent(value: value, composition: .none)))
    }
    func title() -> CaptureTitle { state.withLock { $0.titleReads += 1; return $0.title } }
    func metadata() -> FieldMetadata? { state.withLock { $0.metadata } }
    func content() -> FieldContent? {
        state.withLock {
            $0.contentReads += 1
            if let title = $0.renamedByRead { $0.title = title }
            return $0.content
        }
    }
    var contentReads: Int { state.withLock { $0.contentReads } }
}

final class FakeDesk: CaptureDesk {
    struct State {
        var front: CaptureApp? = editor
        var windows: [Int32: (id: Int, title: CaptureTitle)] = [101: (1, .known("notes.txt")), 102: (2, .known("Home"))]
        var fields: [Int32: FakeField] = [:]
        var underPointer: CaptureApp?
        var windowOwners: [UInt32: CaptureApp] = [:]
        var secureInput = false
        var titleReads = 0
        var changed: (@Sendable (DeskChange, Date) -> Void)?
    }
    let state = Locked(State())
    func start(_ changed: @escaping @Sendable (DeskChange, Date) -> Void) { state.withLock { $0.changed = changed } }
    func stop() { state.withLock { $0.changed = nil } }
    func frontmost() -> CaptureApp? { state.withLock { $0.front } }
    func focusedWindow(of app: CaptureApp) -> Int? { state.withLock { $0.windows[app.pid]?.id } }
    func title(of app: CaptureApp) -> CaptureTitle {
        state.withLock { $0.titleReads += 1; return $0.windows[app.pid]?.title ?? .unavailable }
    }
    func focusedField(of app: CaptureApp) -> (any CaptureFieldSource)? { state.withLock { $0.fields[app.pid] } }
    func app(at point: CGPoint, window: UInt32) -> CaptureApp? {
        state.withLock { window == 0 ? $0.underPointer : $0.windowOwners[window] }
    }
    func secureInputActive() -> Bool { state.withLock { $0.secureInput } }
    func watch(_ app: CaptureApp?, field: (any CaptureFieldSource)?) {}
}

final class FakeClipboard: CaptureClipboard {
    let state = Locked((count: 7, text: "earlier copy", concealed: false, reads: 0))
    var changeCount: Int { state.withLock { $0.count } }
    var isConcealed: Bool { state.withLock { $0.concealed } }
    func text() -> String? { state.withLock { $0.reads += 1; return $0.text } }
    func copy(_ text: String, concealed: Bool = false) {
        state.withLock { $0.count += 1; $0.text = text; $0.concealed = concealed }
    }
    var reads: Int { state.withLock { $0.reads } }
}

final class FakeTapPort: InputTapPort {
    struct State {
        var handle: (@Sendable (CGEventType, TapInput) -> Void)?
        var enabled = false
        var installs = 0
    }
    let state = Locked(State())
    func install(_ handle: @escaping @Sendable (CGEventType, TapInput) -> Void) -> Bool {
        state.withLock { $0.handle = handle; $0.enabled = true; $0.installs += 1 }
        return true
    }
    func isEnabled() -> Bool { state.withLock { $0.enabled } }
    func enable() { state.withLock { $0.enabled = true } }
    func remove() { state.withLock { $0.handle = nil; $0.enabled = false } }
    func post(_ type: CGEventType, flags: CGEventFlags = [], isReturn: Bool = false, at point: CGPoint = .zero, window: UInt32 = 0) {
        state.withLock { $0.handle }?(type, TapInput(flags: flags, isReturn: isReturn, point: point, window: window))
    }
}

final class FakeDecisions: CaptureDecisions {
    let rule = Locked<@Sendable (CaptureSubject) -> Bool>({ _ in true })
    let asked = Locked<[CaptureSubject]>([])
    func allows(_ subject: CaptureSubject) -> Bool {
        asked.withLock { $0.append(subject) }
        return rule.withLock { $0 }(subject)
    }
}

final class FakeSink: CaptureSink {
    let events = Locked<[CaptureEvent]>([])
    let fails = Locked(false)
    let gate = Locked<DispatchSemaphore?>(nil)
    func accept(_ event: CaptureEvent) throws {
        gate.withLock { $0 }?.wait()
        if fails.withLock({ $0 }) { throw HelperError(.internalError, "unreachable") }
        events.withLock { $0.append(event) }
    }
}

final class FakeScreen: CaptureScreenSession {
    let active = Locked(true)
    let reads = Locked(0)
    var isActive: Bool { active.withLock { $0 } }
    func requestRead(app: CaptureApp) { reads.withLock { $0 += 1 } }
}

/// A capture service over stand-ins with its own clock. It reads nothing from this Mac.
final class CaptureRig {
    static let granted = parsePolicy(#"""
    {"actions":{"capture.typed_text":{},"capture.app_switches":{},"capture.clicks":{},"capture.clipboard":{}}}
    """#)
    let desk = FakeDesk(), clipboard = FakeClipboard(), tap = FakeTapPort()
    let decisions = FakeDecisions(), sink = FakeSink(), screen = FakeScreen()
    let clock = Locked(Date(timeIntervalSince1970: 1_800_000_000))
    let policy = Locked(CaptureRig.granted)
    let missing = Locked<Set<String>>([])
    let driven = Locked(false)
    let leases = Locked(0)
    let service: CaptureService

    init(home: URL, field: FakeField? = nil, on: [CaptureStream] = CaptureStream.allCases,
         connected: Bool = true, configure: (CaptureRig) -> Void = { _ in }) throws {
        let clock = clock, policy = policy, missing = missing, driven = driven, leases = leases
        service = CaptureService(environment: .init(
            policy: { policy.withLock { $0 } },
            hasPermission: { name in missing.withLock { !$0.contains(name) } },
            isDriven: { driven.withLock { $0 } },
            leases: { leases.withLock { $0 } },
            now: { clock.withLock { $0 } },
            uptime: { clock.withLock { $0.timeIntervalSince1970 } }
        ), control: CaptureControl(home: home.path), desk: desk, clipboard: clipboard, tapPort: tap,
            decisions: connected ? decisions : nil, sink: connected ? sink : nil, screen: screen)
        desk.state.withLock { $0.fields[editor.pid] = field }
        configure(self)
        for stream in on { try service.set(stream, on: true) }
        service.start(ticking: false)
    }
    deinit { service.stop() }

    var events: [CaptureEvent] { settle(); return sink.events.withLock { $0 } }
    var texts: [String] {
        events.compactMap { if case .typedText(let text, _, _) = $0.content { return text } else { return nil } }
    }
    var clipboardTexts: [String] {
        events.compactMap { if case .clipboard(let text, _) = $0.content { return text } else { return nil } }
    }
    func count(_ content: CaptureEvent.Content) -> Int { events.filter { $0.content == content }.count }

    func settle() {
        service.queue.sync {}
        service.delivery.sync {}
    }
    func change(_ change: DeskChange) {
        let now = clock.withLock { $0 }
        desk.state.withLock { $0.changed }?(change, now)
        service.queue.sync {}
    }
    func set(_ field: FakeField, _ value: String, _ composition: FieldContent.Composition = .none) {
        field.state.withLock { $0.content = FieldContent(value: value, composition: composition) }
        change(.value(field: field.id))
    }
    /// One key press, then the value the field shows after it.
    func key(_ field: FakeField, _ value: String, _ composition: FieldContent.Composition = .none, flags: CGEventFlags = [],
             isReturn: Bool = false) {
        tap.post(.keyDown, flags: flags, isReturn: isReturn)
        service.queue.sync {}
        set(field, value, composition)
    }
    func type(_ text: String, in field: FakeField) {
        for character in text {
            key(field, (field.state.withLock { $0.content?.value } ?? "") + String(character))
        }
    }
    func advance(_ seconds: TimeInterval) {
        clock.withLock { $0 += seconds }
        tick()
    }
    /// Time passes and the next tick has not come yet.
    func elapse(_ seconds: TimeInterval) { clock.withLock { $0 += seconds } }
    func tick() { service.queue.sync { service.tick() } }
    /// The window gets another title while the field keeps the focus. No notification says so.
    func rename(_ field: FakeField, _ title: String) {
        field.state.withLock { $0.title = .known(title) }
        desk.state.withLock { $0.windows[editor.pid]?.title = .known(title) }
    }
    func switchTo(_ app: CaptureApp) {
        desk.state.withLock { $0.front = app }
        change(.app(app))
    }
}
