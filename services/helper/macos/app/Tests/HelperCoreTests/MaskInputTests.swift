import XCTest
@testable import HelperCore

/// Runs the same masking cases as the Rust rules in Psyche.
final class MaskInputTests: XCTestCase {
    private struct Inputs: Decodable { let cases: [Case] }

    private struct Case: Decodable {
        let name: String
        let text: [Piece]

        var input: String {
            text.map { piece in
                switch piece {
                case .stays(let text), .either(let text): text
                case .hidden(let parts): parts.joined()
                }
            }.joined()
        }

        func masked(either: Bool) -> String {
            text.map { piece in
                switch piece {
                case .stays(let text): text
                case .hidden: CaptureMask.mask
                case .either(let text): either ? CaptureMask.mask : text
                }
            }.joined()
        }
    }

    private enum Piece: Decodable {
        case stays(String), hidden([String]), either(String)
        private enum Key: String, CodingKey { case secret, either }

        init(from decoder: Decoder) throws {
            if let text = try? decoder.singleValueContainer().decode(String.self) {
                self = .stays(text)
                return
            }
            let fields = try decoder.container(keyedBy: Key.self)
            if let parts = try fields.decodeIfPresent([String].self, forKey: .secret) {
                self = .hidden(parts)
            } else {
                self = .either(try fields.decode(String.self, forKey: .either))
            }
        }
    }

    /// A copied file can be one word of this length. Read again from each of its letters it took minutes.
    func testALongWordIsReadOnce() {
        let start = Date()
        let text = String(repeating: "q7Rk2Zp9Lw", count: 20_000) + " password: " + "orchard42"
        XCTAssertFalse(CaptureMask.masked(text).contains("orchard42"))
        XCTAssertLessThan(Date().timeIntervalSince(start), 10)
    }

    func testEverySharedInputIsMaskedAsItSays() throws {
        let fixtures = try XCTUnwrap(Bundle.module.url(forResource: "Fixtures", withExtension: nil))
        let file = fixtures.appendingPathComponent("inputs.json")
        let cases = try JSONDecoder().decode(Inputs.self, from: Data(contentsOf: file)).cases
        XCTAssertFalse(cases.isEmpty)
        for item in cases {
            let found = CaptureMask.masked(item.input)
            XCTAssertTrue([true, false].contains { item.masked(either: $0) == found }, "\(item.name): \(found)")
        }
    }
}
