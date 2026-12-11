using Stowpot;

var builder = WebApplication.CreateBuilder(args);
var client = new StowpotClient(Setting("STOWPOT_URL"), Setting("STOWPOT_TOKEN"));
var postTypeId = Guid.Parse(Setting("STOWPOT_BLOG_TYPE_ID"));
var app = builder.Build();

app.MapGet("/posts", async (Guid? cursor, CancellationToken cancellationToken) =>
{
    var page = await client.ListItemsAsync(
        new ItemListOptions(Archived: false, ContentTypeId: postTypeId, Cursor: cursor, Limit: 20),
        cancellationToken);
    return new
    {
        items = page.Items.Select(item => new { item.Id, item.Title, item.CreatedAt }),
        page.NextCursor
    };
});

app.Run();

static string Setting(string name) =>
    Environment.GetEnvironmentVariable(name) ?? throw new InvalidOperationException($"Set {name}.");
