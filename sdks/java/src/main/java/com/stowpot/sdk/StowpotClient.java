package com.stowpot.sdk;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.databind.DeserializationFeature;
import com.fasterxml.jackson.databind.JavaType;
import com.fasterxml.jackson.databind.PropertyNamingStrategies;
import com.fasterxml.jackson.databind.json.JsonMapper;
import com.fasterxml.jackson.datatype.jsr310.JavaTimeModule;
import java.io.IOException;
import java.net.URI;
import java.net.URLEncoder;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.net.http.HttpTimeoutException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Objects;
import java.util.StringJoiner;
import java.util.UUID;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;

/** A reusable, server-side client for the Stowpot REST API. */
public final class StowpotClient {
    private static final String ITEMS = "/v1/items";
    private static final String CONTENT_TYPES = "/v1/content-types";
    private static final Duration REQUEST_TIMEOUT = Duration.ofSeconds(10);
    private static final JsonMapper JSON = JsonMapper.builder()
            .addModule(new JavaTimeModule())
            .propertyNamingStrategy(PropertyNamingStrategies.SNAKE_CASE)
            .serializationInclusion(JsonInclude.Include.NON_NULL)
            .disable(DeserializationFeature.FAIL_ON_UNKNOWN_PROPERTIES)
            .enable(DeserializationFeature.USE_BIG_DECIMAL_FOR_FLOATS)
            .build();
    private static final JavaType ITEM_PAGE = JSON.getTypeFactory().constructParametricType(Page.class, ItemSummary.class);
    private static final JavaType TYPE_PAGE = JSON.getTypeFactory().constructParametricType(Page.class, ContentTypeSummary.class);
    private static final HttpClient HTTP = HttpClient.newBuilder()
            .connectTimeout(REQUEST_TIMEOUT)
            .followRedirects(HttpClient.Redirect.NEVER)
            .build();

    private final URI origin;
    private final String authorization;

    /** Creates a client for an HTTPS origin or a loopback HTTP origin. */
    public StowpotClient(String baseUrl, String token) {
        origin = origin(baseUrl);
        String credential = Objects.requireNonNull(token).strip();
        if (credential.isEmpty() || credential.chars().anyMatch(character -> character <= 32 || character >= 127)) {
            throw new IllegalArgumentException("A valid Stowpot token is required.");
        }
        authorization = "Bearer " + credential;
    }

    /** Lists items with pagination and optional search and archive filters. */
    public Page<ItemSummary> listItems(ItemListOptions options) throws IOException, InterruptedException {
        String archived = switch (options.archive()) {
            case DEFAULT -> null;
            case ACTIVE -> "false";
            case ARCHIVED -> "true";
        };
        String path = query(ITEMS,
                new Query("cursor", options.page().cursor()), new Query("limit", positiveOption(options.page().limit())),
                new Query("q", options.query().isEmpty() ? null : options.query()),
                new Query("archived", archived), new Query("content_type_id", options.contentTypeId()));
        return send(new Call("GET", path), ITEM_PAGE);
    }

    /** Retrieves an item. A zero revision selects the latest revision. */
    public Item getItem(UUID id, int revision) throws IOException, InterruptedException {
        return send(new Call("GET", query(resource(ITEMS, id), new Query("revision", positiveOption(revision)))), Item.class);
    }

    /** Captures an item. A nonempty idempotency key makes a retry safe. */
    public Item createItem(ItemInput item, String idempotencyKey) throws IOException, InterruptedException {
        return send(new Call("POST", ITEMS, Objects.requireNonNull(item), idempotencyKey), Item.class);
    }

    /** Replaces an item's content if its revision matches. */
    public Item reviseItem(UUID id, int expectedRevision, ItemInput item) throws IOException, InterruptedException {
        return send(new Call("PUT", resource(ITEMS, id), new ItemRevision(expectedRevision, item), null), Item.class);
    }

    /** Archives an item. */
    public Item archiveItem(UUID id) throws IOException, InterruptedException {
        return send(new Call("POST", resource(ITEMS, id) + "/archive"), Item.class);
    }

    /** Restores an archived item. */
    public Item restoreItem(UUID id) throws IOException, InterruptedException {
        return send(new Call("DELETE", resource(ITEMS, id) + "/archive"), Item.class);
    }

    /** Lists available content types. */
    public Page<ContentTypeSummary> listContentTypes(PageOptions options) throws IOException, InterruptedException {
        String path = query(CONTENT_TYPES,
                new Query("cursor", options.cursor()), new Query("limit", positiveOption(options.limit())));
        return send(new Call("GET", path), TYPE_PAGE);
    }

    /** Retrieves a content type. A zero version selects the latest version. */
    public ContentType getContentType(UUID id, int version) throws IOException, InterruptedException {
        String path = query(resource(CONTENT_TYPES, id), new Query("version", positiveOption(version)));
        return send(new Call("GET", path), ContentType.class);
    }

