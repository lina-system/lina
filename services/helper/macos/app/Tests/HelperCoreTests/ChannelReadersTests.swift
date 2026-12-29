import Darwin
import Foundation
import SQLite3
import XCTest
@testable import HelperCore

private final class RecordingTransport: ChannelIntakeTransport, @unchecked Sendable {
    private let state = Locked<(reports: [ChannelPassReport], shouldFail: Bool, failAtAttempt: Int?, attempts: Int)>(([], false, nil, 0))

    /// The answers about left-out rooms, in order. The last one repeats, and nil is no answer.
    private let answers = Locked<[Set<ChannelRoom>?]>([[]])

    var reports: [ChannelPassReport] {
        state.withLock { $0.reports }
    }

    func setLeftOut(_ rooms: [Set<ChannelRoom>?]) {
        answers.withLock { $0 = rooms }
    }

    func leftOut(of rooms: [String], channel: String) async throws -> [String] {
        let answer = answers.withLock { $0.count > 1 ? $0.removeFirst() : $0[0] }
        guard let answer else { throw ChannelIntakeError.httpStatus(503) }
        let leftOut = Set(answer.map { Data($0.room.utf8) })
        return rooms.filter { leftOut.contains(Data($0.utf8)) }
    }

    func setFail(_ value: Bool) {
        state.withLock {
            $0.shouldFail = value
            $0.failAtAttempt = nil
        }
    }

    func setFailAtAttempt(_ attempt: Int?) {
        state.withLock {
            $0.shouldFail = false
            $0.failAtAttempt = attempt
            $0.attempts = 0
        }
    }

    func submit(_ report: ChannelPassReport) async throws {
        let fail = state.withLock { current -> Bool in
            current.attempts += 1
            let shouldReject = current.shouldFail || (current.failAtAttempt == current.attempts)
            if !shouldReject {
                current.reports.append(report)
            }
            return shouldReject
        }
        if fail {
            throw ChannelIntakeError.httpStatus(503)
        }
    }
}

/// A stand-in core behind the real HTTP client. Like the core it keeps the key-like part of a left-out room's id
/// masked, so a raw id that the mask changes is not in its list, and it compares ids byte for byte.
private final class StandInCore: URLProtocol {
    struct Call {
        let method: String
        let url: String
        let body: Data
        let timeout: TimeInterval

        /// The rooms a question names.
        func rooms() throws -> [String] {
            struct Question: Decodable { let rooms: [String] }
            return try JSONDecoder().decode(Question.self, from: body).rooms
        }

        /// The messages handed in.
        func messages() throws -> [ChannelMessage] {
            try JSONDecoder().decode(ChannelPassReport.self, from: body).messages ?? []
        }
    }

    struct State {
        var leftOut: [String] = []
        var calls: [Call] = []
        /// Decides a call before the core does: a status other than 200 refuses it.
        var before: ((Call) -> Int)?
    }

    static let state = Locked(State())

    static func client(leftOut: [String], before: ((Call) -> Int)? = nil) -> HTTPChannelIntakeClient {
        state.withLock { $0 = State(leftOut: leftOut, before: before) }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [StandInCore.self]
        return HTTPChannelIntakeClient(
            baseURL: URL(string: "http://core.example.test")!, token: "synthetic", session: URLSession(configuration: configuration))
    }

    /// The messages the core was sent.
    static func sent() throws -> [ChannelMessage] {
        try calls("/intake").flatMap { try $0.messages() }
    }

    static func calls(_ path: String) -> [Call] {
        state.withLock { $0.calls.filter { $0.url.contains(path) } }
    }

    private static func masked(_ id: String) -> String {
        id.replacingOccurrences(of: "sk-[A-Za-z0-9_-]{10,}", with: "«redacted:sk-…»", options: .regularExpression)
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        let call = Call(
            method: request.httpMethod ?? "GET", url: request.url!.absoluteString, body: Self.body(of: request),
            timeout: request.timeoutInterval)
        let before = Self.state.withLock { state in
            state.calls.append(call)
            return state.before
        }
        let status = before?(call) ?? 200
        let stored = Self.state.withLock { $0.leftOut.map(Self.masked) }
        var answer: [String: Any] = [:]
        if call.url.contains("/left-out") {
            let known = Set(stored.map { Data($0.utf8) })
            answer["rooms"] = (try? call.rooms())?.filter { known.contains(Data(Self.masked($0).utf8)) } ?? []
        }
        let response = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: try! JSONSerialization.data(withJSONObject: answer))
        client?.urlProtocolDidFinishLoading(self)
    }

    /// The session hands a body over as a stream.
    private static func body(of request: URLRequest) -> Data {
        if let body = request.httpBody { return body }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var body = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 {
            body.append(contentsOf: buffer[0..<count])
        }
        return body
    }
}

final class ChannelReadersTests: XCTestCase {
    /// The mask changes this invented id, because a part of it looks like a key.
    private static let maskedChat = "iMessage;-;sk-planning-team@example.test"

    // MARK: - Invented Store Builders

    private func execSQL(_ db: OpaquePointer, _ sql: String) throws {
        var errMsg: UnsafeMutablePointer<CChar>?
        let rc = sqlite3_exec(db, sql, nil, nil, &errMsg)
        if rc != SQLITE_OK {
            let text = errMsg.map { String(cString: $0) } ?? "sqlite error \(rc)"
            sqlite3_free(errMsg)
            XCTFail("SQL failed: \(text)")
            throw ChannelReadError.storeUnreadable
        }
    }

