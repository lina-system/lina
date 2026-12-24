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

    func leftOutRooms(channel: String) async throws -> Set<ChannelRoom> {
        let answer = answers.withLock { $0.count > 1 ? $0.removeFirst() : $0[0] }
        guard let answer else { throw ChannelIntakeError.httpStatus(503) }
        return answer
    }

    func leftOut(of rooms: [String], channel: String) async throws -> [String] {
        let leftOut = try await leftOutRooms(channel: channel).map(\.room)
        return rooms.filter { leftOut.contains($0) }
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

    func resetReports() {
        state.withLock {
            $0.reports = []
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
            if call.method == "GET" {
                answer["rooms"] = stored.map { ["account": "user-1", "room": $0] }
            } else {
                let known = Set(stored.map { Data($0.utf8) })
                answer["rooms"] = (try? call.rooms())?.filter { known.contains(Data(Self.masked($0).utf8)) } ?? []
            }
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

    private func buildEncryptedKakaoStore(
        in dir: URL,
        filename: String = "kakao.db",
        hardwareUUID: String,
        userID: String,
        rows: [(logID: Int64, chatID: Int64, title: String, authorID: Int64, nick: String, phone: String?, sentAt: Double, text: String, attachment: String?)],
        withoutChat: [Int64] = []
    ) throws -> URL {
        let plainURL = dir.appendingPathComponent("plain-\(filename)")
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(plainURL.path, &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        try execSQL(db, "PRAGMA page_size = 4096;")
        var reserve: Int32 = Int32(SQLCipherDecryptor.reserveLength)
        XCTAssertEqual(sqlite3_file_control(db, "main", SQLITE_FCNTL_RESERVE_BYTES, &reserve), SQLITE_OK)
        try execSQL(db, """
            CREATE TABLE NTChat (ZCHATID INTEGER PRIMARY KEY, ZTITLE TEXT);
            CREATE TABLE NTUser (ZUSERID INTEGER PRIMARY KEY, ZNICKNAME TEXT, ZPHONENUMBER TEXT);
            CREATE TABLE NTChatMessage (
                ZLOGID INTEGER PRIMARY KEY,
                ZCHATID INTEGER,
                ZAUTHORID INTEGER NOT NULL,
                ZSENTAT REAL NOT NULL,
                ZMESSAGE TEXT NOT NULL,
                ZATTACHMENT TEXT
            );
            """)
        for row in rows {
            try execSQL(db, "INSERT OR REPLACE INTO NTChat VALUES (\(row.chatID), '\(row.title)');")
            let phoneSQL = row.phone.map { "'\($0)'" } ?? "NULL"
            try execSQL(db, "INSERT OR REPLACE INTO NTUser VALUES (\(row.authorID), '\(row.nick)', \(phoneSQL));")
            let attSQL = row.attachment.map { "'\($0)'" } ?? "NULL"
            try execSQL(db, "INSERT INTO NTChatMessage VALUES (\(row.logID), \(row.chatID), \(row.authorID), \(row.sentAt), '\(row.text)', \(attSQL));")
        }
        for logID in withoutChat {
            try execSQL(db, "UPDATE NTChatMessage SET ZCHATID = NULL WHERE ZLOGID = \(logID);")
        }
        try execSQL(db, "VACUUM;")
        sqlite3_close(db)

        let plainData = try Data(contentsOf: plainURL)
        try? FileManager.default.removeItem(at: plainURL)

        var key = try SQLCipherDecryptor.deriveKakaoKey(hardwareUUID: hardwareUUID, userID: userID)
        defer { SQLCipherDecryptor.zeroBytes(&key) }
        let salt = Data((0..<16).map { UInt8($0 + 1) })
        let encrypted = try SQLCipherDecryptor.encryptDatabase(plainSQLite: plainData, key: key, salt: salt)

        let encURL = dir.appendingPathComponent(filename)
        try encrypted.write(to: encURL)
        return encURL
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

    func testKakaoEncryptedStoreDecryptsInMemoryAndRejectsWrongKey() throws {
        let dir = try makeTempDir()
        let hwUUID = "11111111-2222-3333-4444-555555555555"
        let userID = "900100"
        let storeURL = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: hwUUID,
            userID: userID,
            rows: [
                (101, 42, "Hiking", 900100, "Owner", nil, 1_797_238_800, "Trail opens at 8.", nil),
                (102, 42, "Hiking", 900200, "Mira", "+82105550123", 1_797_239_100, "Bringing snacks.", #"[{"name":"map.png","kind":"image/png"}]"#),
            ]
        )

        var derived = try SQLCipherDecryptor.deriveKakaoKey(hardwareUUID: hwUUID, userID: userID)
        XCTAssertEqual(derived.count, 32)
        XCTAssertTrue(derived.contains { $0 != 0 })
        SQLCipherDecryptor.zeroBytes(&derived)
        XCTAssertTrue(derived.allSatisfy { $0 == 0 })

        let config = KakaoTalkStoreConfig(
            storePath: storeURL.path,
            userID: userID,
            hardwareUUIDProvider: { hwUUID }
        )
        let first = try KakaoTalkReader.readNew(config: config, afterRowID: 0)
        XCTAssertEqual(first.nextRowID, 102)
        XCTAssertEqual(first.messages.count, 2)
        XCTAssertEqual(first.messages[0].channel, "kakao")
        XCTAssertEqual(first.messages[0].account, userID)
        XCTAssertEqual(first.messages[0].room, "42")
        XCTAssertEqual(first.messages[0].roomName, "Hiking")
        XCTAssertEqual(first.messages[0].id, "101")
        XCTAssertEqual(first.messages[1].senderName, "Mira")
        XCTAssertEqual(first.messages[1].senderPhone, "+82105550123")
        XCTAssertEqual(first.messages[1].attachments, [ChannelAttachment(name: "map.png", kind: "image/png")])

        // Incremental read past cursor returns nothing new.
        let second = try KakaoTalkReader.readNew(config: config, afterRowID: first.nextRowID)
        XCTAssertTrue(second.messages.isEmpty)
        XCTAssertEqual(second.nextRowID, 102)

        // Wrong hardware UUID (e.g. new Mac) or wrong user ID fails with keyMismatch.
        let wrongMac = KakaoTalkStoreConfig(
            storePath: storeURL.path,
            userID: userID,
            hardwareUUIDProvider: { "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE" }
        )
        XCTAssertThrowsError(try KakaoTalkReader.readNew(config: wrongMac, afterRowID: 0)) { error in
            XCTAssertEqual(error as? ChannelReadError, .keyMismatch)
        }
    }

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

    private func leftOutScheduler(_ dir: URL, _ transport: RecordingTransport, batchBytes: Int) throws
        -> (scheduler: ChannelReaderScheduler, cursors: ChannelCursorStore) {
        let kakaoURL = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: "HW-UUID-1",
            userID: "user-1",
            rows: [
                (1, 10, "Out", 2, "Sam", nil, 1_797_238_800, "Left out.", nil),
                (2, 11, "In", 2, "Sam", nil, 1_797_238_900, String(repeating: "a", count: 700), nil),
                (3, 12, "Later", 2, "Sam", nil, 1_797_239_000, String(repeating: "b", count: 700), nil),
            ]
        )
        let messagesURL = try buildMessagesStore(in: dir, walMode: false)
        let cursors = ChannelCursorStore(home: dir.appendingPathComponent("helper-home").path)
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let scheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                kakao: KakaoTalkStoreConfig(storePath: kakaoURL.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" }),
                messages: MessagesStoreConfig(storePath: messagesURL.path),
                maxBatchBytes: batchBytes
            ),
            cursors: cursors,
            transport: transport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_000) }
        )
        return (scheduler, cursors)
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
        in dir: URL, _ transport: ChannelIntakeTransport, kakao: URL? = nil, messages: URL? = nil,
        batchBytes: Int = ChannelReaderSettings.defaultMaxBatchBytes
    ) async -> (reports: [ChannelPassReport], cursors: ChannelCursorStore) {
        let cursors = ChannelCursorStore(home: dir.appendingPathComponent("helper-home").path)
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let scheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                kakao: kakao.map { KakaoTalkStoreConfig(storePath: $0.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" }) },
                messages: messages.map { MessagesStoreConfig(storePath: $0.path) },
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
        let kakao = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: "HW-UUID-1",
            userID: "user-1",
            rows: [
                (1, 10, "Out", 2, "Sam", nil, 1_797_238_800, "Left out.", nil),
                (2, 11, "In", 2, "Sam", nil, 1_797_238_900, "Kept.", nil),
            ]
        )
        let messages = try buildMessagesStore(in: dir)
        try addChat(Self.maskedChat, rowID: 50, to: messages)
        let core = StandInCore.client(leftOut: ["10", "iMessage;-;+15550101", Self.maskedChat])
        _ = await pass(in: dir, core, kakao: kakao, messages: messages)
        let sent = try StandInCore.sent().map(\.room)
        XCTAssertTrue(sent.contains("11") && sent.contains("RCS;-;rcs-peer@example.com"), "\(sent)")
        XCTAssertFalse(sent.contains("10"), "a left-out KakaoTalk room was sent")
        XCTAssertFalse(sent.contains("iMessage;-;+15550101"), "a left-out Messages room was sent")
        XCTAssertFalse(sent.contains(Self.maskedChat), "a left-out Messages room whose id the mask changes was sent")
    }

    func testLeftOutRoomsAreNeitherReadNorSent() async throws {
        let dir = try makeTempDir()
        let transport = RecordingTransport()
        let (scheduler, cursors) = try leftOutScheduler(dir, transport, batchBytes: 1024)
        let before: Set = [
            ChannelRoom(account: "user-1", room: "10"),
            ChannelRoom(account: "owner@example.com", room: "iMessage;-;+15550101"),
        ]
        // Room 12 is left out after the read, while its batch waits.
        let later = before.union([ChannelRoom(account: "user-1", room: "12")])
        transport.setLeftOut([before, before, later])

        let config = KakaoTalkStoreConfig(
            storePath: dir.appendingPathComponent("kakao.db").path,
            userID: "user-1",
            hardwareUUIDProvider: { "HW-UUID-1" }
        )
        let read = try KakaoTalkReader.readNew(config: config, afterRowID: 0, leftOut: before)
        XCTAssertEqual(read.messages.map(\.room), ["11", "12"])
        let messages = MessagesStoreConfig(storePath: dir.appendingPathComponent("chat.db").path)
        let chats = try MessagesReader.readNew(config: messages, afterRowID: 0, leftOut: before)
        XCTAssertEqual(chats.messages.map(\.id), ["rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])

        _ = await scheduler.runPass()
        let sent = transport.reports.flatMap { $0.messages ?? [] }
        XCTAssertEqual(sent.map(\.id), ["2", "rcs-1", "sms-ok-1", "sms-ok-2", "sms-otp-1"])
        XCTAssertEqual(cursors.cursor(for: "kakao"), 3)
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

    func testARoomLeftOutAfterTheReadIsNotSentWhateverItsAccount() async throws {
        let dir = try makeTempDir()
        let store = try buildMessagesStore(in: dir)
        try addChat(Self.maskedChat, rowID: 50, to: store)
        // The core lists it under "user-1", the store has it under another account of the owner.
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
                let kakao = try buildEncryptedKakaoStore(
                    in: dir,
                    hardwareUUID: "HW-UUID-1",
                    userID: "user-1",
                    rows: [(1, 10, "Room", 2, "Sam", nil, 1_797_238_800, "Hello", nil)]
                )
                let store = try buildMessagesStore(in: dir)
                for (channel, kakaoURL, messagesURL) in [("kakao", kakao, nil), ("messages", nil, store)] {
                    let before = try copies()
                    let held = Locked<Set<String>>([])
                    let core = StandInCore.client(leftOut: []) { call in
                        guard call.url.contains("/left-out") else { return 200 }
                        if let now = try? copies() { held.withLock { $0.formUnion(now.subtracting(before)) } }
                        return StandInCore.calls("/left-out").count == refused ? status : 200
                    }
                    let done = await pass(in: dir, core, kakao: kakaoURL, messages: messagesURL)
                    let which = "\(channel), \(status) to question \(refused)"
                    XCTAssertEqual(done.reports.map(\.code), ["rooms_unknown"], which)
                    XCTAssertEqual(try StandInCore.sent(), [], which)
                    XCTAssertEqual(done.cursors.cursor(for: channel), 0, which)
                    let copy = held.withLock { $0 }
                    XCTAssertEqual(copy.isEmpty, channel == "kakao", which)
                    XCTAssertTrue(try copies().isDisjoint(with: copy), "a copy was left behind: \(which)")
                }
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
        let listed = try await StandInCore.client(leftOut: ids).leftOutRooms(channel: "kakao")
        XCTAssertEqual(listed.count, 2, "the list lost a spelling")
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
        _ = try await core.leftOutRooms(channel: "kakao")
        _ = try await core.leftOut(of: ["room"], channel: "messages")
        XCTAssertEqual(StandInCore.calls("/left-out").map(\.timeout), [15, 15])
    }

    func testAKakaoRoomLeftOutUnderAnEarlierAccountIsSkipped() async throws {
        let dir = try makeTempDir()
        let store = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: "HW-UUID-1",
            userID: "user-1",
            rows: [
                (1, 10, "Out", 2, "Sam", nil, 1_797_238_800, "Left out.", nil),
                (2, 11, "In", 2, "Sam", nil, 1_797_238_900, "Kept.", nil),
            ]
        )
        let config = KakaoTalkStoreConfig(storePath: store.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" })
        let read = try KakaoTalkReader.readNew(
            config: config, afterRowID: 0, leftOut: [ChannelRoom(account: "earlier", room: "10")])
        XCTAssertEqual(read.messages.map(\.room), ["11"])
    }

    func testAKakaoRowWithoutAChatIsLeftOutOnlyAsItsOwnRoom() throws {
        let dir = try makeTempDir()
        let store = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: "HW-UUID-1",
            userID: "user-1",
            rows: [
                (1, 10, "Out", 2, "Sam", nil, 1_797_238_800, "Left out.", nil),
                (2, 11, "None", 2, "Sam", nil, 1_797_238_900, "No chat.", nil),
            ],
            withoutChat: [2]
        )
        let config = KakaoTalkStoreConfig(storePath: store.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" })
        for (out, stays) in [("10", "0"), ("0", "10")] {
            let read = try KakaoTalkReader.readNew(
                config: config, afterRowID: 0, leftOut: [ChannelRoom(account: "user-1", room: out)])
            XCTAssertEqual(read.messages.map(\.room), [stays])
        }
    }

    func testNoAnswerAboutRoomsMeansNoRead() async throws {
        let dir = try makeTempDir()
        let transport = RecordingTransport()
        let (scheduler, cursors) = try leftOutScheduler(dir, transport, batchBytes: 48 * 1024)
        transport.setLeftOut([nil])
        let reports = await scheduler.runPass()
        XCTAssertEqual(reports.map(\.code), ["rooms_unknown", "rooms_unknown"])
        // The answer that is missing only before the hand-over stops it too.
        transport.setLeftOut([[], nil])
        _ = await scheduler.runPass()
        XCTAssertTrue(transport.reports.allSatisfy { $0.status == "failed" })
        XCTAssertEqual(cursors.cursor(for: "kakao"), 0)
        XCTAssertEqual(cursors.cursor(for: "messages"), 0)
    }

    func testTwoMacsSharingAKakaoRoomProduceIdenticalMessageIdentityKeys() throws {
        let dir = try makeTempDir()
        let sharedRow = (Int64(501), Int64(77), "Shared", Int64(8001), "Alex", Optional<String>.none, 1_797_240_000.0, "Same message", Optional<String>.none)
        let macAStore = try buildEncryptedKakaoStore(
            in: dir,
            filename: "mac-a.db",
            hardwareUUID: "MAC-A-UUID",
            userID: "user-1",
            rows: [sharedRow]
        )
        let macBStore = try buildEncryptedKakaoStore(
            in: dir,
            filename: "mac-b.db",
            hardwareUUID: "MAC-B-UUID",
            userID: "user-1",
            rows: [sharedRow]
        )

        let fromA = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(storePath: macAStore.path, userID: "user-1", hardwareUUIDProvider: { "MAC-A-UUID" }),
            afterRowID: 0
        ).messages
        let fromB = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(storePath: macBStore.path, userID: "user-1", hardwareUUIDProvider: { "MAC-B-UUID" }),
            afterRowID: 0
        ).messages

        XCTAssertEqual(fromA, fromB)
    }

    func testSchedulerOrderEmptyPassesFailureReportingAndCursorSafety() async throws {
        let dir = try makeTempDir()
        let home = dir.appendingPathComponent("helper-home").path
        let kakaoURL = try buildEncryptedKakaoStore(
            in: dir,
            hardwareUUID: "HW-UUID-1",
            userID: "user-1",
            rows: [(1, 10, "Room", 2, "Sam", nil, 1_797_238_800, "Hello", nil)]
        )
        let messagesURL = try buildMessagesStore(in: dir, walMode: false)

        let transport = RecordingTransport()
        let cursors = ChannelCursorStore(home: home)
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let settings = ChannelReaderSettings(
            machine: "mac-a",
            kakao: KakaoTalkStoreConfig(storePath: kakaoURL.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" }),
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

        // First pass: KakaoTalk first, then Messages.
        let first = await scheduler.runPass()
        XCTAssertEqual(first.map(\.channel), ["kakao", "messages"])
        XCTAssertEqual(first[0].status, "ok")
        XCTAssertEqual(first[0].messages?.count, 1)
        XCTAssertEqual(first[1].status, "ok")
        XCTAssertEqual(first[1].messages?.count, 5)

        // Second pass: nothing new, still reported to core with 0 messages.
        let second = await scheduler.runPass()
        XCTAssertEqual(second.map(\.channel), ["kakao", "messages"])
        XCTAssertEqual(second[0].status, "ok")
        XCTAssertEqual(second[0].messages, [])
        XCTAssertEqual(second[1].status, "ok")
        XCTAssertEqual(second[1].messages, [])
        XCTAssertEqual(transport.reports.count, 4)

        // Failure reporting: wrong KakaoTalk key + unreadable Messages store (chmod 000).
        XCTAssertEqual(chmod(messagesURL.path, 0o000), 0)
        defer { _ = chmod(messagesURL.path, 0o600) }
        let brokenScheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                kakao: KakaoTalkStoreConfig(storePath: kakaoURL.path, userID: "user-1", hardwareUUIDProvider: { "WRONG-UUID" }),
                messages: MessagesStoreConfig(storePath: messagesURL.path)
            ),
            cursors: cursors,
            transport: transport,
            policyProvider: { policy },
            now: { Date(timeIntervalSince1970: 1_797_240_600) }
        )
        let failed = await brokenScheduler.runPass()
        XCTAssertEqual(failed.map(\.status), ["failed", "failed"])
        XCTAssertEqual(failed[0].code, "key_mismatch")
        // When running as root in some environments chmod 000 can still open; non-root sees grant_refused.
        if geteuid() != 0 {
            XCTAssertEqual(failed[1].code, "grant_refused")
        }

        // Cursor does not advance when intake transport fails.
        let freshHome = dir.appendingPathComponent("helper-home-2").path
        let freshCursors = ChannelCursorStore(home: freshHome)
        transport.setFail(true)
        let failingIntakeScheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                kakao: KakaoTalkStoreConfig(storePath: kakaoURL.path, userID: "user-1", hardwareUUIDProvider: { "HW-UUID-1" }),
                messages: nil
            ),
            cursors: freshCursors,
            transport: transport,
            policyProvider: { policy }
        )
        _ = await failingIntakeScheduler.runPass()
        XCTAssertEqual(freshCursors.cursor(for: "kakao"), 0)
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

    func testKakaoEncryptedWALStoreDecryptsAndQueriesInMemory() throws {
        let dir = try makeTempDir()
        let hwUUID = "22222222-3333-4444-5555-666666666666"
        let userID = "900200"

        let plainURL = dir.appendingPathComponent("plain-kakao-wal.db")
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(plainURL.path, &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(db) }

        try execSQL(db, "PRAGMA page_size = 4096;")
        var reserve: Int32 = Int32(SQLCipherDecryptor.reserveLength)
        XCTAssertEqual(sqlite3_file_control(db, "main", SQLITE_FCNTL_RESERVE_BYTES, &reserve), SQLITE_OK)
        try execSQL(db, "PRAGMA journal_mode = WAL;")
        try execSQL(db, "PRAGMA wal_autocheckpoint = 0;")
        try execSQL(db, """
            CREATE TABLE NTChat (ZCHATID INTEGER PRIMARY KEY, ZTITLE TEXT);
            CREATE TABLE NTUser (ZUSERID INTEGER PRIMARY KEY, ZNICKNAME TEXT, ZPHONENUMBER TEXT);
            CREATE TABLE NTChatMessage (
                ZLOGID INTEGER PRIMARY KEY,
                ZCHATID INTEGER NOT NULL,
                ZAUTHORID INTEGER NOT NULL,
                ZSENTAT REAL NOT NULL,
                ZMESSAGE TEXT NOT NULL,
                ZATTACHMENT TEXT
            );
            INSERT INTO NTChat VALUES (42, 'WAL Room');
            INSERT INTO NTUser VALUES (900200, 'Owner', NULL);
            INSERT INTO NTChatMessage VALUES (101, 42, 900200, 1797238800, 'Checkpointed row', NULL);
            """)
        try execSQL(db, "PRAGMA wal_checkpoint(TRUNCATE);")

        let checkpointedPlain = try Data(contentsOf: plainURL)
        XCTAssertGreaterThanOrEqual(checkpointedPlain.count, 4096)
        XCTAssertEqual(checkpointedPlain[18], 2)
        XCTAssertEqual(checkpointedPlain[19], 2)

        var key = try SQLCipherDecryptor.deriveKakaoKey(hardwareUUID: hwUUID, userID: userID)
        defer { SQLCipherDecryptor.zeroBytes(&key) }
        let salt = Data((0..<16).map { UInt8($0 + 17) })

        // 1. Checkpointed WAL-mode database (header bytes 18/19 == 2, no -wal file).
        let checkpointedEnc = try SQLCipherDecryptor.encryptDatabase(
            plainSQLite: checkpointedPlain,
            key: key,
            salt: salt
        )
        let checkpointedURL = dir.appendingPathComponent("kakao-wal-checkpointed.db")
        try checkpointedEnc.write(to: checkpointedURL)

        let checkpointedResult = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(
                storePath: checkpointedURL.path,
                userID: userID,
                hardwareUUIDProvider: { hwUUID }
            ),
            afterRowID: 0
        )
        XCTAssertEqual(checkpointedResult.nextRowID, 101)
        XCTAssertEqual(checkpointedResult.messages.map(\.text), ["Checkpointed row"])

        // 2. Active uncheckpointed WAL frames written on top of the WAL-mode database.
        try execSQL(db, """
            INSERT INTO NTChatMessage VALUES (102, 42, 900200, 1797238900, 'Row from encrypted WAL', NULL);
            """)
        let activeMainPlain = try Data(contentsOf: plainURL)
        let activeWALPlain = try Data(contentsOf: URL(fileURLWithPath: plainURL.path + "-wal"))
        XCTAssertEqual(activeMainPlain[18], 2)
        XCTAssertEqual(activeMainPlain[19], 2)
        XCTAssertGreaterThanOrEqual(activeWALPlain.count, 32 + 24 + 4096)

        let activeMainEnc = try SQLCipherDecryptor.encryptDatabase(
            plainSQLite: activeMainPlain,
            key: key,
            salt: salt
        )
        let activeWALEnc = try SQLCipherDecryptor.encryptWAL(
            plainWAL: activeWALPlain,
            key: key,
            salt: salt
        )
        let activeURL = dir.appendingPathComponent("kakao-wal-active.db")
        try activeMainEnc.write(to: activeURL)
        try activeWALEnc.write(to: URL(fileURLWithPath: activeURL.path + "-wal"))

        let activeResult = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(
                storePath: activeURL.path,
                userID: userID,
                hardwareUUIDProvider: { hwUUID }
            ),
            afterRowID: 0
        )
        XCTAssertEqual(activeResult.nextRowID, 102)
        XCTAssertEqual(activeResult.messages.map(\.text), ["Checkpointed row", "Row from encrypted WAL"])
    }

    func testSchedulerSplitsLargeReportsAdvancesCursorPerBatchAndTruncatesOversizedMessage() async throws {
        let dir = try makeTempDir()
        let hwUUID = "33333333-4444-5555-6666-777777777777"
        let userID = "user-batch"
        let payloadChunk = String(repeating: "x", count: 5_000)
        let rows: [(logID: Int64, chatID: Int64, title: String, authorID: Int64, nick: String, phone: String?, sentAt: Double, text: String, attachment: String?)] = (1...20).map { i in
            (Int64(i), 10, "Bulk", 2, "Sam", nil, 1_797_238_800 + Double(i), "msg-\(i)-\(payloadChunk)", nil)
        }
        let kakaoURL = try buildEncryptedKakaoStore(
            in: dir,
            filename: "kakao-bulk.db",
            hardwareUUID: hwUUID,
            userID: userID,
            rows: rows
        )

        let encoder = JSONEncoder()
        let policy = parsePolicy(#"{"actions":{"channels.read":{}}}"#)
        let settings = ChannelReaderSettings(
            machine: "mac-a",
            kakao: KakaoTalkStoreConfig(storePath: kakaoURL.path, userID: userID, hardwareUUIDProvider: { hwUUID }),
            messages: nil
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
        XCTAssertEqual(cursors.cursor(for: "kakao"), 20)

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
        XCTAssertEqual(partialCursors.cursor(for: "kakao"), Int64(firstBatchCount))

        // Retrying after transport recovers delivers only the remaining messages.
        partialTransport.setFailAtAttempt(nil)
        _ = await partialScheduler.runPass()
        let totalDelivered = partialTransport.reports.flatMap { $0.messages ?? [] }.map(\.id)
        XCTAssertEqual(totalDelivered, (1...20).map(String.init))
        XCTAssertEqual(partialCursors.cursor(for: "kakao"), 20)

        // 3. A single oversized (>64 KiB) message is truncated safely without deadlocking.
        let hugeText = String(repeating: "z", count: 80 * 1024)
        let hugeURL = try buildEncryptedKakaoStore(
            in: dir,
            filename: "kakao-huge.db",
            hardwareUUID: hwUUID,
            userID: userID,
            rows: [
                (1, 10, "Huge", 2, "Sam", nil, 1_797_238_800, hugeText, nil),
                (2, 10, "Huge", 2, "Sam", nil, 1_797_238_810, "after huge", nil),
            ]
        )
        let hugeTransport = RecordingTransport()
        let hugeCursors = ChannelCursorStore(home: dir.appendingPathComponent("home-huge").path)
        let hugeScheduler = ChannelReaderScheduler(
            settings: ChannelReaderSettings(
                machine: "mac-a",
                kakao: KakaoTalkStoreConfig(storePath: hugeURL.path, userID: userID, hardwareUUIDProvider: { hwUUID }),
                messages: nil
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
        XCTAssertEqual(hugeCursors.cursor(for: "kakao"), 2)
    }

    func testGenuineSQLCipherV4FixturesDecryptInPassphraseAndRawKeyWALModes() throws {
        guard let fixturesDir = Bundle.module.url(forResource: "Fixtures", withExtension: nil) else {
            XCTFail("Missing Fixtures bundle resource")
            return
        }

        // 1. Genuine SQLCipher 4.6.1 passphrase-mode DB (default kdf_iter=256000, PBKDF2-HMAC-SHA512, HMAC-SHA512).
        let passURL = fixturesDir.appendingPathComponent("sqlcipher-v4-passphrase.db")
        let passData = try Data(contentsOf: passURL)
        let plainPassDB = try SQLCipherDecryptor.decryptDatabase(
            mainData: passData,
            key: Array("lina-v4-test-passphrase".utf8),
            keyMode: .passphrase()
        )
        XCTAssertEqual(plainPassDB.prefix(16), Data("SQLite format 3\0".utf8))

        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(":memory:", &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(db) }
        let size = Int64(plainPassDB.count)
        guard let rawMem = sqlite3_malloc64(UInt64(size)) else {
            throw ChannelReadError.storeUnreadable
        }
        plainPassDB.withUnsafeBytes { src in
            if let base = src.baseAddress {
                memcpy(rawMem, base, plainPassDB.count)
            }
        }
        XCTAssertEqual(
            sqlite3_deserialize(
                db,
                "main",
                rawMem.assumingMemoryBound(to: UInt8.self),
                size,
                size,
                UInt32(SQLITE_DESERIALIZE_FREEONCLOSE | SQLITE_DESERIALIZE_READONLY)
            ),
            SQLITE_OK
        )
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, "SELECT ZLOGID, ZMESSAGE FROM NTChatMessage;", -1, &stmt, nil), SQLITE_OK)
        defer { sqlite3_finalize(stmt) }
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_ROW)
        XCTAssertEqual(sqlite3_column_int64(stmt, 0), 701)
        XCTAssertEqual(String(cString: sqlite3_column_text(stmt, 1)), "Passphrase SQLCipher v4")

        XCTAssertThrowsError(
            try SQLCipherDecryptor.decryptDatabase(
                mainData: passData,
                key: Array("wrong-passphrase".utf8),
                keyMode: .passphrase()
            )
        ) { error in
            XCTAssertEqual(error as? ChannelReadError, .keyMismatch)
        }

        // 2. Genuine SQLCipher 4.6.1 raw-key + WAL-mode DB + active uncheckpointed -wal frames.
        let dir = try makeTempDir()
        let hwUUID = "44444444-5555-6666-7777-888888888888"
        let userID = "900400"

        let activeDB = dir.appendingPathComponent("real-v4-wal.db")
        let activeWAL = URL(fileURLWithPath: activeDB.path + "-wal")
        try FileManager.default.copyItem(
            at: fixturesDir.appendingPathComponent("sqlcipher-v4-rawkey-wal.db"),
            to: activeDB
        )
        try FileManager.default.copyItem(
            at: fixturesDir.appendingPathComponent("sqlcipher-v4-rawkey-wal.db-wal"),
            to: activeWAL
        )

        let activeResult = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(
                storePath: activeDB.path,
                userID: userID,
                hardwareUUIDProvider: { hwUUID }
            ),
            afterRowID: 0
        )
        XCTAssertEqual(activeResult.nextRowID, 802)
        XCTAssertEqual(activeResult.messages.map(\.roomName), ["RawKey WAL Room", "RawKey WAL Room"])
        XCTAssertEqual(activeResult.messages.map(\.text), ["Checkpointed SQLCipher v4", "Active WAL SQLCipher v4"])

        // 3. Same genuine SQLCipher 4.6.1 WAL-mode DB without -wal (verifies WAL header normalization).
        let checkpointedDB = dir.appendingPathComponent("real-v4-checkpointed.db")
        try FileManager.default.copyItem(
            at: fixturesDir.appendingPathComponent("sqlcipher-v4-rawkey-wal.db"),
            to: checkpointedDB
        )
        let checkpointedResult = try KakaoTalkReader.readNew(
            config: KakaoTalkStoreConfig(
                storePath: checkpointedDB.path,
                userID: userID,
                hardwareUUIDProvider: { hwUUID }
            ),
            afterRowID: 0
        )
        XCTAssertEqual(checkpointedResult.nextRowID, 801)
        XCTAssertEqual(checkpointedResult.messages.map(\.text), ["Checkpointed SQLCipher v4"])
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

    func testKakaoTalkReaderSurfacesCorruptStepAsStoreUnreadable() throws {
        let dir = try makeTempDir()
        let hwUUID = "55555555-6666-7777-8888-999999999999"
        let userID = "900500"
        let plainURL = dir.appendingPathComponent("plain-corrupt-kakao.db")

        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(plainURL.path, &db), SQLITE_OK)
        guard let db else { throw ChannelReadError.storeUnreadable }
        try execSQL(db, "PRAGMA page_size = 4096;")
        var reserve: Int32 = Int32(SQLCipherDecryptor.reserveLength)
        XCTAssertEqual(sqlite3_file_control(db, "main", SQLITE_FCNTL_RESERVE_BYTES, &reserve), SQLITE_OK)
        try execSQL(db, """
            CREATE TABLE NTChat (ZCHATID INTEGER PRIMARY KEY, ZTITLE TEXT);
            CREATE TABLE NTUser (ZUSERID INTEGER PRIMARY KEY, ZNICKNAME TEXT, ZPHONENUMBER TEXT);
            CREATE TABLE NTChatMessage (
                ZLOGID INTEGER PRIMARY KEY,
                ZCHATID INTEGER NOT NULL,
                ZAUTHORID INTEGER NOT NULL,
                ZSENTAT REAL NOT NULL,
                ZMESSAGE TEXT NOT NULL,
                ZATTACHMENT TEXT
            );
            INSERT INTO NTChat VALUES (1, 'Room');
            INSERT INTO NTUser VALUES (1, 'Alice', NULL);
            INSERT INTO NTChatMessage VALUES (10, 1, 1, 1797238800, 'Hello', NULL);
            VACUUM;
            """)
        let messageRootPage = Int(try queryInt64(db, "SELECT rootpage FROM sqlite_master WHERE type = 'table' AND name = 'NTChatMessage';"))
        sqlite3_close(db)
        XCTAssertGreaterThan(messageRootPage, 1)

        // Corrupt NTChatMessage's B-tree root page before encrypting so SQLCipher page HMACs stay
        // valid, sqlite3_prepare_v2 succeeds on page 1, and sqlite3_step fails with SQLITE_CORRUPT.
        try corruptSQLitePage(at: plainURL, pageNumber: messageRootPage, pageSize: SQLCipherDecryptor.defaultPageSize)
        let corruptedPlain = try Data(contentsOf: plainURL)
        try? FileManager.default.removeItem(at: plainURL)

        var key = try SQLCipherDecryptor.deriveKakaoKey(hardwareUUID: hwUUID, userID: userID)
        defer { SQLCipherDecryptor.zeroBytes(&key) }
        let salt = Data((0..<16).map { UInt8($0 + 7) })
        let encrypted = try SQLCipherDecryptor.encryptDatabase(plainSQLite: corruptedPlain, key: key, salt: salt)
        let encURL = dir.appendingPathComponent("corrupt-kakao.db")
        try encrypted.write(to: encURL)

        XCTAssertThrowsError(
            try KakaoTalkReader.readNew(
                config: KakaoTalkStoreConfig(
                    storePath: encURL.path,
                    userID: userID,
                    hardwareUUIDProvider: { hwUUID }
                ),
                afterRowID: 0
            )
        ) { error in
            XCTAssertEqual(error as? ChannelReadError, .storeUnreadable)
        }
    }
}
