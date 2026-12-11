# Stowpot Lua SDK

Install the `stowpot` rock with LuaRocks.

```sh
luarocks install stowpot
```

The SDK is server-side and synchronous. It is tested with Lua 5.4 and LuaJIT 2.1.
Its HTTP dependencies require a C compiler and OpenSSL development headers when
LuaRocks builds them from source. On Apple Silicon with OpenSSL from Homebrew, use:

```sh
luarocks install stowpot CRYPTO_DIR="$(brew --prefix openssl@3)" OPENSSL_DIR="$(brew --prefix openssl@3)"
```

If your Lua installation does not find the installed modules, use
`eval "$(luarocks path)"` in your shell.

```lua
local stowpot = require("stowpot")
local client = assert(stowpot.new({
    base_url = os.getenv("STOWPOT_URL"),
    token = os.getenv("STOWPOT_TOKEN"),
}))

local page = assert(client:list_items({ q = "desk lamp", limit = 10 }))
for _, item in ipairs(page.items) do
    print(item.id, item.title)
end

if page.next_cursor ~= stowpot.null then
    page = assert(client:list_items({
        q = "desk lamp", limit = 10, cursor = page.next_cursor,
    }))
end
```

Use a scoped API token. The origin may use plain HTTP on loopback. HTTPS uses
OpenSSL's trusted roots and validates the server name. Requests do not follow
redirects or use environment proxies. The client timeout defaults to 10 seconds.

## Operations

| Method | Arguments following the receiver |
| --- | --- |
| `list_items` | Optional table with `cursor`, `limit`, `q`, `archived`, and `content_type_id` |
| `get_item` | UUID and optional table with `revision` |
| `create_item` | Item input and optional table with `idempotency_key` |
| `revise_item` | UUID, expected revision, and item input |
| `archive_item`, `restore_item` | UUID |
| `list_content_types` | Optional table with `cursor` and `limit` |
| `get_content_type` | UUID and optional table with `version` |
| `create_content_type` | Schema input |
| `revise_content_type` | UUID, expected version, and schema input |

The [REST API reference](https://stowpot.com/docs/rest-api) describes the input and
response fields. Call methods with Lua's colon syntax. Use `stowpot.null` for JSON
null, such as when clearing an item's content type. An empty table encodes as an
array. Use `setmetatable({}, { __jsontype = "object" })` for an empty JSON object.

Failed calls return `nil, err`. All errors have `kind` and `message`. API errors
also carry `status` and, when provided by the API, `code` and `field`.

See the [Markdown publishing example](../../examples/lua-markdown).
