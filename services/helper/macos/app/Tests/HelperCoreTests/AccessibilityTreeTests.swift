import XCTest
import ApplicationServices
@testable import HelperCore

final class FakeElement: AccessibilityElement {
    let role: String
    var subrole: String?
    let frame: CGRect?
    var text = String(repeating: "v", count: 600)
    var children: [FakeElement]
    var requestedChildren = 0
    var valueReads = 0
    var unreadable: Set<String> = []
    var address: String?
    var failsToCount = false, failsToFetch = false
    var countError: HelperError?
    var onSnapshot: () -> Void = {}
    init(_ role: String, subrole: String? = nil, frame: CGRect? = nil, text: String? = nil, _ children: [FakeElement] = []) {
        self.role = role; self.subrole = subrole; self.frame = frame; self.children = children
        if let text { self.text = text }
    }
    func snapshot() throws -> [String: JSONValue] {
        onSnapshot()
        let all: [String: JSONValue] = ["role": .string(role), "subrole": subrole.map(JSONValue.string) ?? .null,
         "title": .string(String(repeating: "🙂", count: 600)),
         "frame": frame.map { .object(["x": .number($0.minX), "y": .number($0.minY), "width": .number($0.width), "height": .number($0.height)]) } ?? .null]
        return all.filter { !unreadable.contains($0.key) }
    }
    func value() throws -> String? { valueReads += 1; return text }
    func label(_ snapshot: [String: JSONValue]) throws -> String? { "label of " + role }
    func pageAddress() throws -> String? { address }
    func childCount() throws -> Int? {
        if let countError { throw countError }
        return failsToCount ? nil : children.count
    }
    func child(at index: Int) throws -> (any AccessibilityElement)? {
        requestedChildren += 1
        return !failsToFetch && children.indices.contains(index) ? children[index] : nil
    }
}