    private func buildMessagesStore(in dir: URL, walMode: Bool = false) throws -> URL {
        let dbURL = dir.appendingPathComponent("chat.db")
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(dbURL.path, &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        if walMode {
            try execSQL(db, "PRAGMA journal_mode = WAL;")
        }
        try execSQL(db, """
            CREATE TABLE chat (
                ROWID INTEGER PRIMARY KEY,
                guid TEXT NOT NULL,
                service_name TEXT NOT NULL,
                display_name TEXT,
                account_login TEXT
            );
            CREATE TABLE handle (
                ROWID INTEGER PRIMARY KEY,
                id TEXT NOT NULL,
                service TEXT NOT NULL
            );
            CREATE TABLE message (
                ROWID INTEGER PRIMARY KEY,
                guid TEXT NOT NULL,
                text TEXT,
                attributedBody BLOB,
                handle_id INTEGER,
                is_from_me INTEGER NOT NULL DEFAULT 0,
                service TEXT,
                date INTEGER NOT NULL
            );
            CREATE TABLE chat_message_join (
                chat_id INTEGER NOT NULL,
                message_id INTEGER NOT NULL
            );
            CREATE TABLE attachment (
                ROWID INTEGER PRIMARY KEY,
                filename TEXT,
                mime_type TEXT,
                uti TEXT,
                transfer_name TEXT
            );
            CREATE TABLE message_attachment_join (
                message_id INTEGER NOT NULL,
                attachment_id INTEGER NOT NULL
            );
            """)
        // CoreData timestamp for 2026-12-14T09:00:00Z in nanoseconds
        let baseNs: Int64 = (1_797_238_800 - 978_307_200) * 1_000_000_000

        try execSQL(db, """
            INSERT INTO handle VALUES (1, '+15550101', 'iMessage');
            INSERT INTO handle VALUES (2, 'rcs-peer@example.com', 'RCS');
            INSERT INTO handle VALUES (3, '+15550103', 'SMS');
            INSERT INTO handle VALUES (4, '+15550199', 'SMS');

            INSERT INTO chat VALUES (10, 'iMessage;-;+15550101', 'iMessage', 'Sam', 'E:owner@example.com');
            INSERT INTO chat VALUES (20, 'RCS;-;rcs-peer@example.com', 'RCS', 'Pat', 'E:owner@example.com');
            INSERT INTO chat VALUES (30, 'SMS;-;+15550103', 'SMS', 'Bank', 'P:+15550000');
            INSERT INTO chat VALUES (40, 'SMS;-;+15550199', 'SMS', 'OTP Alerts', 'P:+15550000');

            INSERT INTO message VALUES (1, 'im-1', 'Dinner at 7?', NULL, 1, 0, 'iMessage', \(baseNs));
            INSERT INTO chat_message_join VALUES (10, 1);
            INSERT INTO attachment VALUES (100, '/tmp/ignored/menu.pdf', 'application/pdf', 'com.adobe.pdf', 'menu.pdf');
            INSERT INTO message_attachment_join VALUES (1, 100);

            INSERT INTO message VALUES (2, 'rcs-1', 'RCS check-in', NULL, 2, 0, 'RCS', \(baseNs + 60_000_000_000));
            INSERT INTO chat_message_join VALUES (20, 2);

            INSERT INTO message VALUES (3, 'sms-ok-1', 'Confirming appointment', NULL, 3, 0, 'SMS', \(baseNs + 120_000_000_000));
            INSERT INTO chat_message_join VALUES (30, 3);
            INSERT INTO message VALUES (4, 'sms-ok-2', 'Yes, confirmed', NULL, 3, 1, 'SMS', \(baseNs + 180_000_000_000));
            INSERT INTO chat_message_join VALUES (30, 4);

            INSERT INTO message VALUES (5, 'sms-otp-1', 'Your code is 123456', NULL, 4, 0, 'SMS', \(baseNs + 240_000_000_000));
            INSERT INTO chat_message_join VALUES (40, 5);
            """)
        if !walMode {
            sqlite3_close(db)
        } else {
            // Keep WAL uncheckpointed so `-wal` and `-shm` exist on disk during the read-only copy.
            try execSQL(db, "PRAGMA wal_autocheckpoint = 0;")
            try execSQL(db, """
                INSERT INTO message VALUES (6, 'im-wal-2', 'Message in WAL', NULL, 1, 0, 'iMessage', \(baseNs + 300_000_000_000));
                INSERT INTO chat_message_join VALUES (10, 6);
                """)
            sqlite3_close(db)
        }
        return dbURL
    }

    // MARK: - Tests

    func testMessagesReadsEveryIMessageRCSAndSMSRoomAndPreservesOriginalStore() throws {
        let dir = try makeTempDir()
        let dbURL = try buildMessagesStore(in: dir, walMode: true)
        let originalAttrs = try FileManager.default.attributesOfItem(atPath: dbURL.path)
        let originalMtime = originalAttrs[.modificationDate] as? Date
        let originalSize = originalAttrs[.size] as? NSNumber

        let config = MessagesStoreConfig(storePath: dbURL.path)
        let result = try MessagesReader.readNew(config: config, afterRowID: 0)

        // Original store file is completely untouched.
        let afterAttrs = try FileManager.default.attributesOfItem(atPath: dbURL.path)
        XCTAssertEqual(afterAttrs[.modificationDate] as? Date, originalMtime)
        XCTAssertEqual(afterAttrs[.size] as? NSNumber, originalSize)

        let ids = result.messages.map(\.id)
        // Includes iMessage (including WAL message), RCS, and SMS, also the SMS room where the owner never wrote (sms-otp-1).
        XCTAssertEqual(ids, ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1", "im-wal-2"])
        XCTAssertEqual(result.messages[0].attachments, [ChannelAttachment(name: "menu.pdf", kind: "application/pdf")])
        XCTAssertEqual(result.messages[0].account, "owner@example.com")
        XCTAssertEqual(result.messages[1].senderMail, "rcs-peer@example.com")
        XCTAssertEqual(result.messages[3].sender, "+15550000") // is_from_me -> own account
    }

    /// Adds an iMessage chat with one message to the store of [buildMessagesStore].
    private func addChat(_ guid: String, rowID: Int64, to store: URL) throws {
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(store.path, &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(db) }
        try execSQL(db, """
            INSERT INTO chat VALUES (\(rowID), '\(guid)', 'iMessage', NULL, 'E:owner@example.com');
            INSERT INTO message VALUES (\(rowID), 'im-\(rowID)', 'See you at ten.', NULL, 1, 0, 'iMessage', 0);
            INSERT INTO chat_message_join VALUES (\(rowID), \(rowID));
            """)
    }

    private func pass(
        in dir: URL, _ transport: ChannelIntakeTransport, messages: URL,
        batchBytes: Int = ChannelReaderSettings.defaultMaxBatchBytes
    ) async -> (reports: [ChannelPassReport], cursors: ChannelCursorStore) {
        let cursors = ChannelCursorStore(home: dir.appendingPathComponent("helper-home").path)
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let scheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                messages: MessagesStoreConfig(storePath: messages.path),
                maxBatchBytes: batchBytes
            ),
            cursors: cursors,
            transport: transport,
            policyProvider: { policy }
        )
        return (await scheduler.runPass(), cursors)
    }

