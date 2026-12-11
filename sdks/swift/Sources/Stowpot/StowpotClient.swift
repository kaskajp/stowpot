import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif

/// An HTTP error returned by the Stowpot API.
public struct StowpotAPIError: LocalizedError, Equatable, Sendable {
    public let status: Int
    public let code: String?
    public let message: String
    public let field: String?

    public var errorDescription: String? { message }
}

public enum StowpotClientError: LocalizedError, Equatable, Sendable {
    case invalidOrigin
    case invalidToken
    case invalidIdempotencyKey
    case invalidHTTPResponse

    public var errorDescription: String? {
        switch self {
        case .invalidOrigin: "Use an HTTPS origin or an HTTP loopback origin."
        case .invalidToken: "A valid Stowpot token is required."
        case .invalidIdempotencyKey: "Use 1 to 128 printable ASCII characters without spaces for the idempotency key."
        case .invalidHTTPResponse: "Stowpot returned an invalid HTTP response."
        }
    }
}

/// A reusable, server-side client for the Stowpot REST API.
public struct StowpotClient: Sendable {
    private static let itemsPath = "/v1/items"
    private static let contentTypesPath = "/v1/content-types"
    private static let session: URLSession = {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 15
        configuration.timeoutIntervalForResource = 30
        configuration.httpShouldSetCookies = false
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.urlCache = nil
        return URLSession(configuration: configuration, delegate: RedirectPolicy(), delegateQueue: nil)
    }()

    private let origin: URLComponents
    private let token: String

    public init(baseURL: String, token: String) throws {
        guard let origin = URLComponents(string: baseURL),
              let scheme = origin.scheme?.lowercased(),
              let host = origin.host?.lowercased(),
              !host.isEmpty,
              origin.user == nil, origin.password == nil,
              origin.query == nil, origin.fragment == nil,
              origin.percentEncodedPath.isEmpty || origin.percentEncodedPath == "/",
              origin.url != nil else {
            throw StowpotClientError.invalidOrigin
        }
        let loopback = ["localhost", "127.0.0.1", "::1", "[::1]"].contains(host)
        guard scheme == "https" || (scheme == "http" && loopback) else {
            throw StowpotClientError.invalidOrigin
        }
        let credential = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !credential.isEmpty, credential.utf8.allSatisfy({ (33...126).contains($0) }) else {
            throw StowpotClientError.invalidToken
        }
        self.origin = origin
        self.token = credential
    }

    public func listItems(_ options: ItemListOptions = .init()) async throws -> Page<ItemSummary> {
        let query = pageQuery(options.page) + [
            ("q", options.query),
            ("archived", options.archived?.description),
            ("content_type_id", options.contentTypeID.map(uuidString))
        ]
        return try await send("GET", Self.itemsPath, query: query)
    }

    public func getItem(_ id: UUID, revision: Int? = nil) async throws -> Item {
        try await send("GET", itemPath(id), query: [("revision", revision.map(String.init))])
    }

    public func createItem(_ item: ItemInput, idempotencyKey: String? = nil) async throws -> Item {
        if let key = idempotencyKey,
           !(1...128).contains(key.utf8.count) || !key.utf8.allSatisfy({ (33...126).contains($0) }) {
            throw StowpotClientError.invalidIdempotencyKey
        }
        return try await send("POST", Self.itemsPath, body: item, idempotencyKey: idempotencyKey)
    }

    public func reviseItem(_ id: UUID, expectedRevision: Int, item: ItemInput) async throws -> Item {
        try await send("PUT", itemPath(id), body: ItemRevision(expectedRevision: expectedRevision, item: item))
    }

    public func archiveItem(_ id: UUID) async throws -> Item {
        try await send("POST", itemPath(id) + "/archive")
    }

    public func restoreItem(_ id: UUID) async throws -> Item {
        try await send("DELETE", itemPath(id) + "/archive")
    }

    public func listContentTypes(_ options: PageOptions = .init()) async throws -> Page<ContentTypeSummary> {
        try await send("GET", Self.contentTypesPath, query: pageQuery(options))
    }

    public func getContentType(_ id: UUID, version: Int? = nil) async throws -> ContentType {
        try await send("GET", typePath(id), query: [("version", version.map(String.init))])
    }

    public func createContentType(_ schema: TypeInput) async throws -> ContentType {
        try await send("POST", Self.contentTypesPath, body: schema)
    }

    public func reviseContentType(_ id: UUID, expectedVersion: Int, schema: TypeInput) async throws -> ContentType {
        try await send("PUT", typePath(id), body: TypeRevision(expectedVersion: expectedVersion, schema: schema))
    }

    private func send<Response: Decodable>(
        _ method: String,
        _ path: String,
        query: [(String, String?)] = [],
        body: (any Encodable)? = nil,
        idempotencyKey: String? = nil
    ) async throws -> Response {
        try Task.checkCancellation()
        var target = origin
        target.path = path
        let items = query.compactMap { name, value in value.map { URLQueryItem(name: name, value: $0) } }
        if !items.isEmpty {
            target.queryItems = items
            // Stowpot decodes query parameters as form data, where an unescaped plus is a space.
            target.percentEncodedQuery = target.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        }
        guard let url = target.url else {
            throw StowpotClientError.invalidOrigin
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            let encoder = JSONEncoder()
            encoder.keyEncodingStrategy = .convertToSnakeCase
            request.httpBody = try encoder.encode(body)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        request.setValue(idempotencyKey, forHTTPHeaderField: "Idempotency-Key")

        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await Self.session.data(for: request)
        } catch {
            try Task.checkCancellation()
            throw error
        }
        try Task.checkCancellation()
        guard let http = response as? HTTPURLResponse else {
            throw StowpotClientError.invalidHTTPResponse
        }
        guard (200...299).contains(http.statusCode) else {
            let details = try? JSONDecoder().decode(ErrorEnvelope.self, from: data).error
            throw StowpotAPIError(
                status: http.statusCode,
                code: details?.code,
                message: details?.message ?? "Stowpot returned HTTP \(http.statusCode).",
                field: details?.field
            )
        }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let value = try container.decode(String.self)
            if let date = try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(value) {
                return date
            }
            return try Date.ISO8601FormatStyle().parse(value)
        }
        return try decoder.decode(Response.self, from: data)
    }

    private func itemPath(_ id: UUID) -> String { "\(Self.itemsPath)/\(uuidString(id))" }
    private func typePath(_ id: UUID) -> String { "\(Self.contentTypesPath)/\(uuidString(id))" }
    private func uuidString(_ id: UUID) -> String { id.uuidString.lowercased() }

    private func pageQuery(_ options: PageOptions) -> [(String, String?)] {
        [("cursor", options.cursor.map(uuidString)), ("limit", options.limit.map(String.init))]
    }

    private struct ItemRevision: Encodable {
        let expectedRevision: Int
        let item: ItemInput
    }

    private struct TypeRevision: Encodable {
        let expectedVersion: Int
        let schema: TypeInput
    }

    private struct ErrorEnvelope: Decodable {
        let error: Details

        struct Details: Decodable {
            let code: String?
            let message: String?
            let field: String?
        }
    }
}

private final class RedirectPolicy: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}
