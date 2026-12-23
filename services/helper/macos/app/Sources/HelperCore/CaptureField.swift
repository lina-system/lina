import Foundation

/// What is read about a focused element before its content may be read.
struct FieldMetadata: Equatable, Sendable {
    var role: String
    var subrole: String?
    /// Text a person sees as the element's name: title, description, placeholder.
    var labels: [String]
    /// Names only a developer sees. They can mark a field as protected but never vouch for it.
    var identifiers: [String] = []
    var site: CaptureSite

    enum Kind: Equatable { case eligible(CaptureField), protected, unknown }

    /// Protected and unknown fields are handled alike: nothing is read, timed, counted or recorded.
    var kind: Kind {
        guard subrole != "AXSecureTextField", role != "AXSecureTextField" else { return .protected }
        guard ["AXTextField", "AXTextArea", "AXComboBox"].contains(role), site != .unknown else { return .unknown }
        let names = labels.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        if (names + identifiers).contains(where: Self.namesProtectedField) { return .protected }
        // A one-line field that does not say what it is may be a card or password field.
        if names.isEmpty && role != "AXTextArea" { return .unknown }
        return .eligible(CaptureField(role: role, name: names.first, site: site))
    }

    // English and Korean names, and the word for "password" in five more languages. A field named in
    // any other language is not recognized. A space also matches where the name is written without it.

    /// Matched as whole words, because they also stand inside ordinary words.
    private static let protectedWords = [
        // Passwords and codes
        "pass", "pwd", "pw", "pin", "otp", "totp", "secret", "api key", "private key",
        "security code", "verification code", "one time code", "digit code", "recovery code", "backup code",
        "seed phrase", "recovery phrase",
        // Cards, accounts and payment
        "cc", "card", "credit", "debit", "cvv", "cvc", "csc", "payment", "billing",
        "exp", "expiry", "expiration", "mm / yy", "mm / yyyy",
        "account number", "account no", "routing", "sort code", "iban", "bic", "swift",
        // National ID numbers
        "ssn", "social security",
    ]
    /// Matched anywhere, also inside an identifier in one case such as `newpassword`.
    private static let protectedParts = [
        "password", "passwd", "passcode", "passphrase",
        "cardnumber", "cardno", "creditcard", "accountnumber", "accountno", "apikey",
        "비밀 번호", "비번", "암호", "패스워드", "핀 번호", "인증 번호", "인증 코드", "일회용 번호", "일회용 코드", "보안 코드",
        "카드", "유효 기간", "계좌", "결제", "주민 번호", "주민 등록 번호", "외국인 등록 번호",
        "passwort", "mot de passe", "contraseña", "パスワード", "密码",
    ]
    private static let protectedPattern: String = {
        func either(_ names: [String]) -> String { names.joined(separator: "|").replacingOccurrences(of: " ", with: " ?") }
        return "(?:^|[^a-z])(?:\(either(protectedWords)))(?:$|[^a-z])|\(either(protectedParts))"
    }()

    private static func namesProtectedField(_ name: String) -> Bool {
        // Split `cardNumber`, `CVVCode`, `card_number` and `cc-number` into words before matching.
        name.precomposedStringWithCanonicalMapping
            .replacingOccurrences(of: "([a-z])([A-Z])|([A-Z])(?=[A-Z][a-z])", with: "$1$3 $2", options: .regularExpression)
            .replacingOccurrences(of: "[-_.0-9 ]+", with: " ", options: .regularExpression)
            .lowercased()
            .range(of: protectedPattern, options: .regularExpression) != nil
    }
}

struct FieldContent: Equatable, Sendable {
    enum Composition: Equatable, Sendable {
        case none
        /// UTF-16 range of the text the input method has not committed yet.
        case marked(NSRange)
        /// The app does not say whether text is still being composed.
        case unknown
    }
    var value: String
    var composition: Composition

    /// The committed text, the uncommitted part, and where that part stands in the committed text.
    var parts: (committed: [Character], marked: [Character], markedAt: Int) {
        guard case .marked(let range) = composition, let marked = Range(range, in: value) else { return (Array(value), [], 0) }
        let before = Array(value[..<marked.lowerBound])
        return (before + value[marked.upperBound...], Array(value[marked]), before.count)
    }
}

/// Follows which characters of one field the person typed. It keeps the field's current text and
/// the typed ranges in it, so no history of edits exists at any point.
///
/// Keys vouch for text by number only: the composed text they commit, a character each, and one more,
/// as for a closing bracket or a Hangul syllable that splits in two. The app wrote a longer
/// insertion, as with a terminal's output or a completion.
struct TypedTextTracker {
    struct Change: Equatable {
        /// The committed text is different.
        var committed = false
        /// How many of the given keys the change accounts for. Nil when they do not explain it.
        var keys: Int?
    }
    /// Who wrote the text that is still being composed.
    private enum Composer { case person, app, unknown }

