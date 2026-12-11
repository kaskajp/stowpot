# Publish Markdown with Lua

Use Lua 5.4 or LuaJIT 2.1 and install the Stowpot client with LuaRocks.

```sh
luarocks install stowpot
printf '# Hello Stowpot\n\nMy first note.\n' > note.md
lua publish.lua 'Hello Stowpot' note.md hello-stowpot-v1
```

Set `STOWPOT_URL` to your Stowpot origin and `STOWPOT_TOKEN` to a scoped token
with write access before running the script. With LuaJIT, use `luajit` in place
of `lua` and install the rock for Lua 5.1.

The script prints the created item ID. Run it again with the same title, file
content, and key to retrieve the same ID. Use a new key for a new item.
