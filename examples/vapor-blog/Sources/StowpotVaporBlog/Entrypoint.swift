import Foundation
import Stowpot
import Vapor

@main
enum Entrypoint {
    static func main() async throws {
        let client = try StowpotClient(baseURL: setting("STOWPOT_URL"), token: setting("STOWPOT_TOKEN"))
        guard let typeID = try UUID(uuidString: setting("STOWPOT_BLOG_TYPE_ID")) else {
            throw StartupError(message: "Set STOWPOT_BLOG_TYPE_ID to the UUID of the Blog Post content type.")
        }
        guard let resource = Bundle.module.url(forResource: "blog", withExtension: "css") else {
            throw StartupError(message: "The bundled blog stylesheet is missing.")
        }
        let stylesheet = try String(contentsOf: resource, encoding: .utf8)
        let blog = Blog(
            client: client, typeID: typeID,
            title: Environment.get("BLOG_TITLE") ?? "My Stowpot blog",
            description: Environment.get("BLOG_DESCRIPTION") ?? "Writing and notes"
        )

        var environment = try Environment.detect()
        try LoggingSystem.bootstrap(from: &environment)
        let app = try await Application.make(environment)
        blog.registerRoutes(on: app, stylesheet: stylesheet)
        do {
            try await app.execute()
        } catch {
            try? await app.asyncShutdown()
            throw error
        }
        try await app.asyncShutdown()
    }

    private static func setting(_ name: String) throws -> String {
        guard let value = Environment.get(name), !value.isEmpty else {
            throw StartupError(message: "Set \(name) before starting the blog.")
        }
        return value
    }

    private struct StartupError: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }
}