    private(set) var characters: [Character]
    private var marked: [Character]
    private var markedAt: Int
    /// Text that was open before anyone watched the field was typed while nothing may be recorded.
    private var composer = Composer.unknown
    /// Keys spent on the open composition. A conversion may lengthen it again, up to this number.
    private var composedKeys = 0
    private var typed: [Range<Int>] = []

    init(_ content: FieldContent) { (characters, marked, markedAt) = content.parts }

    /// `keys` is the number of key presses that have not explained a change yet.
    @discardableResult
    mutating func update(_ content: FieldContent, keys: Int) -> Change {
        let next = content.parts
        let committed = next.committed != characters
        guard committed || next.marked != marked else {
            markedAt = next.markedAt
            return Change()
        }
        let used = replace(with: next.committed, keys: keys)
        let left = keys - (used ?? keys)
        var composed = 0
        if next.marked.isEmpty {
            composedKeys = 0
        } else if next.marked != marked {
            // An input method may put spaces between the syllables it composes.
            let letters = next.marked.filter { !$0.isWhitespace }.count
            composed = min(left, max(1, letters - composedKeys))
            composedKeys += composed
            if letters > composedKeys { composer = .app } else if committed || marked.isEmpty { composer = .person }
        }
        (marked, markedAt) = (next.marked, next.markedAt)
        guard let used else { return Change(committed: committed) }
        // Ending a composition without a commit, as Delete does, also took a key.
        return Change(committed: committed, keys: committed ? used + composed : max(composed, min(keys, 1)))
    }

    /// The text of a message that the Return key just sent, which emptied the field. That key also
    /// commits the syllable still being composed.
    mutating func takeSentText() -> String? {
        if !marked.isEmpty { _ = replace(with: Array(characters[..<markedAt]) + marked + characters[markedAt...], keys: 0) }
        return takeText()
    }

    /// Returns how many keys the change of the committed text needed, or nil when `keys` cannot explain it.
    private mutating func replace(with next: [Character], keys: Int) -> Int? {
        guard next != characters else { return 0 }
        let shared = min(characters.count, next.count)
        var prefix = 0
        while prefix < shared, characters[prefix] == next[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < shared - prefix, characters[characters.count - 1 - suffix] == next[next.count - 1 - suffix] { suffix += 1 }
        let removed = prefix..<(characters.count - suffix)
        let inserted = prefix..<(next.count - suffix)
        let shift = inserted.count - removed.count
        var ranges: [Range<Int>] = []
        for range in typed {
            let before = range.lowerBound..<max(range.lowerBound, min(range.upperBound, removed.lowerBound))
            let after = min(range.upperBound, max(range.lowerBound, removed.upperBound))..<range.upperBound
            if !before.isEmpty { ranges.append(before) }
            if !after.isEmpty { ranges.append(after.lowerBound + shift..<after.upperBound + shift) }
        }
        // The insertion starts with the composed text, or with what the input method turned it into.
        let commits = !marked.isEmpty && next[inserted].starts(with: marked)
        let converts = !marked.isEmpty && composer != .app && prefix == markedAt && keys > 0
        let composed = commits || converts ? min(marked.count, inserted.count) : 0
        let rest = inserted.count - composed
        let explained = rest <= (keys > 0 ? keys + 1 : 0)
        // A paste or a click may commit the composed text: that part was still typed.
        let from = composer == .person ? 0 : composed
        let count = explained ? inserted.count : (commits ? composed : 0)
        if count > from { ranges.append(prefix + from..<prefix + count) }
        typed = ranges.sorted { $0.lowerBound < $1.lowerBound }.reduce(into: []) { merged, range in
            if let last = merged.last, last.upperBound == range.lowerBound {
                merged[merged.count - 1] = last.lowerBound..<range.upperBound
            } else { merged.append(range) }
        }
        composedKeys = max(0, composedKeys - inserted.count)
        characters = next
        return explained ? min(keys, inserted.isEmpty ? 1 : rest) : nil
    }

    /// The finished text, masked by its context in the field, and a clean start for the next burst.
    mutating func takeText() -> String? {
        guard !typed.isEmpty else { return nil }
        let text = String(characters)
        // Joining characters can merge them, so walk the string instead of trusting offsets.
        let starts = characters.reduce(into: [0]) { $0.append($0.last! + $1.utf16.count) }
        let parts = typed.map {
            String.Index(utf16Offset: starts[$0.lowerBound], in: text)..<String.Index(utf16Offset: starts[$0.upperBound], in: text)
        }
        typed = []
        let masked = CaptureMask.masked(text, keeping: parts)
        return masked.contains { !$0.isWhitespace } ? masked : nil
    }
}
