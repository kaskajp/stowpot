# Stowpot Swift SDK

A Swift 6 client for the Stowpot REST API with no external package dependencies.

## Try it from a checkout

Add the package in this directory as a local SwiftPM dependency:

```swift
.package(path: "../stowpot/sdks/swift")
```

In the consumer target, add `.product(name: "Stowpot", package: "swift")` to its dependencies.

```swift
import Foundation
import Stowpot

let environment = ProcessInfo.processInfo.environment
guard let origin = environment["STOWPOT_URL"],
      let token = environment["STOWPOT_TOKEN"] else {
    fatalError("Set STOWPOT_URL and STOWPOT_TOKEN.")
}

let client = try StowpotClient(baseURL: origin, token: token)
let page = try await client.listItems(.init(page: .init(limit: 20)))
for item in page.items {
    print(item.title)
}
```

Use a read-scoped credential for listing. For a server-rendered app, keep the credential in the server environment. The client accepts HTTPS origins and loopback HTTP for local development.

Pass `nextCursor` as `PageOptions.cursor` to read another page. Supply the current revision when revising an item. Use `.clear` to remove its content type. For repeatable creates, use the same idempotency key and input when retrying. `StowpotAPIError` exposes the HTTP status, message, and any API error code and field.

## Verify the package

From the repository root, run:

```sh
swift test --package-path sdks/swift
python3 sdks/test_swift_contract.py
```
