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

    private static let protectedWords = #"(?:^|[^a-z])(?:pass(?:word|wd|code|phrase)?|pwd|pw|pin|otp|totp|cvv2?|cvc2?|csc|iban|bic|swift|ssn|cc|card|credit|debit|payment|billing|expiry|expiration|exp|account ?(?:number|no)|routing|sort ?code|(?:security|verification|one ?time) ?code|secret|api ?key)(?:$|[^a-z])"#
        + #"|비밀 ?번호|비번|암호|패스워드|인증 ?(?:번호|코드)|보안 ?코드|카드|유효 ?기간|계좌|결제|주민(?:등록)? ?번호"#

    private static func namesProtectedField(_ name: String) -> Bool {
        // Split `cardNumber`, `card_number` and `cc-number` into words before matching.
        let words = name
            .replacingOccurrences(of: "([a-z])([A-Z])", with: "$1 $2", options: .regularExpression)
            .replacingOccurrences(of: "[-_.0-9]+", with: " ", options: .regularExpression)
            .lowercased()
        let joined = ["cardnumber", "cardno", "creditcard", "accountnumber", "accountno", "apikey"]
        return words.range(of: protectedWords, options: .regularExpression) != nil
            || joined.contains { words.contains($0) }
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
struct TypedTextTracker {
    enum Origin: Equatable { case typed, other }
    private(set) var characters: [Character]
    private var marked: [Character]
    private var markedAt: Int
    private var typed: [Range<Int>] = []

    init(_ content: FieldContent) { (characters, marked, markedAt) = content.parts }

    /// Returns whether the committed text changed.
    @discardableResult
    mutating func update(_ content: FieldContent, origin: Origin) -> Bool {
        let next = content.parts
        let changed = next.committed != characters
        replace(with: next.committed, origin: origin)
        (marked, markedAt) = (next.marked, next.markedAt)
        return changed
    }

    /// Emptying a field in one step, as on sending a message, finishes the text that stood in it.
    /// The key press that sends also commits the syllable still being composed.
    mutating func takeText(clearedBy content: FieldContent) -> String? {
        guard content.value.isEmpty, characters.count + marked.count > 1 else { return nil }
        if !marked.isEmpty {
            replace(with: Array(characters[..<markedAt]) + marked + characters[markedAt...], origin: .typed)
        }
        return takeText()
    }

    private mutating func replace(with next: [Character], origin: Origin) {
        guard next != characters else { return }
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
        // A paste or a click may commit the composed syllable: that part was still typed.
        let count = origin == .typed ? inserted.count
            : (!marked.isEmpty && next[inserted].starts(with: marked) ? marked.count : 0)
        if count > 0 { ranges.append(prefix..<prefix + count) }
        typed = ranges.sorted { $0.lowerBound < $1.lowerBound }.reduce(into: []) { merged, range in
            if let last = merged.last, last.upperBound == range.lowerBound {
                merged[merged.count - 1] = last.lowerBound..<range.upperBound
            } else { merged.append(range) }
        }
        characters = next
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
