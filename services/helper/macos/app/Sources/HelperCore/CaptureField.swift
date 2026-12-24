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

    // The names the mask knows (`CaptureMask.protectedNames`) and those below, which only ever name a
    // field. Both lists are in English and Korean, with the word for "password" in five more languages,
    // and neither is complete. A space also matches where the name is written without it.

    /// Matched as whole words, because they also stand inside ordinary words.
    private static let protectedWords = [
        // Passwords and codes
        "pass", "pwd", "secret", "token", "recovery key",
        "digit code", "recovery code", "backup code", "enter code", "enter the code", "enter your code",
        "seed phrase", "recovery phrase",
        // Cards, accounts and payment
        "cc", "credit", "debit", "cvv", "cvc", "csc", "payment", "billing",
        "exp", "expiry", "expiration", "mm / yy", "mm / yyyy", "sort code", "bic", "swift",
    ]
    /// Matched anywhere, also inside an identifier in one case such as `newpassword`.
    private static let protectedParts = [
        "password", "passwd", "passcode", "passphrase",
        "cardnumber", "cardno", "creditcard", "accountnumber", "accountno", "apikey",
        "인증 키", "비밀 키", "유효 기간", "결제",
        "passwort", "mot de passe", "contraseña", "パスワード", "密码",
    ]
    private static let protectedPattern: String = {
        func either(_ names: [String]) -> String { names.joined(separator: "|").replacingOccurrences(of: " ", with: " ?") }
        return "(?<![a-z])(?:\(either(protectedWords))|\(CaptureMask.protectedNames))(?![a-z])|\(either(protectedParts))"
    }()

    private static func namesProtectedField(_ name: String) -> Bool {
        // Split `cardNumber`, `CVVCode`, `card_number`, `cc-number` and `my비밀번호` into words before matching.
        let words = name.precomposedStringWithCanonicalMapping
            .replacingOccurrences(of: "([a-z])([A-Z])|([A-Z])(?=[A-Z][a-z])", with: "$1$3 $2", options: .regularExpression)
            .lowercased()
            .replacingOccurrences(of: #"[-_. ]+|(?<=[a-z])(?=\p{Hangul})|(?<=\p{Hangul})(?=[a-z])"#, with: " ", options: .regularExpression)
        // A number can be part of a name, as in "2FA code", or stand inside one, as in "Account 1 number".
        return [words, words.replacingOccurrences(of: "[0-9 ]+", with: " ", options: .regularExpression)]
            .contains { $0.range(of: protectedPattern, options: .regularExpression) != nil }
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

    /// False when the text being composed lies outside the value: then nobody knows what is finished.
    var isConsistent: Bool {
        guard case .marked(let range) = composition else { return true }
        return Range(range, in: value) != nil
    }

    /// The committed text, the uncommitted part, and where that part stands in the committed text.
    var parts: (committed: [Character], marked: [Character], markedAt: Int) {
        guard case .marked(let range) = composition, let marked = Range(range, in: value) else { return (Array(value), [], 0) }
        let before = Array(value[..<marked.lowerBound])
        return (before + value[marked.upperBound...], Array(value[marked]), before.count)
    }
}

extension CaptureTitle {
    /// Whether this title, following `last` over the same `text`, stands for another document: it has
    /// another word in place of one, as "Bob - Chat" after "Alice - Chat". A title that only gains or
    /// loses words, as by "Edited", does not, nor does one whose new words come from the text's first
    /// line, as a mail's subject. A count in brackets is no word.
    func isAnotherDocument(after last: CaptureTitle, text: String) -> Bool {
        guard let change = change(after: last, text: text) else { return false }
        return change.loses && !change.gainsOnlyText
    }

    /// Whether this title only goes along with `text` after `last`: its new words come from the first line,
    /// or no word changed, as after a space. One that only loses words may name another document.
    func follows(_ text: String, after last: CaptureTitle) -> Bool {
        guard let change = change(after: last, text: text) else { return false }
        return change.gainsOnlyText && (change.gains || !change.loses)
    }

    private func change(after last: CaptureTitle, text: String) -> (gains: Bool, loses: Bool, gainsOnlyText: Bool)? {
        guard case .known(let title) = self, case .known(let old) = last else { return nil }
        func words(_ line: some StringProtocol) -> Set<String> {
            Set(line.lowercased().split(whereSeparator: \.isWhitespace)
                .filter { $0.range(of: #"^\([0-9]+\)$"#, options: .regularExpression) == nil }
                .map { $0.trimmingCharacters(in: .alphanumerics.inverted) }.filter { !$0.isEmpty })
        }
        let gained = words(title).subtracting(words(old)), lost = words(old).subtracting(words(title))
        let typed = words(text.split(whereSeparator: \.isNewline).first ?? "")
        // The app may cut the title inside a word, or be a few letters behind.
        return (!gained.isEmpty, !lost.isEmpty, gained.allSatisfy { word in
            typed.contains(word) || (word.count > 1 && typed.contains { $0.hasPrefix(word) })
        })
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
        /// Some text the person typed is gone.
        var cut = false
        /// Keys do not explain the change, and most of what the person typed is gone. What is left is
        /// what two texts have in common by chance, so it does not count as typed any more.
        var isOtherText = false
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

    /// Whether the field holds text the person typed, committed or still being composed.
    var hasText: Bool { !typed.isEmpty || (!marked.isEmpty && composer == .person) }

    /// Whether the last typed character belongs to a number that may go on, as in "4111 1111 ".
    var endsInNumber: Bool {
        guard let end = typed.last?.upperBound else { return false }
        return characters[..<end].last { $0 != " " && $0 != "-" }?.isNumber == true
    }

    /// The text with what is being composed in it.
    private var whole: [Character] { characters[..<markedAt] + marked + characters[markedAt...] }

    /// Whether this text left the field, which holds no more than what `keys` typed since.
    func isGone(from content: FieldContent, keys: Int) -> Bool {
        let old = whole, new = Array(content.value), shared = Self.shared(old, new)
        return new.count <= keys && shared.prefix + shared.suffix < old.count
    }

    /// Whether `content` is this text after no more than `keys` edits, and not another text in its place.
    func continues(in content: FieldContent, keys: Int) -> Bool {
        let old = whole, new = Array(content.value)
        let shared = Self.shared(old, new)
        // A key can turn the whole composed text into something else, or the one syllable that may be
        // open in an app that hides composition.
        let open = keys > 0 ? max(marked.count, content.composition == .unknown ? 1 : 0) : 0
        let removed = max(0, old.count - shared.prefix - shared.suffix - open)
        let inserted = max(0, new.count - shared.prefix - shared.suffix - open)
        // Arrow keys can lead to another document. However many there were, they vouch for no text that
        // has nothing in common with this one.
        if removed > 0, !new.isEmpty, shared.prefix + shared.suffix == 0 { return false }
        return removed + inserted <= keys || (removed == 0 && keys > 0 && inserted <= keys + 1)
    }

    /// How many characters two texts have in common at the start, and at the end of the rest.
    private static func shared(_ old: [Character], _ new: [Character]) -> (prefix: Int, suffix: Int) {
        let shorter = min(old.count, new.count)
        var prefix = 0
        while prefix < shorter, old[prefix] == new[prefix] { prefix += 1 }
        var suffix = 0
        while suffix < shorter - prefix, old[old.count - 1 - suffix] == new[new.count - 1 - suffix] { suffix += 1 }
        return (prefix, suffix)
    }

    /// `keys` is the number of key presses that have not explained a change yet.
    @discardableResult
    mutating func update(_ content: FieldContent, keys: Int) -> Change {
        let next = content.parts
        let committed = next.committed != characters
        guard committed || next.marked != marked else {
            markedAt = next.markedAt
            return Change()
        }
        let open = composer == .person && next.marked.isEmpty ? marked.count : 0
        let before = typed.reduce(open) { $0 + $1.count }
        let (used, standing) = replace(with: next.committed, keys: keys)
        let isOtherText = used == nil && standing * 2 < before
        if isOtherText { typed = [] }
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
        let cut = standing < before
        guard let used else { return Change(committed: committed, cut: cut, isOtherText: isOtherText) }
        // Ending a composition without a commit, as Delete does, also took a key.
        return Change(committed: committed, keys: committed ? used + composed : max(composed, min(keys, 1)), cut: cut)
    }

    /// The text of a message that the Return key just sent, which emptied the field. That key also
    /// commits the syllable still being composed.
    mutating func takeSentText() -> String? {
        if !marked.isEmpty { _ = replace(with: Array(characters[..<markedAt]) + marked + characters[markedAt...], keys: 0) }
        return takeText()
    }

    /// Returns how many keys the change of the committed text needed, or nil when `keys` cannot explain
    /// it, and how much of the text typed or composed before still stands.
    private mutating func replace(with next: [Character], keys: Int) -> (keys: Int?, standing: Int) {
        guard next != characters else { return (0, typed.reduce(0) { $0 + $1.count }) }
        let (prefix, suffix) = Self.shared(characters, next)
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
        let standing = ranges.reduce(composed - from) { $0 + $1.count }
        let count = explained ? inserted.count : (commits ? composed : 0)
        if count > from { ranges.append(prefix + from..<prefix + count) }
        typed = ranges.sorted { $0.lowerBound < $1.lowerBound }.reduce(into: []) { merged, range in
            if let last = merged.last, last.upperBound == range.lowerBound {
                merged[merged.count - 1] = last.lowerBound..<range.upperBound
            } else { merged.append(range) }
        }
        composedKeys = max(0, composedKeys - inserted.count)
        characters = next
        return (explained ? min(keys, inserted.isEmpty ? 1 : rest) : nil, standing)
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
