import Foundation
import OSLog

/// What a user computer says about itself. The core shows it beside the machine's roster entry and places no work by it.
public struct MachineReport: Codable, Equatable, Sendable {
    public let ok: Bool
    public let line: String

    /// `ok` while every OS permission of `needed` is granted.
    public init(version: String, grants: [String: JSONValue], needed: [String]) {
        let missing = needed.filter { grants[$0] != .bool(true) }
        ok = missing.isEmpty
        line = missing.isEmpty
            ? "Helper \(version), permissions granted"
            : "Helper \(version), not granted: \(missing.joined(separator: ", "))"
    }
}

public protocol MachineReportTransport: Sendable {
    func submit(_ report: MachineReport) async throws
}

public struct HTTPMachineReportClient: MachineReportTransport {
    private let endpoint: URL?
    private let token: String
    private let session: URLSession

    public init(baseURL: URL, machine: String, token: String, session: URLSession = .shared) {
        // A machine's name can hold a slash, and the core reads the name from one segment of the path.
        let segment = machine.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed.subtracting(["/"]))!
        var parts = URLComponents(
            url: baseURL.appendingPathComponent("api/lina/machines/reports"), resolvingAgainstBaseURL: true
        )
        parts?.percentEncodedPath += "/" + segment
        endpoint = parts?.url
        self.token = token
        self.session = session
    }

    public func submit(_ report: MachineReport) async throws {
        guard let endpoint else { throw ChannelIntakeError.invalidEndpoint }
        var request = URLRequest(url: endpoint)
        request.httpMethod = "PUT"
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

/// Reports this computer to the core at start and every 10 minutes. A user computer runs no node, so this is how the
/// machine roster learns that it is in order.
public final class MachineReportScheduler: @unchecked Sendable {
    public static let defaultIntervalSeconds = 600

    private let transport: MachineReportTransport
    private let policyProvider: @Sendable () -> Policy
    private let grants: @Sendable () -> [String: JSONValue]
    private let queue = DispatchQueue(label: "app.lina-os.helper.machine")
    private var timer: DispatchSourceTimer?
    private let logger = Logger(subsystem: "app.lina-os.helper", category: "machine")

    public init(
        transport: MachineReportTransport,
        policyProvider: @escaping @Sendable () -> Policy,
        grants: @escaping @Sendable () -> [String: JSONValue] = SystemActions.grants
    ) {
        self.transport = transport
        self.policyProvider = policyProvider
        self.grants = grants
    }

    public func start() {
        queue.sync {
            guard timer == nil else { return }
            let source = DispatchSource.makeTimerSource(queue: queue)
            source.schedule(deadline: .now(), repeating: .seconds(Self.defaultIntervalSeconds))
            source.setEventHandler { [weak self] in
                guard let self else { return }
                Task { await self.runPass() }
            }
            timer = source
            source.resume()
        }
    }

    public func stop() {
        queue.sync {
            timer?.cancel()
            timer = nil
        }
    }

    deinit {
        timer?.cancel()
    }

    @discardableResult
    public func runPass() async -> MachineReport {
        // The cua driver needs Accessibility and Screen Recording, and the only profile that runs it allows ax.tree
        // and screenshot, which need the same.
        let policy = policyProvider()
        var needed: [String] = []
        for (action, permissions) in SystemActions.permissions where policy.allows(action) {
            needed += permissions.filter { !needed.contains($0) }
        }
        let report = MachineReport(version: SystemActions.version, grants: grants(), needed: needed)
        do {
            try await transport.submit(report)
        } catch {
            logger.error("machine report delivery failed")
        }
        return report
    }
}
