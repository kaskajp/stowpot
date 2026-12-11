local stowpot = require("stowpot")

local function publish(title, path, idempotency_key)
    if not title or not path or not idempotency_key then
        return nil, "Usage: lua publish.lua TITLE FILE IDEMPOTENCY_KEY"
    end
    local file, err = io.open(path, "rb")
    if not file then
        return nil, err
    end
    local maximum_bytes = 32 * 1024
    local markdown, read_error = file:read(maximum_bytes + 1)
    file:close()
    if not markdown then
        return nil, read_error or "the Markdown file is empty"
    end
    if #markdown > maximum_bytes then
        return nil, "the Markdown file exceeds 32 KiB"
    end

    local client, client_error = stowpot.new({
        base_url = os.getenv("STOWPOT_URL"),
        token = os.getenv("STOWPOT_TOKEN"),
    })
    if not client then
        return nil, client_error
    end
    return client:create_item({
        title = title,
        content = { format = "markdown", value = markdown },
        tags = {},
    }, { idempotency_key = idempotency_key })
end

local result, err = publish(arg[1], arg[2], arg[3])
if not result then
    io.stderr:write(tostring(err), "\n")
    os.exit(1)
end
print(result.id)
