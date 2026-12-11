import Foundation

/// A JSON value stored in an item, including scalars, arrays, and objects.
public indirect enum JSONValue: Codable, Equatable, Sendable {
    case null
    case bool(Bool)
    case string(String)
    case number(Decimal)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: any Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() {
            self = .null
        } else if let result = try? value.decode(Bool.self) {
            self = .bool(result)
        } else if let result = try? value.decode(String.self) {
            self = .string(result)
        } else if let result = try? value.decode(Decimal.self) {
            self = .number(result)
        } else if let result = try? value.decode([JSONValue].self) {
            self = .array(result)
        } else {
            self = .object(try value.decode([String: JSONValue].self))
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .null: try value.encodeNil()
        case .bool(let data): try value.encode(data)
        case .string(let data): try value.encode(data)
        case .number(let data): try value.encode(data)
        case .array(let data): try value.encode(data)
        case .object(let data): try value.encode(data)
        }
    }
}

public enum Content: Codable, Equatable, Sendable {
    case markdown(String)
    case json(JSONValue)

    private enum CodingKeys: String, CodingKey { case format, value }
    private enum Format: String, Codable { case markdown, json }

    public init(from decoder: any Decoder) throws {
        let payload = try decoder.container(keyedBy: CodingKeys.self)
        switch try payload.decode(Format.self, forKey: .format) {
        case .markdown:
            self = .markdown(try payload.decode(String.self, forKey: .value))
        case .json:
            self = .json(try payload.decode(JSONValue.self, forKey: .value))
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var payload = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .markdown(let value):
            try payload.encode(Format.markdown, forKey: .format)
            try payload.encode(value, forKey: .value)
        case .json(let value):
            try payload.encode(Format.json, forKey: .format)
            try payload.encode(value, forKey: .value)
        }
    }
}
