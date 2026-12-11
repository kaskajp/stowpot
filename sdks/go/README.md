# Stowpot Go SDK

This Go module uses the standard library to call the Stowpot REST API. It supports item and content type operations, pagination, optimistic revisions, archive and restore, and idempotent item creation.

Use Go 1.22 or later. Run the following in your Go project.

```sh
go get github.com/kaskajp/stowpot/sdks/go
```

```go
client, err := stowpot.NewClient(os.Getenv("STOWPOT_URL"), os.Getenv("STOWPOT_TOKEN"))
if err != nil {
    return err
}
page, err := client.ListItems(ctx, stowpot.ItemListOptions{
    PageOptions: stowpot.PageOptions{Limit: 20},
    Query: "garage",
})
if err != nil {
    return err
}
for _, item := range page.Items {
    fmt.Println(item.Title)
}
```

Pass `*page.NextCursor` as `Cursor` when it is present. Use `errors.As` with `*stowpot.APIError` to read the HTTP status, API code, and field. Keep the token on the server and give it the scope required by the operations you use.

## Import a Markdown file

Set `STOWPOT_URL` to the Stowpot origin and `STOWPOT_TOKEN` to a write-scoped token. From this directory, run the example with a UTF-8 Markdown file.

```sh
go run ./examples/import-markdown ./welcome.md
```

The example uses the filename as the item title and prints the item ID. Running it again with the same title and content returns the original item through the REST API's idempotency key.
