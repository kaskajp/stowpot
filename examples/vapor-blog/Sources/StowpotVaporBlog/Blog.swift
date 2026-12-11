import Foundation
import Stowpot
import Vapor

struct Blog: Sendable {
    let client: StowpotClient
    let typeID: UUID
    let title: String
    let description: String

    func registerRoutes(on app: Application, stylesheet: String) {
        app.get("blog.css") { _ async -> Response in
            var headers = HTTPHeaders()
            headers.replaceOrAdd(name: .contentType, value: "text/css; charset=utf-8")
            headers.replaceOrAdd(name: "X-Content-Type-Options", value: "nosniff")
            return Response(status: .ok, headers: headers, body: .init(string: stylesheet))
        }
        app.get { request async throws -> Response in
            do {
                return try await index(cursor: request.query[String.self, at: "cursor"])
            } catch is CancellationError {
                throw CancellationError()
            } catch {
                return unavailable()
            }
        }
        app.get("posts", ":id") { request async throws -> Response in
            guard let id = request.parameters.get("id").flatMap(UUID.init(uuidString:)) else {
                return missing()
            }
            do {
                return try await post(id)
            } catch is CancellationError {
                throw CancellationError()
            } catch let error as StowpotAPIError where error.status == 404 {
                return missing()
            } catch {
                return unavailable()
            }
        }
    }

    private func index(cursor: String?) async throws -> Response {
        let cursorID = cursor.flatMap(UUID.init(uuidString:))
        if cursor != nil, cursorID == nil {
            return notice(.badRequest, "Invalid page", "Open the blog to start from the first page.")
        }
        let page = try await client.listItems(.init(page: .init(cursor: cursorID, limit: 12), archived: false, contentTypeID: typeID))
        let posts = page.items.filter { $0.archivedAt == nil && $0.contentType?.id == typeID }
        let list = posts.map { post in
            let date = post.createdAt.formatted(.iso8601.year().month().day())
            return """
                <li><time datetime="\(date)">\(date)</time>
                <h2><a href="/posts/\(post.id.uuidString.lowercased())">\(escaped(post.title))</a></h2></li>
                """
        }.joined()
        let older = page.nextCursor.map { cursor in
            """
            <a class="older" href="/?cursor=\(cursor.uuidString.lowercased())">Older posts <span aria-hidden="true">→</span></a>
            """
        } ?? ""
        return html(.ok, title, """
            <section class="intro"><h1>\(escaped(title))</h1><p>\(escaped(description))</p></section>
            \(list.isEmpty ? "<p>No published posts yet.</p>" : "<ol>\(list)</ol>")
            \(older)
            """)
    }

    private func post(_ id: UUID) async throws -> Response {
        let item = try await client.getItem(id)
        guard item.archivedAt == nil, item.contentType?.id == typeID,
              case .json(.object(let fields)) = item.content else {
            return missing()
        }
        let summary: String
        if case .string(let text) = fields["summary"], !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            summary = "<p class=\"lead\">\(escaped(text))</p>"
        } else {
            summary = ""
        }
        let paragraphs: String
        if case .string(let body) = fields["body"] {
            paragraphs = body.replacingOccurrences(of: "\r\n", with: "\n")
                .split(separator: "\n\n")
                .map { "<p>\(escaped(String($0)).replacingOccurrences(of: "\n", with: "<br>"))</p>" }
                .joined()
        } else {
            paragraphs = ""
        }
        return html(.ok, item.title, """
            <article><a href="/">← All posts</a><h1>\(escaped(item.title))</h1>\(summary)\(paragraphs)</article>
            """)
    }

    private func missing() -> Response {
        notice(.notFound, "Post not found", "This post is unavailable.")
    }

    private func unavailable() -> Response {
        notice(.serviceUnavailable, "Blog unavailable", "Try again in a moment.")
    }

    private func notice(_ status: HTTPResponseStatus, _ heading: String, _ detail: String) -> Response {
        html(status, heading, "<h1>\(escaped(heading))</h1><p>\(escaped(detail))</p><p><a href=\"/\">Back to the blog</a></p>")
    }

    private func html(_ status: HTTPResponseStatus, _ heading: String, _ body: String) -> Response {
        var headers = HTTPHeaders()
        headers.replaceOrAdd(name: .contentType, value: "text/html; charset=utf-8")
        headers.replaceOrAdd(name: .cacheControl, value: "no-store")
        headers.replaceOrAdd(name: "Content-Security-Policy", value: "default-src 'none'; style-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")
        headers.replaceOrAdd(name: "X-Content-Type-Options", value: "nosniff")
        return Response(status: status, headers: headers, body: .init(string: """
            <!doctype html>
            <html lang="en">
            <head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
            <title>\(escaped(heading))</title><link rel="stylesheet" href="/blog.css"></head>
            <body><header><a href="/">\(escaped(title))</a></header><main>\(body)</main></body>
            </html>
            """))
    }

    private func escaped(_ value: String) -> String {
        value.replacingOccurrences(of: "&", with: "&amp;")
            .replacingOccurrences(of: "<", with: "&lt;")
            .replacingOccurrences(of: ">", with: "&gt;")
            .replacingOccurrences(of: "\"", with: "&quot;")
            .replacingOccurrences(of: "'", with: "&#39;")
    }
}
