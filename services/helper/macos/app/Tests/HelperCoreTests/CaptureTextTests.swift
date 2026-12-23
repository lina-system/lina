import XCTest
import AppKit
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
        rig.key(field, "안녕", .marked(NSRange(location: 1, length: 1)))
        rig.key(field, "")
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

    func testAKeyPressInAProtectedFieldEndsInTheCallback() {
        let received = Locked<[InputSignal]>([])
        let queue = DispatchQueue(label: "test.tap")
        let tap = InputTap(port: FakeTapPort(), queue: queue) { signal, _ in received.withLock { $0.append(signal) } }
        tap.share(InputFocus(field: nil))
        tap.handle(.keyDown, flags: [], at: .zero)
        tap.share(InputFocus(field: 4))
        tap.handle(.keyDown, flags: [], at: .zero)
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
}