final class AccessibilityTreeTests: XCTestCase {
    private var context: ActionContext { testContext() }
    func testTraversalLimitsAndStablePaths() throws {
        let button = FakeElement("AXButton")
        let root = FakeElement("AXApplication", [FakeElement("AXWindow", [button]), FakeElement("AXWindow")])
        let nodes = try AccessibilityTree.read(root, depth: 8, maxNodes: 2000, context: context)
        XCTAssertEqual(nodes.compactMap { $0["path"]?.string }, ["0", "0/0", "0/0/0", "0/1"])
        XCTAssertEqual(nodes.last?["role"], .string("AXWindow"))
        XCTAssertEqual(nodes.first?["title"]?.string?.count, 512)
        XCTAssertEqual(nodes.first?["value"]?.string?.count, 512)
        XCTAssertEqual(try AccessibilityTree.read(root, depth: 0, maxNodes: 10, context: context).count, 1)
        XCTAssertEqual(try AccessibilityTree.read(root, depth: 1, maxNodes: 10, context: context).count, 3)
        root.requestedChildren = 0
        XCTAssertEqual(try AccessibilityTree.read(root, depth: 8, maxNodes: 1, context: context).count, 1)
        XCTAssertEqual(root.requestedChildren, 0)
        XCTAssertEqual(try AccessibilityTree.read(root, depth: 8, maxNodes: 2, context: context).count, 2)
    }
    func testFailureFromAnAttributeIsAbsentNotFatal() {
        // Finder answers kAXErrorFailure (-25200) for some attributes; that must not fail ax.tree.
        XCTAssertEqual(AXReadOutcome.classify(.failure), .absent)
        XCTAssertEqual(AXReadOutcome.classify(.noValue), .absent)
        XCTAssertEqual(AXReadOutcome.classify(.apiDisabled), .error(.permissionMissing))
        XCTAssertEqual(AXReadOutcome.classify(.invalidUIElement), .error(.targetNotFound))
        XCTAssertEqual(AXReadOutcome.classify(.notImplemented), .error(.internalError))
    }
    func testSecureFieldValueIsNeverReturned() throws {
        for (role, subrole) in [("AXTextField", "AXSecureTextField"), ("AXSecureTextField", nil)] {
            // A browser repeats the typed text in a child of the password field.
            let copy = FakeElement("AXStaticText", text: "fixture-secret")
            let field = FakeElement(role, subrole: subrole, text: "fixture-secret", [copy])
            let nodes = try AccessibilityTree.read(FakeElement("AXApplication", [field]), depth: 8, maxNodes: 100, context: context)
            XCTAssertEqual(nodes.count, 2)
            XCTAssertEqual(nodes.last?["role"], .string(role))
            XCTAssertEqual(nodes.last?["value"], .null)
            XCTAssertEqual(field.valueReads + copy.valueReads, 0)
        }
    }
    func testUnreadableRoleOrSubroleCountsAsSecure() throws {
        for key in ["role", "subrole"] {
            let copy = FakeElement("AXStaticText", text: "fixture-secret")
            let field = FakeElement("AXTextField", text: "fixture-secret", [copy])
            field.unreadable = [key]
            let nodes = try AccessibilityTree.read(FakeElement("AXApplication", [field]), depth: 8, maxNodes: 100, context: context)
            XCTAssertEqual(nodes.count, 2)
            XCTAssertEqual(nodes.last?["value"], .null)
            XCTAssertEqual(nodes.last?[key], .null)
            XCTAssertEqual(field.valueReads + copy.valueReads, 0)
        }
    }
    func testAppWithoutAReadableSubroleIsStillWalked() throws {
        let app = FakeElement("AXApplication", [FakeElement("AXWindow")])
        app.unreadable = ["subrole"]
        XCTAssertEqual(try AccessibilityTree.read(app, depth: 8, maxNodes: 100, context: context).count, 2)
    }
    func testTitleOfASecureFieldIsNotReturned() throws {
        let nodes = try AccessibilityTree.read(FakeElement("AXTextField", subrole: "AXSecureTextField"), depth: 8, maxNodes: 100, context: context)
        XCTAssertEqual(nodes.first?["title"], .null)
    }
    func testDepthLimitAsksNothingOfTheLastLevel() throws {
        let leaf = FakeElement("AXButton")
        leaf.countError = HelperError(.targetNotFound, "gone")
        let nodes = try AccessibilityTree.read(FakeElement("AXApplication", [leaf]), depth: 1, maxNodes: 100, context: context)
        XCTAssertEqual(nodes.compactMap { $0["role"]?.string }, ["AXApplication", "AXButton"])
    }
    func testOnlyAFailedAppAnswerIsUnknown() throws {
        func element(_ error: AXError) -> SystemAccessibilityElement {
            SystemAccessibilityElement(element: AXUIElementCreateApplication(getpid()), calls: AXCalls(
                value: { _, name, value in
                    guard name == kAXRoleAttribute else { return error }
                    value = kAXTextFieldRole as CFString
                    return .success
                }, childCount: { _, _ in error }, child: { _, _, _ in error }))
        }
        XCTAssertTrue(AccessibilityTree.isSecure(try element(.failure).snapshot()))
        XCTAssertNil(try element(.failure).childCount())
        // Most elements have no subrole and no children, and say so with these.
        for error in [AXError.noValue, .attributeUnsupported] {
            XCTAssertFalse(AccessibilityTree.isSecure(try element(error).snapshot()))
            XCTAssertEqual(try element(error).childCount(), 0)
        }
    }
    func testLabelLeavesOutTheTextOfASecureNamingElement() throws {
        func label(subrole: String, parent: AXError = .success, parentSubrole: String = "AXUnknown") throws -> String? {
            let element = SystemAccessibilityElement(element: AXUIElementCreateApplication(getpid()), calls: AXCalls(value: { asked, attribute, value in
                // The naming text, the element around it and the application at the top.
                let name = AXUIElementCreateSystemWide(), around = AXUIElementCreateApplication(1), app = AXUIElementCreateApplication(2)
                let level = [name, around, app].firstIndex { CFEqual(asked, $0) }
                switch (level, attribute) {
                case (nil, kAXTitleUIElementAttribute): value = name
                case (0, kAXRoleAttribute): value = kAXStaticTextRole as CFString
                case (0, kAXSubroleAttribute): value = subrole as CFString
                case (0, kAXValueAttribute): value = "Password" as CFString
                case (0, kAXParentAttribute): value = around; return parent
                case (1, kAXRoleAttribute): value = kAXTextFieldRole as CFString
                case (1, kAXSubroleAttribute): value = parentSubrole as CFString
                case (1, kAXParentAttribute): value = app
                case (2, kAXRoleAttribute): value = kAXApplicationRole as CFString
                default: return .noValue
                }
                return .success
            }))
            return try element.label(["role": .string(kAXTextFieldRole)])
        }
        XCTAssertEqual(try label(subrole: "AXUnknown"), "Password")
        XCTAssertNil(try label(subrole: "AXSecureTextField"))
        XCTAssertNil(try label(subrole: "AXUnknown", parentSubrole: "AXSecureTextField"))
        for error in [AXError.failure, .invalidUIElement] {
            XCTAssertNil(try label(subrole: "AXUnknown", parent: error), "what is above the text could not be checked")
        }
    }
    func testExpiredWorkDoesNotRead() throws {
        let root = FakeElement("AXButton")
        let expired = ActionContext(args: [:], limits: [:], deadline: 0)
        XCTAssertThrowsError(try AccessibilityTree.read(root, depth: 8, maxNodes: 100, context: expired))
    }
}
