import Foundation
import CoreGraphics

/// The only facts about an input event that leave the event tap. There is no key code to leak.
enum InputSignal: Equatable, Sendable {
    /// A key went down in the eligible field with this number.
    case key(field: Int)
    /// The same, and it was Return without a shortcut: only then can an emptied field mean "sent".
    case returnKey(field: Int)
    /// A shortcut or click while that field had the focus: a change it causes was not typed.
    case otherInput(field: Int)
    case click(CGPoint, window: UInt32)
}

/// What the callback takes from one event. The key code is compared with Return and left behind.
struct TapInput {
    var flags: CGEventFlags = []
    var isReturn = false
    var point = CGPoint.zero
    /// The window macOS sends the click to, or 0 when the event names none.
    var window: UInt32 = 0
}

/// What the capture queue shares with the event tap. `field` is nil unless the focused field may
/// be read, so a key press in a protected field ends inside the callback once the service knows
/// that the focus moved there.
struct InputFocus: Equatable, Sendable {
    var field: Int?
    var clicks = false
}

protocol InputTapPort: AnyObject, Sendable {
    /// Returns false when the tap could not be created, as without the permission.
    func install(_ handle: @escaping @Sendable (CGEventType, TapInput) -> Void) -> Bool
    func isEnabled() -> Bool
    func enable()
    func remove()
}

/// The event tap's callback. It reads one shared value and hands a signal to a bounded queue; it
/// makes no call that can wait on another app, because macOS disables a tap that is slow.
final class InputTap: Sendable {
    private struct State {
        var focus = InputFocus()
        var pending = 0
        var reenabled = 0
        var dropped = 0
        var installed = false
    }
    private static let maximumPending = 1024
    private let state = Locked(State())
    private let port: any InputTapPort
    private let queue: DispatchQueue
    private let now: @Sendable () -> Date
    private let receive: @Sendable (InputSignal, Date) -> Void

    init(port: any InputTapPort, queue: DispatchQueue, now: @escaping @Sendable () -> Date = { Date() },
         receive: @escaping @Sendable (InputSignal, Date) -> Void) {
        self.port = port; self.queue = queue; self.now = now; self.receive = receive
    }

    var reenabled: Int { state.withLock { $0.reenabled } }
    var dropped: Int { state.withLock { $0.dropped } }
    var installed: Bool { state.withLock { $0.installed } }
    var focus: InputFocus { state.withLock { $0.focus } }

    func share(_ focus: InputFocus) { state.withLock { $0.focus = focus } }

    func setInstalled(_ wanted: Bool) {
        guard wanted != installed else { return }
        if wanted {
            let installed = port.install { [weak self] in self?.handle($0, $1) }
            state.withLock { $0.installed = installed }
        } else {
            state.withLock { $0.installed = false; $0.focus = InputFocus() }
            port.remove()
        }
    }

    /// macOS can also disable a tap without the notice that `handle` receives.
    func check() {
        if installed, !port.isEnabled() { reenable() }
    }

    private func reenable() {
        guard state.withLock({ state in
            if state.installed { state.reenabled += 1 }
            return state.installed
        }) else { return }
        port.enable()
    }

    func handle(_ type: CGEventType, _ input: TapInput) {
        switch type {
        case .tapDisabledByTimeout, .tapDisabledByUserInput: reenable()
        case .keyDown:
            guard let field = state.withLock({ $0.focus.field }) else { return }
            if !input.flags.isDisjoint(with: [.maskCommand, .maskControl]) {
                send(.otherInput(field: field))
            } else if input.isReturn, input.flags.isDisjoint(with: [.maskShift, .maskAlternate]) {
                send(.returnKey(field: field))
            } else { send(.key(field: field)) }
        case .leftMouseDown, .rightMouseDown, .otherMouseDown:
            let focus = state.withLock { $0.focus }
            if let field = focus.field { send(.otherInput(field: field)) }
            if focus.clicks { send(.click(input.point, window: input.window)) }
        default: break
        }
    }

