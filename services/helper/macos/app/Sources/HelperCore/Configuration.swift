import Foundation
import Darwin

public struct Configuration: Sendable {
    public let home: String
    let runtime: RuntimeDirectory
    public var socketPath: String { get throws { try runtime.socket("helper.sock") } }
    public let policyPath: String
    public let auditDirectory: String
    public let development: Bool
    public let channelIntakeURL: URL?
    public let channelIntakeToken: String?
    public let machineName: String
    public let kakaoStorePath: String?
    public let kakaoUserID: String?
    public let messagesStorePath: String
    public init(environment: [String: String] = ProcessInfo.processInfo.environment,
                ownTeam: String? = PeerAuthorization.ownIdentity().team) {
        let userHome = FileManager.default.homeDirectoryForCurrentUser.path
        development = (ownTeam == nil || ownTeam == "") && environment["LINA_HELPER_DEV"] == "1"
        home = environment["LINA_HELPER_HOME"] ?? userHome + "/Library/Application Support/LINA Helper"
        runtime = environment["LINA_HELPER_HOME"] != nil ? RuntimeDirectory(path: home + "/run") : .perUser
        policyPath = development ? environment["LINA_HELPER_POLICY"] ?? Self.defaultPolicy : Self.defaultPolicy
        // Keep all state isolated when using a test home, including the audit log.
        auditDirectory = environment["LINA_HELPER_HOME"] != nil ? home + "/logs" : userHome + "/Library/Logs/LINA Helper"
        channelIntakeURL = environment["LINA_CORE_URL"].flatMap { URL(string: $0) }
        channelIntakeToken = environment["LINA_CORE_TOKEN"].flatMap { $0.isEmpty ? nil : $0 }
        machineName = environment["LINA_HELPER_MACHINE"].flatMap { $0.isEmpty ? nil : $0 }
            ?? Host.current().localizedName
            ?? ProcessInfo.processInfo.hostName
        kakaoStorePath = environment["LINA_KAKAO_STORE"].flatMap { $0.isEmpty ? nil : $0 }
        kakaoUserID = environment["LINA_KAKAO_USER_ID"].flatMap { $0.isEmpty ? nil : $0 }
        messagesStorePath = environment["LINA_MESSAGES_STORE"].flatMap { $0.isEmpty ? nil : $0 }
            ?? userHome + "/Library/Messages/chat.db"
    }
    public static let defaultPolicy = "/Library/Application Support/LINA Helper/policy.json"
}

/// Where the control sockets live. A socket path has to fit `sockaddr_un.sun_path`, which a long
/// account name under `Application Support` or a deep checkout exceeds.
struct RuntimeDirectory: Sendable {
    let path: String

    /// macOS makes this folder per user with mode 0700 and, unlike the temporary folder, does not purge it.
    static let perUser: RuntimeDirectory = {
        var base = [CChar](repeating: 0, count: Int(PATH_MAX))
        confstr(_CS_DARWIN_USER_CACHE_DIR, &base, base.count)
        return RuntimeDirectory(path: String(cString: base) + "app.lina-os.helper")
    }()

    func socket(_ name: String) throws -> String {
        let socket = path + "/" + name
        let limit = MemoryLayout.size(ofValue: sockaddr_un().sun_path) - 1 // The last byte is the NUL.
        guard socket.utf8.count <= limit else {
            throw HelperError(.badRequest, "socket path is \(socket.utf8.count) bytes and macOS allows \(limit); "
                + "set LINA_HELPER_HOME to a shorter folder: \(socket)")
        }
        return socket
    }
}

enum PrivateFiles {
    static func directory(_ path: String) throws {
        try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: true,
                                               attributes: [.posixPermissions: 0o700])
        let fd = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw HelperError(.internalError, "cannot open private directory") }
        defer { close(fd) }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == getuid(), fchmod(fd, 0o700) == 0 else {
            throw HelperError(.internalError, "unsafe private directory")
        }
    }
}
