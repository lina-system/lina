import Foundation
import AppKit
import ApplicationServices
import CoreGraphics
import Darwin

public enum SystemActions {
    public static let version = "0.1.0"

    /// Probes read-only access to the Mac's Messages store without reading any bytes.
    public static func fullDiskAccessGranted(
        probePath: String = FileManager.default.homeDirectoryForCurrentUser.path + "/Library/Messages/chat.db"
    ) -> Bool {
        let fd = open(probePath, O_RDONLY | O_CLOEXEC)
        if fd >= 0 {
            close(fd)
            return true
        }
        return false
    }

    /// The OS permissions each action needs, in the order it asks for them. The action's own check and the machine
    /// report both read this. The `channels.*` actions find out by reading and are listed for the report.
    static let permissions: KeyValuePairs<String, [String]> = [
        "ax.tree": ["accessibility"],
        "screen.next": ["accessibility"],
        "screen.outline": ["accessibility"],
        "screen.values": ["accessibility"],
        "screenshot": ["screen_recording"],
        "screen.text": ["screen_recording", "accessibility"],
        "channels.read": ["full_disk_access"],
        "channels.pull": ["full_disk_access"],
    ]

    /// The OS permissions this app holds now.
    @Sendable public static func grants() -> [String: JSONValue] {
        [
            "accessibility": .bool(AXIsProcessTrusted()),
            "screen_recording": .bool(CGPreflightScreenCaptureAccess()),
            "full_disk_access": .bool(fullDiskAccessGranted()),
        ]
    }

