import XCTest
@testable import HelperCore

final class ActionValidationTests: XCTestCase {
    func testScreenshotArguments() throws {
        XCTAssertEqual(try ScreenshotArguments(testContext()).target, .main)
        XCTAssertEqual(try ScreenshotArguments(testContext(["display": .number(42)])).target, .display(42))
        XCTAssertEqual(try ScreenshotArguments(testContext(["window": .number(5)])).target, .window(5))
        for args: [String: JSONValue] in [["display": .string("other")], ["window": .number(0)],
            ["display": .number(-1)], ["window": .number(1.2)], ["display": .number(4294967296)],
            ["display": .string("main"), "window": .number(1)], ["unused": .bool(true)]] {
            assertHelperError(.badRequest) { _ = try ScreenshotArguments(testContext(args)) }
        }
    }
    func testTreeLimits() throws {
        let args: [String: JSONValue] = ["app": .string("frontmost")]
        let defaults = try AXTreeArguments(testContext(args))
        XCTAssertEqual(defaults.depth, 8); XCTAssertEqual(defaults.maxNodes, 2000)
        let limits: [String: JSONValue] = ["max_depth": .number(2), "max_nodes": .number(3)]
        XCTAssertEqual(try AXTreeArguments(testContext(args, limits: limits)).depth, 2)
        XCTAssertEqual(try AXTreeArguments(testContext(args, limits: limits)).maxNodes, 3)
        for extra: [String: JSONValue] in [["depth": .number(3)], ["max_nodes": .number(4)],
            ["depth": .number(-1)], ["max_nodes": .number(0)], ["depth": .bool(true)],
            ["depth": .number(1.5)], ["extra": .null]] {
            assertHelperError(.badRequest) { _ = try AXTreeArguments(testContext(args.merging(extra) { _, new in new }, limits: limits)) }
        }
    }
    func testTreeAppBundleArguments() throws {
        XCTAssertEqual(try AXTreeArguments(testContext(["app": .string("com.example.Test")])).app, "com.example.Test")
        for args: [String: JSONValue] in [[:], ["app": .string("")], ["app": .string("/tmp/test.app")],
            ["app": .string("com..test")], ["app": .string("com.example.Test"), "extra": .null]] {
            assertHelperError(.badRequest) { _ = try AXTreeArguments(testContext(args)) }
        }
    }
}
