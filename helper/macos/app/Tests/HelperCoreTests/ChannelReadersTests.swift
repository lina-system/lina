import Darwin
import Foundation
import SQLite3
import XCTest
@testable import HelperCore

private final class RecordingTransport: ChannelIntakeTransport, @unchecked Sendable {
    private let state = Locked<(reports: [ChannelPassReport], shouldFail: Bool)>(([], false))

    var reports: [ChannelPassReport] {
        state.withLock { $0.reports }
    }

    func setFail(_ value: Bool) {
        state.withLock { $0.shouldFail = value }
    }

    func submit(_ report: ChannelPassReport) async throws {
        let fail = state.withLock { current -> Bool in
            if !current.shouldFail {
                current.reports.append(report)
            }
            return current.shouldFail
        }
        if fail {
            throw ChannelIntakeError.httpStatus(503)
        }
    }
}

final class ChannelReadersTests: XCTestCase {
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
        rows: [(logID: Int64, chatID: Int64, title: String, authorID: Int64, nick: String, phone: String?, sentAt: Double, text: String, attachment: String?)]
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
                ZCHATID INTEGER NOT NULL,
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

    func testMessagesReadsIMessageRCSAndParticipatedSMSOnlyAndPreservesOriginalStore() throws {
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
        // Includes iMessage (including WAL message), RCS, and SMS where owner wrote (sms-ok-1, sms-ok-2).
        // Excludes SMS room where owner never wrote (sms-otp-1).
        XCTAssertEqual(ids, ["im-1", "rcs-1", "sms-ok-1", "sms-ok-2", "im-wal-2"])
        XCTAssertEqual(result.messages[0].attachments, [ChannelAttachment(name: "menu.pdf", kind: "application/pdf")])
        XCTAssertEqual(result.messages[0].account, "owner@example.com")
        XCTAssertEqual(result.messages[1].senderMail, "rcs-peer@example.com")
        XCTAssertEqual(result.messages[3].sender, "+15550000") // is_from_me -> own account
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
        XCTAssertEqual(first[1].messages?.count, 4)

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
}
