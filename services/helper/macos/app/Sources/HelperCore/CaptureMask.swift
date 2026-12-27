import Foundation

/// Masks passwords, credentials, and card, account and national ID numbers on the device, before
/// an event is handed over. Names and phone numbers stay. The core masks again when it keeps an
/// original (`contracts/masking/src/lib.rs`).
enum CaptureMask {
    static let mask = "«redacted-secret»"

    static func masked(_ text: String) -> String {
        masked(text, keeping: [text.startIndex..<text.endIndex])
    }

    /// The `parts` of `text`, joined and masked by what the whole text shows: "hunter2" typed
    /// after an existing "password: " is a password although the part alone does not say so.
    static func masked(_ text: String, keeping parts: [Range<String.Index>]) -> String {
        let secrets = secretRanges(in: text)
        return parts.map { part in
            var result = "", at = part.lowerBound
            for secret in secrets where secret.overlaps(part) {
                result += text[at..<max(at, secret.lowerBound)] + mask
                at = min(part.upperBound, secret.upperBound)
            }
            return result + text[at..<part.upperBound]
        }.joined(separator: "\n")
    }

    private struct Rule {
        let expression: NSRegularExpression
        let accepts: @Sendable (Substring) -> Bool
        /// The last group that matched is the secret; group 0 when the rule has no groups.
        init(_ pattern: String, accepts: @escaping @Sendable (Substring) -> Bool = { _ in true }) {
            expression = try! NSRegularExpression(pattern: pattern, options: [.caseInsensitive])
            self.accepts = accepts
        }
    }

    private static let secretName = #"(?:pass(?:word|wd|phrase|code)|pw|pin(?:[ _-]?(?:number|code))?|api[ _-]?key|access[ _-]?key|private[ _-]?key|client[ _-]?secret|(?:access|refresh|auth|api|id)[ _-]?token)"#
    private static let koreanSecretName = #"(?:비밀\s?번호|비번|암호|패스워드|패스코드|핀\s?(?:번호|코드)|api\s?키)"#
    /// Names that also head ordinary text, so their value must look random too.
    private static let hintName = #"(?:token|secret|key|auth|credentials?|pass|토큰|시크릿|(?:인증|비밀)\s?키)"#
    private static let codeName = #"(?<![A-Za-z])(?:[th]?otp|cvv2?|cvc2?|(?:one[ -]?time|verification|security|login|sign[ -]?in|access|auth(?:entication|enticator)?|mfa|2fa)[ _-]?(?:code|pin)|인증\s?(?:번호|코드)|보안\s?코드|일회용\s?(?:번호|코드))"#
    private static let numberName = #"(?:bank[ _-]?account(?:[ _-]?(?:number|no\.?|#))?|account[ _-]?(?:number|no\.?|#)|acct|routing(?:[ _-]?number)?|iban|card(?:[ _-]?(?:number|no\.?))?|ssn|social ?security(?: ?number)?|national[ _-]?id(?:[ _-]?(?:number|no\.?))?|passport(?:[ _-]?(?:number|no\.?))?|driver['’]?s? licen[cs]e(?: number)?|계좌\s?(?:번호)?|카드\s?(?:번호)?|주민\s?(?:등록\s?)?번호|외국인\s?등록\s?번호|여권\s?번호|(?:운전\s?)?면허\s?번호)"#
    /// A plain "account" may also name a person or a login.
    private static let accountName = #"(?<![A-Za-z])(?:account|"# + numberName + ")"
    /// What a protected field is called as well (`FieldMetadata`). The languages are English and Korean.
    static let protectedNames = [secretName, koreanSecretName, codeName, numberName].joined(separator: "|")
    /// What stands between a name and its value: `"password": "`, `비밀번호는 `, `the pin is `.
    private static let link = #"["']?(?:은|는|이|가)?(?:\s*[:=：]\s*|\s+is\s+)"#
    private static let value = #"(?:"([^"\n]+)|'([^'\n]+)|([^\s"',;&]+))"#

    /// Prefixes of keys that no ordinary name holds.
    private static let keyPrefix = #"(?:ctx7sk-|bb_live_|glpat-|gh[pousr]_|github_pat_|[sr]k_(?:live|test)_|do[po]_v1_|tvly-|gsk_|whsec_|xox[baprs]-|xapp-|ntn_|AIza|AKIA|gAAAA)"#
    /// Prefixes whose letters ordinary names hold too: a language (`messages-sk-translations`), a
    /// country (`messages-en-SG.properties`), a tool or a product.
    private static let namePrefix = #"(?:sk-|fal_|SG\.|pypi-|hf_|r8_|npm_|xai-)"#
    private static let keyBody = #"[A-Za-z0-9_.=-]{9,}[A-Za-z0-9_=-]"#

