import AppKit
import CoreGraphics

/// The floor under every policy: apps no screen action may target.
/// `excluded-apps.txt` is compiled into the signed code, never read from the bundle at run time.
enum ExcludedApps {
    private static let entries = String(decoding: PackageResources.excluded_apps_txt, as: UTF8.self)
        .split(whereSeparator: \.isNewline)
        .map { $0.trimmingCharacters(in: .whitespaces).lowercased() }
        .filter { !$0.isEmpty && !$0.hasPrefix("#") }

    static func contains(_ bundleID: String) -> Bool {
        let id = bundleID.lowercased()
        return entries.contains { id == $0 || id.hasPrefix($0 + ".") }
    }

    /// Only for the wording of a refusal, and only for an id that the list contains.
    static func isLINA(_ excludedID: String) -> Bool {
        let id = excludedID.lowercased()
        return id.hasPrefix("app.lina") || id.hasPrefix("system.lina")
    }

    /// An app that cannot be identified is refused too: it could be any of the excluded ones.
    static func check(_ bundleID: String?) throws {
        guard let bundleID, !bundleID.isEmpty else {
            throw HelperError(.targetNotFound, "target does not resolve to an app bundle id")
        }
        guard !contains(bundleID) else {
            throw HelperError(.notAllowed, "\(bundleID) is excluded from screen control")
        }
    }
}

/// Which app a process or window belongs to, as the system reports it and not as the caller claims.
public struct AppLookup: Sendable {
    var bundleID: @Sendable (pid_t) -> String?
    var windowOwner: @Sendable (CGWindowID) -> pid_t?
    var frontmost: @MainActor @Sendable () -> pid_t? = {
        NSWorkspace.shared.frontmostApplication.flatMap { $0.isTerminated ? nil : $0.processIdentifier }
    }

    func check(pid: pid_t) throws { try ExcludedApps.check(bundleID(pid)) }
    func check(window: CGWindowID) throws { try ExcludedApps.check(windowOwner(window).flatMap(bundleID)) }

    public static let system = AppLookup(
        bundleID: { NSRunningApplication(processIdentifier: $0)?.bundleIdentifier },
        windowOwner: WindowOwners.system.owner)
}
