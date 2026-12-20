import Foundation

public protocol ChannelIntakeTransport: Sendable {
    func submit(_ report: ChannelPassReport) async throws
}

public enum ChannelIntakeError: Error, Equatable, Sendable {
    case invalidEndpoint
    case httpStatus(Int)
}

public struct HTTPChannelIntakeClient: ChannelIntakeTransport {
    private let endpoint: URL
    private let token: String
    private let session: URLSession

    public init(baseURL: URL, token: String, session: URLSession = .shared) {
        self.endpoint = baseURL.appendingPathComponent("api/lina/channels/intake")
        self.token = token
        self.session = session
    }

    public func submit(_ report: ChannelPassReport) async throws {
        var request = URLRequest(url: endpoint)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(token, forHTTPHeaderField: "X-Lina-Token")
        request.httpBody = try JSONEncoder().encode(report)
        let (_, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw ChannelIntakeError.invalidEndpoint
        }
        guard (200..<300).contains(http.statusCode) else {
            throw ChannelIntakeError.httpStatus(http.statusCode)
        }
    }
}
