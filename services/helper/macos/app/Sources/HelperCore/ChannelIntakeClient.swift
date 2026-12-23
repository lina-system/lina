import Foundation
import SQLite3

public protocol ChannelIntakeTransport: Sendable {
    func submit(_ report: ChannelPassReport) async throws
    /// The rooms of a channel the owner left out. Nothing is read or sent without an answer.
    func leftOutRooms(channel: String) async throws -> Set<ChannelRoom>
}

/// A room as the core knows it.
public struct ChannelRoom: Hashable, Decodable, Sendable {
    public let account: String
    public let room: String
    public init(account: String, room: String) {
        self.account = account
        self.room = room
    }

    /// Binds the room keys as a JSON list for `json_each`, so a left-out room never leaves the query.
    static func bind(_ rooms: Set<ChannelRoom>, to statement: OpaquePointer, at index: Int32) throws {
        let keys = String(decoding: try JSONEncoder().encode(rooms.map(\.room)), as: UTF8.self)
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
        _ = try await answer(to: request)
    }

    public func leftOutRooms(channel: String) async throws -> Set<ChannelRoom> {
        struct Answer: Decodable { let rooms: Set<ChannelRoom> }
        guard var parts = URLComponents(url: leftOutEndpoint, resolvingAgainstBaseURL: false) else {
            throw ChannelIntakeError.invalidEndpoint
        }
        parts.queryItems = [URLQueryItem(name: "channel", value: channel)]
        guard let url = parts.url else { throw ChannelIntakeError.invalidEndpoint }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.setValue(token, forHTTPHeaderField: "X-Lina-Token")
        return try JSONDecoder().decode(Answer.self, from: try await answer(to: request)).rooms
    }

    private func answer(to request: URLRequest) async throws -> Data {
        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw ChannelIntakeError.invalidEndpoint
        }
        guard (200..<300).contains(http.statusCode) else {
            throw ChannelIntakeError.httpStatus(http.statusCode)
        }
        return data
    }
}
