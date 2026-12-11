# Stowpot .NET SDK

The .NET 10 client provides typed item and content type operations, pagination, optimistic revisions, archive and restore, and idempotent item creation. It uses the .NET runtime libraries and supports cancellation on every call.

Install the SDK from NuGet in your .NET project.

```sh
dotnet add package Stowpot.Client
```

```csharp
using Stowpot;

var client = new StowpotClient(
    Environment.GetEnvironmentVariable("STOWPOT_URL")!,
    Environment.GetEnvironmentVariable("STOWPOT_TOKEN")!);

var page = await client.ListItemsAsync(new ItemListOptions(Query: "garage", Limit: 20));
foreach (var item in page.Items)
{
    Console.WriteLine(item.Title);
}
```

Pass `page.NextCursor` as `Cursor` to continue a listing. `StowpotException` exposes the HTTP status, API code, and field when Stowpot supplies them. Transport errors and cancellations propagate separately.

## ASP.NET Core example

Set `STOWPOT_URL` to the CMS origin, `STOWPOT_TOKEN` to a read-scoped credential, and `STOWPOT_BLOG_TYPE_ID` to the content type ID for public posts. The example returns active posts of that type. Keep the token in the server environment and use a type containing only posts you want this endpoint to expose.

```sh
dotnet run --project examples/AspNetCore -- --urls http://127.0.0.1:5080
```

Open `http://127.0.0.1:5080/posts`. Pass `nextCursor` back as the `cursor` query parameter to fetch the next page.

## Build a local package

```sh
dotnet pack Stowpot.Client -c Release
```
