import Foundation
import Testing

@testable import RiverPilotKit

@Suite(.timeLimit(.minutes(1)))
struct DirectJSONValueDecoderTests {
    private struct ComplexSample: Codable, Equatable {
        struct Nested: Codable, Equatable {
            var label: String
            var tags: [String]
            var count: Int?
        }

        var id: String
        var flag: Bool
        var ratio: Double
        var smallFloat: Float
        var i8: Int8
        var u8: UInt8
        var i64: Int64
        var u64: UInt64
        var optionalPresent: String?
        var optionalNull: String?
        var optionalMissing: String?
        var url: URL?
        var payload: Data
        var nested: Nested
        var matrix: [[Int]]
        var passthrough: JSONValue
    }

    private func assertDifferentialSuccess<T: Decodable & Equatable>(_ type: T.Type, json: JSONValue) throws {
        let data = try JSONCoding.encoder.encode(json)
        let expected = try JSONCoding.decoder.decode(T.self, from: data)
        let actual = try json.decode(T.self)
        #expect(actual == expected)
    }

    private func assertDifferentialFailure<T: Decodable>(_ type: T.Type, json: JSONValue) throws {
        let data = try JSONCoding.encoder.encode(json)
        #expect(throws: (any Error).self) {
            _ = try JSONCoding.decoder.decode(T.self, from: data)
        }
        #expect(throws: (any Error).self) {
            _ = try json.decode(T.self)
        }
    }

    @Test func matchesFoundationJSONDecoderAcrossContainersNullsSpecialTypesAndNumericBoundaries() throws {
        let base64 = Data([0xDE, 0xAD, 0xBE, 0xEF]).base64EncodedString()
        let valid: JSONValue = [
            "id": "sample-1",
            "flag": true,
            "ratio": 3.25,
            "smallFloat": 1.5,
            "i8": -128,
            "u8": 255,
            "i64": .number(Double(1 << 50)),
            "u64": .number(Double(UInt64(1) << 51)),
            "optionalPresent": "hello",
            "optionalNull": .null,
            "url": "https://example.com/v1/models",
            "payload": .string(base64),
            "nested": [
                "label": "inner",
                "tags": ["a", "b"],
                "count": .null,
            ],
            "matrix": [[1, 2], [], [-3, 0, 9]],
            "passthrough": ["raw": [true, .null, "ok"]],
        ]
        try assertDifferentialSuccess(ComplexSample.self, json: valid)

        // Missing keys, fractional integer rejection, out-of-range Int8/UInt8, type mismatches,
        // non-string byte-array Data, non-string URL, and invalid Base64 must fail identically:
        var fractionalInt = valid.objectValue!
        fractionalInt["i8"] = 1.25
        try assertDifferentialFailure(ComplexSample.self, json: .object(fractionalInt))

        var overflowInt8 = valid.objectValue!
        overflowInt8["i8"] = 128
        try assertDifferentialFailure(ComplexSample.self, json: .object(overflowInt8))

        var underflowInt8 = valid.objectValue!
        underflowInt8["i8"] = -129
        try assertDifferentialFailure(ComplexSample.self, json: .object(underflowInt8))

        var negativeUInt = valid.objectValue!
        negativeUInt["u8"] = -1
        try assertDifferentialFailure(ComplexSample.self, json: .object(negativeUInt))

        var overflowUInt8 = valid.objectValue!
        overflowUInt8["u8"] = 256
        try assertDifferentialFailure(ComplexSample.self, json: .object(overflowUInt8))

        var wrongFloatType = valid.objectValue!
        wrongFloatType["smallFloat"] = "not-a-float"
        try assertDifferentialFailure(ComplexSample.self, json: .object(wrongFloatType))

        var badBase64 = valid.objectValue!
        badBase64["payload"] = "%%%not-base64%%%"
        try assertDifferentialFailure(ComplexSample.self, json: .object(badBase64))

        var byteArrayData = valid.objectValue!
        byteArrayData["payload"] = [1, 2, 3, 255]
        try assertDifferentialFailure(ComplexSample.self, json: .object(byteArrayData))

        var nonStringURL = valid.objectValue!
        nonStringURL["url"] = 42
        try assertDifferentialFailure(ComplexSample.self, json: .object(nonStringURL))

        var missingRequired = valid.objectValue!
        missingRequired.removeValue(forKey: "id")
        try assertDifferentialFailure(ComplexSample.self, json: .object(missingRequired))

        // Real protocol models (`Snapshot` and `TranscriptPage`) succeed and match identically:
        let expectedSnapshot = Snapshot(
            threads: [
                RiverPilotThread(id: "t1", title: "Polish Duo", cwd: "/tmp/repo", model: "gpt-6", status: .running)
            ],
            warps: [Warp(id: "w1", name: "Mobile", color: 2)])
        let sampleSnapshot = try JSONValue(encoding: expectedSnapshot)
        try assertDifferentialSuccess(Snapshot.self, json: sampleSnapshot)

        let expectedPage = TranscriptPage(
            threadId: "t1",
            items: [
                Item(id: "m1", threadId: "t1", kind: .assistant, text: "Hello world", state: .complete, at: "2026-12-19T12:00:00Z")
            ],
            related: nil,
            before: 42,
            stale: nil)
        let samplePage = try JSONValue(encoding: expectedPage)
        try assertDifferentialSuccess(TranscriptPage.self, json: samplePage)
    }
}
