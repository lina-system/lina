import XCTest
import AppKit
import CoreGraphics
@testable import HelperCore

final class CaptureTextTests: XCTestCase {
    /// Drives an unshown text view through the calls an input method makes, and lets the service
    /// see it only through the accessibility attributes it reads in other apps.
    @MainActor
    func testComposedKoreanEnglishAndMixedTextIsStoredAsCommitted() throws {
        let syllables: [(String, [String])] = [
            ("안", ["ㅇ", "아", "안"]), ("녕", ["ㄴ", "녀", "녕"]), ("하", ["ㅎ", "하"]),
            ("세", ["ㅅ", "세"]), ("요", ["ㅇ", "요"]),
        ]
        for (korean, latin, expected) in [(true, "", "안녕하세요"), (false, "hello", "hello"), (true, " LINA", "안녕하세요 LINA")] {
            let view = NSTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 40))
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            func press(_ body: () -> Void) throws {
                rig.tap.post(.keyDown)
                rig.service.queue.sync {}
                body()
                let name = NSAccessibility.Attribute(rawValue: "AXTextInputMarkedRange")
                let marked = try XCTUnwrap(view.accessibilityAttributeValue(name) as? NSValue).rangeValue
                rig.set(field, try XCTUnwrap(view.accessibilityValue()), marked.length > 0 ? .marked(marked) : .none)
            }
            let none = NSRange(location: NSNotFound, length: 0)
            if korean {
                for (syllable, steps) in syllables {
                    for step in steps {
                        try press { view.setMarkedText(step, selectedRange: NSRange(location: 1, length: 0), replacementRange: none) }
                    }
                    // Long enough to end a burst, but the syllable is not committed yet.
                    if syllable == "하" { rig.advance(10) }
                    view.insertText(syllable, replacementRange: none)
                }
                try press {}
            }
            for character in latin { try press { view.insertText(String(character), replacementRange: none) } }
            rig.advance(CaptureService.burstPause)
            XCTAssertEqual(rig.texts, [expected])
        }
    }

    func testBurstBelongsToTheAppItWasTypedInAndCopiesAreCountedOnce() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        let started = rig.clock.withLock { $0 }
        rig.type("abcdefghi", in: field)
        // The last letter reaches the field, but its notification has not arrived yet.
        rig.tap.post(.keyDown)
        field.state.withLock { $0.content?.value = "abcdefghij" }
        rig.switchTo(browser)
        rig.clipboard.copy("one"); rig.tick(); rig.tick()
        rig.clipboard.copy("one"); rig.tick(); rig.tick()
        rig.advance(5)

        let typed = rig.events.filter { $0.stream == .typedText }
        XCTAssertEqual(rig.texts, ["abcdefghij"])
        XCTAssertEqual(typed.first?.app, editor)
        XCTAssertEqual(typed.first?.windowTitle, .known("notes.txt"))
        XCTAssertEqual(typed.first?.at, started)
        XCTAssertEqual(rig.events.filter { $0.content == .appSwitch }.map(\.app), [browser])
        XCTAssertEqual(rig.count(.windowFocus), 0)
        XCTAssertEqual(rig.clipboardTexts, ["one", "one"])
    }

    func testBurstEndsOnPauseAndWindowSwitch() throws {
        let first = FakeField(1), second = FakeField(2)
        let rig = try CaptureRig(home: makeTempDir(), field: first)
        rig.type("one", in: first)
        rig.advance(CaptureService.burstPause - 0.1)
        XCTAssertEqual(rig.texts, [])
        rig.advance(0.2)
        XCTAssertEqual(rig.texts, ["one"])
        rig.type("two", in: first)
        rig.desk.state.withLock { $0.windows[101] = (9, .known("other.txt")); $0.fields[101] = second }
        rig.change(.focus)
        XCTAssertEqual(rig.texts, ["one", "two"])
        XCTAssertEqual(rig.events.last { $0.stream == .typedText }?.windowTitle, .known("notes.txt"))
        XCTAssertEqual(rig.events.filter { $0.content == .windowFocus }.map(\.windowTitle), [.known("other.txt")])
    }

    func testEventHoldsTheFieldAndOnlyFinishedTypedText() throws {
        let field = FakeField(1, role: "AXTextField", labels: ["Subject"], site: .host("mail.test"), value: "Re:  (old)")
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        for value in ["Re: L (old)", "Re: Lu (old)", "Re: Lux (old)", "Re: Lu (old)", "Re: Lun (old)", "Re: Lunch (old)"] {
            rig.key(field, value)
        }
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["Lunch"])
        guard case .typedText(_, let named, _)? = rig.events.first?.content else { return XCTFail("no text event") }
        XCTAssertEqual(named, CaptureField(role: "AXTextField", name: "Subject", site: .host("mail.test")))
    }

    func testPastedTextIsNotTypedTextAndASentMessageIs() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("see ", in: field)
        rig.key(field, "see PASTED", flags: .maskCommand)
        rig.type("!", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["see \n!"])

        // The key that sends also commits the last syllable and empties the field.
        rig.key(field, "")
        rig.key(field, "안", .marked(NSRange(location: 0, length: 1)))
        rig.key(field, "안녕", .marked(NSRange(location: 1, length: 1)))
        rig.key(field, "", isReturn: true)
        XCTAssertEqual(rig.texts.last, "안녕")
        rig.advance(2)
        XCTAssertEqual(rig.texts.count, 2)
    }

    func testAnAppThatHidesCompositionIsReadOnlyAfterTheFieldIsLeft() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.key(field, "ㅎ", .unknown)
        rig.advance(30)
        XCTAssertEqual(rig.texts, [])
        rig.key(field, "하", .unknown)
        rig.switchTo(browser)
        XCTAssertEqual(rig.texts, ["하"])
    }

    func testProtectedAndUnknownFieldsLeaveNothing() throws {
        let protected: [(String, FakeField)] = [
            ("secure", FakeField(1, role: "AXTextField", subrole: "AXSecureTextField", labels: ["Notes"])),
            ("password shown as text", FakeField(1, role: "AXTextField", labels: ["Password"])),
            ("Korean password", FakeField(1, role: "AXTextField", labels: ["비밀번호 확인"])),
            ("card number", FakeField(1, role: "AXTextField", labels: ["Card number"])),
            ("card code", FakeField(1, role: "AXTextField", labels: ["CVC"])),
            ("Korean card", FakeField(1, role: "AXTextField", labels: ["카드번호"])),
            ("no label", FakeField(1, role: "AXTextField", labels: [])),
            ("unknown role", FakeField(1, role: "AXGroup")),
            ("unknown site", FakeField(1, site: .unknown)),
        ]
        let identified = FakeField(1, role: "AXTextField", labels: ["Number"])
        identified.state.withLock { $0.metadata?.identifiers = ["billing-cardNumber"] }
        let unreadable = FakeField(1)
        unreadable.state.withLock { $0.metadata = nil }
        for (name, field) in protected + [("card by identifier", identified), ("unreadable", unreadable)] {
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            let before = rig.service.status()
            XCTAssertNil(rig.service.tap.focus.field, name)
            rig.type("1234", in: field)
            rig.advance(3)
            rig.desk.state.withLock { $0.fields[101] = nil }
            rig.change(.focus)
            XCTAssertEqual(rig.events, [], name)
            XCTAssertEqual(field.contentReads, 0, name)
            XCTAssertEqual(rig.service.status(), before, name)
            XCTAssertEqual(rig.screen.reads.withLock { $0 }, 0, name)
        }
    }

    func testNamesOfPasswordCodeAndPaymentFieldsAreRecognized() {
        func kind(_ label: String) -> FieldMetadata.Kind {
            FieldMetadata(role: "AXTextField", subrole: nil, labels: [label], site: .host("shop.test")).kind
        }
        for name in ["Enter the 6-digit code", "Recovery code", "Seed phrase", "Private key", "Social Security number",
                     "MM / YY", "MM/YY", "One-time code", "핀번호", "일회용 번호", "외국인등록번호", "주민등록번호", "비밀 번호",
                     "newpassword", "confirmpassword", "CVVCode", "cardNumber", "cc-number", "accountNo", "API key",
                     "Passwort", "Mot de passe", "Contraseña", "Contrasen\u{303}a", "パスワード", "密码"] {
            XCTAssertEqual(kind(name), .protected, name)
        }
        for name in ["Subject", "Search", "Message", "Shipping address", "Discard reason", "Company", "Description", "제목", "메시지 입력"] {
            XCTAssertEqual(kind(name), .eligible(CaptureField(role: "AXTextField", name: name, site: .host("shop.test"))), name)
        }
    }

    func testNamesOfCodeTokenKeyAndIdentityFieldsAreRecognized() {
        func kind(_ label: String) -> FieldMetadata.Kind {
            FieldMetadata(role: "AXTextField", subrole: nil, labels: [label], site: .host("shop.test")).kind
        }
        for name in ["Authentication code", "Authenticator code", "Login code", "Access code", "2FA code", "Enter code",
                     "Enter the code", "Access token", "accessToken", "Recovery key", "Bank account", "bankAccount",
                     "Passport number", "Driver's license number", "Driver\u{2019}s license number", "National ID", "nationalId",
                     "여권번호", "운전면허번호", "운전 면허 번호", "인증키", "주민 등록 번호", "my비밀번호"] {
            XCTAssertEqual(kind(name), .protected, name)
        }
        for name in ["Postcode", "Passenger name", "Subject", "Account name", "Promo code", "Country code", "Keyword", "Tokenizer",
                     "National holiday", "Accessibility", "Cardinal", "우편번호", "전화번호"] {
            XCTAssertEqual(kind(name), .eligible(CaptureField(role: "AXTextField", name: name, site: .host("shop.test"))), name)
        }
    }

    func testNamesWithANumberInsideOrWithoutASpaceAreRecognized() {
        func kind(_ label: String) -> FieldMetadata.Kind {
            FieldMetadata(role: "AXTextField", subrole: nil, labels: [label], site: .host("shop.test")).kind
        }
        for name in ["Account 1 number", "Verification 6 code", "주민1번호", "socialsecurity", "socialSecurityNumber", "card2number",
                     "2FA code", "Enter 2FA code", "Enter the 6-digit code"] {
            XCTAssertEqual(kind(name), .protected, name)
        }
        for name in ["Address line 2", "Phone 1", "Top 10 names", "Social media", "Question 3 of 5", "제목 2"] {
            XCTAssertEqual(kind(name), .eligible(CaptureField(role: "AXTextField", name: name, site: .host("shop.test"))), name)
        }
    }

    func testAMarkedRangeOutsideTheValueIsNotFinishedText() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.key(field, "ㅎ", .marked(NSRange(location: 40, length: 1)))
        rig.advance(3)
        rig.switchTo(browser)
        XCTAssertEqual(rig.texts, [])
    }

    func testTheLastLetterBeforeASwitchByShortcutIsKept() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("ab", in: field)
        rig.tap.post(.keyDown)
        field.state.withLock { $0.content?.value = "abc" }
        rig.tap.post(.keyDown, flags: .maskCommand)
        rig.switchTo(browser)
        XCTAssertEqual(rig.texts, ["abc"])
    }

    // MARK: Window titles

    func testTextGoesOutUnderTheTitleItWasTypedUnder() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("hello", in: field)
        rig.rename(field, "other.txt")
        rig.type("!!", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["hello", "!!"])
        XCTAssertEqual(rig.events.filter { $0.stream == .typedText }.map(\.windowTitle), [.known("notes.txt"), .known("other.txt")])
    }

    func testAnExcludedTitleCountsAlsoWhileTheFieldStays() throws {
        for sees in ["key", "tick", "change"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field) {
                $0.decisions.rule.withLock { $0 = { $0.windowTitle != .known("Dr. Kim") } }
            }
            rig.type("hello", in: field)
            let reads = field.contentReads
            rig.rename(field, "Dr. Kim")
            switch sees {
            case "tick": rig.tick()
            case "change": rig.set(field, "hello, private")
            default: break
            }
            rig.type("private", in: field)
            rig.advance(3)
            rig.switchTo(browser)
            // Also "hello" stays here: the window it would come from is excluded at the hand-over.
            XCTAssertEqual(rig.texts, [], sees)
            XCTAssertEqual(field.contentReads, reads, sees)
        }
    }

    func testContentReadAcrossARenameIsNotRecorded() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("one", in: field)
        field.state.withLock { $0.renamedByRead = .known("Dr. Kim") }
        rig.key(field, "oneX")
        rig.advance(3)
        XCTAssertFalse(rig.texts.joined().contains("X"))
        XCTAssertFalse(rig.events.contains { $0.stream == .typedText && $0.windowTitle != .known("notes.txt") })
    }

    private func typedTitles(_ rig: CaptureRig) -> [CaptureTitle] {
        rig.events.filter { $0.stream == .typedText }.map(\.windowTitle)
    }

    /// Types in an app that changes the title with every letter, before or after the letter is seen.
    private func type(_ text: String, in field: FakeField, _ rig: CaptureRig, titleFirst: Bool, title: (String) -> String) {
        var value = field.state.withLock { $0.content?.value } ?? ""
        for character in text {
            value.append(character)
            rig.elapse(0.1)
            if titleFirst {
                rig.tap.post(.keyDown)
                rig.service.queue.sync {}
                rig.rename(field, title(value))
                rig.set(field, value)
            } else {
                rig.key(field, value)
                rig.rename(field, title(value))
            }
        }
    }

    func testATitleThatFollowsTheTextDoesNotSplitTheBurst() throws {
        let titles: [(String) -> String] = [{ $0.isEmpty ? "(no subject)" : $0 }, { "Write: \($0) - Mail" },
                                          { $0.isEmpty ? "notes.txt" : "notes.txt - Edited" }]
        for title in titles {
            for titleFirst in [true, false] {
                let field = FakeField(1, role: "AXTextField", labels: ["Subject"])
                let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, title("")) }
                type("Lunch at noom", in: field, rig, titleFirst: titleFirst, title: title)
                rig.key(field, "Lunch at noo")
                rig.rename(field, title("Lunch at noo"))
                type("n", in: field, rig, titleFirst: titleFirst, title: title)
                rig.advance(2)
                let name = "\(title("x")), title first: \(titleFirst)"
                XCTAssertEqual(rig.texts, ["Lunch at noon"], name)
                XCTAssertEqual(typedTitles(rig), [.known(title(""))], name)
                XCTAssertEqual(rig.service.status()["dropped"], .object([:]), name)
            }
        }
    }

    func testATitleThatKeepsChangingCutsABurstOnceAtMost() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        for (index, character) in "git push origin".enumerated() {
            rig.type(String(character), in: field)
            rig.elapse(0.1)
            if index % 2 == 1 { rig.rename(field, "\(index)%") }
        }
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["gi", "t push origin"])
    }

    func testACardNumberTypedAcrossATitleChangeIsMaskedWhole() throws {
        let card = "4111 1111 1111 1111"
        for cut in 1..<card.count {
            for titleFirst in [true, false] {
                let field = FakeField(1)
                let rig = try CaptureRig(home: makeTempDir(), field: field)
                type(card, in: field, rig, titleFirst: titleFirst) { $0.count < cut ? "notes.txt" : "other.txt" }
                rig.advance(2)
                XCTAssertEqual(rig.texts, [CaptureMask.mask], "\(cut), title first: \(titleFirst)")
            }
        }
    }

    func testAChatThatChangesConversationKeepsTheTextsApart() throws {
        for (alice, bob) in [("Alice", "Bob"), ("Chat with Alice", "Chat with Bob")] {
            for draft in ["", "hey", "hello Bob"] {
                for how in ["together", "title first", "click"] {
                    let field = FakeField(1), name = "\(bob), \(draft), \(how)"
                    let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, alice) }
                    rig.type("hello", in: field)
                    if how == "click" { rig.tap.post(.leftMouseDown) }
                    rig.rename(field, bob)
                    if how == "title first" { rig.tick() }
                    rig.set(field, draft)
                    rig.type("!?", in: field)
                    rig.advance(2)
                    // After a click nobody can tell whether the text was left there or taken out.
                    XCTAssertEqual(rig.texts, how == "click" ? ["!?"] : ["hello", "!?"], name)
                    XCTAssertEqual(typedTitles(rig), (how == "click" ? [bob] : [alice, bob]).map(CaptureTitle.known), name)
                }
            }
        }
        // A chat that takes its title from the message that was just sent.
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "New chat") }
        rig.key(field, "안", .marked(NSRange(location: 0, length: 1)))
        rig.key(field, "안녕", .marked(NSRange(location: 1, length: 1)))
        rig.tap.post(.keyDown, isReturn: true)
        rig.rename(field, "Greeting")
        rig.set(field, "")
        rig.type("next", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["안녕", "next"])
        XCTAssertEqual(typedTitles(rig), [.known("New chat"), .known("Greeting")])
    }

    func testAMoveToAnotherDocumentSeparatesTheTextsInEitherOrder() throws {
        typealias Case = (first: String, old: String, second: String, draft: String)
        let moves: [Case] = [
            ("Alice - Acme - Slack", "hello", "Bob - Acme - Slack", "yo"),
            ("Alice - Acme - Slack", "hello", "Bob - Acme - Slack", ""),
            ("Alice - Acme - Slack", "", "Bob - Acme - Slack", ""),
            ("Groceries", "Groceries: milk and eggs.", "Ideas", "Ideas: a big house."),
            ("alpha", "alpha", "beta one", "beta one"),
            ("Alice", "hello", "Alice, Bob", "yo"),
            ("Alice", "are you coming?", "Bob", "Bob, are you here?"),
        ]
        for move in moves {
            for order in ["title first", "text first", "together"] {
                for clicks in [true, false] {
                    // A letter typed between the two halves may belong to either document.
                    for early in order == "together" ? [false] : [false, true] {
                        let field = FakeField(1), name = "\(move), \(order), click: \(clicks), early letter: \(early)"
                        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, move.first) }
                        rig.type(move.old, in: field)
                        if clicks { rig.tap.post(.leftMouseDown); rig.settle() }
                        if order == "title first" { rig.rename(field, move.second); rig.change(.focus) }
                        if order == "text first" { rig.set(field, move.draft) }
                        rig.elapse(0.1)
                        if early { rig.key(field, move.draft + "s") }
                        rig.rename(field, move.second)
                        if !early { rig.set(field, move.draft) }
                        rig.type("ecret plan", in: field)
                        rig.advance(2)
                        let typed = rig.events.filter { $0.stream == .typedText }
                        let texts = { (title: String) in
                            typed.filter { $0.windowTitle == .known(title) }.compactMap { event -> String? in
                                if case .typedText(let text, _, _) = event.content { return text } else { return nil }
                            }
                        }
                        // Nobody can tell a move from a deletion after a click, or once the first text is
                        // gone. A title that only gains a word cannot end the burst before the text does.
                        let isKept = !clicks && order != "text first" && !(early && move.second.hasPrefix(move.first))
                        // With no text at all, the early letter was typed under the first title.
                        let kept = move.old.isEmpty ? (early && order == "text first" && !clicks ? ["s"] : []) : (isKept ? [move.old] : [])
                        XCTAssertEqual(texts(move.first), kept, name)
                        XCTAssertTrue(["ecret plan", "secret plan"].contains(texts(move.second).joined()), "\(texts(move.second)), \(name)")
                        if !isKept, !move.old.isEmpty { XCTAssertNotEqual(rig.service.status()["dropped"], .object([:]), name) }
                    }
                }
            }
        }
    }

    func testTextOfAnotherDocumentIsNotRecordedAsSentUnderTheFirstTitle() throws {
        // The conversation is picked with an arrow key and Return, and its title follows a letter later.
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
        rig.type("hello", in: field)
        rig.tap.post(.keyDown); rig.tap.post(.keyDown, isReturn: true); rig.settle()
        rig.set(field, "")
        rig.type("s", in: field)
        rig.rename(field, "Alice, Bob")
        rig.type("ecret", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["ecret"])
        XCTAssertEqual(typedTitles(rig), [.known("Alice, Bob")])

        // The message has already left when its title appears.
        let other = FakeField(1)
        let sent = try CaptureRig(home: makeTempDir(), field: other) { $0.rename(other, "Alice") }
        sent.type("hello", in: other)
        sent.set(other, "yo")
        sent.type("s", in: other)
        sent.tap.post(.keyDown, isReturn: true); sent.settle()
        sent.rename(other, "Bob")
        sent.set(other, "")
        sent.advance(3)
        XCTAssertEqual(sent.texts, [])
    }

    func testWhatTwoTextsShareByChanceIsNotTyped() throws {
        typealias Case = (name: String, typed: String, next: String, texts: [String], dropped: [String: JSONValue])
        let cases: [Case] = [
            ("another text", "hello", "yo", [" there"], ["text_unverified": .number(1)]),
            ("a corrected word", "I would definately", "I would definitively", ["I would defin\nely there"], [:]),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type(item.typed, in: field)
            rig.tap.post(.leftMouseDown); rig.settle()
            rig.set(field, item.next)
            rig.type(" there", in: field)
            rig.advance(2)
            XCTAssertEqual(rig.texts, item.texts, item.name)
            XCTAssertEqual(rig.service.status()["dropped"], .object(item.dropped), item.name)
        }
    }

    func testATitleThatOnlyCountsOrFollowsAnOpenSyllableKeepsTheBurst() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "(1) Alice - Chat") }
        rig.type("on my", in: field)
        rig.rename(field, "(12) Alice - Chat")
        rig.type(" way", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["on my way"])

        // An app that names its window after the text and hides what is being composed.
        let subject = FakeField(1)
        let mail = try CaptureRig(home: makeTempDir(), field: subject) { $0.rename(subject, "Untitled") }
        for value in ["ㅈ", "저", "점", "점ㅅ", "점시", "점심"] {
            mail.key(subject, value, .unknown)
            mail.rename(subject, value)
        }
        mail.switchTo(browser)
        XCTAssertEqual(mail.texts, ["점심"])

        // A slow app that names its window after the text: a dropped message costs no later one.
        let note = FakeField(1)
        let slow = try CaptureRig(home: makeTempDir(), field: note) { $0.rename(note, "Untitled") }
        func press(isReturn: Bool = false) { slow.tap.post(.keyDown, isReturn: isReturn); slow.settle(); slow.elapse(0.1) }
        func show(_ text: String) { slow.rename(note, text.isEmpty ? "Untitled" : text); slow.set(note, text) }
        func send(_ text: String) {
            press()
            for end in 1...text.count { press(isReturn: end == text.count); show(String(text.prefix(end))) }
        }
        send("one")
        press(); show(""); show("t") // Begun before "one" had left, so "one" is dropped.
        press(); show("tw"); press(isReturn: true); show("")
        slow.advance(2)
        send("three"); show("")
        slow.advance(2)
        XCTAssertEqual(slow.texts.last, "three")
    }

    func testNothingIsCountedWhenNoTypedTextWasLost() throws {
        let field = FakeField(1, value: "draft")
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.tap.post(.keyDown) // An arrow key.
        rig.settle()
        rig.rename(field, "other.txt")
        rig.set(field, "something else")
        rig.advance(3)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(rig.service.status()["dropped"], .object([:]))
    }

    func testALetterTypedAfterAClickIsNotRecordedUnderTheTitleBeforeIt() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
        rig.tap.post(.leftMouseDown); rig.settle()
        // The empty field already belongs to the group, whose title comes later.
        rig.type("s", in: field)
        rig.rename(field, "Alice, Bob")
        rig.type("ecret", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["ecret"])
        XCTAssertEqual(typedTitles(rig), [.known("Alice, Bob")])
    }

    func testTextThatIsBeingErasedWhenTheAppIsLeftIsNotRecorded() throws {
        for clicks in [false, true] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("hunter2", in: field)
            if clicks { rig.tap.post(.leftMouseDown) } else { rig.tap.post(.keyDown, flags: .maskCommand) }
            rig.settle()
            rig.tap.post(.keyDown); rig.settle()
            // The app has not deleted it yet.
            rig.switchTo(browser)
            XCTAssertEqual(rig.texts, [])
            XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))
        }
        // A letter from before the deletion, or a paste, shows late and uses up its key.
        for late in ["hunter2", "hunter, a longer text"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("hunter", in: field)
            rig.tap.post(.keyDown); rig.settle()
            rig.tap.post(.keyDown, flags: .maskCommand); rig.settle()
            rig.tap.post(.keyDown); rig.settle()
            rig.set(field, late)
            rig.switchTo(browser)
            XCTAssertEqual(rig.texts, [], late)
            XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]), late)
        }
    }

    func testLeavingByAShortcutOrClickDoesNotVouchForTextThatIsBeingErased() throws {
        let shortcut: (CaptureRig) -> Void = { $0.tap.post(.keyDown, flags: .maskCommand); $0.settle() }
        let click: (CaptureRig) -> Void = { $0.tap.post(.leftMouseDown); $0.settle() }
        let key: (CaptureRig) -> Void = { $0.tap.post(.keyDown); $0.settle() }
        let returnKey: (CaptureRig) -> Void = { $0.tap.post(.keyDown, isReturn: true); $0.settle() }
        typealias Case = (name: String, erase: (CaptureRig, FakeField) -> Void)
        let cases: [Case] = [
            ("select by shortcut, Delete", { rig, _ in shortcut(rig); key(rig) }),
            ("select by click, Delete", { rig, _ in click(rig); key(rig) }),
            ("cut, Return", { rig, _ in shortcut(rig); returnKey(rig) }),
            ("cut, Return, a tick", { rig, _ in shortcut(rig); returnKey(rig); rig.advance(0.6) }),
            ("Delete, text of the app", { rig, field in key(rig); rig.set(field, "hunter2 and a completion") }),
            ("cut, Return, text of the app", { rig, field in
                shortcut(rig); returnKey(rig)
                rig.set(field, "hunter2 and a completion")
            }),
        ]
        let leaves: [(name: String, press: (CaptureRig) -> Void)] = [
            ("shortcut", shortcut), ("click", click), ("shortcuts in a row", { shortcut($0); shortcut($0); click($0); shortcut($0) }),
        ]
        for item in cases {
            for leave in leaves {
                let field = FakeField(1), name = "\(item.name), left by \(leave.name)"
                let rig = try CaptureRig(home: makeTempDir(), field: field)
                rig.type("hunter2", in: field)
                item.erase(rig, field)
                leave.press(rig)
                // The app has not deleted it yet.
                rig.switchTo(browser)
                XCTAssertEqual(rig.texts, [], name)
                XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]), name)
            }
        }
    }

    func testAnOrdinaryTextLeftByAShortcutOrClickIsRecordedWhole() throws {
        for clicks in [false, true] {
            for times in 1...3 {
                let field = FakeField(1), name = "click: \(clicks), \(times) times"
                let rig = try CaptureRig(home: makeTempDir(), field: field)
                rig.type("on my wa", in: field)
                // The last letter shows, but its notification has not come.
                rig.tap.post(.keyDown); rig.settle()
                field.state.withLock { $0.content?.value = "on my way" }
                for _ in 0..<times {
                    if clicks { rig.tap.post(.leftMouseDown) } else { rig.tap.post(.keyDown, flags: .maskCommand) }
                    rig.settle()
                }
                rig.switchTo(browser)
                XCTAssertEqual(rig.texts, ["on my way"], name)
                XCTAssertEqual(rig.service.status()["dropped"], .object([:]), name)
            }
        }
    }

    func testALetterAfterAClickStaysInDoubtThroughAShortcutAndANewTitle() throws {
        for shortcuts in 1...3 {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
            rig.tap.post(.leftMouseDown); rig.settle()
            // The empty field already belongs to the group, whose title comes later.
            rig.type("s", in: field)
            for _ in 0..<shortcuts { rig.tap.post(.keyDown, flags: .maskCommand); rig.settle() }
            rig.rename(field, "Alice, Bob")
            rig.type("ecret plan", in: field)
            rig.advance(2)
            XCTAssertEqual(rig.texts, ["ecret plan"], "\(shortcuts)")
            XCTAssertEqual(typedTitles(rig), [.known("Alice, Bob")], "\(shortcuts)")
        }

        // The title of the click is still to come after another one has ended the burst.
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
        rig.tap.post(.leftMouseDown); rig.settle()
        rig.type("s", in: field)
        rig.rename(field, "Bob")
        rig.type("ecret", in: field)
        rig.rename(field, "Bob, Carol")
        rig.type(" plan", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, [" plan"])
        XCTAssertEqual(typedTitles(rig), [.known("Bob, Carol")])
    }

    func testATitleThatFollowsTheTextAfterAClickSplitsTheBurstOnce() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Untitled") }
        rig.tap.post(.leftMouseDown); rig.settle()
        for (index, character) in "on my way".enumerated() {
            rig.elapse(0.05)
            rig.type(String(character), in: field)
            rig.rename(field, String("on my way".prefix(index + 1)))
        }
        rig.advance(0.6)
        rig.key(field, "", isReturn: true)
        // Only the letter that may belong to the document before the click is missing.
        XCTAssertEqual(rig.texts, ["n my way"])
        XCTAssertEqual(typedTitles(rig), [.known("o")])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))
    }

    func testLateLettersInAWindowNamedAfterItsTextDoNotHideADeletion() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Untitled") }
        rig.tap.post(.leftMouseDown); rig.settle()
        // A message, then another one that Option-Delete erases before Return. The app shows each key 0.3 s
        // late, and after the click the title of the new document before its text.
        let textFrom = 0.63
        let keys: [(at: Double, shows: String, isReturn: Bool)] = [
            (0.08, "o", false), (0.22, "on", false), (0.55, "onm", false), (0.79, "onmy", false), (1.07, "onmyw", false),
            (1.21, "onmywa", false), (1.31, "onmyway", false), (1.46, "", true),
            (3.38, "h", false), (3.58, "hu", false), (3.79, "hun", false), (4.03, "", false), (4.28, "", true),
        ]
        var steps: [(at: Double, run: () -> Void)] = stride(from: 0.11, to: 8, by: 0.5).map { ($0, { rig.tick() }) }
        steps.append((textFrom, { rig.set(field, "on") }))
        for key in keys {
            steps.append((key.at, { rig.tap.post(.keyDown, isReturn: key.isReturn); rig.settle() }))
            steps.append((key.at + 0.3, {
                rig.rename(field, key.shows.isEmpty ? "Untitled" : key.shows)
                if key.at + 0.3 > textFrom { rig.set(field, key.shows) }
            }))
        }
        var time = 0.0
        for step in steps.sorted(by: { $0.at < $1.at }) {
            rig.elapse(step.at - time)
            time = step.at
            step.run()
        }
        XCTAssertEqual(rig.texts, ["onmyway"])
        XCTAssertEqual(typedTitles(rig), [.known("on")])
    }

    func testAPauseDoesNotEndTheBurstRightAfterAShortcutOrClick() throws {
        for (erases, texts) in [(true, []), (false, ["hunter2"])] {
            for wait in [1.7, 1.95] {
                for clicks in [false, true] {
                    let field = FakeField(1), name = "erased: \(erases), \(wait) s, click: \(clicks)"
                    let rig = try CaptureRig(home: makeTempDir(), field: field)
                    rig.type("hunter2", in: field)
                    rig.elapse(wait)
                    if clicks { rig.tap.post(.leftMouseDown) } else { rig.tap.post(.keyDown, flags: .maskCommand) }
                    rig.settle()
                    // The pause is over before the app shows a cut.
                    rig.advance(2.01 - wait)
                    if erases { rig.set(field, "") }
                    rig.advance(0.5)
                    XCTAssertEqual(rig.texts, texts, name)
                    XCTAssertEqual(rig.service.status()["dropped"], .object([:]), name)
                }
            }
        }
    }

    func testInputJustAfterThePauseDoesNotHideACutJustBeforeIt() throws {
        // Seconds after the last key: the cut, the next input, the check, and when the app shows the cut.
        let timings = [(1.95, 2.02, 2.1, 2.15), (1.8, 2.05, 2.1, 2.15), (1.7, 2.01, 2.05, 2.1), (1.8, 2.05, 2.2, 2.25), (1.9, 2.1, 2.3, 2.35)]
        for (cut, next, check, shown) in timings {
            for clicks in [true, false] {
                let field = FakeField(1), name = "cut: \(cut) s, next: \(next) s, click: \(clicks)"
                let rig = try CaptureRig(home: makeTempDir(), field: field)
                rig.type("hunter2", in: field)
                rig.elapse(cut)
                rig.tap.post(.keyDown, flags: .maskCommand); rig.settle()
                rig.elapse(next - cut)
                if clicks { rig.tap.post(.leftMouseDown) } else { rig.tap.post(.keyDown, flags: .maskCommand) }
                rig.settle()
                rig.advance(check - next)
                rig.elapse(shown - check)
                rig.set(field, "")
                rig.advance(0.5)
                XCTAssertEqual(rig.texts, [], name)
            }
        }
    }

    func testAClickAfterThePauseKeepsTheDraftUnderItsOwnConversation() throws {
        for wait in [2.05, 2.2, 2.3] {
            let field = FakeField(1), name = "\(wait) s"
            let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
            rig.type("draft for alice", in: field)
            for _ in 0..<3 { rig.advance(0.5) }
            rig.advance(0.4)
            // The pause is over, and the owner opens another conversation before the next tick.
            rig.elapse(wait - 1.9)
            rig.tap.post(.leftMouseDown); rig.settle()
            rig.advance(2.4 - wait)
            rig.rename(field, "Bob")
            rig.set(field, "")
            rig.advance(0.5)
            XCTAssertEqual(rig.texts, ["draft for alice"], name)
            XCTAssertEqual(typedTitles(rig), [.known("Alice")], name)
            XCTAssertEqual(rig.service.status()["dropped"], .object([:]), name)
        }
    }

    func testALetterTypedAfterAClickJustAfterThePauseIsNotRecordedUnderTheTitleBeforeIt() throws {
        for clicks in [true, false] {
            let field = FakeField(1), name = "click: \(clicks)"
            let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
            rig.type("o", in: field)
            rig.key(field, "")
            for _ in 0..<3 { rig.advance(0.5) }
            rig.advance(0.4)
            // The pause is over, and the owner opens the group just before the next tick.
            rig.elapse(0.4)
            if clicks { rig.tap.post(.leftMouseDown) } else { rig.tap.post(.keyDown, flags: .maskCommand) }
            rig.settle()
            rig.advance(0.1)
            // The empty field already belongs to the group, whose title comes later.
            rig.type("s", in: field)
            rig.rename(field, "Alice, Bob")
            rig.type("ecret plan", in: field)
            rig.advance(2)
            XCTAssertEqual(rig.texts, ["ecret plan"], name)
            XCTAssertEqual(typedTitles(rig), [.known("Alice, Bob")], name)
            XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]), name)
        }
    }

    func testRepeatedClicksDoNotDelayTheHandOverWithoutEnd() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("on my way", in: field)
        // A click 0.1 s before every tick.
        for _ in 0..<6 {
            rig.elapse(0.4)
            rig.tap.post(.leftMouseDown); rig.settle()
            rig.advance(0.1)
        }
        XCTAssertEqual(rig.texts, ["on my way"])
        XCTAssertEqual(rig.service.status()["dropped"], .object([:]))
    }

    func testArrowKeysDoNotVouchForTheTextOfAnotherDocument() throws {
        for order in ["title first", "text first", "together"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field) { $0.rename(field, "Alice") }
            rig.type("ok", in: field)
            for _ in 0..<5 { rig.tap.post(.keyDown); rig.settle() }
            if order == "title first" { rig.rename(field, "Alice, Bob"); rig.change(.focus) }
            if order == "text first" { rig.set(field, "yo") }
            rig.elapse(0.1)
            rig.rename(field, "Alice, Bob")
            rig.set(field, "yo")
            rig.type(" secret", in: field)
            rig.advance(2)
            XCTAssertEqual(rig.texts, [" secret"], order)
            XCTAssertEqual(typedTitles(rig), [.known("Alice, Bob")], order)
            XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]), order)
        }
        // Letters corrected between two looks are an edit, also when the title says "Edited" with them.
        for title in ["notes.txt", "notes.txt - Edited"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("teh", in: field)
            for _ in 0..<4 { rig.tap.post(.keyDown); rig.settle() }
            rig.rename(field, title)
            rig.set(field, "the")
            rig.type(" plan", in: field)
            rig.advance(2)
            XCTAssertEqual(rig.texts, ["the plan"], title)
        }
    }

    func testAnExcludedTitleDropsTheBurstThatWentOnUnderIt() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field) {
            $0.rename(field, "(no subject)")
            $0.decisions.rule.withLock { $0 = { if case .known(let title) = $0.windowTitle { !title.contains("Kim") } else { true } } }
        }
        type("Dinner with Kim", in: field, rig, titleFirst: false) { $0 }
        let reads = field.contentReads
        type(" at 7", in: field, rig, titleFirst: false) { $0 }
        rig.advance(3)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(field.contentReads, reads)

        // At the hand-over the first and the last title both count.
        for excluded in ["(no subject)", "Lunch"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field) {
                $0.rename(field, "(no subject)")
                $0.decisions.rule.withLock { $0 = { $0.stage == .beforeRead || $0.windowTitle != .known(excluded) } }
            }
            type("Lunch", in: field, rig, titleFirst: false) { $0 }
            rig.advance(2)
            XCTAssertEqual(rig.texts, [], excluded)
        }
    }

    // MARK: Erased and sent text

    func testErasedTextIsNotRecordedAndSentTextIs() throws {
        typealias Case = (name: String, end: (CaptureRig, FakeField) -> Void, texts: [String])
        let cases: [Case] = [
            ("select all and delete", { rig, field in
                rig.key(field, "hunter2", flags: .maskCommand)
                rig.key(field, "")
            }, []),
            ("delete the line", { $0.key($1, "", flags: .maskCommand) }, []),
            ("cut from the menu", { rig, field in rig.tap.post(.leftMouseDown); rig.set(field, "") }, []),
            ("delete after a Return", { rig, field in
                rig.key(field, "hunter2", isReturn: true)
                rig.key(field, "")
            }, []),
            ("replace all with a new line", { rig, field in
                rig.key(field, "hunter2", flags: .maskCommand)
                rig.key(field, "\n", isReturn: true)
            }, []),
            ("line break", { $0.key($1, "", flags: .maskShift, isReturn: true) }, []),
            ("Return", { $0.key($1, "", isReturn: true) }, ["hunter2"]),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("hunter2", in: field)
            item.end(rig, field)
            rig.advance(3)
            XCTAssertEqual(rig.texts, item.texts, item.name)
        }
    }

    func testTextThatMayHaveBeenErasedSinceTheLastLookIsNotRecorded() throws {
        typealias Case = (name: String, press: (CaptureRig) -> Void, texts: [String])
        let cases: [Case] = [
            ("select all and delete", { $0.tap.post(.keyDown, flags: .maskCommand); $0.tap.post(.keyDown) }, []),
            ("cut", { $0.tap.post(.keyDown, flags: .maskCommand) }, []),
            ("Return", { $0.tap.post(.keyDown, isReturn: true) }, ["hunter2"]),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("hunter2", in: field)
            // The window closes before anyone could look at the field again.
            item.press(rig)
            field.state.withLock { $0.content = nil; $0.title = .unavailable }
            rig.switchTo(browser)
            XCTAssertEqual(rig.texts, item.texts, item.name)
            let dropped: [String: JSONValue] = item.texts.isEmpty ? ["text_unverified": .number(1)] : [:]
            XCTAssertEqual(rig.service.status()["dropped"], .object(dropped), item.name)
        }
    }

    /// A paste and then Return looks the same as a cut and then Return, so the text is dropped.
    func testAMessageSentRightAfterAPasteKeepsItsTypedPart() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("see ", in: field)
        rig.key(field, "see LINK", flags: .maskCommand)
        // The app has already sent the message when the key signal is handled.
        field.state.withLock { $0.content?.value = "" }
        rig.key(field, "", isReturn: true)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))
    }

    func testOnlyReturnAloneMeansThatAnEmptiedFieldWasSent() throws {
        typealias Case = (name: String, typed: String, press: (CaptureRig) -> Void, texts: [String])
        let shortcut: (CaptureRig) -> Void = { $0.tap.post(.keyDown, flags: .maskCommand) }
        let cases: [Case] = [
            ("select all and delete", "hunter2", { shortcut($0); $0.tap.post(.keyDown) }, []),
            ("Option-Delete", "hunter2", { $0.tap.post(.keyDown, flags: .maskAlternate) }, []),
            ("cut", "hunter2", shortcut, []),
            ("select all and type hi", "hunter2", { shortcut($0); $0.tap.post(.keyDown); $0.tap.post(.keyDown) }, []),
            ("last letters not seen", "hel", { $0.tap.post(.keyDown); $0.tap.post(.keyDown) }, []),
            ("ordinary message", "hello", { _ in }, ["hello"]),
        ]
        // The app answers at once, or only after a tick has looked at the field in between.
        for item in cases {
            for wait in [0, 0.6] {
                let field = FakeField(1), name = "\(item.name), \(wait) s"
                let rig = try CaptureRig(home: makeTempDir(), field: field)
                rig.type(item.typed, in: field)
                item.press(rig)
                rig.tap.post(.keyDown, isReturn: true)
                rig.advance(wait)
                rig.set(field, "")
                rig.advance(3)
                XCTAssertEqual(rig.texts, item.texts, name)
                let dropped: [String: JSONValue] = item.texts.isEmpty ? ["text_unverified": .number(1)] : [:]
                XCTAssertEqual(rig.service.status()["dropped"], .object(dropped), name)
            }
        }
    }

    /// The app is behind: what came before the deletion shows only after it, and uses up its key.
    func testInputThatShowsLateDoesNotTurnADeletionIntoASentMessage() throws {
        let shortcut: (CaptureRig) -> Void = { $0.tap.post(.keyDown, flags: .maskCommand) }
        let click: (CaptureRig) -> Void = { $0.tap.post(.leftMouseDown) }
        typealias Case = (name: String, late: (CaptureRig) -> Void, value: String)
        let cases: [Case] = [("letter", { $0.tap.post(.keyDown) }, "hunter2"), ("paste", shortcut, "hunter, a longer text")]
        for item in cases {
            for (select, selects) in [("shortcut", shortcut), ("click", click)] {
                for returnFirst in [true, false] {
                    for ticks in [false, true] {
                        let name = "\(item.name), \(select), Return first: \(returnFirst), tick: \(ticks)"
                        let field = FakeField(1)
                        let rig = try CaptureRig(home: makeTempDir(), field: field)
                        rig.type("hunter", in: field)
                        item.late(rig); rig.settle(); rig.elapse(0.1)
                        selects(rig); rig.settle(); rig.elapse(0.1)
                        rig.tap.post(.keyDown); rig.settle(); rig.elapse(0.05)
                        if returnFirst { rig.tap.post(.keyDown, isReturn: true); rig.settle() }
                        rig.set(field, item.value)
                        if !returnFirst { rig.tap.post(.keyDown, isReturn: true); rig.settle() }
                        if ticks { rig.tick() }
                        rig.elapse(0.1)
                        rig.set(field, "")
                        rig.advance(3)
                        XCTAssertEqual(rig.texts, [], name)
                        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]), name)
                    }
                }
            }
        }
    }

    func testALineBreakOrAReturnWithoutEffectAfterAPasteKeepsTheText() throws {
        // The text stands for a whole pause, or a look settles the paste before the app is left.
        for (answer, leaves) in [("PASTED!\n", false), ("PASTED!\n", true), ("PASTED!", false)] {
            let field = FakeField(1), name = "\(answer.debugDescription), leaves: \(leaves)"
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.key(field, "PASTED", flags: .maskCommand)
            rig.key(field, "PASTED!")
            rig.key(field, answer, isReturn: true)
            for _ in 0..<(leaves ? 3 : 8) { rig.advance(0.5) }
            if leaves { rig.switchTo(browser) }
            XCTAssertEqual(rig.texts, [String(answer.dropFirst(6))], name)
            XCTAssertEqual(rig.service.status()["dropped"], .object([:]), name)
        }
    }

    func testAKeyGivenUpWhenTheAppWritesTextStaysInDoubt() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("hunter2", in: field)
        // Option-Delete, whose effect shows only after the app has added text of its own.
        rig.tap.post(.keyDown, flags: .maskAlternate); rig.settle()
        rig.set(field, "hunter2 and a completion")
        rig.tap.post(.keyDown, isReturn: true); rig.settle()
        rig.set(field, "")
        rig.advance(3)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))
    }

    func testALetterThatWasGivenUpDoesNotVouchForADeletionLater() throws {
        // A tick comes between the deletion and the late letter.
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        func press(_ flags: CGEventFlags = [], isReturn: Bool = false) {
            rig.tap.post(.keyDown, flags: flags, isReturn: isReturn); rig.settle()
        }
        rig.type("hunter", in: field)
        press(); rig.elapse(0.1)
        press(.maskCommand); rig.elapse(0.45)
        press(); rig.advance(0.1)
        rig.set(field, "hunter2")
        press(isReturn: true)
        rig.set(field, "")
        rig.advance(3)
        XCTAssertEqual(rig.texts, [])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))

        // A new title ends the burst while a letter has not shown yet, so every later one is a key behind.
        let other = FakeField(1)
        let next = try CaptureRig(home: makeTempDir(), field: other)
        func key(_ flags: CGEventFlags = [], isReturn: Bool = false) {
            next.tap.post(.keyDown, flags: flags, isReturn: isReturn); next.settle()
        }
        next.type("hello", in: other)
        key()
        next.rename(other, "Bob")
        key(); next.set(other, "hellox")
        key(); next.set(other, "helloxa")
        key(.maskAlternate); next.set(other, "helloxab")
        key(isReturn: true)
        next.set(other, "")
        next.advance(3)
        XCTAssertFalse(next.texts.joined().contains("x"), "\(next.texts)")
    }

    func testAMessageReplacedByTheNextOneBeforeALookIsCounted() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("hello", in: field)
        rig.tap.post(.keyDown, isReturn: true)
        // The app sent it only after the next key, and shows both changes at once.
        rig.key(field, "h")
        rig.type("i", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["hi"])
        XCTAssertEqual(rig.service.status()["dropped"], .object(["text_unverified": .number(1)]))
    }

    // MARK: Text the app writes

    func testTextTheAppWritesAfterAKeyIsNotTyped() throws {
        typealias Case = (name: String, act: (CaptureRig, FakeField) -> Void, texts: [String])
        let cases: [Case] = [
            ("terminal output", { rig, field in
                rig.type("cat .env", in: field)
                rig.key(field, "cat .env\nTOKEN=abc\n$ ", isReturn: true)
            }, ["cat .env"]),
            ("completion", { rig, field in
                rig.type("Dear M", in: field)
                rig.key(field, "Dear Morgan, thank you for your letter")
            }, ["Dear M"]),
            ("recalled message", { rig, field in
                rig.type("ok", in: field)
                rig.key(field, "an older message")
            }, []),
            ("a second part of the output", { rig, field in
                rig.type("ls", in: field)
                rig.tap.post(.keyDown); rig.tap.post(.keyDown); rig.tap.post(.keyDown)
                rig.set(field, "ls and a lot more")
                rig.set(field, "ls and a lot more!")
            }, ["ls"]),
            ("long after an arrow key", { rig, field in
                rig.type("a", in: field)
                rig.key(field, "a")
                rig.advance(1)
                rig.set(field, "ab")
            }, ["a"]),
            ("draft put back after sending", { rig, field in
                rig.type("sent", in: field)
                rig.key(field, "", isReturn: true)
                rig.set(field, "draft ")
                rig.type("x", in: field)
            }, ["sent", "x"]),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            item.act(rig, field)
            rig.advance(3)
            XCTAssertEqual(rig.texts, item.texts, item.name)
        }
    }

    func testComposedTextIsTypedHoweverItIsCommitted() throws {
        func open(_ at: Int, _ length: Int = 1) -> FieldContent.Composition { .marked(NSRange(location: at, length: length)) }
        typealias Case = (name: String, act: (CaptureRig, FakeField) -> Void, texts: [String])
        let cases: [Case] = [
            ("syllable that splits", { rig, field in
                rig.key(field, "ㄱ", open(0)); rig.key(field, "가", open(0)); rig.key(field, "간", open(0))
                rig.key(field, "가나", open(1)); rig.key(field, "가나 ")
            }, ["가나 "]),
            ("two notifications for one key", { rig, field in
                rig.key(field, "안", open(0))
                rig.key(field, "안")
                rig.set(field, "안ㄴ", open(1))
                rig.key(field, "안녕", open(1)); rig.key(field, "안녕!")
            }, ["안녕!"]),
            ("commit by clicking elsewhere", { rig, field in
                rig.key(field, "하", open(0))
                rig.tap.post(.leftMouseDown)
                rig.set(field, "하")
            }, ["하"]),
            ("kana and back from kanji", { rig, field in
                for step in ["ｎ", "に", "にｈ", "にほ", "にほｎ", "にほん"] {
                    rig.key(field, step, open(0, step.count))
                }
                rig.key(field, "日本", open(0, 2)); rig.key(field, "にほん", open(0, 3)); rig.key(field, "日本", open(0, 2))
                rig.key(field, "日本", isReturn: true)
            }, ["日本"]),
            ("pinyin with spaces", { rig, field in
                rig.key(field, "n", open(0)); rig.key(field, "ni", open(0, 2)); rig.key(field, "ni h", open(0, 4))
                rig.key(field, "ni ha", open(0, 5)); rig.key(field, "ni hao", open(0, 6)); rig.key(field, "你好")
            }, ["你好"]),
            ("prediction taken over", { rig, field in
                rig.key(field, "meeting", open(1, 6)); rig.key(field, "meeting", open(2, 5))
                rig.key(field, "meeting ")
            }, ["me\n "]),
            ("syllable that splits in an app that hides composition", { rig, field in
                rig.key(field, "ㄱ", .unknown); rig.key(field, "가", .unknown); rig.key(field, "간", .unknown)
                rig.key(field, "가나", .unknown)
                rig.switchTo(browser)
            }, ["가나"]),
        ]
        for item in cases {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            item.act(rig, field)
            rig.advance(3)
            XCTAssertEqual(rig.texts, item.texts, item.name)
        }
    }

    func testASyllableComposedDuringAPauseIsNotRecordedAfterIt() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        try rig.service.pause(for: 900)
        rig.set(field, "비", .marked(NSRange(location: 0, length: 1)))
        rig.advance(900)
        rig.key(field, "비ㄱ", .marked(NSRange(location: 1, length: 1)))
        rig.key(field, "비가", .marked(NSRange(location: 1, length: 1)))
        rig.key(field, "비가!")
        rig.advance(2)
        XCTAssertEqual(rig.texts, ["가!"])
    }

    func testAKeyForTheNextFieldLeavesNoTime() throws {
        let field = FakeField(1)
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        let started = rig.clock.withLock { $0 }
        rig.type("casey", in: field)
        // Tab and the first keys of a password arrive before the app reports the new focus.
        for _ in 0..<3 { rig.elapse(0.1); rig.tap.post(.keyDown) }
        rig.desk.state.withLock { $0.fields[101] = FakeField(2, role: "AXTextField", subrole: "AXSecureTextField") }
        rig.change(.focus)
        guard case .typedText("casey", _, let ended)? = rig.events.last?.content else { return XCTFail("no text event") }
        XCTAssertEqual(ended, started)
    }

    func testAKeyPressInAProtectedFieldEndsInTheCallback() {
        let received = Locked<[InputSignal]>([])
        let queue = DispatchQueue(label: "test.tap")
        let tap = InputTap(port: FakeTapPort(), queue: queue) { signal, _ in received.withLock { $0.append(signal) } }
        tap.share(InputFocus(field: nil))
        tap.handle(.keyDown, TapInput())
        tap.share(InputFocus(field: 4))
        tap.handle(.keyDown, TapInput())
        queue.sync {}
        XCTAssertEqual(received.withLock { $0 }, [.key(field: 4)])
    }

    func testAFieldThatTurnsProtectedMidBurstLeavesNothing() throws {
        for change in ["subrole", "secure input"] {
            let field = FakeField(1)
            let rig = try CaptureRig(home: makeTempDir(), field: field)
            rig.type("abc", in: field)
            if change == "subrole" { field.state.withLock { $0.metadata?.subrole = "AXSecureTextField" } }
            else { rig.desk.state.withLock { $0.secureInput = true } }
            rig.switchTo(browser)
            XCTAssertEqual(rig.texts, [], change)
        }
    }

    func testMaskUsesTheTextAroundWhatWasTyped() throws {
        let field = FakeField(1, value: "password: ")
        let rig = try CaptureRig(home: makeTempDir(), field: field)
        rig.type("hunter2", in: field)
        rig.advance(2)
        XCTAssertEqual(rig.texts, [CaptureMask.mask])
    }

    func testMaskCoversSecretsAndNumbersAndKeepsNamesAndPhones() {
        let key = "sk-" + String(repeating: "a1", count: 12)
        let masked: [(String, String)] = [
            ("password: hunter2 ok", "hunter2"), ("DB_PASSWORD=hunter2", "hunter2"), ("dbPassword=hunter2", "hunter2"),
            (#"{"password": "two words"}"#, "two words"), ("비밀번호는 hunter2야", "hunter2"), ("비번 0000", "0000"),
            ("curl -u me:hunter2 x", "hunter2"), ("mysql --password hunter2", "hunter2"),
            ("use \(key) now", key), ("Authorization: Bearer abcdefgh1234", "abcdefgh1234"),
            ("postgres://me:hunter2@db/x", "hunter2"), ("인증번호 482913", "482913"), ("your login code is 482913", "482913"),
            ("card 4111 1111 1111 1111 exp", "4111 1111 1111 1111"), ("4111-1111-1111-1111", "4111-1111-1111-1111"),
            ("4111111111111111", "4111111111111111"), ("3782 822463 10005", "3782 822463 10005"),
            ("GB82 WEST 1234 5698 7654 32", "GB82 WEST 1234 5698 7654 32"), ("계좌번호 국민 123456789012", "123456789012"),
            ("account number: 12345678", "12345678"), ("110-123-456789로 보내", "110-123-456789"),
            ("국민은행 123456-78-901234", "123456-78-901234"),
            ("900101-1234567", "900101-1234567"), ("9001011234567", "9001011234567"), ("123-45-6789", "123-45-6789"),
            ("여권번호 M12345678", "M12345678"), ("11-12-123456-78", "11-12-123456-78"),
            ("-----BEGIN " + "PRIVATE KEY-----\nQUJD\n-----END " + "PRIVATE KEY-----", "QUJD"),
        ]
        for (text, secret) in masked {
            let result = CaptureMask.masked(text)
            XCTAssertFalse(result.contains(secret), "\(text) -> \(result)")
            XCTAssertTrue(result.contains(CaptureMask.mask), text)
        }
        for text in ["Call Casey Kim at 010-1234-5678 or +82 10 1234 5678", "02-123-4567, 415-555-0199, 1-415-555-0199",
                     "01012345678 01098765432", "우리은행 010-1234-5678", "비밀번호를 바꾸는 방법", "The meeting is on 2026-12-24 at 12:30",
                     "order 1234567890123", "https://example.com/docs?lang=en", "The key: simplicity"] {
            XCTAssertEqual(CaptureMask.masked(text), text)
        }
        XCTAssertEqual(CaptureMask.masked("비밀번호는 hunter2야"), "비밀번호는 \(CaptureMask.mask)야")
    }

    func testAKeyThatAHyphenJoinsToAWordIsMasked() {
        // Joined here so that no line of this file has the form of a key.
        let random = "q7Rk2Zp9Lw4Xv8Bn3Td6"
        for (prefix, body) in [("sk-", "proj-\(random)_\(random)"), ("sk-", "abcdefghij0123456789"), ("SK-", random),
                               ("ghp_", random), ("glpat-", "Vr7uUsv-xBClA81-QzD1"), ("AKIA", "QWERTYUIOPASDFGH"),
                               ("SG.", "\(random).\(random)"), ("npm_", random)] {
            XCTAssertEqual(CaptureMask.masked("open /srv/backup-\(prefix)\(body)/notes.txt"),
                           "open /srv/backup-\(CaptureMask.mask)/notes.txt")
        }
    }

    func testKeysOfMoreProvidersAreMaskedAndTheWordAsiaStays() {
        let random = "q7Rk2Zp9Lw4Xv8Bn3Td6Yc5Hs1Mf0Jg8Ea2Uo4"
        for key in ["whsec_" + random, "ASIA" + "Q7RK2ZP9LW4XV8BN", "rk_test_" + random, "GHP_" + random,
                    "SG." + random + "." + random] {
            for before in ["use ", "/srv/", "backup-"] {
                XCTAssertEqual(CaptureMask.masked("\(before)\(key) now"), "\(before)\(CaptureMask.mask) now")
            }
        }
        for text in ["asia-pacific-headquarters", "ASIAPACIFIC offices", "Asia1234567890123456"] {
            XCTAssertEqual(CaptureMask.masked(text), text)
        }
    }

    func testANameThatHoldsTheLettersOfAPrefixAfterAHyphenStays() {
        for text in ["docs/risk-management-plan-2026.md", "desk-booking-overview and disk-space-report-20241215T101500",
                     "locales/messages-sk-translations.json", "dist/messages-sk-DfG3kLm9.js", "WEB-SK-MESSAGES-2024-01-15",
                     "messages-en-SG.properties", "app-zh-sg.translation-file.json", "run-npm_configuration.log",
                     "publish-pypi-package-v1beta1"] {
            XCTAssertEqual(CaptureMask.masked(text), text)
        }
    }
}
