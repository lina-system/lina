import XCTest
import Darwin
@testable import HelperCore

/// Opt-in native acceptance tests against the built upstream binary. These never
/// run a tool that captures the screen or posts input, and sign copies only ad-hoc.
final class CuaNativeTests: XCTestCase {
    private func binary() throws -> URL {
        guard ProcessInfo.processInfo.environment["LINA_CUA_NATIVE_TESTS"] == "1" else {
            throw XCTSkip("set LINA_CUA_NATIVE_TESTS=1 after make app for native signature checks")
        }
        let root = packageRoot().deletingLastPathComponent()
        let binary = root.appendingPathComponent("build/LINA Helper.app/Contents/Helpers/cua-driver")
        XCTAssertTrue(FileManager.default.isExecutableFile(atPath: binary.path))
        return binary
    }

    private func suspended(_ binary: URL, body: (pid_t) throws -> Void) throws {
        let child = try CuaProcess.spawn(CuaLaunch(executable: binary.path, arguments: ["--version"],
            environment: ["PATH": "/usr/bin:/bin", "CUA_DRIVER_EMBEDDED": "1", "CUA_DRIVER_RS_TELEMETRY_ENABLED": "0"]))
        defer { kill(child, SIGKILL); _ = CuaProcess.reap(child, wait: true) }
        XCTAssertFalse(CuaProcess.reap(child, wait: false), "spawn must leave the child suspended")
        try body(child)
    }

    func testUpstreamGuestPassesBeforeResume() throws {
        try suspended(binary()) { child in try CuaProcess.verify(child) }
    }

    func testResignedCopyIsRejectedBeforeResume() throws {
        let original = try binary()
        let copy = original.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("cua-native-resigned-" + UUID().uuidString)
        try FileManager.default.copyItem(at: original, to: copy)
        defer { try? FileManager.default.removeItem(at: copy) }
        let signing = Process()
        signing.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        signing.arguments = ["--force", "--sign", "-", copy.path]
        try signing.run(); signing.waitUntilExit()
        XCTAssertEqual(signing.terminationStatus, 0)
        try suspended(copy) { child in XCTAssertThrowsError(try CuaProcess.verify(child)) }
    }

    func testModifiedExecutedPageIsKilledByKernel() throws {
        let original = try binary()
        let build = original.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let copy = build.appendingPathComponent("cua-native-page-" + UUID().uuidString)
        var bytes = try Data(contentsOf: original)
        func integer(_ offset: Int, _ count: Int, big: Bool = false) -> UInt64 {
            let values = Array(bytes[offset..<offset + count])
            return (big ? values : values.reversed()).reduce(0) { ($0 << 8) | UInt64($1) }
        }
        var slice = 0
        if integer(0, 4, big: true) == 0xcafebabe {
            for i in 0..<Int(integer(4, 4, big: true)) {
                let index = 8 + i * 20
                if integer(index, 4, big: true) == 0x0100000c { slice = Int(integer(index + 8, 4, big: true)); break }
            }
        }
        XCTAssertEqual(integer(slice, 4), 0xfeedfacf)
        var command = slice + 32
        var entry: Int?
        for _ in 0..<Int(integer(slice + 16, 4)) {
            if integer(command, 4) == 0x80000028 { entry = slice + Int(integer(command + 8, 8)); break }
            command += Int(integer(command + 4, 4))
        }
        bytes[try XCTUnwrap(entry)] ^= 1
        try bytes.write(to: copy)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: copy.path)
        defer { try? FileManager.default.removeItem(at: copy) }
        let pid = try CuaProcess.spawn(CuaLaunch(executable: copy.path, arguments: ["--version"], environment: ["PATH": "/usr/bin:/bin"]))
        var reaped = false
        defer { if !reaped { kill(pid, SIGKILL); _ = CuaProcess.reap(pid, wait: true) } }
        // The identity and CDHash are unchanged. The executed page's integrity is
        // enforced by the kernel at page-in, not by the suspended identity check.
        try CuaProcess.verify(pid)
        XCTAssertEqual(kill(pid, SIGCONT), 0)
        let deadline = ProcessInfo.processInfo.systemUptime + 3
        while ProcessInfo.processInfo.systemUptime < deadline {
            var status: Int32 = 0
            if waitpid(pid, &status, WNOHANG) == pid {
                reaped = true
                XCTAssertEqual(status & 0x7f, SIGKILL)
                return
            }
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTFail("kernel did not kill the modified executable page")
    }

