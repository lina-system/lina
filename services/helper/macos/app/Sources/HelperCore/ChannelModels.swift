import Foundation

public struct ChannelAttachment: Codable, Equatable, Sendable {
    public let name: String
    public let kind: String

    public init(name: String, kind: String) {
        self.name = name
        self.kind = kind
    }
}

public struct ChannelMessage: Codable, Equatable, Sendable {
    public let channel: String
    public let account: String
    public let room: String
    public let roomName: String?
    public let id: String
    public let sender: String
    public let senderName: String?
    public let senderPhone: String?
    public let senderMail: String?
    public let ts: String
    public let text: String
    public let attachments: [ChannelAttachment]?

    public init(
        channel: String,
        account: String,
        room: String,
        roomName: String? = nil,
        id: String,
        sender: String,
        senderName: String? = nil,
        senderPhone: String? = nil,
        senderMail: String? = nil,
        ts: String,
        text: String,
        attachments: [ChannelAttachment]? = nil
    ) {
        self.channel = channel
        self.account = account
        self.room = room
        self.roomName = roomName
        self.id = id
        self.sender = sender
        self.senderName = senderName
        self.senderPhone = senderPhone
        self.senderMail = senderMail
        self.ts = ts
        self.text = text
        self.attachments = attachments
    }

    enum CodingKeys: String, CodingKey {
        case channel, account, room, id, sender, ts, text, attachments
        case roomName = "room_name"
        case senderName = "sender_name"
        case senderPhone = "sender_phone"
        case senderMail = "sender_mail"
    }
}

public struct ChannelMessageRecord: Equatable, Sendable {
    public let rowID: Int64
    public let message: ChannelMessage

    public init(rowID: Int64, message: ChannelMessage) {
        self.rowID = rowID
        self.message = message
    }
}

public struct ChannelPassReport: Codable, Equatable, Sendable {
    public let status: String
    public let channel: String
    public let machine: String
    public let at: String
    public let messages: [ChannelMessage]?
    public let code: String?

    public static func ok(
        channel: String,
        machine: String,
        at: Date,
        messages: [ChannelMessage]
    ) -> Self {
        Self(
            status: "ok",
            channel: channel,
            machine: machine,
            at: ChannelDateFormat.rfc3339(at),
            messages: messages,
            code: nil
        )
    }

    public static func failed(
        channel: String,
        machine: String,
        at: Date,
        code: String
    ) -> Self {
        Self(
            status: "failed",
            channel: channel,
            machine: machine,
            at: ChannelDateFormat.rfc3339(at),
            messages: nil,
            code: code
        )
    }
}

public enum ChannelReadError: Error, Equatable, Sendable {
    case grantRefused
    case keyMismatch
    case storeMissing
    case storeUnreadable
    /// The core did not say which rooms are left out, so nothing was read.
    case roomsUnknown

    public var passCode: String {
        switch self {
        case .grantRefused: return "grant_refused"
        case .keyMismatch: return "key_mismatch"
        case .storeMissing: return "store_missing"
        case .storeUnreadable: return "store_unreadable"
        case .roomsUnknown: return "rooms_unknown"
        }
    }
}

public enum ChannelDateFormat {
    public static func rfc3339(_ date: Date) -> String {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        return formatter.string(from: date)
    }
}

/// Persists only per-channel high-water marks (row IDs) inside LINA Helper's private directory.
/// Never stores keys, credentials, or copied store files.
public final class ChannelCursorStore: Sendable {
    private let directory: String
    private let filePath: String
    private let state: Locked<[String: Int64]>

    public init(home: String) {
        let dir = home + "/channels"
        self.directory = dir
        self.filePath = dir + "/cursors.json"
        let loaded = (try? Data(contentsOf: URL(fileURLWithPath: filePath)))
            .flatMap { try? JSONDecoder().decode([String: Int64].self, from: $0) } ?? [:]
        self.state = Locked(loaded)
    }

    public func cursor(for channel: String) -> Int64 {
        state.withLock { $0[channel] ?? 0 }
    }

    public func advance(channel: String, to rowID: Int64) throws {
        try state.withLock { map in
            guard rowID > (map[channel] ?? 0) else { return }
            try PrivateFiles.directory(directory)
            map[channel] = rowID
            let data = try JSONEncoder().encode(map)
            let url = URL(fileURLWithPath: filePath)
            try data.write(to: url, options: .atomic)
            _ = chmod(filePath, 0o600)
        }
    }
}
