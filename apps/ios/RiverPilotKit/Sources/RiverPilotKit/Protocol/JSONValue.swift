import Foundation

/// Untyped JSON, for call arguments, results, and event payloads that pass
/// through the client untouched.
public enum JSONValue: Sendable, Equatable, Hashable {
    case null
    case bool(Bool)
    case number(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public subscript(key: String) -> JSONValue? {
        if case .object(let fields) = self { return fields[key] }
        return nil
    }

    public var stringValue: String? {
        if case .string(let value) = self { return value }
        return nil
    }

    public var boolValue: Bool? {
        if case .bool(let value) = self { return value }
        return nil
    }

    public var numberValue: Double? {
        if case .number(let value) = self { return value }
        return nil
    }

    public var arrayValue: [JSONValue]? {
        if case .array(let value) = self { return value }
        return nil
    }

    public var objectValue: [String: JSONValue]? {
        if case .object(let value) = self { return value }
        return nil
    }

    public var isNull: Bool {
        if case .null = self { return true }
        return false
    }

    /// Decodes this value as `T` directly from the in-memory `JSONValue` tree without
    /// re-encoding to UTF-8 `Data` or re-parsing through `JSONSerialization`.
    public func decode<T: Decodable>(_ type: T.Type = T.self) throws -> T {
        try DirectJSONValueDecoder.decodeValue(type, from: self, codingPath: [])
    }

    /// Encodes `value` into a `JSONValue`.
    public init<T: Encodable>(encoding value: T) throws {
        self = try JSONCoding.decoder.decode(JSONValue.self, from: JSONCoding.encoder.encode(value))
    }
}

extension JSONValue: Codable {
    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Double.self) {
            self = .number(value)
        } else if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if let value = try? container.decode([JSONValue].self) {
            self = .array(value)
        } else if let value = try? container.decode([String: JSONValue].self) {
            self = .object(value)
        } else {
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "not JSON")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let value): try container.encode(value)
        case .number(let value):
            if value.rounded() == value, abs(value) < 9_007_199_254_740_992 {
                try container.encode(Int64(value))
            } else {
                try container.encode(value)
            }
        case .string(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        }
    }
}

extension JSONValue: ExpressibleByStringLiteral, ExpressibleByBooleanLiteral, ExpressibleByIntegerLiteral,
    ExpressibleByFloatLiteral, ExpressibleByArrayLiteral, ExpressibleByDictionaryLiteral, ExpressibleByNilLiteral
{
    public init(stringLiteral value: String) { self = .string(value) }
    public init(booleanLiteral value: Bool) { self = .bool(value) }
    public init(integerLiteral value: Int) { self = .number(Double(value)) }
    public init(floatLiteral value: Double) { self = .number(value) }
    public init(arrayLiteral elements: JSONValue...) { self = .array(elements) }
    public init(dictionaryLiteral elements: (String, JSONValue)...) {
        self = .object(Dictionary(elements, uniquingKeysWith: { _, last in last }))
    }
    public init(nilLiteral: ()) { self = .null }
}

/// The one decoder and encoder configuration for the wire: camelCase keys as
/// declared, ISO 8601 dates kept as strings, no escaping of slashes.
public enum JSONCoding {
    public static let decoder: JSONDecoder = {
        let decoder = JSONDecoder()
        return decoder
    }()

    public static let encoder: JSONEncoder = {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return encoder
    }()
}

// MARK: - Zero-serialization `JSONValue` Decoder

private struct DirectJSONCodingKey: CodingKey {
    var stringValue: String
    var intValue: Int?

    init?(stringValue: String) {
        self.stringValue = stringValue
        self.intValue = nil
    }

    init?(intValue: Int) {
        self.stringValue = "Index \(intValue)"
        self.intValue = intValue
    }
}

private struct DirectJSONValueDecoder: Decoder {
    let value: JSONValue
    let codingPath: [any CodingKey]
    var userInfo: [CodingUserInfoKey: Any] { [:] }

