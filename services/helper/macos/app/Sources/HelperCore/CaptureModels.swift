import Foundation

/// One independently granted and switched source of activity events.
/// The raw value is also the policy action that grants it and the action that switches it.
public enum CaptureStream: String, CaseIterable, Sendable {
    case typedText = "capture.typed_text"
    case appSwitches = "capture.app_switches"
    case clicks = "capture.clicks"
    case clipboard = "capture.clipboard"
}

public struct CaptureApp: Equatable, Sendable {
    public let pid: Int32
    public let bundleID: String
    public let name: String
    public init(pid: Int32, bundleID: String, name: String) {
        self.pid = pid; self.bundleID = bundleID; self.name = name
    }
}

public enum CaptureTitle: Equatable, Sendable {
    /// The decision is being asked before the title is read.
    case notRead
    case unavailable
    case known(String)
}

public enum CaptureSite: Equatable, Sendable {
    case notWeb
    /// Web content whose host could not be read. Typed text is never collected from it.
    case unknown
    case host(String)
}

public struct CaptureField: Equatable, Sendable {
    public let role: String
    public let name: String?
    public let site: CaptureSite
    public init(role: String, name: String?, site: CaptureSite) {
        self.role = role; self.name = name; self.site = site
    }
}

/// Everything a never-capture rule may match on. It holds metadata only, never content.
public struct CaptureSubject: Equatable, Sendable {
    public enum Stage: Equatable, Sendable { case beforeRead, beforeHandOver }
    public enum Purpose: Equatable, Sendable { case stream(CaptureStream), screenRead }
    public let purpose: Purpose
    public let stage: Stage
    public let app: CaptureApp
    public let windowTitle: CaptureTitle
    public let field: CaptureField?
    public init(purpose: Purpose, stage: Stage, app: CaptureApp, windowTitle: CaptureTitle, field: CaptureField? = nil) {
        self.purpose = purpose; self.stage = stage; self.app = app
        self.windowTitle = windowTitle; self.field = field
    }
}

/// The never-capture decision (lina#1969). It is asked on the capture queue before each read and
/// on the delivery queue before each hand-over, so it must answer from local state without
/// blocking, and must answer `false` for anything it cannot decide.
public protocol CaptureDecisions: Sendable {
    func allows(_ subject: CaptureSubject) -> Bool
}

public struct CaptureEvent: Equatable, Sendable {
    public enum Content: Equatable, Sendable {
        case typedText(text: String, field: CaptureField, endedAt: Date)
        case appSwitch
        case windowFocus
        case click
        /// `text` is masked and holds at most `CaptureService.clipboardLimit` characters.
        case clipboard(text: String, truncated: Bool)
    }
    /// The native event id: a retry of the same event keeps it.
    public let id: UUID
    public let at: Date
    public let app: CaptureApp
    public let windowTitle: CaptureTitle
    public let content: Content
    public var stream: CaptureStream {
        switch content {
        case .typedText: return .typedText
        case .appSwitch, .windowFocus: return .appSwitches
        case .click: return .clicks
        case .clipboard: return .clipboard
        }
    }
}

/// Where permitted, masked events go (lina#1966). Called one event at a time on the delivery
/// queue, so it may be slow. A thrown error drops the event and counts it: captured content is
/// never written to this Mac's disk.
public protocol CaptureSink: Sendable {
    func accept(_ event: CaptureEvent) throws
}

/// A separately authorized screen session. Activity can ask it for a read but never opens one.
public protocol CaptureScreenSession: Sendable {
    var isActive: Bool { get }
    func requestRead(app: CaptureApp)
}