    private static let rules: [Rule] = [
        Rule(#"-----BEGIN[A-Z ]{0,48}PRIVATE KEY-----[\s\S]*?(?:-----END[A-Z ]{0,48}PRIVATE KEY-----|\z)"#),
        Rule(#"(?<![A-Za-z0-9_-])(?:\#(keyPrefix)|\#(namePrefix))\#(keyBody)"#),
        // A hyphen can join a key to the word before it. An underscore joins the parts of one identifier.
        Rule(#"(?<=-)\#(keyPrefix)\#(keyBody)"#),
        Rule(#"(?<=-)\#(namePrefix)\#(keyBody)"#, accepts: { !readsAsName($0) }),
        // "Asia" is a word, so its case and the length of the key count.
        Rule(#"(?<![A-Za-z0-9_])(?-i:ASIA[A-Z0-9]{16})(?![A-Za-z0-9_-])"#),
        Rule(#"eyJ[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_=-]{4,}){0,2}"#),
        // The scheme is bounded, so a long word without one is read once and not again from each of its letters.
        Rule(#"[a-z][a-z0-9+.-]{0,30}://[^\s/@:]*:([^\s@/]+)@"#),
        Rule(#"[a-z][a-z0-9+.-]{0,30}://([^\s:@/]{8,})@"#),
        Rule(#"(?<![A-Za-z0-9])(?:bearer|basic)[ \t]+([A-Za-z0-9._~+/=-]{8,})"#),
        Rule(#"authorization:\s*(?:[a-z][\w.+-]*[ \t]+)?([^\s"']+)"#),
        Rule(#"(?<!\S)(?:-u|--user|--proxy-user)(?:=|[ \t]+)["']?[^\s"':]+:([^\s"']+)"#),
        Rule(#"(?<!\S)--?(?:[a-z0-9]+[-_])*"# + secretName + #"(?:=|[ \t]+)"# + value),
        Rule(#"(?:(?<![A-Za-z])|(?<=[a-z])(?=(?-i:[A-Z])))"# + secretName + link + value),
        Rule(koreanSecretName + link + value),
        Rule(koreanSecretName + #"(?:은|는|이|가)?\s+([^\s\p{Hangul},;&|"']+)"#),
        // A field called token hides any value. In a sentence (`Invalid token: expected string`) it is only a hint.
        Rule(#"(?:(?<![A-Za-z])|(?<=[a-z])(?=(?-i:[A-Z])))token["']?(?:=|:[ \t]*)(?:"([^"\n]+)|'([^'\n]+)|([^\s"',;&]*[^\s"',;&.!?])(?=[.!?]?[ \t]*(?:[\n"',;&}\])]|$)))"#, accepts: isTokenValue),
        Rule(#"(?<![A-Za-z])"# + hintName + link + value, accepts: looksRandom),
        Rule(codeName + #"["']?(?:은|는|이|가)?(?:\s*[:=：]\s*|\s+(?:is\s+)?)["']?([A-Za-z0-9-]{3,})"#, accepts: hasDigit),
        Rule(accountName + #"["']?(?:은|는|이|가)?(?:\s*[:=：#]\s*|\s+(?:is\s+)?)(?:[\p{Hangul}]{1,8}\s+)?["']?([A-Z]{0,3}[0-9](?:[ -]?[0-9]){3,33})"#),
        Rule(#"(?<![A-Za-z0-9])[A-Z]{2}[0-9]{2}(?:[ ]?[A-Z0-9]{4}){2,7}(?:[ ]?[A-Z0-9]{1,4})?(?![A-Za-z0-9])"#, accepts: isIBAN),
        // Cards, in the groups they are written in, so two phone numbers side by side are not one.
        Rule(#"(?<![0-9])[2-6][0-9]{12,18}(?![0-9])"#, accepts: luhn),
        Rule(#"(?<![0-9])[2-6][0-9]{3}([ -]{1,2})[0-9]{4}\1[0-9]{4}\1[0-9]{4}(?:\1[0-9]{1,3})?(?![0-9])"#, accepts: luhn),
        Rule(#"(?<![0-9])3[47][0-9]{2}([ -]{1,2})[0-9]{6}\1[0-9]{5}(?![0-9])"#, accepts: luhn),
        // Korean resident and foreigner registration numbers, with a real month and day.
        Rule(#"(?<![0-9])[0-9]{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12][0-9]|3[01])(?:\s?-\s?)?[1-8][0-9]{6}(?![0-9])"#),
        Rule(#"(?<![0-9-])(?!000|666|9)[0-9]{3}-(?!00)[0-9]{2}-(?!0000)[0-9]{4}(?![0-9-])"#),
        // Korean driver's licence.
        Rule(#"(?<![0-9-])[1-2][0-9]-[0-9]{2}-[0-9]{6}-[0-9]{2}(?![0-9-])"#),
        // Accounts after a bank's name, then the layouts Korean banks print.
        Rule(#"(?:은행|뱅크|농협|신협|새마을금고|우체국|bank)\s*([0-9](?:-?[0-9]){9,15})(?![0-9-])"#, accepts: { !isPhone($0) }),
        Rule(#"(?<![0-9-])(?:[0-9]{3}-[0-9]{3}-[0-9]{6}|[0-9]{3}-[0-9]{2}-[0-9]{6}|[0-9]{4}-[0-9]{3}-[0-9]{6}|[0-9]{4}-[0-9]{2}-[0-9]{7}|[0-9]{6}-[0-9]{2}-[0-9]{6}|[0-9]{3}-[0-9]{4}-[0-9]{4}-[0-9]{2}|[0-9]{3}-[0-9]{6}-[0-9]{5}|[0-9]{3}-[0-9]{6}-[0-9]{2}-[0-9]{3})(?![0-9-])"#),
    ]

    private static func secretRanges(in text: String) -> [Range<String.Index>] {
        let whole = NSRange(text.startIndex..<text.endIndex, in: text)
        var found: [Range<String.Index>] = []
        for rule in rules {
            for match in rule.expression.matches(in: text, range: whole) {
                // Card patterns use their group only as a back-reference to the separator.
                let group = (1..<max(1, match.numberOfRanges)).last {
                    match.range(at: $0).location != NSNotFound && !isSeparator(match.range(at: $0), in: text)
                } ?? 0
                guard let range = Range(match.range(at: group), in: text), !range.isEmpty,
                      rule.accepts(text[range]) else { continue }
                found.append(range)
            }
        }
        // Merge, so overlapping rules leave one mask and no part of a secret between two.
        return found.sorted { $0.lowerBound < $1.lowerBound }.reduce(into: []) { merged, next in
            if let last = merged.last, next.lowerBound < last.upperBound {
                merged[merged.count - 1] = last.lowerBound..<max(last.upperBound, next.upperBound)
            } else { merged.append(next) }
        }
    }

    private static func isSeparator(_ range: NSRange, in text: String) -> Bool {
        guard let range = Range(range, in: text) else { return true }
        return text[range].allSatisfy { $0 == " " || $0 == "-" }
    }

    private static func digits(_ text: Substring) -> [Int] {
        text.unicodeScalars.compactMap { (48...57).contains($0.value) ? Int($0.value) - 48 : nil }
    }
    @Sendable private static func hasDigit(_ text: Substring) -> Bool { !digits(text).isEmpty }

    /// Not a reference, a path or a time of day.
    @Sendable private static func isTokenValue(_ text: Substring) -> Bool {
        !"$/~".contains(text.first ?? "$")
            && text.range(of: #"^[0-9]{1,2}(?::[0-9]{2}){1,2}$"#, options: .regularExpression) == nil
    }

    @Sendable private static func looksRandom(_ text: Substring) -> Bool {
        let letters = text.contains(where: \.isLetter), digit = text.contains(where: \.isNumber)
        return (text.count >= 8 && letters && digit) || (text.count >= 16 && caseFlips(text) >= 3)
    }

    private static func caseFlips(_ text: Substring) -> Int {
        zip(text, text.dropFirst()).filter { $0.isLowercase && $1.isUppercase }.count
    }

    /// Whether the text from one of `namePrefix` on is a part of a name: words, numbers and times, and
    /// at most one short hash. A key has a long part that mixes digits and cases. As `reads_as_name` in
    /// `contracts/masking/src/lib.rs`.
    private static func readsAsName(_ text: Substring) -> Bool {
        let plain = #"^(?:[A-Za-z]{0,24}[0-9]{0,4}|[0-9]{1,14}[A-Za-z]{0,2}|[0-9]{8}T[0-9]{4,6}Z?)$"#
        let others = text.split(whereSeparator: { "_.=-".contains($0) }).filter { part in
            part.range(of: plain, options: .regularExpression) == nil
                || (part.count >= 8 && part.count < 4 * (caseFlips(part) + 1))
        }
        return others.count <= 1 && others.allSatisfy { $0.count <= 8 }
    }

    @Sendable private static func luhn(_ text: Substring) -> Bool {
        let sum = digits(text).reversed().enumerated().reduce(0) { sum, next in
            let doubled = next.element * 2
            return sum + (next.offset % 2 == 0 ? next.element : (doubled > 9 ? doubled - 9 : doubled))
        }
        return sum % 10 == 0
    }

    @Sendable private static func isIBAN(_ text: Substring) -> Bool {
        let values = text.uppercased().utf8.filter { $0 != 32 }.map { Int($0) - ($0 < 65 ? 48 : 55) }
        guard values.count >= 15 else { return false }
        // The match may include a word after the number, so any valid start convicts it.
        return (15...min(34, values.count)).contains { length in
            (values[4..<length] + values[..<4]).reduce(0) { ($0 * ($1 > 9 ? 100 : 10) + $1) % 97 } == 1
        }
    }

    private static func isPhone(_ text: Substring) -> Bool {
        text.range(of: #"^(?:0[0-9]{1,2}|82-?10)-?[0-9]{3,4}-?[0-9]{4}$"#, options: .regularExpression) != nil
    }
}