    public static func registry(
        home: String,
        outbox: Outbox? = nil,
        cua: CuaDriverSupervisor? = nil,
        channels: ChannelReaderScheduler? = nil,
        messages: MessagesStoreConfig = MessagesStoreConfig(),
        apps: AppLookup = .system,
        capture: CaptureService? = nil,
        probe: @escaping @Sendable () -> [String: JSONValue] = SystemActions.grants,
        openPane: @escaping @MainActor @Sendable (URL) -> Bool = { NSWorkspace.shared.open($0) }
    ) -> [String: Action] {
        let started = ProcessInfo.processInfo.systemUptime
        let alert = ScreenAlertState(path: home + "/screen-recording-first-grant.json")
        let outbox = outbox ?? Outbox(home: home)
        let screen = ScreenActions(probe: probe, dependencies: .system(apps: apps, probe: probe))
        let actions: [String: Action] = [
            "cua.status": Action { context in
                guard context.args.isEmpty else { throw HelperError(.badRequest, "cua.status takes no arguments") }
                guard let cua else { throw HelperError(.internalError, "cua supervisor unavailable") }
                cua.checkPolicy()
                return cua.status()
            },
            "cua.restart": Action { context in
                guard context.args.isEmpty else { throw HelperError(.badRequest, "cua.restart takes no arguments") }
                guard let cua else { throw HelperError(.internalError, "cua supervisor unavailable") }
                try context.checkDeadline()
                try cua.restart()
                return cua.status()
            },
            "cua.lease": Action { context in
                try ActionArguments.keys(context, ["holder", "ttl_s"])
                let holder = try ActionArguments.string(context.args["holder"], name: "holder")
                let ttl = try context.args["ttl_s"].map { try ActionArguments.number($0, name: "ttl_s") } ?? 300
                guard let cua else { throw HelperError(.internalError, "cua supervisor unavailable") }
                try context.checkDeadline()
                return try cua.lease.grant(holder: holder, ttl: ttl)
            },
            "cua.release": Action { context in
                try ActionArguments.keys(context, ["holder"])
                let holder = try ActionArguments.string(context.args["holder"], name: "holder")
                guard let cua else { throw HelperError(.internalError, "cua supervisor unavailable") }
                try context.checkDeadline()
                try cua.lease.release(holder: holder)
                return [:]
            },
            "channels.read": Action(timeout: 60) { context in
                guard context.args.isEmpty else { throw HelperError(.badRequest, "channels.read takes no arguments") }
                guard let channels else {
                    return ["configured": .bool(false), "passes": .array([])]
                }
                try context.checkDeadline()
                let done = DispatchSemaphore(value: 0)
                let result = Locked<[ChannelPassReport]>([])
                Task {
                    let reports = await channels.runPass()
                    result.withLock { $0 = reports }
                    done.signal()
                }
                let remaining = max(0, context.deadline - ProcessInfo.processInfo.systemUptime)
                guard done.wait(timeout: .now() + remaining) == .success else {
                    throw HelperError(.timeout, "channel read pass timed out")
                }
                let summaries: [JSONValue] = result.withLock { $0 }.map { report in
                    var entry: [String: JSONValue] = [
                        "channel": .string(report.channel),
                        "machine": .string(report.machine),
                        "status": .string(report.status),
                        "at": .string(report.at),
                    ]
                    if let messages = report.messages {
                        entry["messages"] = .number(Double(messages.count))
                    }
                    if let code = report.code {
                        entry["code"] = .string(code)
                    }
                    return .object(entry)
                }
                return ["configured": .bool(true), "passes": .array(summaries)]
            },
            "channels.pull": ChannelPlugin.action(messages: messages),
            "screenshot": ScreenshotAction.make(outbox: outbox, apps: apps, probe: probe),
            "ax.tree": AXTreeAction.make(apps: apps, probe: probe),
            "screen.next": screen.next,
            "screen.outline": screen.outline,
            "screen.values": screen.values,
            "screen.text": screen.text,
            "status": Action { context in
                guard context.args.isEmpty else { throw HelperError(.badRequest, "status takes no arguments") }
                let grants = probe()
                var result: [String: JSONValue] = ["version": .string(version), "pid": .number(Double(ProcessInfo.processInfo.processIdentifier)),
                        "uptime": .number(ProcessInfo.processInfo.systemUptime - started), "grants": .object(grants),
                        "screen_recording": .object(["next_alert": alert.nextAlert(granted: grants["screen_recording"] == .bool(true))])]
                if let capture { result["capture"] = .object(capture.status()) }
                return result
            },
            "permissions": Action { context in
                guard Set(context.args.keys).isSubset(of: ["open"]) else {
                    throw HelperError(.badRequest, "unsupported permissions argument")
                }
                if let pane = context.args["open"] {
                    let target: String
                    switch pane.string {
                    case "accessibility": target = "Privacy_Accessibility"
                    case "screen_recording": target = "Privacy_ScreenCapture"
                    case "full_disk_access": target = "Privacy_AllFiles"
                    case "input_monitoring": target = "Privacy_ListenEvent"
                    default: throw HelperError(.badRequest, "open must be accessibility, screen_recording, full_disk_access, or input_monitoring")
                    }
                    let done = DispatchSemaphore(value: 0)
                    let opened = Locked(false)
                    DispatchQueue.main.async {
                        defer { done.signal() }
                        guard (try? context.checkDeadline()) != nil else { return }
                        let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?" + target)!
                        opened.withLock { $0 = openPane(url) }
                    }
                    let remaining = max(0, context.deadline - ProcessInfo.processInfo.systemUptime)
                    guard done.wait(timeout: .now() + remaining) == .success else {
                        throw HelperError(.timeout, "opening Settings timed out")
                    }
                    guard opened.withLock({ $0 }) else { throw HelperError(.internalError, "could not open System Settings") }
                }
                return probe()
            },
        ]
        return actions.merging(CaptureActions.registry(capture)) { action, _ in action }
    }
}

/// This is an estimate from the first observed grant, not a read of TCC or replayd.
private final class ScreenAlertState: Sendable {
    private let path: String
    private let first: Locked<Date?>
    init(path: String) {
        self.path = path
        let data = try? Data(contentsOf: URL(fileURLWithPath: path))
        first = Locked(data.flatMap { try? JSONDecoder().decode(Date.self, from: $0) })
    }
    func nextAlert(granted: Bool) -> JSONValue {
        guard granted else { return .null }
        return first.withLock { date in
            if date == nil {
                let now = Date()
                // Do not report an estimate that cannot survive the next restart.
                guard let data = try? JSONEncoder().encode(now),
                      (try? data.write(to: URL(fileURLWithPath: path), options: .atomic)) != nil else { return .null }
                date = now
            }
            return .string(ISO8601DateFormatter().string(from: date!.addingTimeInterval(30 * 86400)))
        }
    }
}
