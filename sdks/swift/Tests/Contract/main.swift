import Foundation
#if canImport(FoundationNetworking)
import FoundationNetworking
#endif
import Stowpot

let arguments = Array(CommandLine.arguments.dropFirst())
precondition(arguments.count == 2, "Pass the fixture origin and item UUID.")
let origin = arguments[0]
let id = UUID(uuidString: arguments[1])!
let client = try StowpotClient(baseURL: origin, token: "fixture")
let item = ItemInput(title: "Desk lamp", content: .markdown("In the study"))

_ = try await client.listItems(.init(page: .init(limit: 5), query: "desk lamp", archived: false))
let created = try await client.createItem(item, idempotencyKey: "lamp-1")
precondition(created.id == id)
do {
    _ = try await client.reviseItem(id, expectedRevision: 1, item: item)
    preconditionFailure("Expected a revision conflict.")
} catch let error as StowpotAPIError {
    precondition(error.status == 409 && error.code == "conflict" && error.message == "Stale revision")
}

_ = try await client.listItems(.init(query: "A+B & café"))
do {
    _ = try await client.listItems(.init(query: "redirect"))
    preconditionFailure("Expected the client to decline the redirect.")
} catch let error as StowpotAPIError {
    precondition(error.status == 307)
}

let pending = Task { try await client.listItems(.init(query: "wait for cancellation")) }
let ready = URL(string: origin + "/cancellation-ready")!
let (_, readiness) = try await URLSession.shared.data(from: ready)
precondition((readiness as? HTTPURLResponse)?.statusCode == 204)
pending.cancel()
do {
    _ = try await pending.value
    preconditionFailure("Expected the in-flight request to be cancelled.")
} catch is CancellationError {}
