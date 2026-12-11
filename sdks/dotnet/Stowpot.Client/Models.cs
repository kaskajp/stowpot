using System.Text.Json;

namespace Stowpot;

public sealed record Content(string Format, JsonElement Value)
{
    public static Content Markdown(string value) => new("markdown", JsonSerializer.SerializeToElement(value));

    public static Content Json<T>(T value) => new("json", JsonSerializer.SerializeToElement(value));
}

public sealed record TypeVersion(Guid Id, int Version);

public sealed record ItemInput(
    string Title,
    Content Content,
    IReadOnlyList<string>? Tags = null,
    TypeVersion? ContentType = null);

public record ItemSummary
{
    public required Guid Id { get; init; }
    public required int Revision { get; init; }
    public required string Title { get; init; }
    public required IReadOnlyList<string> Tags { get; init; }
    public TypeVersion? ContentType { get; init; }
    public required DateTimeOffset CreatedAt { get; init; }
    public required DateTimeOffset UpdatedAt { get; init; }
    public DateTimeOffset? ArchivedAt { get; init; }
}

public sealed record Item : ItemSummary
{
    public required Content Content { get; init; }
}

public sealed record Page<T>(IReadOnlyList<T> Items, Guid? NextCursor);

public sealed record PageOptions(Guid? Cursor = null, int? Limit = null);

public sealed record ItemListOptions(
    string? Query = null,
    bool? Archived = null,
    Guid? ContentTypeId = null,
    Guid? Cursor = null,
    int? Limit = null);

public enum FieldType
{
    Text,
    Number,
    Boolean,
    Choice,
    Reference
}

public sealed record Field(string Key, FieldType Type, bool Required = false, IReadOnlyList<string>? Choices = null);

public sealed record ContentTypeInput(string Name, IReadOnlyList<Field> Fields);

public record ContentTypeSummary
{
    public required Guid Id { get; init; }
    public required int Version { get; init; }
    public required string Name { get; init; }
    public required DateTimeOffset CreatedAt { get; init; }
}

public sealed record ContentType : ContentTypeSummary
{
    public required IReadOnlyList<Field> Fields { get; init; }
}
