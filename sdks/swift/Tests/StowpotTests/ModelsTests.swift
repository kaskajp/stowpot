import Foundation
import Stowpot
import Testing

@Test func typedContentRoundTripsJSONValuesAndFieldNames() throws {
    let wire = Data(#"{"format":"json","value":{"snake_case":[null,true,"123",9007199254740993]}}"#.utf8)
    let decoder = JSONDecoder()
    decoder.keyDecodingStrategy = .convertFromSnakeCase
    let value = try decoder.decode(Content.self, from: wire)
    #expect(value == .json(.object(["snake_case": .array([.null, .bool(true), .string("123"), .number(9007199254740993)])])))

    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    let content = Content.json(.object(["userDefinedKey": .number(123)]))
    let result = try #require(JSONSerialization.jsonObject(with: encoder.encode(content)) as? [String: Any])
    let object = try #require(result["value"] as? [String: Int])
    #expect(object == ["userDefinedKey": 123])
}

@Test func itemInputDistinguishesKeepingClearingAndAssigningAContentType() throws {
    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    let id = try #require(UUID(uuidString: "4c54b102-4724-425e-a537-58644eb5c724"))
    let keep = ItemInput(title: "note", content: .markdown("example"))
    let clear = ItemInput(title: "note", content: .markdown("example"), contentType: .clear)
    let assign = ItemInput(title: "note", content: .markdown("example"), contentType: .set(.init(id: id, version: 2)))
    let omitted = try #require(JSONSerialization.jsonObject(with: encoder.encode(keep)) as? [String: Any])
    let nulled = try #require(JSONSerialization.jsonObject(with: encoder.encode(clear)) as? [String: Any])
    let assigned = try #require(JSONSerialization.jsonObject(with: encoder.encode(assign)) as? [String: Any])
    let reference = try #require(assigned["content_type"] as? [String: Any])
    #expect(omitted["content_type"] == nil)
    #expect(nulled["content_type"] is NSNull)
    #expect((reference["id"] as? String).flatMap(UUID.init(uuidString:)) == id)
    #expect(reference["version"] as? Int == 2)
}

@Test(arguments: [
    "http://example.test", "https://user@example.test", "https://example.test/path",
    "https://example.test?", "https://example.test#fragment", "http://127.0.0.1.example.test"
])
func rejectsInvalidOrigins(origin: String) {
    #expect(throws: StowpotClientError.invalidOrigin) {
        try StowpotClient(baseURL: origin, token: "fixture")
    }
}

@Test func rejectsInvalidHeaderInputs() async throws {
    #expect(throws: StowpotClientError.invalidToken) {
        try StowpotClient(baseURL: "https://example.test", token: "fixture\nextra")
    }
    let client = try StowpotClient(baseURL: "http://[::1]:8080", token: "fixture")
    await #expect(throws: StowpotClientError.invalidIdempotencyKey) {
        try await client.createItem(.init(title: "note", content: .markdown("example")), idempotencyKey: "two words")
    }
}