    /** Creates the first version of a content type. */
    public ContentType createContentType(ContentTypeInput schema) throws IOException, InterruptedException {
        return send(new Call("POST", CONTENT_TYPES, Objects.requireNonNull(schema), null), ContentType.class);
    }

    /** Creates a new schema version if the expected version matches. */
    public ContentType reviseContentType(UUID id, int expectedVersion, ContentTypeInput schema)
            throws IOException, InterruptedException {
        return send(new Call("PUT", resource(CONTENT_TYPES, id), new TypeRevision(expectedVersion, schema), null),
                ContentType.class);
    }

    private <T> T send(Call call, Class<T> type) throws IOException, InterruptedException {
        return send(call, JSON.constructType(type));
    }

    private <T> T send(Call call, JavaType type) throws IOException, InterruptedException {
        HttpRequest.Builder request = HttpRequest.newBuilder(origin.resolve(call.path()))
                .timeout(REQUEST_TIMEOUT)
                .header("Accept", "application/json")
                .header("Authorization", authorization);
        HttpRequest.BodyPublisher body = HttpRequest.BodyPublishers.noBody();
        if (call.payload() != null) {
            request.header("Content-Type", "application/json");
            body = HttpRequest.BodyPublishers.ofByteArray(JSON.writeValueAsBytes(call.payload()));
        }
        if (call.idempotencyKey() != null && !call.idempotencyKey().isEmpty()) {
            request.header("Idempotency-Key", call.idempotencyKey());
        }
        var response = complete(request.method(call.method(), body).build());
        if (response.statusCode() < 200 || response.statusCode() >= 300) {
            throw apiError(response);
        }
        T value = JSON.readValue(response.body(), type);
        if (value == null) {
            throw new IOException("Stowpot returned a null response.");
        }
        return value;
    }

    private static HttpResponse<byte[]> complete(HttpRequest request) throws IOException, InterruptedException {
        var pending = HTTP.sendAsync(request, HttpResponse.BodyHandlers.ofByteArray());
        try {
            return pending.get(REQUEST_TIMEOUT.toMillis(), TimeUnit.MILLISECONDS);
        } catch (TimeoutException failure) {
            pending.cancel(true);
            throw new HttpTimeoutException("Timed out waiting for the Stowpot response.");
        } catch (InterruptedException failure) {
            pending.cancel(true);
            throw failure;
        } catch (ExecutionException failure) {
            if (failure.getCause() instanceof IOException transportFailure) {
                throw transportFailure;
            }
            throw new IOException("The Stowpot request failed.", failure.getCause());
        }
    }

    private static StowpotException apiError(HttpResponse<byte[]> response) {
        try {
            ErrorEnvelope envelope = JSON.readValue(response.body(), ErrorEnvelope.class);
            if (envelope != null && envelope.error() != null) {
                ErrorDetails details = envelope.error();
                return new StowpotException(response.statusCode(), details.code(), details.field(), details.message());
            }
        } catch (IOException ignored) {
            // Proxies can return an HTML error page in place of the API envelope.
        }
        return new StowpotException(response.statusCode(), null, null, null);
    }

    private static URI origin(String baseUrl) {
        URI uri;
        try {
            uri = URI.create(Objects.requireNonNull(baseUrl));
        } catch (IllegalArgumentException failure) {
            throw new IllegalArgumentException("Invalid Stowpot origin.");
        }
        if (uri.getHost() == null || uri.getRawUserInfo() != null || uri.getRawQuery() != null || uri.getRawFragment() != null
                || !(uri.getRawPath().isEmpty() || uri.getRawPath().equals("/"))) {
            throw new IllegalArgumentException("The Stowpot base URL must be an origin.");
        }
        String host = uri.getHost();
        boolean loopback = host.equalsIgnoreCase("localhost") || host.equals("127.0.0.1") || host.equals("[::1]");
        if (!"https".equalsIgnoreCase(uri.getScheme()) && !("http".equalsIgnoreCase(uri.getScheme()) && loopback)) {
            throw new IllegalArgumentException("Stowpot requires HTTPS except on loopback.");
        }
        return uri;
    }

    private static String resource(String collection, UUID id) {
        return collection + "/" + Objects.requireNonNull(id);
    }

    private static Integer positiveOption(int value) {
        return value == 0 ? null : value;
    }

    private static String query(String path, Query... parameters) {
        StringJoiner pairs = new StringJoiner("&");
        for (Query parameter : parameters) {
            if (parameter.value() != null) {
                pairs.add(parameter.name() + "=" + URLEncoder.encode(parameter.value().toString(), StandardCharsets.UTF_8));
            }
        }
        return pairs.length() == 0 ? path : path + "?" + pairs;
    }

    private record Query(String name, Object value) {}
    private record Call(String method, String path, Object payload, String idempotencyKey) {
        private Call(String method, String path) {
            this(method, path, null, null);
        }
    }
    private record ItemRevision(int expectedRevision, ItemInput item) {}
    private record TypeRevision(int expectedVersion, ContentTypeInput schema) {}
    private record ErrorEnvelope(ErrorDetails error) {}
    private record ErrorDetails(String code, String field, String message) {}
}
