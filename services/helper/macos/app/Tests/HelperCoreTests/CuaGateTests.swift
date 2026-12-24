import XCTest
import Darwin
@testable import HelperCore

private final class GateDaemon: @unchecked Sendable {
    private let lock = NSLock()
    private var received: [Data] = []
    var requests: [Data] { lock.lock(); defer { lock.unlock() }; return received }
    let reply: Data
    let respond: (@Sendable (Int32) throws -> Void)?
    let beforeRequest: @Sendable () throws -> Void
    init(reply: Data = Data(), beforeRequest: @escaping @Sendable () throws -> Void = {},
         respond: (@Sendable (Int32) throws -> Void)? = nil) {
        self.reply = reply; self.beforeRequest = beforeRequest; self.respond = respond
    }
    func serve(_ fd: Int32) {
        defer { close(fd) }
        do {
            try Transport.prepare(fd)
            let line = try Transport.readLine(fd, maximumBytes: 4 * 1024 * 1024) + Data([10])
            try beforeRequest()
            lock.lock(); received.append(line); lock.unlock()
            if let respond { try respond(fd) }
            else { try Transport.write(reply, to: fd, timeout: 5) }
        } catch { XCTFail("fake daemon: \(error)") }
    }
    func connect() throws -> Int32 {
        var fds: [Int32] = [-1, -1]
        guard socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0 else { throw HelperError(.internalError, "socketpair") }
        try Transport.prepare(fds[0])
        let daemonFD = fds[1]
        DispatchQueue.global().async { self.serve(daemonFD) }
        return fds[0]
    }
}

private extension WindowOwners {
    /// Process 900 with window 90 is another app, 700 with window 70 is LINA, 701 the helper; 800 cannot be verified.
    static func standIn(front: pid_t? = 900) -> Self {
        Self(identifier: { [900: "com.example.Other", 700: "system.lina.proto", 701: "app.lina-os.helper"][$0] },
             owner: { [90: 900, 70: 700, 71: 701, 80: 800][$0] }, front: { front })
    }
}

