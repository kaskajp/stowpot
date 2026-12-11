package com.stowpot.sdk;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;

import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.HttpURLConnection;
import java.nio.charset.StandardCharsets;
import java.util.Optional;
import java.util.concurrent.atomic.AtomicBoolean;
import org.junit.jupiter.api.Test;

final class StowpotClientTest {
    @Test
    void constructor_remoteHttp_rejected() {
        assertThrows(IllegalArgumentException.class, () -> new StowpotClient("http://example.test", "fixture"));
    }

    @Test
    void listItems_redirectFromStowpot_leavesDestinationUntouched() throws IOException {
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        var redirected = new AtomicBoolean();
        server.createContext("/v1/items", exchange -> {
            try (exchange) {
                exchange.getResponseHeaders().set("Location", "/redirect");
                exchange.sendResponseHeaders(HttpURLConnection.HTTP_MOVED_TEMP, -1);
            }
        });
        server.createContext("/redirect", exchange -> {
            try (exchange) {
                redirected.set(true);
                exchange.sendResponseHeaders(HttpURLConnection.HTTP_NO_CONTENT, -1);
            }
        });
        server.start();
        try {
            var client = new StowpotClient("http://127.0.0.1:" + server.getAddress().getPort(), "fixture");
            StowpotException error = assertThrows(StowpotException.class, () -> client.listItems(ItemListOptions.DEFAULT));
            assertEquals(HttpURLConnection.HTTP_MOVED_TEMP, error.status());
            assertFalse(redirected.get());
        } finally {
            server.stop(0);
        }
    }

    @Test
    void listItems_structuredError_preservesFieldAndMessage() throws IOException {
        HttpServer server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/v1/items", exchange -> {
            try (exchange) {
                byte[] body = """
                        {"error":{"code":"invalid_field","field":"serial","message":"Serial is required"}}
                        """.getBytes(StandardCharsets.UTF_8);
                exchange.sendResponseHeaders(HttpURLConnection.HTTP_BAD_REQUEST, body.length);
                exchange.getResponseBody().write(body);
            }
        });
        server.start();
        try {
            var client = new StowpotClient("http://127.0.0.1:" + server.getAddress().getPort(), "fixture");
            StowpotException error = assertThrows(StowpotException.class, () -> client.listItems(ItemListOptions.DEFAULT));
            assertEquals(HttpURLConnection.HTTP_BAD_REQUEST, error.status());
            assertEquals(Optional.of("invalid_field"), error.code());
            assertEquals(Optional.of("serial"), error.field());
            assertEquals("Serial is required", error.getMessage());
        } finally {
            server.stop(0);
        }
    }
}
