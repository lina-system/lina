import Foundation
import SQLite3
import XCTest
@testable import HelperCore

/// `lina-helperctl channel-plugin` against invented stores. The lines follow `crates/lina-channels/README.md`.
final class ChannelPluginTests: XCTestCase {
    private struct Pass {
        let lines: [[String: Any]]
        let bytes: Data
        var messages: [[String: Any]] { lines.filter { $0["type"] as? String == "message" } }
        var status: [String: Any] { lines.last ?? [:] }
        var cursor: String? { status["cursor"] as? String }
        var ids: [String] { messages.compactMap { $0["native_id"] as? String } }
        func body(_ id: String) -> String? { messages.first { $0["native_id"] as? String == id }?["body"] as? String }

        init(_ bytes: Data) throws {
            self.bytes = bytes
            lines = try bytes.split(separator: 10).map {
                try XCTUnwrap(JSONSerialization.jsonObject(with: Data($0)) as? [String: Any])
            }
        }
    }

    private let now = Date(timeIntervalSince1970: 1_797_238_800)
    private var nowNs: Int64 { (1_797_238_800 - 978_307_200) * 1_000_000_000 }
    private let minute: Int64 = 60_000_000_000
    private let day: Int64 = 86_400_000_000_000

    private func sql(_ store: URL, _ statement: String, blob: Data? = nil) throws {
        var db: OpaquePointer?
        guard sqlite3_open(store.path, &db) == SQLITE_OK, let db else { throw ChannelReadError.storeUnreadable }
        defer { sqlite3_close(db) }
        guard let blob else {
            guard sqlite3_exec(db, statement, nil, nil, nil) == SQLITE_OK else {
                XCTFail(String(cString: sqlite3_errmsg(db)))
                throw ChannelReadError.storeUnreadable
            }
            return
        }
        var prepared: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, statement, -1, &prepared, nil), SQLITE_OK)
        defer { sqlite3_finalize(prepared) }
        _ = blob.withUnsafeBytes {
            sqlite3_bind_blob(prepared, 1, $0.baseAddress, Int32($0.count), unsafeBitCast(-1, to: sqlite3_destructor_type.self))
        }
        XCTAssertEqual(sqlite3_step(prepared), SQLITE_DONE)
    }

    private func makeStore() throws -> URL {
        let store = try makeTempDir().appendingPathComponent("chat.db")
        try sql(store, """
            CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, service_name TEXT, display_name TEXT);
            CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
            CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT, text TEXT, attributedBody BLOB,
                message_summary_info BLOB, handle_id INTEGER DEFAULT 1, is_from_me INTEGER DEFAULT 0, service TEXT,
                date INTEGER, date_edited INTEGER DEFAULT 0, date_retracted INTEGER DEFAULT 0,
                item_type INTEGER DEFAULT 0, associated_message_type INTEGER DEFAULT 0);
            CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
            CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, mime_type TEXT, uti TEXT,
                transfer_name TEXT, total_bytes INTEGER);
            CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
            INSERT INTO handle VALUES (1, '+15550101');
            INSERT INTO chat VALUES (1, 'iMessage;+;team', 'iMessage', 'Team');
            INSERT INTO chat VALUES (2, 'SMS;-;+15550199', 'SMS', NULL);
            """)
        return store
    }

    private func add(_ row: Int, _ text: String, chats: [Int] = [1], to store: URL) throws {
        try sql(store, """
            INSERT INTO message (ROWID, guid, text, date) VALUES (\(row), 'm-\(row)', '\(text)', \(nowNs - day + Int64(row)));
            """ + chats.map { "INSERT INTO chat_message_join VALUES (\($0), \(row));" }.joined())
    }

    /// As the store keeps an edit: `text` is cleared and the new version is in `attributedBody`.
    private func edit(_ row: Int, _ text: String, at: Int64, in store: URL) throws {
        try sql(store, """
            UPDATE message SET text = NULL, date_edited = \(at), attributedBody = ?1 WHERE ROWID = \(row)
            """, blob: archived(text))
    }

    /// As the store keeps an unsent message: only the summary says so, and `date_retracted` stays 0.
    private func unsend(_ row: Int, at: Int64, in store: URL) throws {
        let summary = try PropertyListSerialization.data(
            fromPropertyList: ["otr": ["0": ["lo": 0, "le": 5]], "rp": [0]], format: .binary, options: 0)
        try sql(store, """
            UPDATE message SET text = NULL, attributedBody = NULL, date_edited = \(at), message_summary_info = ?1
            WHERE ROWID = \(row)
            """, blob: summary)
    }

    private func archived(_ text: String) throws -> Data {
        // Messages writes this format, and only the old archiver still makes it.
        let archiver = try XCTUnwrap(NSClassFromString("NSArchiver") as? NSObject.Type)
        let data = archiver.perform(NSSelectorFromString("archivedDataWithRootObject:"), with: NSAttributedString(string: text))
        return try XCTUnwrap(data?.takeUnretainedValue() as? Data)
    }

    private func pull(
        _ store: URL, _ cursor: String? = nil, excluded: [String] = [], limits: MessagesPull.Limits = .init(), at: Date? = nil
    ) throws -> Pass {
        let read = try MessagesPull.read(
            config: .init(storePath: store.path), cursor: cursor, excludedRooms: excluded, now: at ?? now, limits: limits)
        return try Pass(ChannelPlugin.batch(source: "imessage/owner", messages: read.lines, status: read.status))
    }

    // MARK: - Contract

    func testABatchFollowsTheContract() throws {
        let store = try makeStore()
        try add(1, "The launch moved", to: store)
        try add(2, "", to: store)
        try sql(store, """
            UPDATE message SET is_from_me = 1 WHERE ROWID = 2;
            INSERT INTO attachment VALUES (1, '~/Library/Messages/x/plan.pdf', 'application/pdf', NULL, NULL, 2048);
            INSERT INTO attachment VALUES (2, 'a.pluginPayloadAttachment', NULL, NULL, NULL, 1);
            INSERT INTO message_attachment_join VALUES (2, 1);
            INSERT INTO message_attachment_join VALUES (2, 2);
            INSERT INTO message (ROWID, guid, text, date, associated_message_type) VALUES (3, 'r-1', 'Loved it', 1, 2000);
            INSERT INTO chat_message_join VALUES (1, 3);
            """)
        let pass = try pull(store)
        XCTAssertEqual(pass.lines.first as NSDictionary?, ["type": "batch", "version": 1, "source": "imessage/owner"])
        XCTAssertEqual(pass.messages.first as NSDictionary?, [
            "type": "message", "room": "iMessage;+;team", "room_name": "Team", "native_id": "m-1",
            "author": ["id": "+15550101"], "timestamp_us": (nowNs - day + 1) / 1000 + 978_307_200_000_000,
            "body": "The launch moved", "attachments": [Any](),
        ])
        // The reaction is no message, and the attachment does not tell its path.
        XCTAssertEqual(pass.ids, ["m-1", "m-2"])
        XCTAssertEqual(pass.messages.last?["author"] as? [String: String], ["id": "me"])
        XCTAssertEqual(pass.messages.last?["attachments"] as? NSArray,
                       [["name": "plan.pdf", "kind": "application/pdf", "size": 2048]])
        XCTAssertEqual(pass.status["status"] as? String, "ok")

        let next = try pull(store, pass.cursor)
        XCTAssertEqual(next.ids, [])
        XCTAssertEqual(next.status["status"] as? String, "ok")
    }

    func testAMessageWithoutReadableTextMakesThePassPartial() throws {
        let store = try makeStore()
        try add(1, "", to: store)
        try add(2, "Readable", to: store)
        let pass = try pull(store)
        XCTAssertEqual(pass.ids, ["m-2"])
        XCTAssertEqual(pass.status["status"] as? String, "partial")
        XCTAssertEqual(try pull(store, pass.cursor).status["status"] as? String, "ok")
    }

    func testAMessageAheadOfTheClockIsNotLost() throws {
        let store = try makeStore()
        try add(1, "From a phone with a wrong clock", to: store)
        try sql(store, "UPDATE message SET date = \(nowNs + day)")
        // The core refuses a time more than five minutes ahead, and the cursor passes the message.
        XCTAssertEqual(try pull(store).messages.first?["timestamp_us"] as? Int64, nowNs / 1000 + 978_307_200_000_000)
    }

    // MARK: - Edits

    func testAnEditAndAnUnsendAreHandedInOnceWithTheirTime() throws {
        let store = try makeStore()
        for row in 1...3 { try add(row, "First \(row)", to: store) }
        let first = try pull(store)
        XCTAssertEqual(first.ids, ["m-1", "m-2", "m-3"])

        try edit(1, "Corrected", at: nowNs - 2 * minute, in: store)
        try unsend(2, at: nowNs - minute, in: store)
        let second = try pull(store, first.cursor)
        XCTAssertEqual(second.ids, ["m-1", "m-2"])
        XCTAssertEqual(second.body("m-1"), "Corrected")
        XCTAssertEqual(second.body("m-2"), "")
        XCTAssertEqual(second.messages.map { $0["edited_us"] as? Int64 }, [2, 1].map {
            (nowNs - $0 * minute) / 1000 + 978_307_200_000_000
        })
        XCTAssertEqual(try pull(store, second.cursor).ids, [])

        // A change that reached this Mac late is older than one already handed in. Another edit of a message is a new change.
        try sql(store, "UPDATE message SET text = NULL, date_retracted = \(nowNs - 30 * minute) WHERE ROWID = 3")
        try edit(1, "Corrected again", at: nowNs, in: store)
        let third = try pull(store, second.cursor)
        XCTAssertEqual(third.ids, ["m-3", "m-1"])
        XCTAssertEqual(third.body("m-3"), "")
        XCTAssertEqual(third.body("m-1"), "Corrected again")
        XCTAssertEqual(try pull(store, third.cursor).ids, [])
    }

    func testAnEditWithoutReadableTextNeverErasesTheMessage() throws {
        let store = try makeStore()
        try add(1, "Keep me", to: store)
        try add(2, "Old", to: store)
        let first = try pull(store)
        try sql(store, "UPDATE message SET text = NULL, date_edited = \(nowNs - minute) WHERE ROWID = 1")
        let history = try PropertyListSerialization.data(fromPropertyList: [
            "otr": ["0": ["lo": 0, "le": 3]], "ec": ["0": [["d": 1, "t": archived("Old")], ["d": 2, "t": archived("New")]]],
        ], format: .binary, options: 0)
        try sql(store, """
            UPDATE message SET text = NULL, date_edited = \(nowNs - minute), message_summary_info = ?1 WHERE ROWID = 2
            """, blob: history)
        let second = try pull(store, first.cursor)
        XCTAssertEqual(second.ids, ["m-2"])
        XCTAssertEqual(second.body("m-2"), "New")
        XCTAssertEqual(second.status["status"] as? String, "partial")
    }

    func testManyEditsKeepTheCursorSmallWithoutAGapOrARepeat() throws {
        let store = try makeStore()
        let rows = 1...(MessagesPull.maxHandedIn * 2 + 40)
        try sql(store, "BEGIN;" + rows.map {
            """
            INSERT INTO message (ROWID, guid, text, date) VALUES (\($0), 'm-\($0)', 'x', \(nowNs - day));
            INSERT INTO chat_message_join VALUES (1, \($0));
            """
        }.joined() + "COMMIT;")
        var cursor = try pull(store).cursor
        try sql(store, "UPDATE message SET date_edited = \(nowNs - day) + ROWID * 1000")
        var ids: [String] = []
        for _ in rows {
            let pass = try pull(store, cursor, limits: .init(messages: 100))
            if pass.ids.isEmpty { break }
            ids += pass.ids
            cursor = pass.cursor
            XCTAssertLessThan(try XCTUnwrap(cursor).utf8.count, 16 * 1024)
        }
        XCTAssertEqual(ids, rows.map { "m-\($0)" })
        // Later passes forget changes older than the window, and still hand in nothing twice.
        let later = try pull(store, cursor, at: now.addingTimeInterval(30 * 86_400))
        XCTAssertEqual(later.ids, [])
        XCTAssertEqual(try MessagesPull.Cursor.parse(later.cursor).handedIn, [])
        XCTAssertEqual(try pull(store, later.cursor).ids, [])
    }

    func testChangesOfOneMomentKeepTheCursorSmallToo() throws {
        let store = try makeStore()
        let rows = 1...(MessagesPull.maxHandedIn * 3)
        try sql(store, "BEGIN;" + rows.map {
            """
            INSERT INTO message (ROWID, guid, text, date) VALUES (\($0), 'm-\($0)', 'x', \(nowNs - day));
            INSERT INTO chat_message_join VALUES (1, \($0));
            """
        }.joined() + "COMMIT;")
        var cursor = try pull(store).cursor
        try sql(store, "UPDATE message SET date_edited = \(nowNs - minute)")
        var ids: [String] = []
        for _ in 1...4 {
            let pass = try pull(store, cursor, limits: .init(messages: MessagesPull.maxHandedIn + 100))
            ids += pass.ids
            cursor = pass.cursor
            XCTAssertLessThanOrEqual(try MessagesPull.Cursor.parse(cursor).handedIn.count, MessagesPull.maxHandedIn)
        }
        XCTAssertEqual(ids, rows.map { "m-\($0)" })
    }

    // MARK: - Limits

    func testAFullBatchGoesOnFromItsCursor() throws {
        let store = try makeStore()
        // Row 3 is in two rooms. Both have to come before the cursor passes it.
        for row in 1...7 { try add(row, "Message \(row)", chats: row == 3 ? [1, 2] : [1], to: store) }
        var cursor: String?
        var batches: [[String]] = []
        repeat {
            let pass = try pull(store, cursor, limits: .init(messages: 3))
            cursor = pass.cursor
            batches.append(pass.ids)
        } while batches.last?.isEmpty == false && batches.count < 10
        XCTAssertEqual(batches, [["m-1", "m-2"], ["m-3", "m-3", "m-4"], ["m-5", "m-6", "m-7"], []])

        let bytes = try pull(store, nil, limits: .init(bytes: 400))
        XCTAssertEqual(bytes.ids, ["m-1", "m-2"])
    }

    func testNoLineIsLongerThanTheContractAllows() throws {
        let store = try makeStore()
        try add(1, "Short", to: store)
        try add(2, "", to: store)
        try add(3, "After", to: store)
        // Each quote takes two bytes of JSON, and the cut must not split a character.
        let long = String(repeating: "\"한", count: 300_000)
        try sql(store, "UPDATE message SET text = NULL, attributedBody = ?1 WHERE ROWID = 2", blob: archived(long))
        let pass = try pull(store)
        XCTAssertEqual(pass.ids, ["m-1", "m-2", "m-3"])
        for line in pass.bytes.split(separator: 10) { XCTAssertLessThan(line.count, 1024 * 1024) }
        let body = try XCTUnwrap(pass.body("m-2"))
        XCTAssertTrue(body.hasSuffix("... [truncated]"))
        XCTAssertTrue(long.hasPrefix(body.dropLast("... [truncated]".count)))
        XCTAssertGreaterThan(body.utf8.count, 700_000)

        // The JSON of this one is over the limit by more bytes than the text has.
        let quotes = String(repeating: "\"", count: 1_200_000)
        try sql(store, "UPDATE message SET attributedBody = ?1 WHERE ROWID = 2", blob: archived(quotes))
        let escaped = try pull(store)
        XCTAssertEqual(escaped.status["status"] as? String, "ok")
        XCTAssertGreaterThan(try XCTUnwrap(escaped.body("m-2")).utf8.count, 500_000)

        // The cut may fall between the parts of one visible character.
        let family = String(repeating: "\u{1F469}\u{200D}\u{1F467}", count: 120_000)
        try sql(store, "UPDATE message SET attributedBody = ?1 WHERE ROWID = 2", blob: archived(family))
        XCTAssertEqual(try pull(store).body("m-2")?.hasSuffix("... [truncated]"), true)
        for line in escaped.bytes.split(separator: 10) { XCTAssertLessThan(line.count, 1024 * 1024) }
    }

    func testAttributedTextOfEveryLength() throws {
        for count in [1, 127, 128, 300, 40_000, 70_000] {
            let text = String(repeating: "a", count: count)
            XCTAssertEqual(MessagesReader.attributedText(try archived(text)), text, "\(count)")
        }
        XCTAssertNil(MessagesReader.attributedText(Data("NSString\u{1}+".utf8)))
    }

    // MARK: - Exclusions

    func testAnExcludedRoomIsNeverRead() throws {
        let store = try makeStore()
        try add(1, "Open", to: store)
        try add(2, "Private code", chats: [2], to: store)
        try add(3, "In both", chats: [1, 2], to: store)
        let room = "SMS;-;+15550199"
        let first = try pull(store, excluded: [room])
        XCTAssertEqual(first.ids, ["m-1", "m-3"])
        XCTAssertFalse(String(decoding: first.bytes, as: UTF8.self).contains(room))

        try edit(2, "New private code", at: nowNs - minute, in: store)
        try add(4, "Also private", chats: [2], to: store)
        let second = try pull(store, first.cursor, excluded: [room])
        XCTAssertEqual(second.ids, [])
        // What came while the room was left out stays out after it is let in again.
        try add(5, "Open again", chats: [2], to: store)
        XCTAssertFalse(try pull(store, second.cursor).ids.contains("m-4"))
    }

    // MARK: - Command

    /// Runs the built command as the core does: without the environment of the test, and one line on standard input.
    private func runPlugin(_ line: String, home: String) throws -> (output: Data, status: Int32) {
        let process = Process()
        process.executableURL = Bundle(for: Self.self).bundleURL.deletingLastPathComponent()
            .appendingPathComponent("lina-helperctl")
        process.arguments = ["channel-plugin"]
        process.environment = ["LINA_HELPER_HOME": home]
        let input = Pipe(), output = Pipe()
        process.standardInput = input; process.standardOutput = output; process.standardError = FileHandle.nullDevice
        try process.run()
        try input.fileHandleForWriting.write(contentsOf: Data(line.utf8))
        let data = try output.fileHandleForReading.readToEnd() ?? Data()
        process.waitUntilExit()
        return (data, process.terminationStatus)
    }

    /// Answers one connection as the helper does under `policy`.
    private func serve(_ policy: Policy, store: String, home: String) throws {
        try FileManager.default.createDirectory(atPath: home + "/run", withIntermediateDirectories: true)
        let listener = try bindUnixListener(at: home + "/run/helper.sock", backlog: 1)
        let dispatcher = ActionDispatcher(actions: [ChannelPlugin.actionName: ChannelPlugin.action(messages: .init(storePath: store))])
        DispatchQueue.global().async {
            defer { close(listener); unlink(home + "/run/helper.sock") }
            guard (try? Transport.wait(listener, events: Int16(POLLIN), deadline: ProcessInfo.processInfo.systemUptime + 5)) != nil
            else { return }
            let client = accept(listener, nil, nil)
            defer { close(client) }
            guard (try? Transport.prepare(client)) != nil, let line = try? Transport.readLine(client),
                  let request = try? Request.decode(line) else { return }
            try? Transport.write(dispatcher.dispatch(request, policy: policy).line(), to: client)
        }
    }

    private let request = #"{"type":"read","version":1,"source":"imessage/owner","cursor":null,"excluded_rooms":[]}"# + "\n"

    func testTheCommandRelaysABatchAndEveryFailureNamesItsSource() throws {
        let store = try makeStore()
        // More than a pipe or a socket takes at once.
        for row in 1...40 { try add(row, String(repeating: "Text \"\(row)\" ", count: 1_000), to: store) }
        let granted = parsePolicy(#"{"actions":{"channels.pull":{}}}"#)
        let home = try makeSocketHome(prefix: "lh-pl-")

        try serve(granted, store: store.path, home: home)
        let good = try runPlugin(request, home: home)
        XCTAssertEqual(good.status, 0)
        let pass = try Pass(good.output)
        XCTAssertEqual(pass.ids.count, 40)
        XCTAssertEqual(pass.status["status"] as? String, "ok")

        func failure(_ line: String) throws -> [NSDictionary] {
            let run = try runPlugin(line, home: home)
            XCTAssertEqual(run.status, 1)
            return try Pass(run.output).lines.map { $0 as NSDictionary }
        }
        func failed(_ code: String) -> [NSDictionary] {
            [["type": "batch", "version": 1, "source": "imessage/owner"], ["type": "status", "status": "failed", "code": code]]
        }
        // The grant for the push alone does not hand content to a local command.
        try serve(parsePolicy(#"{"actions":{"channels.read":{}}}"#), store: store.path, home: home)
        XCTAssertEqual(try failure(request), failed("grant_refused"))
        try serve(granted, store: store.path, home: home)
        XCTAssertEqual(try failure(request.replacingOccurrences(of: "null", with: #""not a cursor""#)), failed("bad_request"))
        try serve(granted, store: store.path + "-missing", home: home)
        XCTAssertEqual(try failure(request), failed("unavailable"))
        // No helper runs.
        XCTAssertEqual(try failure(request), failed("unavailable"))
        // Without the list of excluded rooms nothing may be read, and without a source there is no batch.
        let broken = try runPlugin(#"{"type":"read","version":1,"source":"imessage/owner"}"# + "\n", home: home)
        XCTAssertEqual(broken.output, Data())
        XCTAssertEqual(broken.status, 1)
    }

    func testAStoreWithoutFullDiskAccessIsARefusedGrant() throws {
        let store = try makeStore()
        XCTAssertEqual(chmod(store.path, 0), 0)
        defer { chmod(store.path, 0o600) }
        assertHelperError(.permissionMissing, detail: "full_disk_access") {
            _ = try ChannelPlugin.action(messages: .init(storePath: store.path)).run(testContext(["request": .string(request)]))
        }
        XCTAssertEqual(ChannelPlugin.failureCode(.permissionMissing), "grant_refused")
    }
}
