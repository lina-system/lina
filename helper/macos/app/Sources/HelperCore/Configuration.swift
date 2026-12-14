import Foundation
import Darwin

public struct Configuration: Sendable {
    public let home: String
    public let socketPath: String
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
        socketPath = home + "/run/helper.sock"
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
