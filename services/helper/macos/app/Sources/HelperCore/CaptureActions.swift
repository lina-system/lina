import Foundation

enum CaptureActions {
    /// What a caller other than the owner may do: switch a granted stream off, and pause. Switching
    /// on and ending a pause are refused with a reason; the menu bar item does both (`perform(_:)`).
    static func registry(_ capture: CaptureService?) -> [String: Action] {
        @Sendable func service() throws -> CaptureService {
            guard let capture else { throw HelperError(.internalError, "capture unavailable") }
            return capture
        }
        var actions: [String: Action] = [
            "capture.pause": Action { context in
                try ActionArguments.keys(context, ["for_s"])
                let seconds = try context.args["for_s"].map {
                    Double(try ActionArguments.integer($0, name: "for_s", range: 1...86_400))
                }
                try service().pauseForCaller(for: seconds)
                return try service().status()
            },
            "capture.resume": Action { context in
                try ActionArguments.keys(context, [])
                throw HelperError(.notAllowed, "only the owner can end a capture pause, in the LINA Helper menu bar item")
            },
        ]
        for stream in CaptureStream.allCases {
            actions[stream.rawValue] = Action { context in
                try ActionArguments.keys(context, ["on"])
                guard case .bool(let on)? = context.args["on"] else { throw HelperError(.badRequest, "on must be true or false") }
                guard !on else {
                    throw HelperError(.notAllowed, "only the owner can switch capture on, in the LINA Helper menu bar item")
                }
                try service().set(stream, on: false)
                return try service().status()
            }
        }
        return actions
    }
}

public struct CaptureMenuItem: Equatable, Sendable {
    public enum Command: Equatable, Sendable {
        case toggle(CaptureStream, on: Bool), pause(TimeInterval?), resume
    }
    public let title: String
    public let checked: Bool
    public let command: Command
}

extension CaptureService {
    public enum Indicator: Sendable { case hidden, idle, paused, recording }

    /// Hidden until the setup policy grants a stream.
    public var indicator: Indicator {
        let states = CaptureStream.allCases.map(state(of:))
        if states.contains(.on) { return .recording }
        if states.contains(.paused) { return .paused }
        return states.allSatisfy { $0 == .notGranted } ? .hidden : .idle
    }

    public func menu() -> [CaptureMenuItem] {
        let names: [CaptureStream: String] = [.typedText: "Typed Text", .appSwitches: "Apps and Windows",
                                              .clicks: "Clicks", .clipboard: "Clipboard"]
        var items = CaptureStream.allCases.compactMap { stream -> CaptureMenuItem? in
            let state = state(of: stream), note: String
            switch state {
            case .notGranted: return nil
            case .off, .on, .paused: note = ""
            case .notConnected: note = " (not connected)"
            case .permissionMissing: note = " (macOS permission missing)"
            case .drivenByLINA: note = " (LINA is using this Mac)"
            }
            return CaptureMenuItem(title: names[stream]! + note, checked: state != .off,
                                   command: .toggle(stream, on: state == .off))
        }
        if pausedUntil != nil {
            items.append(CaptureMenuItem(title: "Resume", checked: false, command: .resume))
        } else {
            items.append(CaptureMenuItem(title: "Pause for 15 Minutes", checked: false, command: .pause(900)))
            items.append(CaptureMenuItem(title: "Pause for 1 Hour", checked: false, command: .pause(3600)))
            items.append(CaptureMenuItem(title: "Pause Until Resumed", checked: false, command: .pause(nil)))
        }
        return items
    }

    /// The owner's choice in the menu bar item.
    public func perform(_ command: CaptureMenuItem.Command) throws {
        switch command {
        case .toggle(let stream, let on): try set(stream, on: on)
        case .pause(let seconds): try pause(for: seconds)
        case .resume: try resume()
        }
    }
}
