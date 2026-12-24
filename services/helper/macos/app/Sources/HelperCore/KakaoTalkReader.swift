import Foundation
import IOKit
import SQLite3

public enum HardwareIdentity {
    /// Reads this Mac's `IOPlatformUUID` via IOKit. Held in memory only for key derivation.
    public static func platformUUID() -> String? {
        let service = IOServiceGetMatchingService(
            kIOMainPortDefault,
            IOServiceMatching("IOPlatformExpertDevice")
        )
        guard service != 0 else { return nil }
        defer { IOObjectRelease(service) }
        guard let cfValue = IORegistryEntryCreateCFProperty(
            service,
            "IOPlatformUUID" as CFString,
            kCFAllocatorDefault,
            0
        )?.takeRetainedValue() else {
            return nil
        }
        return cfValue as? String
    }
}

public struct KakaoTalkStoreConfig: Sendable {
    public let storePath: String
    public let userID: String
    public let pageSize: Int
    public let keyMode: SQLCipherDecryptor.KeyMode
    public let hardwareUUIDProvider: @Sendable () -> String?

    public init(
        storePath: String,
        userID: String,
        pageSize: Int = SQLCipherDecryptor.defaultPageSize,
        keyMode: SQLCipherDecryptor.KeyMode = .rawKey,
        hardwareUUIDProvider: @escaping @Sendable () -> String? = HardwareIdentity.platformUUID
    ) {
        self.storePath = storePath
        self.userID = userID
        self.pageSize = pageSize
        self.keyMode = keyMode
        self.hardwareUUIDProvider = hardwareUUIDProvider
    }
}

/// Reads KakaoTalk's encrypted SQLCipher store on this Mac from a read-only copy.
/// The key is derived in memory from the Mac's hardware UUID and account user ID (PBKDF2-SHA256,
/// 100,000 rounds), wiped immediately after decryption, and never stored, logged, or sent to core.
public enum KakaoTalkReader {
    public static func readNew(
        config: KakaoTalkStoreConfig,
        afterRowID: Int64,
        leftOut: Set<ChannelRoom> = []
    ) throws -> (messages: [ChannelMessage], nextRowID: Int64) {
        let result = try readNewRecords(config: config, afterRowID: afterRowID, leftOut: leftOut)
        return (result.records.map(\.message), result.nextRowID)
    }

    public static func readNewRecords(
        config: KakaoTalkStoreConfig,
        afterRowID: Int64,
        leftOut: Set<ChannelRoom>
    ) throws -> (records: [ChannelMessageRecord], nextRowID: Int64) {
        try StoreSnapshotCopy.withReadOnlyCopy(of: config.storePath) { snapshot in
            guard let hardwareUUID = config.hardwareUUIDProvider(), !hardwareUUID.isEmpty else {
                throw ChannelReadError.keyMismatch
            }
            let mainData: Data
            do {
                mainData = try Data(contentsOf: snapshot.mainFile)
            } catch {
                throw ChannelReadError.storeUnreadable
            }
            let walData = snapshot.walFile.flatMap { try? Data(contentsOf: $0) }

            var key = try SQLCipherDecryptor.deriveKakaoKey(
                hardwareUUID: hardwareUUID,
                userID: config.userID
            )
            defer { SQLCipherDecryptor.zeroBytes(&key) }

            let plainSQLite = try SQLCipherDecryptor.decryptDatabase(
                mainData: mainData,
                walData: walData,
                key: key,
                keyMode: config.keyMode,
                pageSize: config.pageSize
            )
            return try queryInMemory(
                plainSQLite: plainSQLite,
                accountID: config.userID,
                afterRowID: afterRowID,
                // Without the account: the mask can change it too. So a room left out under an earlier account of the
                // owner is skipped under this one as well.
                leftOut: Set(leftOut.map(\.room))
            )
        }
    }

