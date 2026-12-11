import Foundation

public struct Page<Element: Decodable & Sendable>: Decodable, Sendable {
    public let items: [Element]
    public let nextCursor: UUID?
}

public struct PageOptions: Sendable {
    public let cursor: UUID?
    public let limit: Int?

    public init(cursor: UUID? = nil, limit: Int? = nil) {
        self.cursor = cursor
        self.limit = limit
    }
}

public struct ItemListOptions: Sendable {
    public let page: PageOptions
    public let query: String?
    public let archived: Bool?
    public let contentTypeID: UUID?

    public init(page: PageOptions = .init(), query: String? = nil, archived: Bool? = nil, contentTypeID: UUID? = nil) {
        self.page = page
        self.query = query
        self.archived = archived
        self.contentTypeID = contentTypeID
    }
}

public struct TypeVersion: Codable, Equatable, Sendable {
    public let id: UUID
    public let version: Int

    public init(id: UUID, version: Int) {
        self.id = id
        self.version = version
    }
}

/// On revision, an omitted assignment preserves the previous content type and an explicit null clears it.
public enum ContentTypeAssignment: Sendable {
    case unchanged
    case clear
    case set(TypeVersion)
}

public struct ItemInput: Encodable, Sendable {
    public let title: String
    public let content: Content
    public let tags: [String]
    public let contentType: ContentTypeAssignment

    public init(title: String, content: Content, tags: [String] = [], contentType: ContentTypeAssignment = .unchanged) {
        self.title = title
        self.content = content
        self.tags = tags
        self.contentType = contentType
    }

    private enum CodingKeys: String, CodingKey { case title, content, tags, contentType }

    public func encode(to encoder: any Encoder) throws {
        var item = encoder.container(keyedBy: CodingKeys.self)
        try item.encode(title, forKey: .title)
        try item.encode(content, forKey: .content)
        try item.encode(tags, forKey: .tags)
        switch contentType {
        case .unchanged: break
        case .clear: try item.encodeNil(forKey: .contentType)
        case .set(let version): try item.encode(version, forKey: .contentType)
        }
    }
}

public struct ItemSummary: Decodable, Sendable {
    public let id: UUID
    public let revision: Int
    public let title: String
    public let tags: [String]
    public let contentType: TypeVersion?
    public let createdAt: Date
    public let updatedAt: Date
    public let archivedAt: Date?
}

public struct Item: Decodable, Sendable {
    public let id: UUID
    public let revision: Int
    public let title: String
    public let tags: [String]
    public let contentType: TypeVersion?
    public let createdAt: Date
    public let updatedAt: Date
    public let archivedAt: Date?
    public let content: Content
}

public struct Field: Codable, Sendable {
    public enum Kind: String, Codable, Sendable { case text, number, boolean, choice, reference }

    public let key: String
    public let type: Kind
    public let required: Bool?
    public let choices: [String]?

    public init(key: String, type: Kind, required: Bool? = nil, choices: [String]? = nil) {
        self.key = key
        self.type = type
        self.required = required
        self.choices = choices
    }
}

public struct TypeInput: Encodable, Sendable {
    public let name: String
    public let fields: [Field]

    public init(name: String, fields: [Field] = []) {
        self.name = name
        self.fields = fields
    }
}

public struct ContentTypeSummary: Decodable, Sendable {
    public let id: UUID
    public let version: Int
    public let name: String
    public let createdAt: Date
}

public struct ContentType: Decodable, Sendable {
    public let id: UUID
    public let version: Int
    public let name: String
    public let createdAt: Date
    public let fields: [Field]
}
