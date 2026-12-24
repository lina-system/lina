import Foundation
import SQLite3

public protocol ChannelIntakeTransport: Sendable {
    func submit(_ report: ChannelPassReport) async throws
    /// The rooms of a channel the owner left out, as the core stores them: masked where the mask changes an id.
    func leftOutRooms(channel: String) async throws -> Set<ChannelRoom>
    /// Which of `rooms` the owner left out, in the form given. Only the core can match an id the mask changes.
    func leftOut(of rooms: [String], channel: String) async throws -> [String]
}

/// A room as the core knows it. Two ids are the same only byte for byte, as in the core and in SQLite. Swift would also
/// hold two spellings of one character for equal, so no set or comparison here may use the strings themselves.
public struct ChannelRoom: Hashable, Decodable, Sendable {
    public let account: String
    public let room: String
    public init(account: String, room: String) {
        self.account = account
        self.room = room
    }

    private var bytes: [Data] { [Data(account.utf8), Data(room.utf8)] }
    public static func == (one: Self, other: Self) -> Bool { one.bytes == other.bytes }
    public func hash(into hasher: inout Hasher) { hasher.combine(bytes) }

    /// Binds the room keys as a JSON list for `json_each`, so a left-out room never leaves the query.
    static func bind(_ rooms: [String], to statement: OpaquePointer, at index: Int32) throws {
        let keys = String(decoding: try JSONEncoder().encode(rooms), as: UTF8.self)
        let copied = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        guard sqlite3_bind_text(statement, index, keys, -1, copied) == SQLITE_OK else {
            throw ChannelReadError.storeUnreadable
        }
    }
}

public enum ChannelIntakeError: Error, Equatable, Sendable {
    case invalidEndpoint
    case httpStatus(Int)
}

public struct HTTPChannelIntakeClient: ChannelIntakeTransport {
    /// The core refuses a question that names more rooms, or whose body is over `hardMaxBodyBytes`.
    static let maxAskedRooms = 500
    /// How long the core may stay silent after a question about rooms. A copy of a store waits for the answer.
    static let questionTimeout: TimeInterval = 15

    private let endpoint: URL
    private let leftOutEndpoint: URL
    private let token: String
    private let session: URLSession

    public init(baseURL: URL, token: String, session: URLSession = .shared) {
        self.endpoint = baseURL.appendingPathComponent("api/lina/channels/intake")
        self.leftOutEndpoint = baseURL.appendingPathComponent("api/lina/channels/left-out")
        self.token = token
        self.session = session
    }

    public func submit(_ report: ChannelPassReport) async throws {
        var request = URLRequest(url: endpoint)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(token, forHTTPHeaderField: "X-Lina-Token")
        request.httpBody = try JSONEncoder().encode(report)
        _ = try await answer(to: request, accepting: 200..<300)
    }

    public func leftOutRooms(channel: String) async throws -> Set<ChannelRoom> {
        struct Answer: Decodable { let rooms: Set<ChannelRoom> }
        guard var parts = URLComponents(url: leftOutEndpoint, resolvingAgainstBaseURL: false) else {
            throw ChannelIntakeError.invalidEndpoint
        }
        parts.queryItems = [URLQueryItem(name: "channel", value: channel)]
        guard let url = parts.url else { throw ChannelIntakeError.invalidEndpoint }
        var request = URLRequest(
            url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: Self.questionTimeout)
        request.setValue(token, forHTTPHeaderField: "X-Lina-Token")
        return try JSONDecoder().decode(Answer.self, from: try await answer(to: request, accepting: 200..<201)).rooms
    }

    private struct Question: Encodable {
        let channel: String
        let rooms: [String]
    }

    public func leftOut(of rooms: [String], channel: String) async throws -> [String] {
        struct Answer: Decodable { let rooms: [String] }
        var leftOut: [String] = []
        for question in try Self.questions(rooms, channel: channel) {
            var request = URLRequest(
                url: leftOutEndpoint, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: Self.questionTimeout)
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.setValue(token, forHTTPHeaderField: "X-Lina-Token")
            request.httpBody = question
            // An older core without this question answers 405, which is no answer.
            let data = try await answer(to: request, accepting: 200..<201)
            leftOut += try JSONDecoder().decode(Answer.self, from: data).rooms
        }
        return leftOut
    }

    /// The bodies that ask about `rooms`, each within the core's limits. No rooms, no question.
    private static func questions(_ rooms: [String], channel: String) throws -> [Data] {
        let encoder = JSONEncoder()
        let envelope = try encoder.encode(Question(channel: channel, rooms: [])).count
        var parts: [[String]] = []
        var bytes = 0
        for room in rooms {
            // Its brackets count for the comma.
            let size = try encoder.encode([room]).count - 1
            if let last = parts.last, last.count < maxAskedRooms,
               bytes + size <= ChannelReaderSettings.hardMaxBodyBytes {
                parts[parts.count - 1].append(room)
                bytes += size
            } else {
                parts.append([room])
                bytes = envelope + size
            }
        }
        return try parts.map { try encoder.encode(Question(channel: channel, rooms: $0)) }
    }

    private func answer(to request: URLRequest, accepting accepted: Range<Int>) async throws -> Data {
        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw ChannelIntakeError.invalidEndpoint
        }
        guard accepted.contains(http.statusCode) else {
            throw ChannelIntakeError.httpStatus(http.statusCode)
        }
        return data
    }
}