    func container<Key: CodingKey>(keyedBy type: Key.Type) throws -> KeyedDecodingContainer<Key> {
        guard case .object(let dict) = value else {
            throw DecodingError.typeMismatch(
                [String: Any].self,
                .init(codingPath: codingPath, debugDescription: "Expected JSON object, got \(value)"))
        }
        return KeyedDecodingContainer(KeyedContainer<Key>(dict: dict, codingPath: codingPath))
    }

    func unkeyedContainer() throws -> any UnkeyedDecodingContainer {
        guard case .array(let array) = value else {
            throw DecodingError.typeMismatch(
                [Any].self,
                .init(codingPath: codingPath, debugDescription: "Expected JSON array, got \(value)"))
        }
        return UnkeyedContainer(array: array, codingPath: codingPath)
    }

    func singleValueContainer() throws -> any SingleValueDecodingContainer {
        SingleContainer(value: value, codingPath: codingPath)
    }

    fileprivate static func decodeValue<T: Decodable>(_ type: T.Type, from raw: JSONValue, codingPath: [any CodingKey]) throws -> T {
        if T.self == JSONValue.self, let direct = raw as? T {
            return direct
        }
        if T.self == URL.self {
            guard case .string(let s) = raw else {
                throw DecodingError.typeMismatch(URL.self, .init(codingPath: codingPath, debugDescription: "Expected URL string"))
            }
            guard let url = URL(string: s), let typed = url as? T else {
                throw DecodingError.dataCorrupted(.init(codingPath: codingPath, debugDescription: "Invalid URL string"))
            }
            return typed
        }
        if T.self == Data.self {
            guard case .string(let s) = raw else {
                throw DecodingError.typeMismatch(Data.self, .init(codingPath: codingPath, debugDescription: "Expected base64 string for Data"))
            }
            guard let data = Data(base64Encoded: s), let typed = data as? T else {
                throw DecodingError.dataCorrupted(.init(codingPath: codingPath, debugDescription: "Invalid base64 Data string"))
            }
            return typed
        }
        return try T(from: DirectJSONValueDecoder(value: raw, codingPath: codingPath))
    }

    fileprivate static func unboxFloat(_ raw: JSONValue, codingPath: [any CodingKey]) throws -> Float {
        guard case .number(let d) = raw else {
            throw DecodingError.typeMismatch(Float.self, .init(codingPath: codingPath, debugDescription: "Expected Float"))
        }
        let f = Float(d)
        guard !d.isFinite || f.isFinite else {
            throw DecodingError.dataCorrupted(.init(codingPath: codingPath, debugDescription: "Number \(d) does not fit in Float"))
        }
        return f
    }

    fileprivate static func unboxInteger<I: FixedWidthInteger>(_ raw: JSONValue, codingPath: [any CodingKey]) throws -> I {
        guard case .number(let d) = raw else {
            throw DecodingError.typeMismatch(I.self, .init(codingPath: codingPath, debugDescription: "Expected number"))
        }
        guard d.isFinite, d.rounded(.towardZero) == d,
              let exact = Int64(exactly: d).flatMap({ I(exactly: $0) }) ?? (d >= 0 ? UInt64(exactly: d).flatMap { I(exactly: $0) } : nil)
        else {
            throw DecodingError.dataCorrupted(.init(codingPath: codingPath, debugDescription: "Number \(d) does not fit in \(I.self)"))
        }
        return exact
    }

    private struct KeyedContainer<Key: CodingKey>: KeyedDecodingContainerProtocol {
        let dict: [String: JSONValue]
        let codingPath: [any CodingKey]

        var allKeys: [Key] { dict.keys.compactMap { Key(stringValue: $0) } }
        func contains(_ key: Key) -> Bool { dict[key.stringValue] != nil }

        private func entry(for key: Key) throws -> JSONValue {
            guard let v = dict[key.stringValue] else {
                throw DecodingError.keyNotFound(
                    key, .init(codingPath: codingPath, debugDescription: "Missing key '\(key.stringValue)'"))
            }
            return v
        }

