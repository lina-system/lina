import CommonCrypto
import Darwin
import Foundation

/// Pure-CommonCrypto SQLCipher v4 page decryptor and KakaoTalk key derivation.
/// Implements SQLCipher v4 defaults: 4096-byte pages, PBKDF2-HMAC-SHA512 (256,000 rounds for
/// passphrases; 2 rounds with salt XOR 0x3a for HMAC keys), and per-page HMAC-SHA512.
/// Keys exist only in memory for the duration of a pass and are wiped via `zeroBytes`.
public enum SQLCipherDecryptor {
    public enum KeyMode: Equatable, Sendable {
        /// Pre-derived 32-byte encryption key (`PRAGMA key = "x'<64-hex>'"`).
        /// Used directly as the AES-256-CBC key; the HMAC key is derived via PBKDF2-HMAC-SHA512.
        case rawKey
        /// Passphrase bytes (`PRAGMA key = '...'`).
        /// Derived via PBKDF2-HMAC-SHA512 (`iterations` defaults to SQLCipher v4's 256,000).
        case passphrase(iterations: UInt32 = SQLCipherDecryptor.v4KDFIterations)
    }

    public static let defaultPageSize = 4096
    public static let v4KDFIterations: UInt32 = 256_000
    public static let v4FastKDFIterations: UInt32 = 2
    public static let hmacSaltMask: UInt8 = 0x3a
    public static let kakaoKDFRounds: UInt32 = 100_000
    public static let keyLength = 32
    public static let saltLength = 16
    public static let ivLength = 16
    public static let hmacLength = Int(CC_SHA512_DIGEST_LENGTH) // 64
    public static let reserveLength = ivLength + hmacLength // 80
    private static let sqliteHeader = Data("SQLite format 3\0".utf8)