final class CuaGateTests: XCTestCase {
    private let own = CodeIdentity(valid: true, team: "HELPER")
    private func peer() -> Peer {
        var peer = Peer(uid: getuid())
        peer.pid = 123; peer.executable = "/test/proxy"
        peer.parentPID = 42; peer.parentExecutable = "/test/hermes"
        peer.identity = .init(valid: true, team: "YCK386LBJ7", identifier: "cua-driver")
        return peer
    }
    private func home() throws -> String {
        try makeSocketHome(prefix: "cg-", privateDir: true)
    }
    private func entries(_ home: String) throws -> [[String: JSONValue]] {
        try Self.readEntries(home)
    }
    private static func readEntries(_ home: String) throws -> [[String: JSONValue]] {
        let files = try FileManager.default.contentsOfDirectory(atPath: home + "/logs")
        return try files.flatMap { file in
            try Data(contentsOf: URL(fileURLWithPath: home + "/logs/" + file)).split(separator: 10).map {
                try JSONDecoder().decode([String: JSONValue].self, from: Data($0))
            }
        }
    }
    private func pair(_ gate: CuaGate, body: (Int32) throws -> Void) throws {
        let (client, server) = try makeSocketPair()
        let done = DispatchSemaphore(value: 0)
        DispatchQueue.global().async { gate.handle(server); done.signal() }
        defer {
            shutdown(client, SHUT_RDWR); close(client)
            XCTAssertEqual(done.wait(timeout: .now() + 3), .success)
        }
        try body(client)
    }
    private func readAll(_ fd: Int32) throws -> Data {
        var result = Data(), buffer = [UInt8](repeating: 0, count: 32 * 1024)
        while true {
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 5)
            let n = recv(fd, &buffer, buffer.count, 0)
            if n < 0 && (errno == EINTR || errno == EAGAIN) { continue }
            guard n >= 0 else { throw HelperError(.internalError, "test read failed") }
            if n == 0 { return result }
            result.append(contentsOf: buffer.prefix(n))
        }
    }

    private func exchange(_ gate: CuaGate, _ request: [String: JSONValue]) throws -> [String: JSONValue] {
        var response: [String: JSONValue] = [:]
        try pair(gate) { fd in
            try Transport.write(WireJSON.encode(request), to: fd)
            response = try JSONDecoder().decode([String: JSONValue].self, from: readAll(fd))
        }
        return response
    }

    func testLeaseBlocksEveryInputAndAuditsRefusalButAllowsReads() throws {
        let home = try home(), peer = peer()
        let lease = CuaInputLease(now: { 0 })
        _ = try lease.grant(holder: "lina-owner")
        let daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), lease: lease,
                           own: own, inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        let inputs = "click double_click right_click drag scroll move_cursor type_text type_text_chars press_key hotkey set_value invoke_menu launch_app bring_to_front kill_app run_steps run_script set_window_frame clipboard_write browser_click browser_type browser_navigate browser_pointer browser_select browser_set_input_files browser_dialog browser_download page replay_trajectory".split(separator: " ")
        let args: JSONValue = .object(["session": .string("lina-other"), "text": .string("secret")])
        for name in inputs {
            let result = try exchange(gate, ["method": .string("call"), "name": .string(String(name)), "args": args])
            XCTAssertEqual(result, ["ok": .bool(false), "error": .string("lina-owner is using this Mac (300s left)"), "exit_code": .number(75)], String(name))
        }
        XCTAssertTrue(daemon.requests.isEmpty)
        let records = try entries(home)
        XCTAssertEqual(records.count, inputs.count)
        for (record, name) in zip(records, inputs) {
            XCTAssertEqual(record["action"], .string("cua.call:" + name))
            XCTAssertEqual(record["ok"], .bool(false))
            XCTAssertEqual(record["error"], .string("lease held by lina-owner"))
            XCTAssertEqual(record["args"], .object(AuditLog.redact(args.object!)))
        }
        // Unknown/new tools and all non-call methods remain open under operate.
        for request: [String: JSONValue] in [
            ["method": .string("call"), "name": .string("get_window_state"), "args": args],
            ["method": .string("call"), "name": .string("clipboard_read")],
            ["method": .string("call"), "name": .string("future_tool")],
            ["method": .string("list"), "name": .string("click")],
            ["method": .string("session_begin")]] {
            XCTAssertEqual(try exchange(gate, request)["ok"], .bool(true))
        }
        XCTAssertEqual(daemon.requests.count, 5)
    }

    func testNoLeaseOwnLeaseExpiryAndInputDoesNotExtend() throws {
        let home = try home(), peer = peer(), clock = Locked<TimeInterval>(0)
        let lease = CuaInputLease(now: { clock.withLock { $0 } })
        let daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), lease: lease, windows: .standIn(),
                           own: own, inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        let anonymous: [String: JSONValue] = ["method": .string("call"), "name": .string("click")]
        XCTAssertEqual(try exchange(gate, anonymous)["ok"], .bool(true))
        _ = try lease.grant(holder: "lina-owner", ttl: 10)
        XCTAssertEqual(try exchange(gate, anonymous)["exit_code"], .number(75))
        // A top-level session_id is not the lease identity.
        XCTAssertEqual(try exchange(gate, anonymous.merging(["session_id": .string("lina-owner")]) { _, v in v })["exit_code"], .number(75))
        clock.withLock { $0 = 9 }
        var ownRequest = anonymous
        ownRequest["args"] = .object(["session": .string("lina-owner")])
        XCTAssertEqual(try exchange(gate, ownRequest)["ok"], .bool(true))
        XCTAssertEqual(lease.status().object?["expires_in_s"], .number(1))
        clock.withLock { $0 = 10 }
        var other = anonymous
        other["args"] = .object(["session": .string("lina-other")])
        XCTAssertEqual(try exchange(gate, other)["ok"], .bool(true))
        XCTAssertEqual(lease.status(), .null)
        XCTAssertEqual(daemon.requests.count, 3)
    }

    func testIdentityFallbackIsPerProxyPIDAndExpiresAfterTenMinutes() throws {
        let home = try home(), clock = Locked<TimeInterval>(0), currentPeer = Locked(peer())
        let lease = CuaInputLease(now: { clock.withLock { $0 } })
        let daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), lease: lease, windows: .standIn(),
                           own: own, now: { clock.withLock { $0 } }, inspect: { _ in currentPeer.withLock { $0 } },
                           connect: { _ in try daemon.connect() })
        let input: [String: JSONValue] = ["method": .string("call"), "name": .string("bring_to_front")]
        let read: [String: JSONValue] = ["method": .string("call"), "name": .string("list_apps"),
                                        "args": .object(["session": .string("lina-owner")])]
        XCTAssertEqual(try exchange(gate, read)["ok"], .bool(true))
        clock.withLock { $0 = 500 }
        _ = try lease.grant(holder: "lina-owner")
        XCTAssertEqual(try exchange(gate, input)["ok"], .bool(true))
        for session: JSONValue in [.string(""), .null, .number(1)] {
            XCTAssertEqual(try exchange(gate, input.merging(["args": .object(["session": session])]) { _, v in v })["ok"], .bool(true))
        }
        // Same parent executable and PID, different proxy PID: no shared identity.
        currentPeer.withLock { $0.pid = 124 }
        XCTAssertEqual(try exchange(gate, input)["exit_code"], .number(75))
        currentPeer.withLock { $0.pid = nil }
        XCTAssertEqual(try exchange(gate, read)["ok"], .bool(true))
        XCTAssertEqual(try exchange(gate, input)["exit_code"], .number(75))
        currentPeer.withLock { $0.pid = 123 }
        clock.withLock { $0 = 599.9 }
        XCTAssertEqual(try exchange(gate, input)["ok"], .bool(true))
        // Falling back never refreshes the last explicit session's timestamp.
        clock.withLock { $0 = 600.1 }
        XCTAssertEqual(try exchange(gate, input)["exit_code"], .number(75))
        XCTAssertEqual(try exchange(gate, read)["ok"], .bool(true))
        XCTAssertEqual(try exchange(gate, input)["ok"], .bool(true))
        var other = input
        other["args"] = .object(["session": .string("lina-other")])
        XCTAssertEqual(try exchange(gate, other)["exit_code"], .number(75))
        // The last explicit identity wins, even when that request was refused.
        XCTAssertEqual(try exchange(gate, input)["exit_code"], .number(75))
    }

    func testElementIndexDroppedOnlyWhenTokenPresent() throws {
        let both = try JSONDecoder().decode([String: JSONValue].self, from: Data(
            #"{"method":"call","name":"click","args":{"pid":1,"element_index":3,"element_token":"t3"},"session_id":"s"}"#.utf8))
        let adapted = try XCTUnwrap(CuaGate.adaptForDriver(both))
        XCTAssertEqual(adapted["args"]?.object?["element_index"], nil)
        XCTAssertEqual(adapted["args"]?.object?["element_token"], .string("t3"))
        XCTAssertEqual(adapted["session_id"], .string("s"))
        let indexOnly = try JSONDecoder().decode([String: JSONValue].self, from: Data(
            #"{"method":"call","name":"click","args":{"element_index":3}}"#.utf8))
        XCTAssertNil(CuaGate.adaptForDriver(indexOnly))
        let notCall = try JSONDecoder().decode([String: JSONValue].self, from: Data(
            #"{"method":"list","args":{"element_index":3,"element_token":"t"}}"#.utf8))
        XCTAssertNil(CuaGate.adaptForDriver(notCall))
        let gws = try JSONDecoder().decode([String: JSONValue].self, from: Data(
            #"{"method":"call","name":"get_window_state","args":{"pid":1,"window_id":2}}"#.utf8))
        XCTAssertEqual(CuaGate.adaptForDriver(gws)?["args"]?.object?["tree_format"], .string("both"))
        let gwsExplicit = try JSONDecoder().decode([String: JSONValue].self, from: Data(
            #"{"method":"call","name":"get_window_state","args":{"tree_format":"markdown"}}"#.utf8))
        XCTAssertNil(CuaGate.adaptForDriver(gwsExplicit))
    }

    func testAuthorizationMatrix() {
        let upstream = CodeIdentity(valid: true, team: "YCK386LBJ7", identifier: "cua-driver")
        let adhoc = CodeIdentity(valid: true, team: nil)
        for dev in [false, true] {
            XCTAssertTrue(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: own, peer: upstream, development: dev))
            XCTAssertTrue(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: own, peer: own, development: dev))
            for denied in [adhoc, .init(valid: false, team: "HELPER"),
                           .init(valid: true, team: "OTHER", identifier: "cua-driver"),
                           .init(valid: true, team: "YCK386LBJ7", identifier: "other")] {
                XCTAssertFalse(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: own, peer: denied, development: dev))
            }
            for uid: uid_t in [0, 502] {
                XCTAssertFalse(PeerAuthorization.allowsCua(uid: uid, helperUID: 501, own: own, peer: upstream, development: dev))
            }
        }
        XCTAssertFalse(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: adhoc, peer: adhoc, development: false))
        XCTAssertTrue(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: adhoc, peer: adhoc, development: true))
        XCTAssertFalse(PeerAuthorization.allowsCua(uid: 501, helperUID: 501, own: .init(valid: false, team: nil), peer: upstream, development: true))
    }

    func testFiveMegabyteReplyByteExactAndAuditBeforeDaemon() throws {
        let home = try home(), peer = peer()
        let reply = Data("{\"png\":\"".utf8) + Data(repeating: 65, count: 5 * 1024 * 1024) + Data("\"}\n".utf8)
        let daemon = GateDaemon(reply: reply, beforeRequest: {
            XCTAssertEqual(try Self.readEntries(home).count, 1, "audit must precede forwarding")
        })
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), windows: .standIn(), own: own,
                           inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        let request = Data(#"{ "method":"call", "name":"type_text", "args":{"text":"private typed text","x":23},"session_id":"s-1" }"#.utf8) + Data([10])
        try pair(gate) { fd in
            try Transport.write(request.prefix(7), to: fd)
            try Transport.write(request.dropFirst(7), to: fd)
            XCTAssertEqual(try readAll(fd), reply)
        }
        XCTAssertEqual(daemon.requests, [request])
        let records = try entries(home), entry = try XCTUnwrap(records.first)
        XCTAssertEqual(records.count, 1)
        XCTAssertNotNil(UUID(uuidString: try XCTUnwrap(entry["id"]?.string)))
        XCTAssertNotNil(entry["t"]?.string)
        XCTAssertEqual(entry["action"], .string("cua.call:type_text"))
        XCTAssertEqual(entry["ok"], .bool(true))
        XCTAssertNil(entry["error"])
        XCTAssertEqual(entry["session_id"], .string("s-1"))
        XCTAssertEqual(entry["args"], .object(AuditLog.redact(["text": .string("private typed text"), "x": .number(23)])))
        XCTAssertEqual(entry["peer"], .object(["uid": .number(Double(getuid())), "pid": .number(123),
            "exe": .string("/test/proxy"), "team": .string("YCK386LBJ7"),
            "parent_pid": .number(42), "parent_exe": .string("/test/hermes")]))
        XCTAssertFalse(String(decoding: try JSONEncoder().encode(records), as: UTF8.self).contains("private typed text"))
    }

    func testPipelinedLinesEachHaveAuditAndFreshDaemonConnection() throws {
        let home = try home(), peer = peer(), reply = Data("{\"ok\":true}\n".utf8)
        let daemon = GateDaemon(reply: reply)
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), windows: .standIn(), own: own,
                           inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        let requests = [#"{"method":"list"}"#, #"{"method":"metadata"}"#,
                        #"{"method":"session_begin","session_id":"abc"}"#,
                        #"{"method":"call","name":"click","args":{"x":10}}"#,
                        #"{"method":"future_opaque","anything":[1,2]}"#, #"{"method":"session_end"}"#]
            .map { Data(($0 + "\n").utf8) }
        try pair(gate) { fd in
            try Transport.write(requests.reduce(Data(), +), to: fd)
            XCTAssertEqual(try readAll(fd), requests.reduce(Data()) { result, _ in result + reply })
        }
        XCTAssertEqual(daemon.requests, requests)
        let records = try entries(home)
        XCTAssertEqual(records.map { $0["action"]?.string }, ["cua.list", "cua.metadata", "cua.session_begin", "cua.call:click", "cua.future_opaque", "cua.session_end"])
        XCTAssertEqual(Set(records.compactMap { $0["id"]?.string }).count, requests.count)
        XCTAssertTrue(records.allSatisfy { $0["ok"] == .bool(true) })
    }

    func testRefusedPeerNeverConnectsAndIsAuditedWithoutReading() throws {
        let home = try home()
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
            inspect: { _ in Peer(uid: getuid()) }, connect: { _ in XCTFail("refused peer connected"); return -1 })
        try pair(gate) { fd in
            let response = try JSONDecoder().decode([String: JSONValue].self, from: Transport.readLine(fd))
            XCTAssertEqual(response, ["ok": .bool(false), "error": .string("peer identity refused")])
        }
        let records = try entries(home)
        XCTAssertEqual(records.count, 1)
        XCTAssertEqual(records.first?["ok"], .bool(false))
        XCTAssertEqual(records.first?["error"], .string("peer identity refused"))
    }

    func testAuditFailureBlocksForwarding() throws {
        let home = try home(), peer = peer()
        let audit = try AuditLog(directory: home + "/logs")
        try FileManager.default.removeItem(atPath: home + "/logs")
        let gate = CuaGate(home: home, audit: audit, windows: .standIn(), own: own, inspect: { _ in peer },
                           connect: { _ in XCTFail("unaudited request connected"); return -1 })
        try pair(gate) { fd in
            try Transport.write(Data("{\"method\":\"call\",\"name\":\"click\"}\n".utf8), to: fd)
            let response = try JSONDecoder().decode([String: JSONValue].self, from: Transport.readLine(fd))
            XCTAssertEqual(response, ["ok": .bool(false), "error": .string("audit unavailable")])
        }
    }

    func testInvalidAndOversizedLinesAreAuditedAndNeverForwarded() throws {
        for data in [Data("[]\n".utf8), Data("null\n".utf8), Data("no json\n".utf8), Data([0xff, 10]),
                     Data(repeating: 65, count: 4 * 1024 * 1024)] {
            let home = try home(), peer = peer()
            let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                inspect: { _ in peer }, connect: { _ in XCTFail("invalid request connected"); return -1 })
            try pair(gate) { fd in
                try Transport.write(data, to: fd)
                let response = try JSONDecoder().decode([String: JSONValue].self, from: Transport.readLine(fd))
                XCTAssertEqual(response["ok"], .bool(false))
            }
            XCTAssertEqual(try entries(home).count, 1)
            XCTAssertEqual(try entries(home).first?["ok"], .bool(false))
        }
    }

    func testRequestReadTimeoutIsAudited() throws {
        let home = try home(), peer = peer()
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                           readTimeout: 0.05, inspect: { _ in peer })
        try pair(gate) { fd in
            try Transport.write(Data("{".utf8), to: fd)
            let response = try JSONDecoder().decode([String: JSONValue].self, from: Transport.readLine(fd))
            XCTAssertEqual(response["error"], .string("request timeout"))
        }
        XCTAssertEqual(try entries(home).count, 1)
    }

    func testClosedClientCancelsDaemonAndDoesNotForwardPendingLines() throws {
        let home = try home(), peer = peer()
        let received = DispatchSemaphore(value: 0), closed = DispatchSemaphore(value: 0)
        let daemon = GateDaemon(respond: { fd in
            received.signal()
            defer { closed.signal() }
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 2)
            var byte: UInt8 = 0
            XCTAssertEqual(recv(fd, &byte, 1, 0), 0)
        })
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                           inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        try pair(gate) { fd in
            try Transport.write(Data("{\"method\":\"list\"}\n{\"method\":\"metadata\"}\n".utf8), to: fd)
            XCTAssertEqual(received.wait(timeout: .now() + 2), .success)
            shutdown(fd, SHUT_RDWR)
            XCTAssertEqual(closed.wait(timeout: .now() + 2), .success)
        }
        XCTAssertEqual(daemon.requests.count, 1)
        XCTAssertEqual(try entries(home).count, 1)
    }

    func testStopCancelsActiveDaemonAndWaitsForWorker() throws {
        let home = try home(), peer = peer()
        let received = DispatchSemaphore(value: 0), closed = DispatchSemaphore(value: 0)
        let daemon = GateDaemon(respond: { fd in
            received.signal()
            defer { closed.signal() }
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 2)
            var byte: UInt8 = 0
            XCTAssertEqual(recv(fd, &byte, 1, 0), 0)
        })
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                           inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        try pair(gate) { fd in
            try Transport.write(Data("{\"method\":\"list\"}\n".utf8), to: fd)
            XCTAssertEqual(received.wait(timeout: .now() + 2), .success)
            gate.stop()
            XCTAssertEqual(closed.wait(timeout: .now() + 2), .success)
            XCTAssertEqual(try readAll(fd), Data())
        }
        XCTAssertEqual(try entries(home).count, 1)
    }

    func testRelayTimeoutUsesInactivityAndStreamsBeforeEOF() throws {
        let home = try home(), peer = peer()
        let daemon = GateDaemon(respond: { fd in
            for _ in 0..<5 {
                try Transport.write(Data("chunk".utf8), to: fd)
                Thread.sleep(forTimeInterval: 0.1)
            }
        })
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                           relayTimeout: 0.3, inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        try pair(gate) { fd in
            try Transport.write(Data("{\"method\":\"list\"}\n".utf8), to: fd)
            // The first chunk must be delivered while the daemon is still open.
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 0.3)
            XCTAssertEqual(try readAll(fd), Data(String(repeating: "chunk", count: 5).utf8))
        }
        XCTAssertEqual(try entries(home).count, 1)
    }

    func testIdleDaemonTimeoutClosesBothSidesWithoutSecondAudit() throws {
        let home = try home(), peer = peer(), closed = DispatchSemaphore(value: 0)
        let daemon = GateDaemon(respond: { fd in
            defer { closed.signal() }
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 2)
            var byte: UInt8 = 0
            XCTAssertEqual(recv(fd, &byte, 1, 0), 0)
        })
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own,
                           relayTimeout: 0.05, inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        try pair(gate) { fd in
            try Transport.write(Data("{\"method\":\"list\"}\n".utf8), to: fd)
            XCTAssertEqual(try readAll(fd), Data())
            XCTAssertEqual(closed.wait(timeout: .now() + 2), .success)
        }
        XCTAssertEqual(try entries(home).count, 1)
    }

    func testUnsafeSocketPathsArePreserved() throws {
        let home = try home()
        try PrivateFiles.directory(home + "/run")
        let path = home + "/run/cua.sock"
        let data = Data("must survive".utf8)
        try data.write(to: URL(fileURLWithPath: path))
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"))
        XCTAssertThrowsError(try gate.start())
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: path)), data)
        try FileManager.default.moveItem(atPath: path, toPath: home + "/target")
        XCTAssertEqual(symlink(home + "/target", path), 0)
        XCTAssertThrowsError(try gate.start())
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: path), home + "/target")
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: home + "/target")), data)
    }

    func testBusyRefusalAndLiveListenerLock() throws {
        let home = try home(), peer = peer()
        try PrivateFiles.directory(home + "/run")
        try requireUnixBind(in: home)
        let inspected = DispatchSemaphore(value: 0)
        let audit = try AuditLog(directory: home + "/logs")
        let gate = CuaGate(home: home, audit: audit, own: own, capacity: 1, inspect: { _ in
            inspected.signal(); return peer
        })
        try gate.start(); defer { gate.stop() }
        let other = CuaGate(home: home, audit: audit)
        XCTAssertThrowsError(try other.start())
        let first = try Transport.connect(path: home + "/run/cua.sock")
        defer { close(first) }
        XCTAssertEqual(inspected.wait(timeout: .now() + 2), .success)
        let second = try Transport.connect(path: home + "/run/cua.sock")
        defer { close(second) }
        let response = try JSONDecoder().decode([String: JSONValue].self, from: Transport.readLine(second))
        XCTAssertEqual(response, ["ok": .bool(false), "error": .string("busy")])
        XCTAssertEqual(try entries(home).first?["error"], .string("busy"))
        gate.stop()
        XCTAssertFalse(FileManager.default.fileExists(atPath: home + "/run/cua.sock"))
        try other.start(); other.stop()
    }

    func testNamedDaemonRoundTripAndGateSocketLifecycle() throws {
        let home = try home(), peer = peer()
        try PrivateFiles.directory(home + "/run")
        let listener = try bindUnixListener(at: home + "/run/cua-daemon.sock")
        defer { close(listener) }
        let daemon = GateDaemon(reply: Data("{ \"exact\" : true }\n".utf8))
        let done = DispatchSemaphore(value: 0)
        DispatchQueue.global().async {
            defer { done.signal() }
            do {
                try Transport.wait(listener, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 5)
                let fd = accept(listener, nil, nil)
                XCTAssertGreaterThanOrEqual(fd, 0)
                if fd >= 0 { daemon.serve(fd) }
            } catch { XCTFail("accept: \(error)") }
        }
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), own: own, inspect: { _ in peer })
        XCTAssertFalse(FileManager.default.fileExists(atPath: home + "/run/cua.sock"))
        try gate.start()
        defer { gate.stop() }
        for (path, mode) in [(home + "/run", 0o700), (home + "/run/cua.sock", 0o600)] {
            XCTAssertEqual(try posixMode(of: path), mode)
        }
        let client = try Transport.connect(path: home + "/run/cua.sock")
        defer { close(client) }
        let request = Data("{\"method\":\"list\"}\n".utf8)
        try Transport.write(request, to: client)
        XCTAssertEqual(try readAll(client), daemon.reply)
        XCTAssertEqual(done.wait(timeout: .now() + 3), .success)
        XCTAssertEqual(daemon.requests, [request])
        gate.stop()
        XCTAssertFalse(FileManager.default.fileExists(atPath: home + "/run/cua.sock"))
        try gate.start() // Cancellation must not unlink a replacement listener.
        XCTAssertTrue(FileManager.default.fileExists(atPath: home + "/run/cua.sock"))
    }

    // MARK: LINA's own windows

    private static let ownWindow = "hands.excluded_app: this window belongs to LINA; only the owner can act in it"
    private static let unknownTarget = "hands.excluded_app: the target window could not be determined"
    private static let freeCode = "hands.excluded_app: this tool can reach any window and is not allowed"
    private static let foreground = "hands.excluded_app: the pointer can hit any window in the foreground; leave delivery_mode out or use background, without foreground_fallback"
    private static let drag = "hands.excluded_app: drag is not available, because its end point cannot be checked"
    private static let browserDrag = "hands.excluded_app: a drag in a web page works only with input_route \"dom_event\" and refs, as a single call"
    private static let desktopKeys = "hands.excluded_app: keys and text for the whole desktop can reach any app; leave scope out and name a pid or window_id"
    private static let auditErrors = [desktopKeys: "hands.excluded_app: desktop keys", drag: "hands.excluded_app: drag", browserDrag: "hands.excluded_app: browser drag", ownWindow: "hands.excluded_app", unknownTarget: "hands.excluded_app: unresolved",
                                      freeCode: "hands.excluded_app: free code", foreground: "hands.excluded_app: foreground pointer"]

    /// Sends one line through a gate of its own and returns the reply, what the daemon received, and the log.
    private func ask(_ line: String, front: pid_t? = 900, lease: CuaInputLease = CuaInputLease()) throws
        -> (reply: [String: JSONValue], received: [String], log: [[String: JSONValue]]) {
        let home = try home(), peer = peer(), daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), lease: lease, windows: .standIn(front: front),
                           own: own, inspect: { _ in peer }, connect: { _ in try daemon.connect() })
        var reply: [String: JSONValue] = [:]
        try pair(gate) { fd in
            try Transport.write(Data((line + "\n").utf8), to: fd)
            reply = try JSONDecoder().decode([String: JSONValue].self, from: readAll(fd))
        }
        return (reply, daemon.requests.map { String(decoding: $0.dropLast(), as: UTF8.self) }, try entries(home))
    }

    private func assertNoContent(_ log: [[String: JSONValue]], _ line: String, file: StaticString, at: UInt) throws {
        let text = String(decoding: try JSONEncoder().encode(log), as: UTF8.self)
        let hash = try XCTUnwrap(AuditLog.redact(["text": .string("secret")])["text_sha256"]?.string)
        for content in ["secret", hash, "Approval"] { XCTAssertFalse(text.contains(content), "\(content) in the log of \(line)", file: file, line: at) }
    }

    private func assertRefused(_ line: String, _ error: String, front: pid_t? = 900, file: StaticString = #filePath, at: UInt = #line) throws {
        let result = try ask(line, front: front)
        XCTAssertEqual(result.received, [], line, file: file, line: at)
        XCTAssertEqual(result.reply, ["ok": .bool(false), "error": .string(error), "exit_code": .number(77)], line, file: file, line: at)
        XCTAssertEqual(result.log.count, 1, line, file: file, line: at)
        XCTAssertEqual(result.log.first?["ok"], .bool(false), line, file: file, line: at)
        XCTAssertEqual(result.log.first?["error"]?.string, Self.auditErrors[error], line, file: file, line: at)
        try assertNoContent(result.log, line, file: file, at: at)
    }

    private func assertForwarded(_ line: String, front: pid_t? = 900, file: StaticString = #filePath, at: UInt = #line) throws {
        let result = try ask(line, front: front)
        XCTAssertEqual(result.received, [line], file: file, line: at)
        XCTAssertEqual(result.reply["ok"], .bool(true), line, file: file, line: at)
        XCTAssertEqual(result.log.count, 1, line, file: file, line: at)
    }

    private func call(_ name: String, _ args: String) -> String { #"{"method":"call","name":"\#(name)","args":\#(args)}"# }

    func testInputAimedAtLinaWindowIsRefusedAndLogged() throws {
        for name in CuaGate.inputTools.subtracting(["clipboard_write", "launch_app"]).sorted() {
            let error = ["run_script", "replay_trajectory"].contains(name) ? Self.freeCode : name == "drag" ? Self.drag : Self.ownWindow
            try assertRefused(call(name, #"{"pid":700,"text":"secret","action":"insert_text","steps":[{"type_text":{"text":"secret"}}]}"#), error)
        }
        let entry = try XCTUnwrap(ask(call("type_text", #"{"pid":700,"window_id":70,"text":"secret","window":"Approval"}"#)).log.first)
        XCTAssertEqual(entry["action"], .string("cua.call:type_text"))
        XCTAssertEqual(entry["args"], .object(["pid": .number(700), "window_id": .number(70)]))
    }

    func testEveryNamedTargetIsChecked() throws {
        for args in [#"{"window_id":70}"#, #"{"pid":701}"#, #"{"pid":"700"}"#, #"{"pid":900,"window_id":70}"#, #"{"pid":700,"window_id":90}"#,
                     #"{"pid":900,"target":{"kind":"window","pid":700,"window_id":90}}"#,
                     #"{"target":{"kind":"window","pid":900,"window_id":70}}"#, #"{"pid":900,"more":[{"deep":{"pid":700}}]}"#] {
            try assertRefused(call("click", args), Self.ownWindow)
        }
        try assertRefused(call("browser_prepare", #"{"target":{"kind":"window","pid":700,"window_id":90}}"#), Self.ownWindow)
        for args in [#"{"pid":1}"#, #"{"window_id":1}"#, #"{"window_id":80}"#, #"{"pid":0}"#, #"{"pid":4294967996}"#, #"{"pid":" 900"}"#, #"{"pid":true}"#,
                     // The token brings the pid of its own window, which only the driver knows.
                     #"{"element_token":"s00000001:1"}"#, #"{"window_id":90,"element_token":"s00000001:1"}"#] {
            try assertRefused(call("click", args), Self.unknownTarget)
        }
        for args in [#"{"app":"LINA"}"#, #"{"pid":900,"bundle_id":"system.lina.proto"}"#, #"{"title":"Approval"}"#] {
            try assertRefused(call("kill_app", args), Self.unknownTarget)
        }
        for args in [#"{"pid":900,"window_id":90}"#, #"{"pid":"900"}"#, #"{"pid":900,"element_token":"s00000001:1"}"#,
                     #"{"target":{"kind":"window","pid":900,"window_id":90}}"#] {
            try assertForwarded(call("click", args), front: 700)
        }
    }

    func testInputWithoutATargetGoesByTheWindowInFront() throws {
        for (name, args) in [("type_text", #"{"text":"secret"}"#), ("press_key", #"{"key":"return","pid":null}"#),
                             ("hotkey", #"{"keys":["cmd","v"],"scope":"desktop"}"#), ("browser_click", #"{"target_id":"t","tab_id":"1"}"#)] {
            try assertRefused(call(name, args), Self.ownWindow, front: 700)
            try assertRefused(call(name, args), Self.unknownTarget, front: nil)
            try assertRefused(call(name, args), Self.unknownTarget, front: 800)
            // For the whole desktop, what holds the keyboard gets the keys, and that can be another app than the one in front.
            if name == "hotkey" { try assertRefused(call(name, args), Self.desktopKeys) } else { try assertForwarded(call(name, args)) }
        }
        // The key goes to the app in front, whatever pid is named beside this scope.
        try assertRefused(call("press_key", #"{"key":"return","pid":900,"scope":"desktop"}"#), Self.ownWindow, front: 700)
        // The pointer acts at a point of the screen, on whatever window is there.
        for name in ["click", "double_click", "right_click", "drag", "scroll", "move_cursor"] {
            for args in [#"{"x":1,"y":1,"scope":"desktop"}"#, #"{"x":1,"y":1,"target":{"kind":"desktop","display_id":"primary"}}"#] {
                try assertRefused(call(name, args), name == "drag" ? Self.drag : Self.unknownTarget)
            }
        }
    }

    func testEachStepIsCheckedBeforeTheFirstRuns() throws {
        let harmless = #"{"click":{"pid":900,"x":1,"y":1}}"#
        func batch(_ steps: String, _ defaults: String = "") -> String { "{\(defaults)\"steps\":[\(harmless),\(steps),\(harmless)]}" }
        for name in ["run_steps", "run_actions"] {
            for step in [#"{"tool":"type_text","args":{"pid":700,"text":"secret"}}"#, #"{"press":{"window_id":70,"key":"return"}}"#,
                         #"{"wait_for":{"name":"Approval","pid":700}}"#] {
                try assertRefused(call(name, batch(step)), Self.ownWindow)
            }
            for step in [// The driver looks these up by itself, and an app or a title wins over the pid.
                         #"{"click":{"app":"LINA","role":"button"}}"#, #"{"click":{"window":"Approval","pid":900,"x":1,"y":1}}"#,
                         #"{"wait_for":{"app":"LINA","name":"Approval"}}"#, #"{"expect":[{"window":"Approval","text":"secret"}]}"#,
                         #"{"press":{"x":1,"y":1,"scope":"desktop"}}"#, #"{"triple_click":{"x":1,"y":1,"scope":"desktop"}}"#,
                         // Not understood.
                         #"{"tool":"launch_rocket","args":{"pid":900}}"#, #"{"click":{"pid":900},"scroll":{"pid":900}}"#,
                         #"{"tool":"click","args":"secret"}"#, #""secret""#] {
                try assertRefused(call(name, batch(step)), Self.unknownTarget)
            }
        }
        for steps in [#"{"steps":[{"click":{"element_token":"s00000001:1"}}]}"#, #"{"steps":[{"click":{"role":"button","name":"Approval"}}]}"#,
                      #"{"window_id":90,"steps":[{"click":{"element_token":"s00000001:1"}}]}"#, #"{"app":"LINA","steps":[{"key":{"key":"return"}}]}"#, "{}"] {
            try assertRefused(call("run_steps", steps), Self.unknownTarget)
        }
        // A step without a target takes the one of the batch, and the window in front when there is none.
        try assertRefused(call("run_steps", #"{"steps":[{"type":{"text":"secret","scope":"desktop"}}]}"#), Self.ownWindow, front: 700)
        for steps in [batch(#"{"return":{}}"#, #""pid":900,"#), batch(#"{"click":{"role":"button","name":"Save"},"expect":{"text":"Saved"}}"#, #""pid":900,"#),
                      batch(#"{"get_window_state":{}}"#), #"{"pid":900,"steps":[{"click":{"element_token":"s00000001:1"}}],"observe":{}}"#] {
            try assertForwarded(call("run_steps", steps), front: 700)
        }
    }

    /// The driver passes on less from step to step than it seems: neither a `target`, nor the window of an `expect` beside an action.
    func testAStepIsNotAimedByAnEarlierOne() throws {
        let target = #""target":{"kind":"window","pid":900,"window_id":90}"#, token = #""element_token":"s0000abcd:12""#
        for first in ["{\"click\":{\(target),\"x\":1,\"y\":1}}",
                      #"{"type_text":{"text":"a","scope":"desktop"},"expect":{"pid":900,"window_id":90,"text":"a"}}"#,
                      #"{"wait_for":{"pid":900,"window_id":90,"text":"a"}}"#, #"{"click":{"pid":900,"window_id":90,"x":1,"y":1}}"#] {
            for step in ["{\"click\":{\(token)}}", #"{"click":{"role":"button","name":"Approval"}}"#] {
                for front: pid_t in [900, 700] {
                    try assertRefused(call("run_steps", "{\"steps\":[\(first),\(step)]}"), Self.unknownTarget, front: front)
                }
            }
        }
        let typed = call("run_steps", "{\"steps\":[{\"click\":{\(target),\"x\":1,\"y\":1}},{\"type_text\":{\"text\":\"secret\"}}]}")
        try assertRefused(typed, Self.ownWindow, front: 700)
        try assertForwarded(typed)
        // The driver takes no pid from `target` for this tool, and looks for an element in words without it.
        for (tool, args) in [("double_click", "{\(target),\(token)}"), ("click", "{\(target),\"role\":\"button\"}")] {
            try assertRefused(call("run_steps", "{\"steps\":[{\"\(tool)\":\(args)}]}"), Self.unknownTarget)
        }
        try assertRefused(call("double_click", "{\(target),\(token)}"), Self.unknownTarget)
        for line in [call("run_steps", "{\"pid\":900,\"steps\":[{\"click\":{\(token)}},{\"double_click\":{\(token)}}]}"),
                     call("run_steps", "{\"steps\":[{\"click\":{\"pid\":900,\(token)}},{\"type\":{\"pid\":900,\"text\":\"a\"}}]}"),
                     call("run_steps", "{\"steps\":[{\"click\":{\(target),\(token)}}]}"), call("click", "{\(target),\(token)}")] {
            try assertForwarded(line, front: 700)
        }
    }

    /// The point can lie outside the named window, or under another one.
    func testAPointInTheForegroundIsRefused() throws {
        let point = #""pid":900,"window_id":90,"x":1,"y":1"#, foreground = #""delivery_mode":"foreground""#
        for name in ["click", "double_click", "right_click", "scroll", "type_text", "press_key", "hotkey"] {
            try assertRefused(call(name, "{\(point),\(foreground)}"), Self.foreground)
        }
        try assertRefused(call("drag", #"{"pid":900,"window_id":90,"from_x":1,"from_y":1,"to_x":2,"to_y":2,"delivery_mode":"Foreground"}"#), Self.drag)
        try assertRefused(call("click", "{\(point),\"dispatch\":\"foreground\"}"), Self.foreground)
        for steps in ["{\"steps\":[{\"click\":{\(point),\(foreground)}}]}", "{\(foreground),\"steps\":[{\"click\":{\(point)}}]}",
                      "{\"foreground_fallback\":true,\"steps\":[{\"click\":{\(point)}}]}"] {
            try assertRefused(call("run_steps", steps), Self.foreground)
        }
        // Text and keys click the point first. A step takes the mode of its batch even beside a `dispatch` of its own.
        try assertRefused(call("type_text", "{\(point),\"dispatch\":\"FOREGROUND\"}"), Self.foreground)
        for (batch, step) in [(#""dispatch":"foreground""#, ""), (#""dispatch":"Foreground""#, #","delivery_mode":null"#), (foreground, #","dispatch":"background""#),
                              (#""delay_ms":0"#, #","dispatch":"foreground""#), (#""foreground_fallback":1"#, "")] {
            try assertRefused(call("run_steps", "{\(batch),\"steps\":[{\"type_text\":{\(point)\(step)}}]}"), Self.foreground)
        }
        let token = #""pid":900,"element_token":"s00000001:1""#
        for line in [call("click", "{\(point)}"), call("click", "{\(point),\"delivery_mode\":\"background\"}"), call("type_text", "{\(token),\(foreground)}"),
                     call("run_steps", "{\(foreground),\"foreground_fallback\":true,\"steps\":[{\"type_text\":{\(token)}},{\"type_text\":{\(point),\"delivery_mode\":\"background\"}}]}"),
                     // A point of the page, which the driver sends to the tab and not to the screen.
                     call("browser_click", "{\"target_id\":\"t\",\"tab_id\":\"1\",\"x\":1,\"y\":1,\(foreground)}")] {
            try assertForwarded(line)
        }
    }

    /// By element too: with modifier keys such a click uses the real pointer.
    func testThePointerWorksOnlyInTheBackground() throws {
        let token = #""pid":900,"element_token":"s00000001:1""#, keys = ["delivery_mode", "dispatch"]
        let refused = ["null", "1"] + ["foreground", "Foreground", "auto", "Background", ""].map { "\"\($0)\"" }
        func batch(_ step: String, _ mode: String = "", own: String = "") -> String { "{\(mode)\"steps\":[{\"key\":{\"pid\":900,\"key\":\"a\"}},{\"\(step)\":{\(token)\(own)}}]}" }
        let pointers = ["click", "double_click", "right_click", "scroll", "move_cursor"]
        for tool in pointers {
            for key in keys {
                for value in refused { try assertRefused(call(tool, "{\(token),\"\(key)\":\(value)}"), Self.foreground) }
                try assertForwarded(call(tool, "{\(token),\"\(key)\":\"background\"}"))
            }
            try assertForwarded(call(tool, "{\(token)}"))
        }
        for step in pointers + ["press", "triple_click", "hover", "mouse_move"] {
            for key in keys {
                for value in refused {
                    try assertRefused(call("run_steps", batch(step, own: ",\"\(key)\":\(value)")), Self.foreground)
                    // The step's own mode does not excuse the batch.
                    try assertRefused(call("run_steps", batch(step, "\"\(key)\":\(value),", own: #","delivery_mode":"background""#)), Self.foreground)
                }
                try assertForwarded(call("run_steps", batch(step, "\"\(key)\":\"background\",", own: ",\"\(key)\":\"background\"")))
            }
            for value in ["true", "null", "1"] { try assertRefused(call("run_actions", batch(step, "\"foreground_fallback\":\(value),")), Self.foreground) }
            try assertForwarded(call("run_actions", batch(step, #""foreground_fallback":false,"#)))
        }
    }

    func testDragIsRefusedInEveryMode() throws {
        let points = #""from_x":1,"from_y":1,"to_x":2,"to_y":2"#, window = #""pid":900,"window_id":90,"#
        for args in ["{\(window)\(points)}", "{\(window)\(points),\"delivery_mode\":\"background\"}", "{\(window)\(points),\"delivery_mode\":\"foreground\"}",
                     "{\(points),\"scope\":\"desktop\"}", "{\(points)}", #"{"pid":700,"text":"secret"}"#] {
            try assertRefused(call("drag", args), Self.drag)
            for step in ["{\"drag\":\(args)}", "{\"tool\":\"drag\",\"args\":\(args)}"] {
                try assertRefused(call("run_steps", "{\"steps\":[{\"key\":{\"pid\":900,\"key\":\"a\"}},\(step)]}"), Self.drag)
            }
        }
        let entry = try XCTUnwrap(ask(call("drag", "{\(window)\(points)}")).log.first)
        XCTAssertEqual(entry["args"], .object(["pid": .number(900), "window_id": .number(90)]))
    }

    /// The driver takes a route that is absent, null or no string as the trusted one.
    func testADragInAWebPageWorksOnlyWithPageEvents() throws {
        let tab = #""target_id":"t","tab_id":"1","session":"s","ref":"secret""#, drag = "\(tab),\"action\":\"drag\",\"destination_ref\":\"p1:2\""
        for route in [""] + [#""trusted""#, "null", "1", #"["dom_event"]"#, #""DOM_EVENT""#, #""dom_event ""#, #""future""#].map({ ",\"input_route\":\($0)" }) {
            for mode in ["", #","delivery_mode":"background""#, #","delivery_mode":"foreground""#] {
                try assertRefused(call("browser_pointer", "{\(drag)\(route)\(mode)}"), Self.browserDrag)
            }
        }
        let pageEvents = #","input_route":"dom_event""#
        try assertForwarded(call("browser_pointer", "{\(drag)\(pageEvents)}"))
        try assertRefused(call("browser_pointer", "{\(drag)\(pageEvents)}"), Self.ownWindow, front: 700)
        try assertRefused(call("browser_pointer", "{\(drag)\(pageEvents),\"pid\":700}"), Self.ownWindow)
        for action in ["hover", "right_click", "double_click", "scroll"] {
            for route in ["", #","input_route":"trusted""#] { try assertForwarded(call("browser_pointer", "{\(tab),\"action\":\"\(action)\"\(route)}")) }
        }
    }

    func testBrowserPointerIsRefusedAsAStep() throws {
        for route in ["", #","input_route":"trusted""#, #","input_route":"dom_event""#] {
            let args = "{\"target_id\":\"t\",\"tab_id\":\"1\",\"action\":\"drag\",\"ref\":\"secret\",\"destination_ref\":\"p1:2\"\(route)}"
            for step in ["{\"browser_pointer\":\(args)}", "{\"tool\":\"browser_pointer\",\"args\":\(args)}"] {
                for name in ["run_steps", "run_actions"] {
                    try assertRefused(call(name, "{\"pid\":900,\"steps\":[{\"key\":{\"key\":\"a\"}},\(step)]}"), Self.unknownTarget)
                }
            }
        }
    }

    func testFreeCodeAndRecordedInputAreRefused() throws {
        for name in ["run_script", "replay_trajectory"] { try assertRefused(call(name, #"{"pid":900,"script":"secret"}"#), Self.freeCode) }
        for action in [#""execute_javascript""#, #""enable_javascript_apple_events""#, #""future""#, "null"] {
            try assertRefused(call("page", #"{"action":\#(action),"pid":900,"window_id":90,"javascript":"secret"}"#), Self.freeCode)
        }
        try assertForwarded(call("page", #"{"action":"get_text","pid":900,"window_id":90}"#), front: 700)
    }

    func testCallsThatPutNoInputIntoAWindowPass() throws {
        for front: pid_t? in [700, nil] {
            for line in [call("clipboard_write", #"{"text":"secret"}"#), call("launch_app", #"{"bundle_id":"com.example.Other"}"#),
                         call("browser_prepare", #"{"allow_launch":true,"profile":{"mode":"isolated_new"}}"#),
                         call("get_window_state", #"{"pid":700,"window_id":70,"tree_format":"both"}"#), call("list_windows", "{}"),
                         #"{"method":"list"}"#] {
                try assertForwarded(line, front: front)
            }
        }
    }

    func testWhatTheDaemonMayReadDifferentlyIsRefused() throws {
        for line in [#"{"method":"call","name":"click","name":"type_text","args":{"pid":900,"text":"secret"}}"#,
                     call("type_text", #"{"pid":900,"text":"secret","pid":700}"#), call("type_text", #"{"pid":900,"text":"secret","p\u0069d":700}"#),
                     call("click", #"{"target":{"kind":"window","pid":900,"window_id":90,"pid" : 700}}"#),
                     call("run_steps", #"{"steps":[{"type_text":{"pid":900,"text":"secret","pid":700}}]}"#), #"{"method":"list","more":{"a":1,"a":2}}"#,
                     // The driver finds no pid here, and would take the one of the token.
                     call("run_steps", #"{"pid":900.0,"steps":[{"click":{"element_token":"s00000001:1"}}]}"#), call("click", #"{"window_id": 9e1}"#)] {
            let result = try ask(line)
            XCTAssertEqual(result.received, [], line)
            XCTAssertEqual(result.reply["ok"], .bool(false), line)
            XCTAssertNil(result.reply["exit_code"], line)
            XCTAssertEqual(result.log.map { $0["ok"] }, [.bool(false)], line)
            try assertNoContent(result.log, line, file: #filePath, at: #line)
        }
        // The same key in two objects, and text that looks like a key.
        try assertForwarded(call("run_steps", #"{"steps":[{"type":{"pid":900,"text":"\"pid\":1.5, {\\"}},{"key":{"pid":900,"key":"a"}}]}"#))
    }

    func testNoStreamThatTheGateCannotCheckIsOpened() throws {
        for line in [#"{"method":"packed_mcp_stream","args":{"text":"secret"}}"#, #"{"method":"mcp_envelope_stream","args":{"text":"secret"}}"#,
                     #"{"method":"session_begin","session_id":"s","args":{"text":"secret"}}"#, #"{"method":"session_begin","session_id":"s","args":null}"#] {
            let result = try ask(line)
            for received in result.received {
                let request = try JSONDecoder().decode([String: JSONValue].self, from: Data(received.utf8))
                XCTAssertEqual(request, ["method": .string("session_begin"), "session_id": .string("s")], line)
            }
            XCTAssertEqual(result.log.count, 1, line)
            try assertNoContent(result.log, line, file: #filePath, at: #line)
        }
        try assertForwarded(#"{"method":"session_begin","session_id":"s"}"#)
    }

    /// The daemon binds a session to its connection, so no later call may arrive on one that opened a session.
    func testASecondLineNeverReachesTheSameDaemonConnection() throws {
        let home = try home(), peer = peer(), connections = Locked<[String]>([]), closed = DispatchSemaphore(value: 0)
        let gate = CuaGate(home: home, audit: try AuditLog(directory: home + "/logs"), windows: .standIn(), own: own, inspect: { _ in peer }, connect: { _ in
            var fds: [Int32] = [-1, -1]
            guard socketpair(AF_UNIX, SOCK_STREAM, 0, &fds) == 0 else { throw HelperError(.internalError, "socketpair") }
            try Transport.prepare(fds[0])
            let daemon = fds[1]
            DispatchQueue.global().async {
                defer { close(daemon) }
                var bytes = Data(), buffer = [UInt8](repeating: 0, count: 4096), replied = false
                while true {
                    let count = recv(daemon, &buffer, buffer.count, 0)
                    guard count > 0 else { break }
                    bytes.append(contentsOf: buffer.prefix(count))
                    // The gate closes its side after this end of the reply, so the loop has then seen all it sent.
                    if !replied, bytes.contains(10) { replied = true; _ = send(daemon, "{}\n", 3, 0); shutdown(daemon, SHUT_WR) }
                }
                connections.withLock { $0.append(String(decoding: bytes, as: UTF8.self)) }
                closed.signal()
            }
            return fds[0]
        })
        let lines = [#"{"method":"trusted_session_begin","args":{}}"#, call("click", #"{"pid":900}"#)].map { $0 + "\n" }
        try pair(gate) { fd in
            try Transport.write(Data(lines.joined().utf8), to: fd)
            XCTAssertEqual(try readAll(fd), Data("{}\n{}\n".utf8))
        }
        for _ in lines { XCTAssertEqual(closed.wait(timeout: .now() + 2), .success) }
        XCTAssertEqual(connections.withLock { $0.sorted() }, lines.sorted())
    }

    func testToolsMissingFromTheLeaseCheckNowObeyIt() throws {
        let lease = CuaInputLease(now: { 0 })
        _ = try lease.grant(holder: "lina-owner")
        for (name, args) in [("run_actions", #"{"steps":[{"click":{"pid":700}}]}"#), ("browser_prepare", #"{"pid":900}"#)] {
            let result = try ask(call(name, args), lease: lease)
            XCTAssertEqual(result.received, [], name)
            XCTAssertEqual(result.reply["exit_code"], .number(75), name)
        }
    }

    func testSystemLookupVerifiesTheRunningProcess() {
        XCTAssertEqual(WindowOwners.system.identifier(getpid()), PeerAuthorization.ownIdentity().identifier)
        XCTAssertNil(WindowOwners.system.identifier(pid_t.max))
        XCTAssertNil(WindowOwners.system.owner(UInt32.max))
    }

    // MARK: Listed calls and excluded apps

    /// 500 is an ordinary app that owns window 50; 600 is LINA Helper, 601 1Password, and 602 System Settings. 603 is known
    /// as a password manager only by its bundle id and 604 only by its signature. 700 has no bundle id.
    private static let apps = AppLookup(
        bundleID: { [500: "com.example.editor", 600: "app.lina-os.helper", 601: "com.1password.1password",
                     602: "com.apple.systempreferences", 603: "com.bitwarden.desktop", 604: "com.example.renamed"][$0] },
        windowOwner: { [50: 500, 60: 600, 61: 601, 70: 700][$0] })
    private static func owners(front: pid_t?) -> WindowOwners {
        let apps = Self.apps
        return WindowOwners(identifier: { [603: "com.example.signed", 604: "com.lastpass.lastpass", 700: "tool"][$0] ?? apps.bundleID($0) },
                            owner: apps.windowOwner, front: { front })
    }
    private func json(_ data: Data) throws -> [String: JSONValue] {
        try JSONDecoder().decode([String: JSONValue].self, from: data)
    }
    /// With the helper's own list of allowed calls, which the gates of the tests above widen.
    private func listedGate(_ home: String, front: pid_t? = 500, locked: Bool = false, connect: @escaping @Sendable (String) throws -> Int32) throws -> CuaGate {
        let peer = peer()
        return try CuaGate(runtime: RuntimeDirectory(path: home + "/run"), audit: AuditLog(directory: home + "/logs"),
                           windows: Self.owners(front: front), apps: Self.apps, locked: { locked }, own: own, inspect: { _ in peer }, connect: connect)
    }

    private func assertAllRefused(_ requests: [String], _ reason: String, exitCode: JSONValue? = nil, front: pid_t? = 500, locked: Bool = false,
                                  file: StaticString = #filePath, line: UInt = #line) throws {
        let home = try home()
        let gate = try listedGate(home, front: front, locked: locked) { _ in XCTFail("refused request connected", file: file, line: line); return -1 }
        for request in requests {
            let response = try exchange(gate, json(Data(request.utf8)))
            XCTAssertEqual(response["ok"], .bool(false), request, file: file, line: line)
            XCTAssertTrue(response["error"]?.string?.contains(reason) == true, "\(request): \(response)", file: file, line: line)
            XCTAssertEqual(response["exit_code"], exitCode, request, file: file, line: line)
        }
        let records = try entries(home)
        XCTAssertEqual(records.count, requests.count, file: file, line: line)
        XCTAssertTrue(records.allSatisfy { $0["ok"] == .bool(false) && $0["error"] != nil }, file: file, line: line)
        try assertNoContent(records, "the refused calls", file: file, at: line)
    }

    func testUnlistedToolsAndMethodsNeverReachDaemon() throws {
        try assertAllRefused(["future_tool", "get_desktop_state", "kill_app", "clipboard_read", "clipboard_write", "get_browser_state", "browser_motion_policy"].map {
            call($0, #"{"pid":500}"#)
        } + [#"{"method":"call"}"#, call("clipboard_write", #"{"text":"secret"}"#)], "tool is not allowed")
        try assertAllRefused(["trusted_session_begin", "trusted_session_call", "shutdown", "future_method"].map {
            #"{"method":"\#($0)","name":"click","args":{"pid":500}}"#
        }, "method is not allowed")
    }

    func testExcludedAppsAreRefusedHoweverTheyAreNamed() throws {
        let excluded = "is excluded from screen control"
        try assertAllRefused([
            call("get_window_state", #"{"pid":600}"#), call("get_window_state", #"{"pid":601,"window_id":50}"#),
            call("verify_state", #"{"target":{"pid":500,"window_id":61}}"#), call("zoom", #"{"window_id":60}"#),
            call("launch_app", #"{"bundle_id":"COM.Apple.SystemPreferences"}"#),
        ], excluded)
        try assertAllRefused([
            call("type_text", #"{"pid":602,"text":"x"}"#), call("click", #"{"pid":603}"#), call("click", #"{"pid":604}"#),
            call("click", #"{"pid":500,"window_id":61}"#), call("click", #"{"target":{"kind":"window","pid":500,"window_id":61}}"#),
            call("browser_prepare", #"{"pid":601}"#),
            call("run_steps", #"{"steps":[{"click":{"pid":500,"x":1,"y":1}},{"type_text":{"pid":601,"text":"x"}}]}"#),
            call("run_steps", #"{"pid":500,"steps":[{"key":{"key":"a"}},{"zoom":{"window_id":61}}]}"#),
            call("run_steps", #"{"pid":500,"steps":[{"key":{"key":"a"}}],"observe":{"pid":500,"window_id":61}}"#),
        ], excluded, exitCode: .number(77))
        // Without a target, input goes to the window in front.
        try assertAllRefused([call("type_text", #"{"text":"x"}"#), call("browser_click", #"{"target_id":"t","tab_id":"1"}"#),
                              call("run_steps", #"{"steps":[{"key":{"key":"a"}}]}"#)], excluded, exitCode: .number(77), front: 601)
        try assertAllRefused([call("click", #"{"pid":600}"#)], "belongs to LINA", exitCode: .number(77))
    }

    func testTargetsThatAreMissingOrUnresolvedAreRefused() throws {
        try assertAllRefused([call("get_window_state", #"{"pid":700}"#), call("get_window_state", #"{"pid":999}"#),
                              call("zoom", #"{"window_id":70}"#), call("zoom", #"{"window_id":99}"#)], "does not resolve")
        try assertAllRefused([#"{"method":"call","name":"get_window_state"}"#, call("verify_state", #"{"pid":null}"#)], "name the target app")
        // The daemon turns "600" into 600 and wraps 2^32 + 600 to it, so neither may count as an app.
        try assertAllRefused([call("get_window_state", #"{"pid":"600"}"#), call("get_window_state", #"{"pid":4294967896}"#)], "pid")
        try assertAllRefused([call("launch_app", "{}")], "bundle_id")
        try assertAllRefused([call("click", #"{"pid":700}"#), call("click", #"{"pid":999}"#), call("click", #"{"window_id":99}"#),
                              call("click", #"{"scope":"desktop","x":1,"y":1}"#)], "could not be determined", exitCode: .number(77))
    }

    func testAllowedToolOnOrdinaryAppReachesDaemonWithTheCheckedTarget() throws {
        let home = try home(), daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = try listedGate(home) { _ in try daemon.connect() }
        let requests = [call("click", #"{"pid":500,"window_id":50,"x":1}"#), call("launch_app", #"{"bundle_id":"com.example.editor","creates_new_application_instance":true,"session":"s"}"#),
                        call("get_window_state", #"{"pid":500,"window_id":50,"tree_format":"both"}"#),
                        call("browser_click", #"{"target_id":"t","tab_id":"1"}"#), call("run_steps", #"{"pid":500,"steps":[{"key":{"key":"a"}}]}"#),
                        #"{"method":"session_begin","args":{"version":1,"surface":"cli"}}"#]
        for request in requests {
            try pair(gate) { fd in
                try Transport.write(Data((request + "\n").utf8), to: fd)
                XCTAssertEqual(try json(readAll(fd))["ok"], .bool(true), request)
            }
        }
        XCTAssertEqual(daemon.requests.map { String(decoding: $0.dropLast(), as: UTF8.self) },
                       Array(requests.dropLast()) + [#"{"method":"session_begin"}"#])
    }

    func testLaunchAppRefusesEveryFieldThatReachesTheAppUnchecked() throws {
        try assertAllRefused([#""webkit_inspector_port":9222"#, #""additional_arguments":["--inspect"]"#, #""urls":["/tmp"]"#,
                              #""name":"Editor""#, #""future_field":1"#].map { call("launch_app", "{\"bundle_id\":\"com.example.editor\",\($0)}") },
                             "launch_app takes only")
    }

    func testBrowserPrepareNamesTheBrowserItAttachesTo() throws {
        for strategy in [#"{"kind":"existing_profile"}"#, #""existing_profile""#, #"{"kind":"future"}"#] {
            try assertAllRefused([call("browser_prepare", "{\"strategy\":\(strategy)}"),
                                  call("browser_prepare", "{\"strategy\":\(strategy),\"allow_launch\":true,\"profile\":{\"mode\":\"isolated_new\"}}")],
                                 "could not be determined", exitCode: .number(77))
        }
        try assertAllRefused([call("browser_prepare", #"{"strategy":{"kind":"existing_profile"},"pid":500,"window_id":61}"#)],
                             "is excluded from screen control", exitCode: .number(77))
    }

    func testKeysReachTheDriverOnlyInTheBackground() throws {
        let key = #""pid":500,"key":"a""#
        let modes = [#""foreground""#, #""Foreground""#, #""auto""#, "null", "true"]
        var requests = [call("run_steps", "{\"foreground_fallback\":true,\"steps\":[{\"hotkey\":{\(key)}}]}")]
        for mode in modes {
            for field in ["delivery_mode", "dispatch"] {
                requests.append(call("press_key", "{\(key),\"\(field)\":\(mode)}"))
                requests.append(call("hotkey", "{\(key),\"\(field)\":\(mode)}"))
                requests.append(call("run_steps", "{\"steps\":[{\"key\":{\(key),\"\(field)\":\(mode)}}]}"))
                requests.append(call("run_steps", "{\"\(field)\":\(mode),\"steps\":[{\"return\":{\"pid\":500}}]}"))
            }
        }
        try assertAllRefused(requests, "keys can reach any app in the foreground", exitCode: .number(77))
    }

    private func assertRefusedForTheWholeDesktop(_ tool: String, _ input: String, file: StaticString = #filePath, line: UInt = #line) throws {
        var requests: [String] = []
        for desktop in [#""scope":"desktop""#, #""scope":"desktop","pid":500"#, #""scope":"desktop","delivery_mode":"background""#,
                        #""target":{"kind":"desktop","display_id":"primary"}"#] {
            let args = "{\(input),\(desktop)}"
            requests.append(call(tool, args))
            requests.append(call("run_steps", "{\"pid\":500,\"steps\":[{\"\(tool)\":\(args)}]}"))
            requests.append(call("run_steps", "{\"pid\":500,\"steps\":[{\"tool\":\"\(tool)\",\"args\":\(args)}]}"))
        }
        try assertAllRefused(requests, "for the whole desktop can reach any app", exitCode: .number(77), file: file, line: line)
    }

    func testPressKeyForTheWholeDesktopIsRefused() throws {
        try assertRefusedForTheWholeDesktop("press_key", #""key":"return""#)
    }

    func testHotkeyForTheWholeDesktopIsRefused() throws {
        try assertRefusedForTheWholeDesktop("hotkey", #""keys":["cmd","v"]"#)
    }

    func testTypeTextForTheWholeDesktopIsRefused() throws {
        try assertRefusedForTheWholeDesktop("type_text", #""text":"secret""#)
    }

    /// The calls that can carry `locked_input`, with this text put into each place it can stand.
    private func callsWithKeys(_ extra: String) -> [String] {
        var calls: [String] = []
        for (tool, input) in [("press_key", #""key":"a""#), ("type_text", #""text":"secret""#)] {
            let args = "{\"pid\":500,\"window_id\":50,\(input)\(extra)}"
            calls.append(call(tool, args))
            calls.append(call("run_steps", "{\"steps\":[{\"\(tool)\":\(args)}]}"))
            calls.append(call("run_steps", "{\"steps\":[{\"tool\":\"\(tool)\",\"args\":\(args)}]}"))
        }
        let step = #""key":{"key":"a"}"#
        calls.append(call("run_steps", "{\"pid\":500,\"steps\":[{\(step)}]\(extra)}"))
        calls.append(call("run_steps", "{\"pid\":500,\"steps\":[{\(step),\"wait_for\":{\"text\":\"a\"\(extra)}}]}"))
        calls.append(call("run_steps", "{\"pid\":500,\"steps\":[{\(step),\"expect\":[{\"text\":\"a\"\(extra)}]}]}"))
        return calls
    }

    func testTypingWhileTheMacIsLockedIsRefused() throws {
        let values = ["true", #""true""#, #""false""#, "null", "1", "0", "{}"]
        try assertAllRefused(values.flatMap { callsWithKeys(",\"locked_input\":\($0)") }, "while the Mac is locked is not allowed",
                             exitCode: .number(77))
    }

    /// The driver would not notice the lock in the calls that name no window, nor in a foreground `type_text`.
    func testKeysAndTextAreRefusedWhileTheScreenIsLocked() throws {
        let foreground = #"{"pid":500,"window_id":50,"text":"secret","delivery_mode":"foreground"}"#
        try assertAllRefused(callsWithKeys("") + [
            call("press_key", #"{"pid":500,"key":"a"}"#), call("hotkey", #"{"pid":500,"keys":["cmd","v"]}"#),
            call("type_text", #"{"pid":500,"text":"secret"}"#), call("type_text", #"{"text":"secret"}"#),
            call("type_text", foreground), call("run_steps", "{\"steps\":[{\"type_text\":\(foreground)}]}"),
        ], "while the Mac is locked is not allowed", exitCode: .number(77), locked: true)
    }

    func testTheSameKeysWithoutLockedInputReachDaemon() throws {
        let home = try home(), daemon = GateDaemon(reply: Data("{\"ok\":true}\n".utf8))
        let gate = try listedGate(home) { _ in try daemon.connect() }
        let requests = callsWithKeys("") + callsWithKeys(#","locked_input":false"#)
        for request in requests {
            try pair(gate) { fd in
                try Transport.write(Data((request + "\n").utf8), to: fd)
                XCTAssertEqual(try json(readAll(fd))["ok"], .bool(true), request)
            }
        }
        XCTAssertEqual(daemon.requests.map { String(decoding: $0.dropLast(), as: UTF8.self) }, requests)
    }

    /// The reply a client gets when the daemon sends this one in two parts and keeps the connection open.
    private func filtered(_ tool: String, _ reply: String) throws -> [String: JSONValue] {
        let home = try home(), bytes = Data((reply + "\n").utf8)
        let daemon = GateDaemon(respond: { fd in
            try Transport.write(bytes.prefix(20), to: fd)
            try Transport.write(bytes.dropFirst(20), to: fd)
            try Transport.wait(fd, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 5)
        })
        let gate = try listedGate(home) { _ in try daemon.connect() }
        var response: [String: JSONValue] = [:]
        try pair(gate) { fd in
            let args = ["run_steps": #"{"pid":500,"steps":[{"click":{"x":1,"y":1}}]}"#, "page": #"{"pid":500,"action":"get_text"}"#][tool] ?? #"{"pid":500}"#
            try Transport.write(Data((call(tool, args) + "\n").utf8), to: fd)
            response = try json(Transport.readLine(fd))
        }
        return response
    }

    func testListsLeaveOutAppsThatACallMayNotTarget() throws {
        let windows = try filtered("list_windows", #"{"ok":true,"result":{"content":[{"type":"text","text":"secret"}],"structuredContent":{"current_space_id":1,"windows":[{"window_id":50,"pid":500,"app_name":"Editor","title":"notes","is_on_screen":false,"kind":"indicator"},{"window_id":60,"pid":600,"app_name":"LINA","title":"secret"},{"window_id":70,"pid":700,"app_name":"Tool","title":"secret"}]}}}"#)
        XCTAssertEqual(windows, try json(Data(#"{"ok":true,"result":{"content":[{"type":"text","text":"Found 1 window(s).\n- Editor (pid 500) \"notes\" [window_id: 50] [off-screen] [window-sharing indicator]"}],"structuredContent":{"current_space_id":1,"windows":[{"window_id":50,"pid":500,"app_name":"Editor","title":"notes","is_on_screen":false,"kind":"indicator"}]}}}"#.utf8)))
        let listed = try filtered("list_apps", #"{"ok":true,"result":{"content":[{"type":"text","text":"secret"}],"structuredContent":{"apps":[{"pid":500,"name":"Editor","bundle_id":"com.example.editor","running":true},{"pid":601,"name":"secret","bundle_id":"com.1password.1password"},{"pid":0,"name":"secret","bundle_id":"com.apple.Passwords"},{"pid":0,"name":"Viewer","bundle_id":"com.example.viewer"}]}}}"#)
        XCTAssertEqual(listed, try json(Data(#"{"ok":true,"result":{"content":[{"type":"text","text":"Found 2 app(s): 1 running, 1 installed-not-running.\n- Editor (pid 500) [com.example.editor]"}],"structuredContent":{"apps":[{"pid":500,"name":"Editor","bundle_id":"com.example.editor","running":true},{"pid":0,"name":"Viewer","bundle_id":"com.example.viewer"}]}}}"#.utf8)))
    }

    func testActionReplyDoesNotNameNewWindowsOfExcludedApps() throws {
        let text = #"Sent, effect not verified: Clicked.\n\n🪟 Action opened new window(s): 1Password (\"secret\")."#
        // 0.84.1 sends the text of a successful action twice, the second time as "summary", and no window rows.
        let done = try filtered("click", "{\"ok\":true,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"\(text)\"}],\"structuredContent\":{\"effect\":\"unverifiable\",\"summary\":\"\(text)\"}}}")
        XCTAssertEqual(done, try json(Data(#"{"ok":true,"result":{"content":[{"type":"text","text":"Sent, effect not verified: Clicked.\n\n[The report of new windows and any text after it were left out.]"}],"structuredContent":{"effect":"unverifiable","summary":"Sent, effect not verified: Clicked.\n\n[The report of new windows and any text after it were left out.]"}}}"#.utf8)))
        let rows = #""new_windows":[{"window_id":61,"pid":601,"title":"secret"},{"window_id":50,"pid":500,"title":"notes"}],"earlier_new_windows":[{"window_id":60,"pid":600,"title":"secret"}]"#
        let failed = try filtered("click", "{\"ok\":true,\"result\":{\"isError\":true,\"content\":[{\"type\":\"text\",\"text\":\"\(text)\"}],\"structuredContent\":{\"code\":\"x\",\(rows)}}}")
        XCTAssertEqual(failed["result"]?.object?["structuredContent"],
                       .object(["code": .string("x"), "new_windows": .array([
                           .object(["window_id": .number(50), "pid": .number(500), "title": .string("notes")])])]))
        let batch = try filtered("run_steps", "{\"ok\":true,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"1. click ok: \(text)\"}],\"structuredContent\":{\"steps\":[{\"message\":\"\(text)\",\(rows)}]}}}")
        for reply in [done, failed, batch] {
            let sent = String(decoding: try WireJSON.encode(reply), as: UTF8.self)
            XCTAssertTrue(sent.contains("Clicked."), sent)
            XCTAssertFalse(sent.contains("1Password") || sent.contains("secret"), sent)
        }
    }

    /// Only the driver's own report is taken out. The sign it starts with can be in the text of any page or window.
    func testTheContentOfAPageOrWindowIsPassedOnWhole() throws {
        for (tool, reply) in [
            ("page", #"{"ok":true,"result":{"content":[{"type":"text","text":"Order 12, 🪟 Action opened new window(s): 40 EUR"}]}}"#),
            ("click", #"{"ok":true,"result":{"content":[{"type":"text","text":"Clicked \"🪟 Window cleaning\"."}]}}"#),
            ("run_steps", #"{"ok":true,"result":{"content":[{"type":"text","text":"1. click ok: Clicked.\nobservation: get_window_state ok (below)"},{"type":"text","text":"🪟 Window cleaning: 40 EUR"}],"structuredContent":{"steps":[{"message":"Clicked."}],"observation":{"state":"🪟 Action opened new window(s): 40 EUR"}}}}"#),
        ] {
            XCTAssertEqual(try filtered(tool, reply), try json(Data(reply.utf8)), tool)
        }
    }

    func testReplyThatCannotBeCheckedIsNotPassedOn() throws {
        let refused: [String: JSONValue] = ["ok": .bool(false), "error": .string("the driver's reply could not be checked; the call may have taken effect")]
        for reply in [#"["secret, and long enough for two parts"]"#, #"{"ok":true,"result":{"content":[{"type":"text","text":"secret"}]}}"#] {
            XCTAssertEqual(try filtered("list_windows", reply), refused)
        }
        // The daemon ends in the middle of its reply.
        let home = try home(), daemon = GateDaemon(reply: Data(#"{"ok":true,"result":{"content":"secret"#.utf8))
        let gate = try listedGate(home) { _ in try daemon.connect() }
        XCTAssertEqual(try exchange(gate, json(Data(call("click", #"{"pid":500}"#).utf8))), refused)
    }
}
