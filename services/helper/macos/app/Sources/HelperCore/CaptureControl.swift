import Foundation

/// The owner's switches and pause. Every switch starts off, and both survive a restart, so a
/// restart can never end a pause. An unreadable file means everything is off.
final class CaptureControl: Sendable {
    struct Settings: Codable, Equatable, Sendable {
        var on: Set<String> = []
        /// `distantFuture` stands for "until resumed".
        var pausedUntil: Date?
    }
    private let path: String
    private let settings: Locked<Settings>

    init(home: String) {
        path = home + "/capture.json"
        settings = Locked((try? Data(contentsOf: URL(fileURLWithPath: path)))
            .flatMap { try? JSONDecoder().decode(Settings.self, from: $0) } ?? Settings())
    }

    func isOn(_ stream: CaptureStream) -> Bool { settings.withLock { $0.on.contains(stream.rawValue) } }

    func pausedUntil(now: Date) -> Date? {
        settings.withLock { $0.pausedUntil.flatMap { $0 > now ? $0 : nil } }
    }

    func set(_ stream: CaptureStream, on: Bool) throws {
        try change { settings in
            if on { settings.on.insert(stream.rawValue) } else { settings.on.remove(stream.rawValue) }
        }
    }

    func pause(until: Date?) throws { try change { $0.pausedUntil = until } }

    /// Never shortens a pause that is already set.
    func extendPause(until: Date) throws {
        try change { $0.pausedUntil = max($0.pausedUntil ?? until, until) }
    }

    private func change(_ body: (inout Settings) -> Void) throws {
        try settings.withLock { settings in
            // Stopping takes effect even when the file cannot be written; starting does not.
            let before = settings
            body(&settings)
            do {
                try PrivateFiles.directory((path as NSString).deletingLastPathComponent)
                try JSONEncoder().encode(settings).write(to: URL(fileURLWithPath: path), options: .atomic)
            } catch {
                settings.on.formIntersection(before.on)
                if let paused = before.pausedUntil { settings.pausedUntil = max(paused, settings.pausedUntil ?? paused) }
                throw HelperError(.internalError, "cannot save capture settings")
            }
        }
    }
}