    /// Derives the 32-byte KakaoTalk store key on this Mac from its hardware UUID and account user ID
    /// using PBKDF2-HMAC-SHA256 with 100,000 rounds. Held in memory only.
    public static func deriveKakaoKey(hardwareUUID: String, userID: String) throws -> [UInt8] {
        guard !hardwareUUID.isEmpty, !userID.isEmpty else {
            throw ChannelReadError.keyMismatch
        }
        return try pbkdf2(
            algorithm: CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256),
            password: Array(hardwareUUID.utf8),
            salt: Array(userID.utf8),
            rounds: kakaoKDFRounds,
            length: keyLength
        )
    }

    public static func zeroBytes(_ bytes: inout [UInt8]) {
        guard !bytes.isEmpty else { return }
        let count = bytes.count
        bytes.withUnsafeMutableBytes { ptr in
            if let base = ptr.baseAddress {
                _ = memset_s(base, count, 0, count)
            }
        }
    }

    /// Decrypts a SQLCipher v4 database (and optional `-wal` file) completely in memory.
    /// Verifies HMAC-SHA512 on every page and throws `ChannelReadError.keyMismatch` on any mismatch.
    public static func decryptDatabase(
        mainData: Data,
        walData: Data? = nil,
        key: [UInt8],
        keyMode: KeyMode = .rawKey,
        pageSize: Int = defaultPageSize
    ) throws -> Data {
        guard pageSize >= 512,
              pageSize % 512 == 0,
              mainData.count >= pageSize,
              mainData.count % pageSize == 0 else {
            throw ChannelReadError.keyMismatch
        }

        let salt = Array(mainData[0..<saltLength])
        var (encKey, hmacKey) = try derivePageKeys(key: key, salt: salt, keyMode: keyMode)
        defer {
            zeroBytes(&encKey)
            zeroBytes(&hmacKey)
        }

        let pageCount = mainData.count / pageSize
        var plain = Data(capacity: mainData.count)
        for index in 0..<pageCount {
            let pgno = UInt32(index + 1)
            let start = index * pageSize
            let page = mainData[start..<(start + pageSize)]
            let decrypted = try decryptPage(
                page,
                pageNumber: pgno,
                pageSize: pageSize,
                encKey: encKey,
                hmacKey: hmacKey
            )
            plain.append(decrypted)
        }

        guard plain.count >= 24, plain.prefix(saltLength) == sqliteHeader else {
            throw ChannelReadError.keyMismatch
        }

        if let walData, walData.count >= 32 {
            try applyEncryptedWAL(
                walData,
                into: &plain,
                pageSize: pageSize,
                encKey: encKey,
                hmacKey: hmacKey
            )
        }

        // sqlite3_deserialize uses the in-memory VFS, which cannot open WAL-marked databases
        // (header bytes 18 and 19 == 2). Normalize to rollback-journal format (1) after WAL
        // frames are merged so read-only queries succeed.
        if plain.count >= 20 {
            if plain[18] == 2 { plain[18] = 1 }
            if plain[19] == 2 { plain[19] = 1 }
        }

        return plain
    }

    /// Encrypts a plain SQLite database (with reserve_bytes = 80) into SQLCipher v4 format for tests.
    static func encryptDatabase(
        plainSQLite: Data,
        key: [UInt8],
        salt: Data,
        keyMode: KeyMode = .rawKey,
        pageSize: Int = defaultPageSize
    ) throws -> Data {
        guard salt.count == saltLength,
              plainSQLite.count >= pageSize,
              plainSQLite.count % pageSize == 0 else {
            throw ChannelReadError.storeUnreadable
        }
        let saltBytes = Array(salt)
        var (encKey, hmacKey) = try derivePageKeys(key: key, salt: saltBytes, keyMode: keyMode)
        defer {
            zeroBytes(&encKey)
            zeroBytes(&hmacKey)
        }

        let pageCount = plainSQLite.count / pageSize
        var out = Data(capacity: plainSQLite.count)
        for index in 0..<pageCount {
            let pgno = UInt32(index + 1)
            let start = index * pageSize
            let page = plainSQLite[start..<(start + pageSize)]
            let encrypted = try encryptPage(
                page,
                pageNumber: pgno,
                salt: saltBytes,
                pageSize: pageSize,
                encKey: encKey,
                hmacKey: hmacKey
            )
            out.append(encrypted)
        }
        return out
    }

    /// Encrypts a plain SQLite `-wal` file's page frames into SQLCipher v4 format for tests.
    static func encryptWAL(
        plainWAL: Data,
        key: [UInt8],
        salt: Data,
        keyMode: KeyMode = .rawKey,
        pageSize: Int = defaultPageSize
    ) throws -> Data {
        guard salt.count == saltLength,
              plainWAL.count >= 32 else {
            throw ChannelReadError.storeUnreadable
        }
        let saltBytes = Array(salt)
        var (encKey, hmacKey) = try derivePageKeys(key: key, salt: saltBytes, keyMode: keyMode)
        defer {
            zeroBytes(&encKey)
            zeroBytes(&hmacKey)
        }

        var out = Data(capacity: plainWAL.count)
        out.append(plainWAL[plainWAL.startIndex..<(plainWAL.startIndex + 32)])
        let frameSize = 24 + pageSize
        var pos = 32
        while pos + frameSize <= plainWAL.count {
            let frameHeader = plainWAL[(plainWAL.startIndex + pos)..<(plainWAL.startIndex + pos + 24)]
            let pgno = readBE32(plainWAL, at: pos)
            let pageSlice = plainWAL[(plainWAL.startIndex + pos + 24)..<(plainWAL.startIndex + pos + frameSize)]
            let encrypted = try encryptPage(
                pageSlice,
                pageNumber: pgno,
                salt: saltBytes,
                pageSize: pageSize,
                encKey: encKey,
                hmacKey: hmacKey
            )
            out.append(frameHeader)
            out.append(encrypted)
            pos += frameSize
        }
        return out
    }

    private static func decryptPage(
        _ page: Data,
        pageNumber: UInt32,
        pageSize: Int,
        encKey: [UInt8],
        hmacKey: [UInt8]
    ) throws -> Data {
        let offset = pageNumber == 1 ? saltLength : 0
        let cipherEnd = pageSize - reserveLength
        let ivEnd = cipherEnd + ivLength
        let ciphertext = page[page.startIndex + offset ..< page.startIndex + cipherEnd]
        let iv = page[page.startIndex + cipherEnd ..< page.startIndex + ivEnd]
        let storedHmac = page[page.startIndex + ivEnd ..< page.startIndex + pageSize]

        let computed = pageHMAC(ciphertext: ciphertext, iv: iv, pageNumber: pageNumber, hmacKey: hmacKey)
        guard constantTimeEqual(computed, Array(storedHmac)) else {
            throw ChannelReadError.keyMismatch
        }

        let decrypted = try aes256CBC(
            operation: CCOperation(kCCDecrypt),
            input: Array(ciphertext),
            key: encKey,
            iv: Array(iv)
        )

        var out = Data(capacity: pageSize)
        if pageNumber == 1 {
            out.append(sqliteHeader)
        }
        out.append(contentsOf: decrypted)
        out.append(Data(count: reserveLength))
        return out
    }

    private static func encryptPage(
        _ page: Data,
        pageNumber: UInt32,
        salt: [UInt8],
        pageSize: Int,
        encKey: [UInt8],
        hmacKey: [UInt8]
    ) throws -> Data {
        let offset = pageNumber == 1 ? saltLength : 0
        let cipherEnd = pageSize - reserveLength
        let plaintext = Array(page[page.startIndex + offset ..< page.startIndex + cipherEnd])
        var iv = [UInt8](repeating: 0, count: ivLength)
        guard SecRandomCopyBytes(kSecRandomDefault, ivLength, &iv) == errSecSuccess else {
            throw ChannelReadError.storeUnreadable
        }
        let ciphertext = try aes256CBC(
            operation: CCOperation(kCCEncrypt),
            input: plaintext,
            key: encKey,
            iv: iv
        )
        let hmac = pageHMAC(ciphertext: Data(ciphertext), iv: Data(iv), pageNumber: pageNumber, hmacKey: hmacKey)
        var out = Data(capacity: pageSize)
        if pageNumber == 1 {
            out.append(contentsOf: salt)
        }
        out.append(contentsOf: ciphertext)
        out.append(contentsOf: iv)
        out.append(contentsOf: hmac)
        return out
    }

    private static func applyEncryptedWAL(
        _ walData: Data,
        into plain: inout Data,
        pageSize: Int,
        encKey: [UInt8],
        hmacKey: [UInt8]
    ) throws {
        let magic = readBE32(walData, at: 0)
        guard magic == 0x377f0682 || magic == 0x377f0683 else { return }
        let walPageSize = Int(readBE32(walData, at: 8))
        guard walPageSize == pageSize else { return }
        let salt1 = readBE32(walData, at: 16)
        let salt2 = readBE32(walData, at: 20)

        let frameSize = 24 + pageSize
        var pos = 32
        var pending: [(pgno: UInt32, data: Data)] = []

        while pos + frameSize <= walData.count {
            let pgno = readBE32(walData, at: pos)
            let dbSizePages = readBE32(walData, at: pos + 4)
            let frameSalt1 = readBE32(walData, at: pos + 8)
            let frameSalt2 = readBE32(walData, at: pos + 12)
            guard frameSalt1 == salt1, frameSalt2 == salt2, pgno >= 1 else { break }

            let pageSlice = walData[(pos + 24)..<(pos + frameSize)]
            let decrypted = try decryptPage(
                pageSlice,
                pageNumber: pgno,
                pageSize: pageSize,
                encKey: encKey,
                hmacKey: hmacKey
            )
            pending.append((pgno, decrypted))
            if dbSizePages > 0 {
                let targetSize = Int(dbSizePages) * pageSize
                if plain.count < targetSize {
                    plain.append(Data(count: targetSize - plain.count))
                } else if plain.count > targetSize {
                    plain.removeSubrange(targetSize..<plain.count)
                }
                for frame in pending {
                    let offset = Int(frame.pgno - 1) * pageSize
                    if offset + pageSize <= plain.count {
                        plain.replaceSubrange(offset..<(offset + pageSize), with: frame.data)
                    }
                }
                pending.removeAll()
            }
            pos += frameSize
        }
    }

    private static func pageHMAC(
        ciphertext: Data,
        iv: Data,
        pageNumber: UInt32,
        hmacKey: [UInt8]
    ) -> [UInt8] {
        var ctx = CCHmacContext()
        hmacKey.withUnsafeBytes { keyPtr in
            CCHmacInit(&ctx, CCHmacAlgorithm(kCCHmacAlgSHA512), keyPtr.baseAddress, hmacKey.count)
        }
        ciphertext.withUnsafeBytes { ptr in
            CCHmacUpdate(&ctx, ptr.baseAddress, ptr.count)
        }
        iv.withUnsafeBytes { ptr in
            CCHmacUpdate(&ctx, ptr.baseAddress, ptr.count)
        }
        var pgnoLE = pageNumber.littleEndian
        withUnsafeBytes(of: &pgnoLE) { ptr in
            CCHmacUpdate(&ctx, ptr.baseAddress, ptr.count)
        }
        var mac = [UInt8](repeating: 0, count: hmacLength)
        CCHmacFinal(&ctx, &mac)
        return mac
    }

    private static func derivePageKeys(
        key: [UInt8],
        salt: [UInt8],
        keyMode: KeyMode
    ) throws -> (encKey: [UInt8], hmacKey: [UInt8]) {
        var encKey: [UInt8]
        switch keyMode {
        case .rawKey:
            guard key.count == keyLength else {
                throw ChannelReadError.keyMismatch
            }
            encKey = key
        case .passphrase(let iterations):
            guard !key.isEmpty, iterations >= 1 else {
                throw ChannelReadError.keyMismatch
            }
            encKey = try pbkdf2(
                algorithm: CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA512),
                password: key,
                salt: salt,
                rounds: iterations,
                length: keyLength
            )
        }

        let hmacSalt = salt.map { $0 ^ hmacSaltMask }
        do {
            let hmacKey = try pbkdf2(
                algorithm: CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA512),
                password: encKey,
                salt: hmacSalt,
                rounds: v4FastKDFIterations,
                length: keyLength
            )
            return (encKey, hmacKey)
        } catch {
            zeroBytes(&encKey)
            throw error
        }
    }

    private static func pbkdf2(
        algorithm: CCPseudoRandomAlgorithm,
        password: [UInt8],
        salt: [UInt8],
        rounds: UInt32,
        length: Int
    ) throws -> [UInt8] {
        var derived = [UInt8](repeating: 0, count: length)
        let status = password.withUnsafeBytes { passPtr in
            salt.withUnsafeBytes { saltPtr in
                CCKeyDerivationPBKDF(
                    CCPBKDFAlgorithm(kCCPBKDF2),
                    passPtr.baseAddress?.assumingMemoryBound(to: Int8.self),
                    password.count,
                    saltPtr.baseAddress?.assumingMemoryBound(to: UInt8.self),
                    salt.count,
                    algorithm,
                    rounds,
                    &derived,
                    length
                )
            }
        }
        guard status == kCCSuccess else {
            throw ChannelReadError.keyMismatch
        }
        return derived
    }

    private static func aes256CBC(
        operation: CCOperation,
        input: [UInt8],
        key: [UInt8],
        iv: [UInt8]
    ) throws -> [UInt8] {
        var out = [UInt8](repeating: 0, count: input.count)
        var moved = 0
        let status = CCCrypt(
            operation,
            CCAlgorithm(kCCAlgorithmAES),
            0, // No padding: SQLCipher encrypts exact 16-byte-aligned page payloads.
            key,
            key.count,
            iv,
            input,
            input.count,
            &out,
            out.count,
            &moved
        )
        guard status == kCCSuccess, moved == input.count else {
            throw ChannelReadError.keyMismatch
        }
        return out
    }

    private static func constantTimeEqual(_ a: [UInt8], _ b: [UInt8]) -> Bool {
        guard a.count == b.count else { return false }
        var diff: UInt8 = 0
        for i in 0..<a.count {
            diff |= a[i] ^ b[i]
        }
        return diff == 0
    }

    private static func readBE32(_ data: Data, at offset: Int) -> UInt32 {
        let base = data.startIndex + offset
        return (UInt32(data[base]) << 24)
            | (UInt32(data[base + 1]) << 16)
            | (UInt32(data[base + 2]) << 8)
            | UInt32(data[base + 3])
    }
}
