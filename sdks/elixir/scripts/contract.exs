[origin, id] = System.argv()
{:ok, client} = Stowpot.new(origin, "fixture")
item = %{title: "Desk lamp", content: %{format: "markdown", value: "In the study"}, tags: []}

{:ok, %{"items" => [], "next_cursor" => nil}} =
  Stowpot.list_items(client, q: "desk lamp", archived: false, limit: 5)

{:ok, %{"id" => ^id}} = Stowpot.create_item(client, item, idempotency_key: "lamp-1")

{:error, %Stowpot.Error{status: 409, code: "conflict", message: "Stale revision"}} =
  Stowpot.revise_item(client, id, 1, item)

{:ok, _} = Stowpot.list_items(client, q: "A+B & café")
{:error, %Stowpot.Error{status: 307}} = Stowpot.list_items(client, q: "redirect")
