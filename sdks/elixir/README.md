# Stowpot Elixir SDK

Use the Stowpot REST API from an Elixir application. Add the package to your Mix dependencies.

```elixir
{:stowpot, "~> 0.1.0"}
```

In the Stowpot checkout, an app can use the SDK as a local path dependency instead.

```elixir
{:stowpot, path: "../stowpot/sdks/elixir"}
```

```elixir
{:ok, client} =
  Stowpot.new(System.fetch_env!("STOWPOT_URL"), System.fetch_env!("STOWPOT_TOKEN"))

{:ok, %{"items" => items, "next_cursor" => cursor}} =
  Stowpot.list_items(client, limit: 20)
```

Use a read-scoped token for listing. Pass the next cursor back as `cursor: cursor` to continue the same listing. Responses are maps with the API's string keys. API errors return `{:error, %Stowpot.Error{}}` with the HTTP status, message, and any API error code or field. Transport failures are returned separately.

Use the same item input and idempotency key when retrying a create. Supply the current revision when revising an item. Omitting `content_type` preserves its assignment, and setting it to `nil` clears the assignment.

## Checks

From this directory, run `mix deps.get` and `mix test`. From the Stowpot repository root, run `python3 sdks/test_elixir_contract.py` to exercise the shared HTTP fixture.
