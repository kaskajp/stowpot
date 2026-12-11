using System.Net;
using Stowpot;

if (args is ["--live"])
{
    await VerifyLiveAsync();
    return;
}

if (args is not [var origin, var itemId])
{
    throw new ArgumentException("Expected a fixture origin and item ID.");
}

var client = new StowpotClient(origin, "fixture");
await client.ListItemsAsync(new ItemListOptions(Query: "desk lamp", Archived: false, Limit: 5));
var item = new ItemInput("Desk lamp", Content.Markdown("In the study"));
var created = await client.CreateItemAsync(item, "lamp-1");
Require(created.Id == Guid.Parse(itemId), "CreateItem returned the wrong ID.");
try
{
    await client.ReviseItemAsync(created.Id, 1, item);
    throw new InvalidOperationException("The fixture accepted a stale revision.");
}
catch (StowpotException error) when (error.Status == HttpStatusCode.Conflict && error.Code == "conflict")
{
    return;
}

static async Task VerifyLiveAsync()
{
    var sdk = new StowpotClient(Settings("STOWPOT_URL"), Settings("STOWPOT_TOKEN"));
    var schema = new ContentTypeInput(".NET inventory", [new Field("serial", FieldType.Text, Required: true)]);
    var type = await sdk.CreateContentTypeAsync(schema);
    var typeList = await sdk.ListContentTypesAsync(new PageOptions(Limit: 1));
    Require(typeList.Items[0].Id == type.Id, "The new content type was missing from the list.");
    var oldType = await sdk.GetContentTypeAsync(type.Id, 1);
    Require(oldType.Fields[0].Type == FieldType.Text, "The field type didn't round-trip.");
    var updatedType = await sdk.ReviseContentTypeAsync(type.Id, type.Version,
        schema with { Fields = [.. schema.Fields, new Field("location", FieldType.Text)] });
    Require(updatedType.Version == 2, "The content type version didn't advance.");

    var input = new ItemInput("Fixture camera", Content.Json(new { serial = "C-1" }), ContentType: new TypeVersion(type.Id, 1));
    var newItem = await sdk.CreateItemAsync(input, "dotnet-camera");
    var retry = await sdk.CreateItemAsync(input, "dotnet-camera");
    Require(newItem.Id == retry.Id && retry.Revision == 1, "The retry created a duplicate.");
    var revised = await sdk.ReviseItemAsync(newItem.Id, newItem.Revision, input with { Title = "Revised fixture camera" });
    Require(revised.Revision == 2, "The item revision didn't advance.");
    var history = await sdk.GetItemAsync(newItem.Id, 1);
    Require(history.Title == input.Title && history.Content.Value.GetProperty("serial").GetString() == "C-1",
        "The original item revision or its typed JSON was lost.");
    Require((await sdk.ArchiveItemAsync(newItem.Id)).ArchivedAt.HasValue, "Archive state didn't change.");
    var archived = await sdk.ListItemsAsync(new ItemListOptions(Query: "camera", Archived: true, ContentTypeId: type.Id));
    Require(archived.Items.Count == 1 && archived.Items[0].Id == newItem.Id, "The archived search missed the item.");
    Require((await sdk.RestoreItemAsync(newItem.Id)).ArchivedAt is null, "Restore kept the archive state.");

    using var canceled = new CancellationTokenSource();
    canceled.Cancel();
    try
    {
        await sdk.ListItemsAsync(cancellationToken: canceled.Token);
        throw new InvalidOperationException("The SDK ignored cancellation.");
    }
    catch (OperationCanceledException) when (canceled.IsCancellationRequested)
    {
    }

    Console.WriteLine(".NET SDK passed the content lifecycle and cancellation checks.");
}

static string Settings(string name) =>
    Environment.GetEnvironmentVariable(name) ?? throw new InvalidOperationException($"Set {name}.");

static void Require(bool condition, string message)
{
    if (!condition)
    {
        throw new InvalidOperationException(message);
    }
}