        func decodeNil(forKey key: Key) throws -> Bool {
            guard let v = dict[key.stringValue] else { return true }
            return v.isNull
        }

        func decode(_ type: Bool.Type, forKey key: Key) throws -> Bool {
            let v = try entry(for: key)
            guard case .bool(let b) = v else {
                throw DecodingError.typeMismatch(Bool.self, .init(codingPath: codingPath + [key], debugDescription: "Expected Bool"))
            }
            return b
        }

        func decode(_ type: String.Type, forKey key: Key) throws -> String {
            let v = try entry(for: key)
            guard case .string(let s) = v else {
                throw DecodingError.typeMismatch(String.self, .init(codingPath: codingPath + [key], debugDescription: "Expected String"))
            }
            return s
        }

        func decode(_ type: Double.Type, forKey key: Key) throws -> Double {
            let v = try entry(for: key)
            guard case .number(let d) = v else {
                throw DecodingError.typeMismatch(Double.self, .init(codingPath: codingPath + [key], debugDescription: "Expected Double"))
            }
            return d
        }

        func decode(_ type: Float.Type, forKey key: Key) throws -> Float { try unboxFloat(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: Int.Type, forKey key: Key) throws -> Int { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: Int8.Type, forKey key: Key) throws -> Int8 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: Int16.Type, forKey key: Key) throws -> Int16 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: Int32.Type, forKey key: Key) throws -> Int32 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: Int64.Type, forKey key: Key) throws -> Int64 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: UInt.Type, forKey key: Key) throws -> UInt { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: UInt8.Type, forKey key: Key) throws -> UInt8 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: UInt16.Type, forKey key: Key) throws -> UInt16 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: UInt32.Type, forKey key: Key) throws -> UInt32 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }
        func decode(_ type: UInt64.Type, forKey key: Key) throws -> UInt64 { try unboxInteger(try entry(for: key), codingPath: codingPath + [key]) }

        func decode<T: Decodable>(_ type: T.Type, forKey key: Key) throws -> T {
            try decodeValue(type, from: try entry(for: key), codingPath: codingPath + [key])
        }

        func nestedContainer<NestedKey: CodingKey>(keyedBy type: NestedKey.Type, forKey key: Key) throws -> KeyedDecodingContainer<NestedKey> {
            try DirectJSONValueDecoder(value: try entry(for: key), codingPath: codingPath + [key]).container(keyedBy: type)
        }

        func nestedUnkeyedContainer(forKey key: Key) throws -> any UnkeyedDecodingContainer {
            try DirectJSONValueDecoder(value: try entry(for: key), codingPath: codingPath + [key]).unkeyedContainer()
        }

        func superDecoder() throws -> any Decoder {
            DirectJSONValueDecoder(value: dict["super"] ?? .null, codingPath: codingPath)
        }

        func superDecoder(forKey key: Key) throws -> any Decoder {
            DirectJSONValueDecoder(value: dict[key.stringValue] ?? .null, codingPath: codingPath + [key])
        }
    }

    private struct UnkeyedContainer: UnkeyedDecodingContainer {
        let array: [JSONValue]
        let codingPath: [any CodingKey]
        var currentIndex = 0

        var count: Int? { array.count }
        var isAtEnd: Bool { currentIndex >= array.count }

        private mutating func nextValue() throws -> (JSONValue, [any CodingKey]) {
            guard !isAtEnd else {
                throw DecodingError.valueNotFound(
                    Any.self, .init(codingPath: codingPath, debugDescription: "Unkeyed container is at end"))
            }
            let key = DirectJSONCodingKey(intValue: currentIndex)!
            let v = array[currentIndex]
            currentIndex += 1
            return (v, codingPath + [key])
        }

        mutating func decodeNil() throws -> Bool {
            guard !isAtEnd else { return false }
            if array[currentIndex].isNull {
                currentIndex += 1
                return true
            }
            return false
        }

        mutating func decode(_ type: Bool.Type) throws -> Bool {
            let (v, path) = try nextValue()
            guard case .bool(let b) = v else { throw DecodingError.typeMismatch(Bool.self, .init(codingPath: path, debugDescription: "Expected Bool")) }
            return b
        }

        mutating func decode(_ type: String.Type) throws -> String {
            let (v, path) = try nextValue()
            guard case .string(let s) = v else { throw DecodingError.typeMismatch(String.self, .init(codingPath: path, debugDescription: "Expected String")) }
            return s
        }

        mutating func decode(_ type: Double.Type) throws -> Double {
            let (v, path) = try nextValue()
            guard case .number(let d) = v else { throw DecodingError.typeMismatch(Double.self, .init(codingPath: path, debugDescription: "Expected Double")) }
            return d
        }

        mutating func decode(_ type: Float.Type) throws -> Float { let (v, p) = try nextValue(); return try unboxFloat(v, codingPath: p) }
        mutating func decode(_ type: Int.Type) throws -> Int { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: Int8.Type) throws -> Int8 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: Int16.Type) throws -> Int16 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: Int32.Type) throws -> Int32 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: Int64.Type) throws -> Int64 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: UInt.Type) throws -> UInt { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: UInt8.Type) throws -> UInt8 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: UInt16.Type) throws -> UInt16 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: UInt32.Type) throws -> UInt32 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }
        mutating func decode(_ type: UInt64.Type) throws -> UInt64 { let (v, p) = try nextValue(); return try unboxInteger(v, codingPath: p) }

        mutating func decode<T: Decodable>(_ type: T.Type) throws -> T {
            let (v, path) = try nextValue()
            return try decodeValue(type, from: v, codingPath: path)
        }

        mutating func nestedContainer<NestedKey: CodingKey>(keyedBy type: NestedKey.Type) throws -> KeyedDecodingContainer<NestedKey> {
            let (v, path) = try nextValue()
            return try DirectJSONValueDecoder(value: v, codingPath: path).container(keyedBy: type)
        }

        mutating func nestedUnkeyedContainer() throws -> any UnkeyedDecodingContainer {
            let (v, path) = try nextValue()
            return try DirectJSONValueDecoder(value: v, codingPath: path).unkeyedContainer()
        }

        mutating func superDecoder() throws -> any Decoder {
            let (v, path) = try nextValue()
            return DirectJSONValueDecoder(value: v, codingPath: path)
        }
    }

    private struct SingleContainer: SingleValueDecodingContainer {
        let value: JSONValue
        let codingPath: [any CodingKey]

        func decodeNil() -> Bool { value.isNull }

        func decode(_ type: Bool.Type) throws -> Bool {
            guard case .bool(let b) = value else { throw DecodingError.typeMismatch(Bool.self, .init(codingPath: codingPath, debugDescription: "Expected Bool")) }
            return b
        }

        func decode(_ type: String.Type) throws -> String {
            guard case .string(let s) = value else { throw DecodingError.typeMismatch(String.self, .init(codingPath: codingPath, debugDescription: "Expected String")) }
            return s
        }

        func decode(_ type: Double.Type) throws -> Double {
            guard case .number(let d) = value else { throw DecodingError.typeMismatch(Double.self, .init(codingPath: codingPath, debugDescription: "Expected Double")) }
            return d
        }

        func decode(_ type: Float.Type) throws -> Float { try unboxFloat(value, codingPath: codingPath) }
        func decode(_ type: Int.Type) throws -> Int { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: Int8.Type) throws -> Int8 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: Int16.Type) throws -> Int16 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: Int32.Type) throws -> Int32 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: Int64.Type) throws -> Int64 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: UInt.Type) throws -> UInt { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: UInt8.Type) throws -> UInt8 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: UInt16.Type) throws -> UInt16 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: UInt32.Type) throws -> UInt32 { try unboxInteger(value, codingPath: codingPath) }
        func decode(_ type: UInt64.Type) throws -> UInt64 { try unboxInteger(value, codingPath: codingPath) }

        func decode<T: Decodable>(_ type: T.Type) throws -> T {
            try decodeValue(type, from: value, codingPath: codingPath)
        }
    }
}
