import XCTest
@testable import HelperCore

private final class RecordingMachineTransport: MachineReportTransport, @unchecked Sendable {
    private let sent = Locked<[MachineReport]>([])
    var reports: [MachineReport] { sent.withLock { $0 } }
    func submit(_ report: MachineReport) async throws { sent.withLock { $0.append(report) } }
}

private final class CapturingProtocol: URLProtocol {
    static let seen = Locked<[URLRequest]>([])
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Self.seen.withLock { $0.append(request) }
        let response = HTTPURLResponse(url: request.url!, statusCode: 204, httpVersion: nil, headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class MachineReportTests: XCTestCase {
    func testAPassReportsThePermissionsThePolicyNeeds() async {
        let transport = RecordingMachineTransport()
        let held: [String: JSONValue] = [
            "accessibility": .bool(true), "screen_recording": .bool(true), "full_disk_access": .bool(false),
        ]
        let onlyDisk: [String: JSONValue] = [
            "accessibility": .bool(false), "screen_recording": .bool(false), "full_disk_access": .bool(true),
        ]
        let observe = parsePolicy(#"{"profile":"observe"}"#)
        let reads = parsePolicy(#"{"actions":{"channels.read":{}}}"#)

        await MachineReportScheduler(transport: transport, policyProvider: { observe }, grants: { held }).runPass()
        await MachineReportScheduler(transport: transport, policyProvider: { reads }, grants: { held }).runPass()
        await MachineReportScheduler(transport: transport, policyProvider: { reads }, grants: { onlyDisk }).runPass()
        await MachineReportScheduler(transport: transport, policyProvider: { observe }, grants: { onlyDisk }).runPass()

        XCTAssertEqual(transport.reports.map(\.ok), [true, false, true, false])
        XCTAssertEqual(transport.reports[1].line, "Helper \(SystemActions.version), not granted: full_disk_access")
        XCTAssertEqual(
            transport.reports[3].line,
            "Helper \(SystemActions.version), not granted: accessibility, screen_recording"
        )
    }

    func testAPolicyWithOnlyScreenActionsNeedsTheirPermissions() async {
        let transport = RecordingMachineTransport()
        let none: [String: JSONValue] = [
            "accessibility": .bool(false), "screen_recording": .bool(false), "full_disk_access": .bool(false),
        ]
        let cases = [
            ("screen.next", "accessibility"), ("screen.outline", "accessibility"), ("screen.values", "accessibility"),
            ("screen.text", "screen_recording, accessibility"),
        ]
        for (action, missing) in cases {
            let policy = parsePolicy(#"{"actions":{"\#(action)":{}}}"#)
            let report = await MachineReportScheduler(
                transport: transport, policyProvider: { policy }, grants: { none }
            ).runPass()
            XCTAssertFalse(report.ok, action)
            XCTAssertEqual(report.line, "Helper \(SystemActions.version), not granted: \(missing)", action)
        }
    }

    func testTheReportGoesToThisMachinesEntryInTheRoster() async throws {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [CapturingProtocol.self]
        for (machine, segment) in [("My laptop", "My%20laptop"), ("Home/Mac", "Home%2FMac"), ("Home/", "Home%2F"),
                                   ("50%2F?#", "50%252F%3F%23")] {
            let client = HTTPMachineReportClient(
                baseURL: URL(string: "http://core.example")!, machine: machine, token: "synthetic",
                session: URLSession(configuration: configuration)
            )
            try await client.submit(MachineReport(version: "1", grants: [:], needed: []))
            let request = try XCTUnwrap(CapturingProtocol.seen.withLock { $0.last })
            XCTAssertEqual(request.httpMethod, "PUT")
            XCTAssertEqual(request.url?.absoluteString, "http://core.example/api/lina/machines/reports/\(segment)")
            XCTAssertEqual(request.value(forHTTPHeaderField: "X-Lina-Token"), "synthetic")
        }
    }
}
