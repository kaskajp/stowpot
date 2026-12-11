local cqueues = require("cqueues")
local json = require("dkjson")
local http_request = require("http.request")
local http_tls = require("http.tls")
local http_util = require("http.util")
local origin_pattern = require("lpeg_patterns.uri").uri * -1

local stowpot = { null = json.null }
local Client = {}
Client.__index = Client
local clients = setmetatable({}, { __mode = "k" })
local error_mt = { __tostring = function(err) return err.message end }

local items = "/v1/items"
local content_types = "/v1/content-types"
local max_response_bytes = 8 * 1024 * 1024
local uuid_pattern = "^" .. string.rep("%x", 8) .. "%-"
    .. string.rep(string.rep("%x", 4) .. "%-", 3) .. string.rep("%x", 12) .. "$"

local function failure(kind, message)
    return setmetatable({ kind = kind, message = message }, error_mt)
end

local function parse_origin(url)
    local address = type(url) == "string" and origin_pattern:match(url)
    if not address or not address.host or address.host == ""
        or address.userinfo or address.query or address.fragment
        or (address.path and address.path ~= "/")
        or (address.port and (address.port < 1 or address.port > 65535))
        or url:match(":/?$") then
        return nil
    end
    local host = address.host:lower()
    if not http_util.is_ip(host) and not host:match("^[a-z0-9][a-z0-9%.%-]*$") then
        return nil
    end
    local loopback = host == "localhost" or host == "127.0.0.1" or host == "0:0:0:0:0:0:0:1"
    if address.scheme == "https" or (address.scheme == "http" and loopback) then
        address.host = host
        return address
    end
end

function stowpot.new(options)
    if type(options) ~= "table" then
        return nil, failure("invalid_request", "Stowpot client options must be a table")
    end
    local origin = parse_origin(options.base_url)
    if not origin then
        return nil, failure("invalid_request", "base_url must be an HTTPS or HTTP loopback origin")
    end
    if origin.scheme == "https" and not http_tls.has_hostname_validation then
        return nil, failure("transport", "TLS hostname validation is unavailable")
    end
    local token = type(options.token) == "string" and options.token:match("^ *(.-) *$")
    if not token or token == "" or token:find("[^!-~]") then
        return nil, failure("invalid_request", "a valid Stowpot bearer token is required")
    end
    local timeout = options.timeout
    if timeout == nil then
        timeout = 10
    end
    if type(timeout) ~= "number" or not (timeout > 0 and timeout <= 300) then
        return nil, failure("invalid_request", "timeout must be positive and at most 300 seconds")
    end
    local client = setmetatable({}, Client)
    clients[client] = { origin = origin, token = token, timeout = timeout }
    return client
end

local function decode_object(body)
    local ok, value, position = pcall(json.decode, body, 1, stowpot.null)
    if not ok then
        return nil
    end
    local meta = getmetatable(value)
    if type(meta) == "table" and meta.__jsontype == "object" and not body:find("%S", position) then
        return value
    end
end

local function read_body(stream, deadline)
    local chunks, total = {}, 0
    while true do
        local chunk, err = stream:get_next_chunk(math.max(0, deadline - cqueues.monotime()))
        if err then
            return nil, failure("transport", "could not read the Stowpot response")
        end
        if chunk == nil then
            return table.concat(chunks)
        end
        total = total + #chunk
        if total > max_response_bytes then
            return nil, failure("invalid_response", "Stowpot response exceeds 8 MiB")
        end
        chunks[#chunks + 1] = chunk
    end
end

local function perform(request, timeout)
    local deadline = cqueues.monotime() + timeout
    local headers, stream = request:go(timeout)
    if not headers then
        return nil, failure("transport", "could not connect to Stowpot or receive a response")
    end
    local raw_body, err = read_body(stream, deadline)
    stream:shutdown()
    if not raw_body then
        return nil, err
    end

    local status = tonumber(headers:get(":status"))
    if not status then
        return nil, failure("invalid_response", "Stowpot response is missing an HTTP status")
    end
    local body = decode_object(raw_body)
    if status < 200 or status >= 300 then
        local details = body and type(body.error) == "table" and body.error or {}
        local message = type(details.message) == "string" and details.message
        err = failure("api", message or ("Stowpot returned HTTP " .. status))
        err.status = status
        err.code = type(details.code) == "string" and details.code or nil
        err.field = type(details.field) == "string" and details.field or nil
        return nil, err
    end
    if not body then
        return nil, failure("invalid_response", "Stowpot returned an invalid JSON object")
    end
    return body
end

local function request(client, method, path, query, body, idempotency_key)
    if not path then
        return nil, failure("invalid_request", "resource ID must be a UUID")
    end
    local state = clients[client]
    local origin = state.origin
    local req = http_request.new_from_uri({
        scheme = origin.scheme, host = origin.host, port = origin.port, path = path, query = query,
    })
    req.follow_redirects = false
    req.proxies = false
    req.cookie_store = false
    req.hsts = false
    req.headers:upsert(":method", method)
    req.headers:upsert("authorization", "Bearer " .. state.token, true)
    req.headers:upsert("accept", "application/json")
    if body ~= nil then
        local ok, encoded = pcall(json.encode, body)
        if not ok then
            return nil, failure("invalid_request", "Stowpot request body cannot be encoded as JSON")
        end
        req.headers:upsert("content-type", "application/json")
        req:set_body(encoded)
    end
    if idempotency_key ~= nil then
        if type(idempotency_key) ~= "string" or #idempotency_key == 0
            or #idempotency_key > 128 or idempotency_key:find("[^!-~]") then
            return nil, failure("invalid_request", "idempotency key must be 1–128 printable ASCII characters without spaces")
        end
        req.headers:upsert("idempotency-key", idempotency_key, true)
    end
    return perform(req, state.timeout)
end

local function resource(collection, id, suffix)
    if type(id) == "string" and id:match(uuid_pattern) then
        return collection .. "/" .. id .. (suffix or "")
    end
end

local function query_string(options, keys)
    local query = {}
    for _, key in ipairs(keys) do
        local value = options and options[key]
        if value ~= nil then
            query[key] = tostring(value)
        end
    end
    if next(query) then
        return http_util.dict_to_query(query)
    end
end

function Client:list_items(options)
    local query = query_string(options, { "cursor", "limit", "q", "archived", "content_type_id" })
    return request(self, "GET", items, query)
end

function Client:get_item(id, options)
    return request(self, "GET", resource(items, id), query_string(options, { "revision" }))
end

function Client:create_item(item, options)
    return request(self, "POST", items, nil, item, options and options.idempotency_key)
end

function Client:revise_item(id, expected_revision, item)
    return request(self, "PUT", resource(items, id), nil, { expected_revision = expected_revision, item = item })
end

function Client:archive_item(id)
    return request(self, "POST", resource(items, id, "/archive"))
end

function Client:restore_item(id)
    return request(self, "DELETE", resource(items, id, "/archive"))
end

function Client:list_content_types(options)
    return request(self, "GET", content_types, query_string(options, { "cursor", "limit" }))
end

function Client:get_content_type(id, options)
    return request(self, "GET", resource(content_types, id), query_string(options, { "version" }))
end

function Client:create_content_type(schema)
    return request(self, "POST", content_types, nil, schema)
end

function Client:revise_content_type(id, expected_version, schema)
    return request(self, "PUT", resource(content_types, id), nil, { expected_version = expected_version, schema = schema })
end

return stowpot
