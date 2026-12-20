import XCTest
import Darwin
@testable import HelperCore

extension XCTestCase {
    func makeTempDir(create: Bool = true) throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        if create {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        }
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return dir
    }

    func makeSocketHome(prefix: String = "lh-", privateDir: Bool = false) throws -> String {
        let path = "/tmp/\(prefix)\(UUID().uuidString)"
        if privateDir {
            try PrivateFiles.directory(path)
        }
        addTeardownBlock { try? FileManager.default.removeItem(atPath: path) }
        return path
    }

    func bindUnixListener(at path: String, backlog: Int32 = 16, file: StaticString = #filePath, line: UInt = #line) throws -> Int32 {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw HelperError(.internalError, "cannot create test socket") }
        let bound = try Transport.withAddress(path) { Darwin.bind(fd, $0, $1) }
        let bindError = errno
        if bound != 0 {
            close(fd)
            if bindError == EPERM {
                throw XCTSkip("environment prohibits Unix listener bind (EPERM)")
            }
            throw HelperError(.internalError, "test bind failed: \(bindError)")
        }
        XCTAssertEqual(listen(fd, backlog), 0, file: file, line: line)
        try Transport.prepare(fd)
        return fd
    }

    func requireUnixBind(in directory: String) throws {
        let probePath = directory + "/probe.sock"
        let fd = try bindUnixListener(at: probePath, backlog: 1)
        close(fd)
        unlink(probePath)
    }

    func makeSocketPair(prepareBoth: Bool = true, file: StaticString = #filePath, line: UInt = #line) throws -> (Int32, Int32) {
        var fds: [Int32] = [-1, -1]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &fds), 0, file: file, line: line)
        try Transport.prepare(fds[0])
        if prepareBoth {
            try Transport.prepare(fds[1])
        }
        return (fds[0], fds[1])
    }
}

func parsePolicy(_ raw: String, owner: uid_t = 0, mode: mode_t = 0o644) -> Policy {
    Policy.parse(Data(raw.utf8), owner: owner, mode: mode)
}

func testContext(_ args: [String: JSONValue] = [:], limits: [String: JSONValue] = [:], timeout: TimeInterval = 10) -> ActionContext {
    ActionContext(args: args, limits: limits, deadline: ProcessInfo.processInfo.systemUptime + timeout)
}

func assertHelperError(_ code: ErrorCode, detail: String? = nil, file: StaticString = #filePath, line: UInt = #line, _ body: () throws -> Void) {
    XCTAssertThrowsError(try body(), file: file, line: line) { error in
        let helperError = error as? HelperError
        XCTAssertEqual(helperError?.code, code, file: file, line: line)
        if let detail {
            XCTAssertEqual(helperError?.detail, detail, file: file, line: line)
        }
    }
}

func makePeer(uid: uid_t = getuid(), valid: Bool = true, team: String? = nil, identifier: String? = nil) -> Peer {
    var peer = Peer(uid: uid)
    peer.identity = CodeIdentity(valid: valid, team: team, identifier: identifier)
    return peer
}

func posixMode(of path: String) throws -> Int? {
    let attrs = try FileManager.default.attributesOfItem(atPath: path)
    return (attrs[.posixPermissions] as? NSNumber)?.intValue
}

func packageRoot(from file: StaticString = #filePath) -> URL {
    URL(fileURLWithPath: String(describing: file))
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
}
