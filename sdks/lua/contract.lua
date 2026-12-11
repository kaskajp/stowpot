local stowpot = require("stowpot")
local origin, id, scenario = arg[1], arg[2], arg[3]
local client = assert(stowpot.new({ base_url = origin, token = "fixture" }))

if scenario == "tls_success" then
    assert(client:list_items())
    return
end
if scenario == "tls_failure" then
    local result, err = client:list_items()
    assert(not result and err.kind == "transport", tostring(err))
    return
end

local item = {
    title = "Desk lamp",
    content = { format = "markdown", value = "In the study" },
    tags = {},
}
local page = assert(client:list_items({ q = "desk lamp", archived = false, limit = 5 }))
assert(page.next_cursor == stowpot.null and #page.items == 0)
assert(assert(client:create_item(item, { idempotency_key = "lamp-1" })).id == id)
local revised, conflict = client:revise_item(id, 1, item)
assert(not revised and conflict.status == 409 and conflict.code == "conflict", tostring(conflict))

local first = assert(client:list_items({ q = "café + lamp", content_type_id = id }))
assert(first.next_cursor == id)
assert(assert(client:list_items({ cursor = first.next_cursor })).next_cursor == stowpot.null)
assert(client:get_item(id, { revision = 2 }))
assert(client:archive_item(id))
assert(client:restore_item(id))
assert(client:list_content_types({ limit = 3 }))
assert(client:get_content_type(id, { version = 2 }))
local schema = { name = "Fixture", fields = {} }
assert(client:create_content_type(schema))
local result, type_error = client:revise_content_type(id, 2, schema)
assert(not result and type_error.status == 409 and type_error.code == "conflict")
item.content_type = stowpot.null
assert(client:create_item(item))
local redirected, redirect_error = client:list_items({ q = "redirect" })
assert(not redirected and redirect_error.kind == "api" and redirect_error.status == 302)
local invalid, invalid_error = client:list_items({ q = "invalid response" })
assert(not invalid and invalid_error.kind == "invalid_response")
local field_result, field_error = client:list_items({ q = "invalid field" })
assert(not field_result and field_error.status == 400
    and field_error.code == "invalid_field" and field_error.field == "title")

for _, url in ipairs({
    "http://example.org", "https://", "https://example.org:", "https://example.org:65536",
    "https://example.org/?", "https://example.org/#", "https://example.org/path",
    "https://user@example.org", "http://127.0.0.1.example.org",
}) do
    local rejected, err = stowpot.new({ base_url = url, token = "fixture" })
    assert(not rejected and err.kind == "invalid_request", url)
end
assert(stowpot.new({ base_url = "http://[::1]:8080/", token = "fixture" }))
local bad_id, id_error = client:get_item(id .. "/archive")
assert(not bad_id and id_error.kind == "invalid_request")
local bad_key, key_error = client:create_item(item, { idempotency_key = "invalid\nkey" })
assert(not bad_key and key_error.kind == "invalid_request")