    private func send(_ signal: InputSignal) {
        let admitted = state.withLock { state in
            guard state.pending < Self.maximumPending else { state.dropped += 1; return false }
            state.pending += 1
            return true
        }
        guard admitted else { return }
        let at = now()
        queue.async { [self] in
            state.withLock { $0.pending -= 1 }
            receive(signal, at)
        }
    }
}

extension TapInput {
    init(_ type: CGEventType, _ event: CGEvent) {
        self.init()
        switch type {
        case .keyDown:
            flags = event.flags
            // Return and the keypad's Enter.
            isReturn = [36, 76].contains(event.getIntegerValueField(.keyboardEventKeycode))
        case .leftMouseDown, .rightMouseDown, .otherMouseDown:
            point = event.location
            window = UInt32(exactly: event.getIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent)) ?? 0
        default: break // The notice of a disabled tap is not an input event, so nothing is read from it.
        }
    }
}

/// A listen-only tap on its own thread, so a busy main thread cannot make macOS disable it.
final class SystemInputTapPort: InputTapPort, @unchecked Sendable {
    private final class Handler {
        let handle: @Sendable (CGEventType, TapInput) -> Void
        init(_ handle: @escaping @Sendable (CGEventType, TapInput) -> Void) { self.handle = handle }
    }
    /// Core Foundation values on their way to the tap's thread. The installing thread creates them,
    /// starts that thread and waits until it has taken them over, so the two never use them at once.
    private struct Setup: @unchecked Sendable {
        let port: CFMachPort
        let source: CFRunLoopSource?
        let handler: Unmanaged<Handler>
    }
    private struct Running: @unchecked Sendable {
        let port: CFMachPort
        let loop: CFRunLoop
        let handler: Unmanaged<Handler>
    }
    private let running = Locked<Running?>(nil)

    func install(_ handle: @escaping @Sendable (CGEventType, TapInput) -> Void) -> Bool {
        // Preflight never shows a prompt; creating a tap without the permission would.
        guard CGPreflightListenEventAccess() else { return false }
        let types: [CGEventType] = [.keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown]
        let handler = Unmanaged.passRetained(Handler(handle))
        guard let port = CGEvent.tapCreate(
            tap: .cgSessionEventTap, place: .tailAppendEventTap, options: .listenOnly,
            eventsOfInterest: types.reduce(0) { $0 | CGEventMask(1) << $1.rawValue },
            callback: { _, type, event, context in
                Unmanaged<Handler>.fromOpaque(context!).takeUnretainedValue().handle(type, TapInput(type, event))
                return Unmanaged.passUnretained(event)
            }, userInfo: handler.toOpaque()) else { handler.release(); return false }
        let setup = Setup(port: port, source: CFMachPortCreateRunLoopSource(nil, port, 0), handler: handler)
        let ready = DispatchSemaphore(value: 0)
        let thread = Thread { [running, setup] in
            CFRunLoopAddSource(CFRunLoopGetCurrent(), setup.source, .commonModes)
            running.withLock { $0 = Running(port: setup.port, loop: CFRunLoopGetCurrent(), handler: setup.handler) }
            ready.signal()
            CFRunLoopRun()
            // The callback cannot run any more on this thread, so its context can go.
            setup.handler.release()
        }
        thread.name = "app.lina-os.helper.input-tap"
        thread.qualityOfService = .userInteractive
        thread.start()
        ready.wait()
        return true
    }

    func isEnabled() -> Bool {
        running.withLock { value in value.map { CGEvent.tapIsEnabled(tap: $0.port) } ?? false }
    }

    func enable() {
        running.withLock { if let port = $0?.port { CGEvent.tapEnable(tap: port, enable: true) } }
    }

    func remove() {
        guard let stopped = running.withLock({ value -> Running? in defer { value = nil }; return value }) else { return }
        CGEvent.tapEnable(tap: stopped.port, enable: false)
        CFMachPortInvalidate(stopped.port)
        CFRunLoopPerformBlock(stopped.loop, CFRunLoopMode.commonModes.rawValue) { CFRunLoopStop(CFRunLoopGetCurrent()) }
        CFRunLoopWakeUp(stopped.loop)
    }
}