    /// The driver's own clients open with `session_begin` and `args`, which asks for a stream of tool calls.
    /// Without the `args`, which the gate removes, they must send single calls that the gate checks one by one.
    func testDriversOwnClientsSendSingleCallsThroughTheGate() throws {
        let driver = try binary()
        let home = try makeSocketHome(prefix: "cn-", privateDir: true)
        let runtime = RuntimeDirectory(path: home + "/run")
        // The real peer check: the client is let in by the upstream signature.
        let gate = try CuaGate(runtime: runtime, audit: try AuditLog(directory: home + "/logs"),
                               own: CodeIdentity(valid: true, team: "HELPER"))
        // The helper's own launch, except that HOME is private too.
        let inPrivateHome: @Sendable (CuaLaunch) -> CuaLaunch = { launch in
            CuaLaunch(executable: launch.executable, arguments: launch.arguments,
                      environment: launch.environment.merging(["HOME": home]) { _, new in new })
        }
        let events = Locked<[String]>([]), ready = DispatchSemaphore(value: 0)
        let supervisor = try CuaDriverSupervisor(home: home, runtime: runtime, executable: driver.path, dependencies: CuaDependencies(
            policy: { parsePolicy(#"{"profile":"operate"}"#) },
            grants: { CuaGrants(accessibility: false, screenRecording: false) },
            now: { ProcessInfo.processInfo.systemUptime }, sleep: { Thread.sleep(forTimeInterval: $0) },
            spawn: { try CuaProcess.spawn(inPrivateHome($0)) }, verify: { try CuaProcess.verify($0) },
            signal: { _ = kill($0, $1) }, reap: { CuaProcess.reap($0, wait: $1) },
            socketReady: { CuaProcess.socketReady($0) }, query: { try CuaProcess.query(inPrivateHome($0)) },
            audit: { event in
                events.withLock { $0.append(event) }
                if event.hasPrefix("cua-driver ready") { ready.signal() }
            }), gate: gate)
        defer { supervisor.shutdown() }
        supervisor.startMonitoring()
        guard ready.wait(timeout: .now() + 15) == .success else {
            return XCTFail("driver not ready: \(events.withLock { $0 })")
        }

        let socket = try runtime.socket("cua.sock")
        let call = try runClient(driver, ["call", "--socket", socket, "get_screen_size", "{}"], home: home)
        XCTAssertTrue(call.contains("scale_factor"), call)
        XCTAssertEqual(try gateActions(home, "cua.call:get_screen_size"), [true])
        XCTAssertEqual(try gateActions(home, "cua.session_begin"), [true])
        // The client checks replies against its schema, so the filtered list must still fit it.
        let list = try runClient(driver, ["call", "--socket", socket, "list_windows", "{}"], home: home)
        XCTAssertTrue(list.contains("\"windows\""), list)

        let mcp = try runClient(driver, ["mcp", "--socket", socket], input: [
            #"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
            #"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            #"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_screen_size","arguments":{}}}"#,
            #"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_recording_state","arguments":{}}}"#,
        ], home: home)
        XCTAssertTrue(mcp.contains("scale_factor"), mcp)
        XCTAssertTrue(mcp.contains("tool is not allowed"), mcp)
        XCTAssertEqual(try gateActions(home, "cua.call:get_screen_size"), [true, true])
        XCTAssertEqual(try gateActions(home, "cua.call:get_recording_state"), [false])
    }

    /// Runs the driver as a client and returns its output. Input and output go through files, so a client
    /// that exits early cannot block the test or raise SIGPIPE in it.
    private func runClient(_ driver: URL, _ arguments: [String], input: [String] = [], home: String) throws -> String {
        let stdin = URL(fileURLWithPath: home + "/stdin"), stdout = URL(fileURLWithPath: home + "/stdout")
        try Data(input.map { $0 + "\n" }.joined().utf8).write(to: stdin)
        try Data().write(to: stdout)
        let process = Process()
        process.executableURL = driver
        process.arguments = arguments
        process.environment = ["HOME": home, "PATH": "/usr/bin:/bin", "TMPDIR": home, "CUA_DRIVER_EMBEDDED": "1",
                               "CUA_DRIVER_RS_HOME": home + "/client", "CUA_DRIVER_RS_UPDATE_CHECK": "false",
                               "CUA_DRIVER_RS_TELEMETRY_ENABLED": "0", "CUA_DRIVER_CLI_TELEMETRY_CHILD": "1"]
        process.standardInput = try FileHandle(forReadingFrom: stdin)
        process.standardOutput = try FileHandle(forWritingTo: stdout)
        process.standardError = FileHandle.nullDevice
        try process.run()
        let pid = process.processIdentifier
        let limit = DispatchWorkItem { _ = kill(pid, SIGKILL) }
        DispatchQueue.global().asyncAfter(deadline: .now() + 20, execute: limit)
        process.waitUntilExit()
        limit.cancel()
        return try String(contentsOf: stdout, encoding: .utf8)
    }

    /// Whether the gate let each request with this audit action through, oldest first.
    private func gateActions(_ home: String, _ action: String) throws -> [Bool] {
        var allowed: [Bool] = []
        for file in try FileManager.default.contentsOfDirectory(atPath: home + "/logs").sorted() {
            for line in try Data(contentsOf: URL(fileURLWithPath: home + "/logs/" + file)).split(separator: 10) {
                let entry = try JSONDecoder().decode([String: JSONValue].self, from: Data(line))
                if entry["action"] == .string(action) { allowed.append(entry["ok"] == .bool(true)) }
            }
        }
        return allowed
    }
}