    private static func queryInMemory(
        plainSQLite: Data,
        accountID: String,
        afterRowID: Int64,
        leftOut: Set<String>
    ) throws -> (records: [ChannelMessageRecord], nextRowID: Int64) {
        var db: OpaquePointer?
        guard sqlite3_open(":memory:", &db) == SQLITE_OK, let db else {
            if let db { sqlite3_close(db) }
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_close(db) }

        let size = Int64(plainSQLite.count)
        guard let rawMem = sqlite3_malloc64(UInt64(size)) else {
            throw ChannelReadError.storeUnreadable
        }
        plainSQLite.withUnsafeBytes { src in
            if let base = src.baseAddress {
                memcpy(rawMem, base, plainSQLite.count)
            }
        }
        let flags = UInt32(SQLITE_DESERIALIZE_FREEONCLOSE | SQLITE_DESERIALIZE_READONLY)
        let rc = sqlite3_deserialize(
            db,
            "main",
            rawMem.assumingMemoryBound(to: UInt8.self),
            size,
            size,
            flags
        )
        guard rc == SQLITE_OK else {
            sqlite3_free(rawMem)
            throw ChannelReadError.storeUnreadable
        }

        let sql = """
            SELECT
                m.ZLOGID,
                m.ZCHATID,
                c.ZTITLE,
                m.ZAUTHORID,
                u.ZNICKNAME,
                u.ZPHONENUMBER,
                m.ZSENTAT,
                m.ZMESSAGE,
                m.ZATTACHMENT
            FROM NTChatMessage AS m
            LEFT JOIN NTChat AS c ON c.ZCHATID = m.ZCHATID
            LEFT JOIN NTUser AS u ON u.ZUSERID = m.ZAUTHORID
            WHERE m.ZLOGID > ?1
              AND coalesce(CAST(m.ZCHATID AS TEXT), '0') NOT IN (SELECT value FROM json_each(?2))
            ORDER BY m.ZLOGID ASC
            """
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            throw ChannelReadError.storeUnreadable
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_int64(stmt, 1, afterRowID)
        try ChannelRoom.bind(leftOut, to: stmt, at: 2)

        var records: [ChannelMessageRecord] = []
        var maxRowID = afterRowID
        var stepResult = sqlite3_step(stmt)
        while stepResult == SQLITE_ROW {
            let logID = sqlite3_column_int64(stmt, 0)
            let chatID = sqliteText(stmt, 1) ?? String(sqlite3_column_int64(stmt, 1))
            let roomName = nonEmpty(sqliteText(stmt, 2))
            let authorID = sqliteText(stmt, 3) ?? String(sqlite3_column_int64(stmt, 3))
            let senderName = nonEmpty(sqliteText(stmt, 4))
            let senderPhone = nonEmpty(sqliteText(stmt, 5))
            let sentAt = sqlite3_column_double(stmt, 6)
            let text = sqliteText(stmt, 7) ?? ""
            let attachments = parseAttachments(sqliteText(stmt, 8))

            let ts = ChannelDateFormat.rfc3339(Date(timeIntervalSince1970: sentAt))
            let message = ChannelMessage(
                channel: "kakao",
                account: accountID,
                room: chatID,
                roomName: roomName,
                id: String(logID),
                sender: authorID,
                senderName: senderName,
                senderPhone: senderPhone,
                senderMail: nil,
                ts: ts,
                text: text,
                attachments: attachments
            )
            records.append(ChannelMessageRecord(rowID: logID, message: message))
            if logID > maxRowID {
                maxRowID = logID
            }
            stepResult = sqlite3_step(stmt)
        }
        guard stepResult == SQLITE_DONE else {
            throw ChannelReadError.storeUnreadable
        }
        return (records, maxRowID)
    }

    private static func sqliteText(_ stmt: OpaquePointer, _ index: Int32) -> String? {
        guard sqlite3_column_type(stmt, index) != SQLITE_NULL,
              let ptr = sqlite3_column_text(stmt, index) else {
            return nil
        }
        return String(cString: ptr)
    }

    private static func nonEmpty(_ value: String?) -> String? {
        guard let value, !value.isEmpty else { return nil }
        return value
    }

    private static func parseAttachments(_ raw: String?) -> [ChannelAttachment]? {
        guard let raw, !raw.isEmpty, let data = raw.data(using: .utf8) else { return nil }
        if let list = try? JSONDecoder().decode([ChannelAttachment].self, from: data), !list.isEmpty {
            return list
        }
        if let dict = try? JSONDecoder().decode([String: String].self, from: data),
           let name = dict["name"], !name.isEmpty {
            let kind = dict["kind"] ?? "file"
            return [ChannelAttachment(name: name, kind: kind)]
        }
        return nil
    }
}
