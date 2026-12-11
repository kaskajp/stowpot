using System.Globalization;
using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Stowpot;

/// <summary>A reusable, server-side client for the Stowpot REST API.</summary>
public sealed class StowpotClient
{
    private const string ItemsPath = "/v1/items";
    private const string ContentTypesPath = "/v1/content-types";
    private static readonly HttpClient Transport = new(new SocketsHttpHandler
    {
        AllowAutoRedirect = false,
        UseCookies = false,
        PooledConnectionLifetime = TimeSpan.FromMinutes(5)
    })
    {
        Timeout = TimeSpan.FromSeconds(10),
        MaxResponseContentBufferSize = 16 * 1024 * 1024
    };

    private static readonly JsonSerializerOptions Wire = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        Converters = { new JsonStringEnumConverter<FieldType>(JsonNamingPolicy.SnakeCaseLower, allowIntegerValues: false) }
    };

    private readonly Uri _origin;
    private readonly AuthenticationHeaderValue _authorization;

    public StowpotClient(string baseUrl, string token)
    {
        if (!Uri.TryCreate(baseUrl, UriKind.Absolute, out var origin)
            || origin.Host.Length == 0 || origin.UserInfo.Length != 0 || origin.AbsolutePath != "/"
            || baseUrl.Contains('?') || baseUrl.Contains('#'))
        {
            throw new ArgumentException("The Stowpot base URL must be an origin.", nameof(baseUrl));
        }
        if (origin.Scheme != Uri.UriSchemeHttps && !(origin.Scheme == Uri.UriSchemeHttp && origin.IsLoopback))
        {
            throw new ArgumentException("Stowpot requires HTTPS except on loopback.", nameof(baseUrl));
        }

        ArgumentNullException.ThrowIfNull(token);
        token = token.Trim();
        if (token.Length == 0 || token.Any(char.IsWhiteSpace))
        {
            throw new ArgumentException("A valid Stowpot token is required.", nameof(token));
        }
        _origin = origin;
        _authorization = new AuthenticationHeaderValue("Bearer", token);
    }

    public Task<Page<ItemSummary>> ListItemsAsync(ItemListOptions? options = null, CancellationToken cancellationToken = default)
    {
        var path = WithQuery(ItemsPath,
            ("cursor", options?.Cursor?.ToString("D")),
            ("limit", Number(options?.Limit)),
            ("q", options?.Query),
            ("archived", options?.Archived?.ToString().ToLowerInvariant()),
            ("content_type_id", options?.ContentTypeId?.ToString("D")));
        return SendAsync<Page<ItemSummary>>(HttpMethod.Get, path, cancellationToken);
    }

    public Task<Item> GetItemAsync(Guid id, int? revision = null, CancellationToken cancellationToken = default) =>
        SendAsync<Item>(HttpMethod.Get, WithQuery($"{ItemsPath}/{id:D}", ("revision", Number(revision))), cancellationToken);

    public Task<Item> CreateItemAsync(ItemInput item, string? idempotencyKey = null, CancellationToken cancellationToken = default) =>
        SendAsync<Item>(HttpMethod.Post, ItemsPath, cancellationToken, WithTags(item), idempotencyKey);

    public Task<Item> ReviseItemAsync(Guid id, int expectedRevision, ItemInput item, CancellationToken cancellationToken = default) =>
        SendAsync<Item>(HttpMethod.Put, $"{ItemsPath}/{id:D}", cancellationToken, new ItemRevision(expectedRevision, WithTags(item)));

    public Task<Item> ArchiveItemAsync(Guid id, CancellationToken cancellationToken = default) =>
        SendAsync<Item>(HttpMethod.Post, $"{ItemsPath}/{id:D}/archive", cancellationToken);

    public Task<Item> RestoreItemAsync(Guid id, CancellationToken cancellationToken = default) =>
        SendAsync<Item>(HttpMethod.Delete, $"{ItemsPath}/{id:D}/archive", cancellationToken);

    public Task<Page<ContentTypeSummary>> ListContentTypesAsync(PageOptions? options = null, CancellationToken cancellationToken = default) =>
        SendAsync<Page<ContentTypeSummary>>(HttpMethod.Get,
            WithQuery(ContentTypesPath, ("cursor", options?.Cursor?.ToString("D")), ("limit", Number(options?.Limit))),
            cancellationToken);

    public Task<ContentType> GetContentTypeAsync(Guid id, int? version = null, CancellationToken cancellationToken = default) =>
        SendAsync<ContentType>(HttpMethod.Get,
            WithQuery($"{ContentTypesPath}/{id:D}", ("version", Number(version))), cancellationToken);

    public Task<ContentType> CreateContentTypeAsync(ContentTypeInput schema, CancellationToken cancellationToken = default) =>
        SendAsync<ContentType>(HttpMethod.Post, ContentTypesPath, cancellationToken, schema);

    public Task<ContentType> ReviseContentTypeAsync(Guid id, int expectedVersion, ContentTypeInput schema, CancellationToken cancellationToken = default) =>
        SendAsync<ContentType>(HttpMethod.Put, $"{ContentTypesPath}/{id:D}", cancellationToken, new TypeRevision(expectedVersion, schema));

    private async Task<T> SendAsync<T>(
        HttpMethod method, string path, CancellationToken cancellationToken, object? body = null, string? idempotencyKey = null)
        where T : class
    {
        using var request = new HttpRequestMessage(method, new Uri(_origin, path));
        request.Headers.Authorization = _authorization;
        request.Headers.Accept.ParseAdd("application/json");
        if (body is not null)
        {
            request.Content = new ByteArrayContent(JsonSerializer.SerializeToUtf8Bytes(body, body.GetType(), Wire));
            request.Content.Headers.ContentType = new MediaTypeHeaderValue("application/json");
        }
        if (!string.IsNullOrEmpty(idempotencyKey))
        {
            request.Headers.Add("Idempotency-Key", idempotencyKey);
        }

        using var response = await Transport.SendAsync(request, cancellationToken).ConfigureAwait(false);
        if (!response.IsSuccessStatusCode)
        {
            throw await ReadErrorAsync(response, cancellationToken).ConfigureAwait(false);
        }
        return await response.Content.ReadFromJsonAsync<T>(Wire, cancellationToken).ConfigureAwait(false)
            ?? throw new JsonException("Stowpot returned a null response.");
    }

    private static async Task<StowpotException> ReadErrorAsync(HttpResponseMessage response, CancellationToken cancellationToken)
    {
        ErrorDetails? details;
        try
        {
            details = (await response.Content.ReadFromJsonAsync<ErrorEnvelope>(Wire, cancellationToken).ConfigureAwait(false))?.Error;
        }
        catch (JsonException)
        {
            details = null;
        }
        return new StowpotException(response.StatusCode, details?.Code, details?.Field, details?.Message);
    }

    private static ItemInput WithTags(ItemInput item) => item with { Tags = item.Tags ?? [] };

    private static string? Number(int? value) => value?.ToString(CultureInfo.InvariantCulture);

    private static string WithQuery(string path, params (string Name, string? Value)[] parameters)
    {
        var query = string.Join("&", parameters
            .Where(parameter => parameter.Value is not null)
            .Select(parameter => $"{parameter.Name}={Uri.EscapeDataString(parameter.Value!)}"));
        return query.Length == 0 ? path : $"{path}?{query}";
    }

    private sealed record ItemRevision(int ExpectedRevision, ItemInput Item);
    private sealed record TypeRevision(int ExpectedVersion, ContentTypeInput Schema);
    private sealed record ErrorDetails(string? Code, string? Field, string? Message);
    private sealed record ErrorEnvelope(ErrorDetails? Error);
}