    func testNothingOfALeftOutRoomReachesTheCore() async throws {
        let dir = try makeTempDir()
        let messages = try buildMessagesStore(in: dir)
        try addChat(Self.maskedChat, rowID: 50, to: messages)
        let core = StandInCore.client(leftOut: ["iMessage;-;+15550101", Self.maskedChat])
        _ = await pass(in: dir, core, messages: messages)
        let sent = try StandInCore.sent().map(\.room)
        XCTAssertTrue(sent.contains("RCS;-;rcs-peer@example.com"), "\(sent)")
        XCTAssertFalse(sent.contains("iMessage;-;+15550101"), "a left-out Messages room was sent")
        XCTAssertFalse(sent.contains(Self.maskedChat), "a left-out Messages room whose id the mask changes was sent")
    }

    func testLeftOutRoomsAreNeitherReadNorSent() async throws {
        let dir = try makeTempDir()
        let transport = RecordingTransport()
        let store = try buildMessagesStore(in: dir)
        let before: Set = [ChannelRoom(account: "owner@example.com", room: "iMessage;-;+15550101")]
        // A long id puts the last chat in a later batch. Exclude it after the first one.
        let last = "iMessage;-;" + String(repeating: "x", count: 700)
        try addChat(last, rowID: 6, to: store)
        let later = before.union([ChannelRoom(account: "other", room: last)])
        transport.setLeftOut([before, before, later])

        let messages = MessagesStoreConfig(storePath: store.path)
        let chats = try MessagesReader.readNew(config: messages, afterRowID: 0, leftOut: before)
        XCTAssertEqual(chats.messages.map(\.id), ["rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1", "im-6"])

        let done = await pass(in: dir, transport, messages: store, batchBytes: 1024)
        let sent = transport.reports.flatMap { $0.messages ?? [] }
        XCTAssertGreaterThan(transport.reports.count, 1)
        XCTAssertEqual(sent.map(\.id), ["rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        XCTAssertEqual(done.cursors.cursor(for: "messages"), 6)
    }

    func testAChatThatAppearsBetweenTheListAndTheReadWaitsForTheNextPass() async throws {
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        let failure = Locked<Error?>(nil)
        let core = StandInCore.client(leftOut: []) { call in
            // While the core is asked for the first time, a new chat and a later message in a known one arrive.
            guard call.method == "POST", StandInCore.calls("/left-out").count == 1 else { return 200 }
            do {
                try self.addChat("iMessage;-;new@example.test", rowID: 60, to: store)
                try self.addChat("iMessage;-;+15550101", rowID: 61, to: store)
            } catch {
                failure.withLock { $0 = error }
            }
            return 200
        }
        let first = await pass(in: dir, core, messages: store)
        XCTAssertNil(failure.withLock { $0 })
        XCTAssertEqual(try StandInCore.sent().map(\.id), ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        XCTAssertEqual(first.cursors.cursor(for: "messages"), 5)
        _ = await pass(in: dir, core, messages: store)
        XCTAssertEqual(try StandInCore.sent().suffix(2).map(\.id), ["im-60", "im-61"])
    }

    func testAMaskedRoomLeftOutAfterTheReadIsNotSent() async throws {
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        try addChat(Self.maskedChat, rowID: 50, to: store)
        let core = StandInCore.client(leftOut: []) { _ in
            if StandInCore.calls("/left-out").count == 2 {
                StandInCore.state.withLock { $0.leftOut = [Self.maskedChat] }
            }
            return 200
        }
        let done = await pass(in: dir, core, messages: store)
        XCTAssertEqual(StandInCore.calls("/left-out").count, 2)
        XCTAssertEqual(try StandInCore.sent().map(\.id), ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        XCTAssertEqual(done.cursors.cursor(for: "messages"), 50)
    }

    func testAnyAnswerOtherThan200MeansNoReadAndNoSend() async throws {
        func copies() throws -> Set<String> {
            let names = try FileManager.default.contentsOfDirectory(atPath: FileManager.default.temporaryDirectory.path)
            return Set(names.filter { $0.hasPrefix("lina-channel-copy-") })
        }
        // 405 is what a core without this question answers.
        for status in [204, 400, 405, 500] {
            // The first question comes before the read, the second before the batch.
            for refused in [1, 2] {
                let dir = try makeTempDir()
                let store = try buildMessagesStore(in: dir)
                let before = try copies()
                let held = Locked<Set<String>>([])
                let core = StandInCore.client(leftOut: []) { call in
                    guard call.url.contains("/left-out") else { return 200 }
                    if let now = try? copies() { held.withLock { $0.formUnion(now.subtracting(before)) } }
                    return StandInCore.calls("/left-out").count == refused ? status : 200
                }
                let done = await pass(in: dir, core, messages: store)
                let which = "\(status) to question \(refused)"
                XCTAssertEqual(done.reports.map(\.code), ["rooms_unknown"], which)
                XCTAssertEqual(try StandInCore.sent(), [], which)
                XCTAssertEqual(done.cursors.cursor(for: "messages"), 0, which)
                let copy = held.withLock { $0 }
                XCTAssertFalse(copy.isEmpty, which)
                XCTAssertTrue(try copies().isDisjoint(with: copy), "a copy was left behind: \(which)")
            }
        }
    }

    func testAQuestionNamesOnlyRoomsTheReadWouldTakeAndOnlyInItsBody() async throws {
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        try addChat(Self.maskedChat, rowID: 50, to: store)
        try addChat("", rowID: 70, to: store)
        // The read takes no chat of another service, so it is not named.
        try addChat("Other;-;+15550188", rowID: 80, to: store)
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(store.path, &db), SQLITE_OK)
        try execSQL(try XCTUnwrap(db), "UPDATE chat SET service_name = 'Other' WHERE ROWID = 80")
        sqlite3_close(db)
        let core = StandInCore.client(leftOut: [Self.maskedChat, "chat-70"])
        _ = await pass(in: dir, core, messages: store)
        let asked = try XCTUnwrap(StandInCore.calls("/left-out").first)
        let question = try XCTUnwrap(JSONSerialization.jsonObject(with: asked.body) as? [String: Any])
        XCTAssertEqual(question["channel"] as? String, "messages")
        XCTAssertEqual(Set(try XCTUnwrap(question["rooms"] as? [String])), [
            "iMessage;-;+15550101", "RCS;-;rcs-peer@example.com", "SMS;-;+15550103", "SMS;-;+15550199",
            Self.maskedChat, "chat-70",
        ])
        XCTAssertEqual(try StandInCore.sent().map(\.id), ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        // The question before the batch names only what was read, and nothing of a left-out room was.
        let again = String(decoding: try XCTUnwrap(StandInCore.calls("/left-out").last).body, as: UTF8.self)
        XCTAssertTrue(again.contains("+15550101"), again)
        XCTAssertFalse(again.contains("sk-planning") || again.contains("chat-70"), again)

        let refusing = StandInCore.client(leftOut: []) { $0.url.contains("/left-out") ? 500 : 200 }
        _ = await pass(in: try makeTempDir(), refusing, messages: store)
        let failed = try XCTUnwrap(StandInCore.calls("/intake").first)
        XCTAssertFalse(String(decoding: failed.body, as: UTF8.self).contains("example"))
        for call in [asked, failed] + StandInCore.calls("/left-out") {
            XCTAssertNil(URLComponents(string: call.url)?.query, call.url)
            XCTAssertTrue(call.url.hasSuffix("/channels/left-out") || call.url.hasSuffix("/channels/intake"), call.url)
        }
    }

    func testAPassWithoutNewRoomsAsksNothing() async throws {
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        let core = StandInCore.client(leftOut: [])
        _ = await pass(in: dir, core, messages: store)
        let asked = StandInCore.calls("/left-out").count
        let quiet = await pass(in: dir, core, messages: store)
        XCTAssertEqual(quiet.reports.map(\.status), ["ok"])
        XCTAssertEqual(StandInCore.calls("/left-out").count, asked)
    }

    func testALongQuestionIsSplitWithinTheLimitsOfTheCore() async throws {
        func bodies() throws -> [[String]] {
            try StandInCore.calls("/left-out").map {
                XCTAssertLessThanOrEqual($0.body.count, 64 * 1024)
                let question = try XCTUnwrap(JSONSerialization.jsonObject(with: $0.body) as? [String: Any])
                return try XCTUnwrap(question["rooms"] as? [String])
            }
        }
        let many = (0..<1001).map { "room-\($0)" }
        let core = StandInCore.client(leftOut: ["room-0", "room-1000"])
        let left = try await core.leftOut(of: many, channel: "messages")
        XCTAssertEqual(left, ["room-0", "room-1000"])
        XCTAssertEqual(try bodies().map(\.count), [500, 500, 1])
        XCTAssertEqual(try bodies().flatMap { $0 }, many)

        // JSON writes each slash as two bytes, so two of these fit a body and three do not.
        let long = (0..<3).map { String(repeating: "a/", count: 10_000) + "\($0)" }
        let other = StandInCore.client(leftOut: [long[2]])
        let found = try await other.leftOut(of: long, channel: "messages")
        XCTAssertEqual(found, [long[2]])
        XCTAssertEqual(try bodies(), [[long[0], long[1]], [long[2]]])

        // One part without an answer leaves the whole question open.
        let half = StandInCore.client(leftOut: []) { _ in StandInCore.calls("/left-out").count == 2 ? 500 : 200 }
        do {
            _ = try await half.leftOut(of: many, channel: "messages")
            XCTFail("half an answer was taken for a whole one")
        } catch {
            XCTAssertEqual(error as? ChannelIntakeError, .httpStatus(500))
        }
    }

    func testTwoSpellingsOfOneCharacterAreTwoRooms() async throws {
        // Swift holds these two ids for equal. The core and SQLite do not.
        let ids = ["iMessage;-;jos\u{e9}@example.test", "iMessage;-;jose\u{301}@example.test"]
        for out in [[0], [1], [0, 1]] {
            for question in [1, 2] {
                let dir = try makeTempDir()
                let store = try buildMessagesStore(in: dir)
                for (index, id) in ids.enumerated() { try addChat(id, rowID: 50 + Int64(index), to: store) }
                let leftOut = out.map { ids[$0] }
                let core = StandInCore.client(leftOut: question == 1 ? leftOut : []) { _ in
                    if StandInCore.calls("/left-out").count == question {
                        StandInCore.state.withLock { $0.leftOut = leftOut }
                    }
                    return 200
                }
                _ = await pass(in: dir, core, messages: store)
                let which = "\(out) left out before question \(question)"
                let kept = [0, 1].filter { !out.contains($0) }
                let sent = try StandInCore.sent().map(\.id).filter { $0.hasPrefix("im-5") }
                XCTAssertEqual(sent, kept.map { "im-\(50 + $0)" }, which)
                // The question before the batch names what was read.
                let read = try XCTUnwrap(StandInCore.calls("/left-out").last).rooms().map { Data($0.utf8) }
                XCTAssertEqual([0, 1].filter { read.contains(Data(ids[$0].utf8)) }, question == 1 ? kept : [0, 1], which)
            }
        }
    }

    func testAMessageInSeveralChatsWaitsUntilAllAreHandedIn() async throws {
        let chats = ["iMessage;-;ada@example.test", "iMessage;-;ben@example.test", "iMessage;-;cleo@example.test"]
        for refusing in ["/left-out", "/intake"] {
            let dir = try makeTempDir()
            let store = try buildMessagesStore(in: dir)
            try addChat(chats[0], rowID: 90, to: store)
            var db: OpaquePointer?
            XCTAssertEqual(sqlite3_open(store.path, &db), SQLITE_OK)
            try execSQL(try XCTUnwrap(db), """
                UPDATE message SET text = '\(String(repeating: "a", count: 700))' WHERE ROWID = 90;
                INSERT INTO chat VALUES (91, '\(chats[1])', 'iMessage', NULL, 'E:owner@example.com');
                INSERT INTO chat VALUES (92, '\(chats[2])', 'iMessage', NULL, 'E:owner@example.com');
                INSERT INTO chat_message_join VALUES (91, 90);
                INSERT INTO chat_message_join VALUES (92, 90);
                """)
            sqlite3_close(db)
            let refuses = Locked(true)
            let accepted = Locked<[String]>([])
            // Each chat's copy fills a batch of its own. The one of the last chat is refused.
            let core = StandInCore.client(leftOut: []) { call in
                let body = String(decoding: call.body, as: UTF8.self)
                if refuses.withLock({ $0 }), call.url.contains(refusing), body.contains(chats[2]), !body.contains(chats[0]) {
                    return 500
                }
                let rooms = (try? call.messages().filter { $0.id == "im-90" }.map(\.room)) ?? []
                accepted.withLock { $0 += rooms }
                return 200
            }
            for _ in 1...2 {
                let refused = await pass(in: dir, core, messages: store, batchBytes: 1024)
                XCTAssertEqual(refused.cursors.cursor(for: "messages"), 89, "the cursor passed a copy: \(refusing)")
            }
            refuses.withLock { $0 = false }
            let done = await pass(in: dir, core, messages: store, batchBytes: 1024)
            XCTAssertEqual(done.cursors.cursor(for: "messages"), 90, refusing)
            // The first two were handed in again each time, and the core knows them by room and id.
            XCTAssertEqual(accepted.withLock { $0 }, chats[0...1] + chats[0...1] + chats, refusing)
            // Then it ends.
            _ = await pass(in: dir, core, messages: store, batchBytes: 1024)
            XCTAssertEqual(accepted.withLock { $0.count }, 7, refusing)
        }
    }

    func testStartRemovesACopyLeftBehindAndNothingElse() async throws {
        let files = FileManager.default
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        func temporary(_ name: String) -> URL {
            let url = files.temporaryDirectory.appendingPathComponent(name)
            addTeardownBlock { try? FileManager.default.removeItem(at: url) }
            return url
        }
        func copies() throws -> Set<String> {
            Set(try files.contentsOfDirectory(atPath: files.temporaryDirectory.path).filter { $0.hasPrefix("lina-channel-copy-") })
        }
        let abandoned = temporary("lina-channel-copy-\(UUID().uuidString)")
        let withoutLock = temporary("lina-channel-copy-\(UUID().uuidString)")
        let link = temporary("lina-channel-copy-\(UUID().uuidString)")
        let otherName = temporary("lina-channel-copy-notes")
        let otherPrefix = temporary("another-channel-copy-\(UUID().uuidString)")
        let linked = dir.appendingPathComponent("linked")
        let before = try copies()
        let used = Locked<[URL]>([])
        let failure = Locked<Error?>(nil)
        let policy = parsePolicy("{}")
        let core = StandInCore.client(leftOut: []) { _ in
            guard StandInCore.calls("/left-out").count == 1, used.withLock({ $0.isEmpty }) else { return 200 }
            // A pass is waiting for the core. What a process that ended here leaves is the same folder without its lock held.
            do {
                let held = try copies().subtracting(before).map { files.temporaryDirectory.appendingPathComponent($0) }
                used.withLock { $0 = held }
                for place in [abandoned, otherName, otherPrefix, linked] { try files.copyItem(at: held[0], to: place) }
                try files.createSymbolicLink(at: link, withDestinationURL: linked)
                try files.createDirectory(at: withoutLock, withIntermediateDirectories: false)
                try files.copyItem(at: store, to: withoutLock.appendingPathComponent("chat.db"))
                let starting = ChannelReaderScheduler(
                    settings: ChannelReaderSettings(machine: "mac-a"),
                    cursors: ChannelCursorStore(home: dir.appendingPathComponent("second-home").path),
                    transport: RecordingTransport(), policyProvider: { policy })
                starting.start()
                starting.stop()
                for url in held where !files.fileExists(atPath: url.appendingPathComponent("chat.db").path) {
                    XCTFail("a copy in use was removed")
                }
            } catch {
                failure.withLock { $0 = error }
            }
            return 200
        }
        _ = await pass(in: dir, core, messages: store)
        XCTAssertNil(failure.withLock { $0 })
        XCTAssertEqual(used.withLock { $0.count }, 1)
        XCTAssertEqual(try StandInCore.sent().map(\.id), ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        XCTAssertFalse(files.fileExists(atPath: abandoned.path), "the copy left behind is still there")
        for (place, what) in [
            (withoutLock, "a copy without a lock"), (otherName, "another name"), (otherPrefix, "another prefix"),
            (link, "the target of a link"),
        ] {
            XCTAssertTrue(files.fileExists(atPath: place.appendingPathComponent("chat.db").path), "\(what) was removed")
        }
        XCTAssertTrue(try copies().isDisjoint(with: used.withLock { $0.map(\.lastPathComponent) }))
    }

    func testAQuestionToTheCoreHasAShortTimeLimit() async throws {
        let core = StandInCore.client(leftOut: [])
        _ = try await core.leftOut(of: ["room"], channel: "messages")
        XCTAssertEqual(StandInCore.calls("/left-out").map(\.timeout), [15])
    }

    func testNoAnswerAboutRoomsMeansNoRead() async throws {
        let dir = try makeTempDir()
        let transport = RecordingTransport()
        let store = try buildMessagesStore(in: dir)
        for answers: [Set<ChannelRoom>?] in [[nil], [[], nil]] {
            transport.setLeftOut(answers)
            let done = await pass(in: dir, transport, messages: store)
            XCTAssertEqual(done.reports.map(\.code), ["rooms_unknown"])
            XCTAssertEqual(done.cursors.cursor(for: "messages"), 0)
        }
        XCTAssertEqual(transport.reports.map(\.status), ["failed", "failed"])
    }

    func testSchedulerReportsOnlyMessagesIncludingEmptyPassesAndFailures() async throws {
        let dir = try makeTempDir()
        let home = dir.appendingPathComponent("helper-home").path
        let messagesURL = try buildMessagesStore(in: dir, walMode: false)

        let transport = RecordingTransport()
        let cursors = ChannelCursorStore(home: home)
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let settings = ChannelReaderSettings(
            machine: "mac-a",
            messages: MessagesStoreConfig(storePath: messagesURL.path)
        )
        XCTAssertEqual(settings.intervalSeconds, 600)

        let scheduler = ChannelReaderScheduler(
            settings: settings,
            cursors: cursors,
            transport: transport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_000) }
        )

        let first = await scheduler.runPass()
        XCTAssertEqual(first.map(\.channel), ["messages"])
        XCTAssertEqual(first.first?.status, "ok")
        XCTAssertEqual(first.first?.messages?.count, 5)

        let second = await scheduler.runPass()
        XCTAssertEqual(second.map(\.channel), ["messages"])
        XCTAssertEqual(second.first?.status, "ok")
        XCTAssertEqual(second.first?.messages, [])
        XCTAssertEqual(transport.reports.map(\.channel), ["messages", "messages"])

        // A failed delivery must leave the new messages available for retry.
        let freshCursors = ChannelCursorStore(home: dir.appendingPathComponent("helper-home-2").path)
        transport.setFail(true)
        let failingIntakeScheduler = ChannelReaderScheduler(
            settings: settings, cursors: freshCursors, transport: transport, policyProvider: { policy }
        )
        _ = await failingIntakeScheduler.runPass()
        XCTAssertEqual(freshCursors.cursor(for: "messages"), 0)

        transport.setFail(false)
        XCTAssertEqual(chmod(messagesURL.path, 0o000), 0)
        defer { _ = chmod(messagesURL.path, 0o600) }
        let failed = await scheduler.runPass()
        // Root can still read a file with mode 000.
        if geteuid() != 0 {
            XCTAssertEqual(failed.map(\.status), ["failed"])
            XCTAssertEqual(failed.first?.code, "grant_refused")
            XCTAssertEqual(transport.reports.last?.code, "grant_refused")
        }
    }

    @MainActor
    func testChannelReadPermissionIsIsolatedFromScreenAndCUARights() async throws {
        let dir = try makeTempDir()
        let channelsOnly = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        XCTAssertTrue(channelsOnly.allows("channels.read"))
        XCTAssertFalse(channelsOnly.allows("screenshot"))
        XCTAssertFalse(channelsOnly.allows("ax.tree"))
        XCTAssertFalse(channelsOnly.allows("cua.lease"))
        XCTAssertFalse(channelsOnly.allows("cua.restart"))
        XCTAssertFalse(channelsOnly.runsCuaDriver)

        // Observe policy does not implicitly grant channels.read.
        let observe = parsePolicy(#"{"profile":"observe"}"#)
        XCTAssertFalse(observe.allows("channels.read"))

        // Permissions action supports opening Full Disk Access pane beside screen rights.
        let opened = Locked<[String]>([])
        let registry = SystemActions.registry(
            home: dir.path,
            probe: {
                ["accessibility": .bool(false), "screen_recording": .bool(false), "full_disk_access": .bool(true)]
            },
            openPane: { url in
                opened.withLock { $0.append(url.absoluteString) }
                return true
            }
        )
        let dispatcher = ActionDispatcher(actions: registry)
        let perm = await Task.detached {
            dispatcher.dispatch(Request(action: "permissions", args: ["open": .string("full_disk_access")]), policy: .restricted)
        }.value
        XCTAssertTrue(perm.ok)
        XCTAssertEqual(perm.result?["full_disk_access"], .bool(true))
        XCTAssertEqual(opened.withLock { $0 }, ["x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles"])

        let readRes = await Task.detached {
            dispatcher.dispatch(Request(action: "channels.read"), policy: channelsOnly)
        }.value
        XCTAssertTrue(readRes.ok)

        let deniedScreen = await Task.detached {
            dispatcher.dispatch(Request(action: "screenshot"), policy: channelsOnly)
        }.value
        XCTAssertEqual(deniedScreen.error?.code, .notAllowed)
    }

    func testSchedulerSplitsLargeReportsAdvancesCursorPerBatchAndTruncatesOversizedMessage() async throws {
        let dir = try makeTempDir()
        func messagesStore(_ texts: [String]) throws -> URL {
            let store = try buildMessagesStore(in: makeTempDir())
            var db: OpaquePointer?
            XCTAssertEqual(sqlite3_open(store.path, &db), SQLITE_OK)
            guard let db else { throw ChannelReadError.storeUnreadable }
            defer { sqlite3_close(db) }
            try execSQL(db, "DELETE FROM message_attachment_join; DELETE FROM chat_message_join; DELETE FROM message;")
            for (index, text) in texts.enumerated() {
                let id = index + 1
                try execSQL(db, """
                    INSERT INTO message VALUES (\(id), '\(id)', '\(text)', NULL, 1, 0, 'iMessage', 0);
                    INSERT INTO chat_message_join VALUES (10, \(id));
                    """)
            }
            return store
        }
        let payloadChunk = String(repeating: "x", count: 5_000)
        let store = try messagesStore((1...20).map { "msg-\($0)-\(payloadChunk)" })

        let encoder = JSONEncoder()
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let settings = ChannelReaderSettings(
            machine: "mac-a",
            messages: MessagesStoreConfig(storePath: store.path)
        )

        // 1. >64 KiB of unread messages splits into multiple <64 KiB requests and delivers all 20.
        let transport = RecordingTransport()
        let cursors = ChannelCursorStore(home: dir.appendingPathComponent("home-full").path)
        let scheduler = ChannelReaderScheduler(
            settings: settings,
            cursors: cursors,
            transport: transport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_000) }
        )
        let fullPass = await scheduler.runPass()
        XCTAssertEqual(fullPass.count, 1)
        XCTAssertEqual(fullPass[0].messages?.count, 20)
        XCTAssertGreaterThan(transport.reports.count, 1)
        for report in transport.reports {
            let encoded = try encoder.encode(report)
            XCTAssertLessThan(encoded.count, ChannelReaderSettings.hardMaxBodyBytes)
            XCTAssertLessThanOrEqual(encoded.count, settings.maxBatchBytes)
        }
        let deliveredIDs = transport.reports.flatMap { $0.messages ?? [] }.map(\.id)
        XCTAssertEqual(deliveredIDs, (1...20).map(String.init))
        XCTAssertEqual(cursors.cursor(for: "messages"), 20)

        // 2. If a later batch fails, the cursor advances only through previously succeeded batches.
        let partialTransport = RecordingTransport()
        partialTransport.setFailAtAttempt(2)
        let partialCursors = ChannelCursorStore(home: dir.appendingPathComponent("home-partial").path)
        let partialScheduler = ChannelReaderScheduler(
            settings: settings,
            cursors: partialCursors,
            transport: partialTransport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_000) }
        )
        _ = await partialScheduler.runPass()
        XCTAssertEqual(partialTransport.reports.count, 1)
        let firstBatchCount = partialTransport.reports[0].messages?.count ?? 0
        XCTAssertGreaterThan(firstBatchCount, 0)
        XCTAssertLessThan(firstBatchCount, 20)
        XCTAssertEqual(partialCursors.cursor(for: "messages"), Int64(firstBatchCount))

        // Retrying after transport recovers delivers only the remaining messages.
        partialTransport.setFailAtAttempt(nil)
        _ = await partialScheduler.runPass()
        let totalDelivered = partialTransport.reports.flatMap { $0.messages ?? [] }.map(\.id)
        XCTAssertEqual(totalDelivered, (1...20).map(String.init))
        XCTAssertEqual(partialCursors.cursor(for: "messages"), 20)

        // 3. A single oversized (>64 KiB) message is truncated safely without deadlocking.
        let hugeText = String(repeating: "z", count: 80 * 1024)
        let hugeURL = try messagesStore([hugeText, "after huge"])
        let hugeTransport = RecordingTransport()
        let hugeCursors = ChannelCursorStore(home: dir.appendingPathComponent("home-huge").path)
        let hugeScheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                messages: MessagesStoreConfig(storePath: hugeURL.path)
            ),
            cursors: hugeCursors,
            transport: hugeTransport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_000) }
        )
        _ = await hugeScheduler.runPass()
        XCTAssertGreaterThanOrEqual(hugeTransport.reports.count, 2)
        for report in hugeTransport.reports {
            let encoded = try encoder.encode(report)
            XCTAssertLessThan(encoded.count, ChannelReaderSettings.hardMaxBodyBytes)
        }
        let hugeMessages = hugeTransport.reports.flatMap { $0.messages ?? [] }
        XCTAssertEqual(hugeMessages.map(\.id), ["1", "2"])
        XCTAssertTrue(hugeMessages[0].text.hasSuffix("... [truncated]"))
        XCTAssertEqual(hugeMessages[1].text, "after huge")
        XCTAssertEqual(hugeCursors.cursor(for: "messages"), 2)
    }

    // MARK: - Snapshot Copy & Step Error Hardening (#1126)

    private func queryInt64(_ db: OpaquePointer, _ sql: String) throws -> Int64 {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        guard sqlite3_step(stmt) == SQLITE_ROW else {
            throw ChannelReadError.storeUnreadable
        }
        return sqlite3_column_int64(stmt, 0)
    }

    private func queryText(_ db: OpaquePointer, _ sql: String) throws -> String {
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        guard sqlite3_step(stmt) == SQLITE_ROW, let ptr = sqlite3_column_text(stmt, 0) else {
            throw ChannelReadError.storeUnreadable
        }
        return String(cString: ptr)
    }

    private func flipBytePreservingMtime(at path: String, offset: Int) throws {
        var st = stat()
        XCTAssertEqual(stat(path, &st), 0)
        var data = try Data(contentsOf: URL(fileURLWithPath: path))
        XCTAssertGreaterThan(data.count, offset)
        data[offset] ^= 0xFF
        let fd = open(path, O_WRONLY)
        XCTAssertGreaterThanOrEqual(fd, 0)
        defer { close(fd) }
        let written = data.withUnsafeBytes { ptr in
            pwrite(fd, ptr.baseAddress!.advanced(by: offset), 1, off_t(offset))
        }
        XCTAssertEqual(written, 1)

        var times = [
            timeval(tv_sec: st.st_atimespec.tv_sec, tv_usec: Int32(st.st_atimespec.tv_nsec / 1000)),
            timeval(tv_sec: st.st_mtimespec.tv_sec, tv_usec: Int32(st.st_mtimespec.tv_nsec / 1000)),
        ]
        XCTAssertEqual(utimes(path, &times), 0)
    }

    private func corruptSQLitePage(at url: URL, pageNumber: Int, pageSize: Int) throws {
        var data = try Data(contentsOf: url)
        let pageStart = (pageNumber - 1) * pageSize
        XCTAssertGreaterThanOrEqual(data.count, pageStart + pageSize)
        data.replaceSubrange(pageStart..<(pageStart + 64), with: Data(repeating: 0xFF, count: 64))
        try data.write(to: url, options: .atomic)
    }

    func testStoreSnapshotCopyRetriesConcurrentWALCheckpointUntilStable() throws {
        let dir = try makeTempDir()
        let dbURL = dir.appendingPathComponent("live-wal.db")
        var writerDB: OpaquePointer?
        XCTAssertEqual(sqlite3_open(dbURL.path, &writerDB), SQLITE_OK)
        guard let writerDB else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(writerDB) }

        try execSQL(writerDB, "PRAGMA journal_mode = WAL;")
        try execSQL(writerDB, "PRAGMA wal_autocheckpoint = 0;")
        try execSQL(writerDB, "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT);")
        try execSQL(writerDB, "INSERT INTO items VALUES (1, 'initial');")
        try execSQL(writerDB, "PRAGMA wal_checkpoint(PASSIVE);")
        try execSQL(writerDB, "INSERT INTO items VALUES (2, 'in-wal');")

        var attempts = 0
        let (integrity, count) = try StoreSnapshotCopy.withReadOnlyCopy(
            of: dbURL.path,
            maxAttempts: 4,
            retryDelayNanoseconds: 0,
            afterMainCopyHook: { attempt in
                attempts = attempt
                if attempt == 1 {
                    try self.execSQL(writerDB, "INSERT INTO items VALUES (3, 'post-checkpoint');")
                    try self.execSQL(writerDB, "PRAGMA wal_checkpoint(TRUNCATE);")
                }
            }
        ) { snapshot in
            var copyDB: OpaquePointer?
            XCTAssertEqual(sqlite3_open_v2(snapshot.mainFile.path, &copyDB, SQLITE_OPEN_READONLY, nil), SQLITE_OK)
            guard let copyDB else { throw ChannelReadError.storeUnreadable }
            defer { sqlite3_close(copyDB) }
            let check = try self.queryText(copyDB, "PRAGMA integrity_check;")
            let rowCount = try self.queryInt64(copyDB, "SELECT count(*) FROM items;")
            return (check, rowCount)
        }

        XCTAssertEqual(attempts, 2)
        XCTAssertEqual(integrity, "ok")
        XCTAssertEqual(count, 3)
    }

    func testStoreSnapshotCopyDetectsHeaderCounterAndWALSaltMutationWithPreservedMtime() throws {
        let dir = try makeTempDir()
        let dbURL = dir.appendingPathComponent("header-mutation-wal.db")
        var writerDB: OpaquePointer?
        XCTAssertEqual(sqlite3_open(dbURL.path, &writerDB), SQLITE_OK)
        guard let writerDB else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(writerDB) }

        try execSQL(writerDB, "PRAGMA journal_mode = WAL;")
        try execSQL(writerDB, "PRAGMA wal_autocheckpoint = 0;")
        try execSQL(writerDB, "CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT);")
        try execSQL(writerDB, "INSERT INTO items VALUES (1, 'in-wal');")

        let walPath = dbURL.path + "-wal"
        XCTAssertTrue(FileManager.default.fileExists(atPath: walPath))

        var attempts = 0
        try StoreSnapshotCopy.withReadOnlyCopy(
            of: dbURL.path,
            maxAttempts: 4,
            retryDelayNanoseconds: 0,
            afterMainCopyHook: { attempt in
                attempts = attempt
                if attempt == 1 {
                    // Mutate SQLite file change counter byte (bytes 24..<28) while preserving mtime.
                    try self.flipBytePreservingMtime(at: dbURL.path, offset: 27)
                } else if attempt == 2 {
                    // Mutate WAL header salt byte (bytes 16..<24) while preserving mtime.
                    try self.flipBytePreservingMtime(at: walPath, offset: 20)
                }
            }
        ) { _ in }

        XCTAssertEqual(attempts, 3)
    }

    func testStoreSnapshotCopyThrowsStoreUnreadableWhenMutationNeverSettles() throws {
        let dir = try makeTempDir()
        let dbURL = try buildMessagesStore(in: dir, walMode: false)

        var attempts = 0
        XCTAssertThrowsError(
            try StoreSnapshotCopy.withReadOnlyCopy(
                of: dbURL.path,
                maxAttempts: 3,
                retryDelayNanoseconds: 0,
                afterMainCopyHook: { attempt in
                    attempts = attempt
                    try self.flipBytePreservingMtime(at: dbURL.path, offset: 27)
                }
            ) { _ in }
        ) { error in
            XCTAssertEqual(error as? ChannelReadError, .storeUnreadable)
        }
        XCTAssertEqual(attempts, 3)
    }

    func testMessagesReaderSurfacesCorruptStepAsStoreUnreadable() throws {
        // 1. Corrupt the `message` table root page while leaving page 1 (sqlite_master) intact so
        // sqlite3_prepare_v2 succeeds and sqlite3_step returns SQLITE_CORRUPT.
        let dir1 = try makeTempDir()
        let dbURL1 = try buildMessagesStore(in: dir1, walMode: false)
        var db1: OpaquePointer?
        XCTAssertEqual(sqlite3_open(dbURL1.path, &db1), SQLITE_OK)
        guard let db1 else { throw ChannelReadError.storeUnreadable }
        let pageSize1 = Int(try queryInt64(db1, "PRAGMA page_size;"))
        let messageRootPage = Int(try queryInt64(db1, "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'message';"))
        sqlite3_close(db1)
        XCTAssertGreaterThan(messageRootPage, 1)

        try corruptSQLitePage(at: dbURL1, pageNumber: messageRootPage, pageSize: pageSize1)

        XCTAssertThrowsError(
            try MessagesReader.readNew(config: MessagesStoreConfig(storePath: dbURL1.path), afterRowID: 0)
        ) { error in
            XCTAssertEqual(error as? ChannelReadError, .storeUnreadable)
        }

        // 2. Corrupt only the `attachment` table root page so the main query succeeds and
        // loadAttachments hits a non-SQLITE_DONE step error.
        let dir2 = try makeTempDir()
        let dbURL2 = try buildMessagesStore(in: dir2, walMode: false)
        var db2: OpaquePointer?
        XCTAssertEqual(sqlite3_open(dbURL2.path, &db2), SQLITE_OK)
        guard let db2 else { throw ChannelReadError.storeUnreadable }
        let pageSize2 = Int(try queryInt64(db2, "PRAGMA page_size;"))
        let attachmentRootPage = Int(try queryInt64(db2, "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'attachment';"))
        sqlite3_close(db2)
        XCTAssertGreaterThan(attachmentRootPage, 1)

        try corruptSQLitePage(at: dbURL2, pageNumber: attachmentRootPage, pageSize: pageSize2)

        XCTAssertThrowsError(
            try MessagesReader.readNew(config: MessagesStoreConfig(storePath: dbURL2.path), afterRowID: 0)
        ) { error in
            XCTAssertEqual(error as? ChannelReadError, .storeUnreadable)
        }
    }
}
