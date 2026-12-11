import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import sys
from threading import Thread
import unittest
from urllib.parse import parse_qs, urlsplit

SDK_ROOT = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(SDK_ROOT / "python"))
from stowpot import Stowpot, StowpotError

ITEM_ID = "00000000-0000-4000-8000-000000000001"
ITEM = {"title": "Desk lamp", "content": {"format": "markdown", "value": "In the study"}, "tags": []}
EXPECTED = [
    ("GET", "/v1/items", {"q": ["desk lamp"], "archived": ["false"], "limit": ["5"]}, None, None),
    ("POST", "/v1/items", {}, "lamp-1", ITEM),
    ("PUT", f"/v1/items/{ITEM_ID}", {}, None, {"expected_revision": 1, "item": ITEM}),
]


class Fixture(BaseHTTPRequestHandler):
    def handle_request(self):
        size = int(self.headers.get("Content-Length", 0))
        body = json.loads(self.rfile.read(size)) if size else None
        url = urlsplit(self.path)
        self.server.requests.append((
            self.command, url.path, parse_qs(url.query), self.headers.get("Idempotency-Key"), body
        ))
        self.server.authorization.append(self.headers.get("Authorization"))
        if self.command == "PUT":
            status, response = 409, {"error": {"code": "conflict", "message": "Stale revision"}}
        elif self.command == "GET":
            status, response = 200, {"items": [], "next_cursor": None}
        else:
            status, response = 201, {
                "id": ITEM_ID, "revision": 1, **ITEM,
                "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            }
        data = json.dumps(response).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = handle_request
    do_POST = handle_request
    do_PUT = handle_request

    def log_message(self, format, *args):
        pass


class SDKContractTest(unittest.TestCase):
    def test_sdks_use_the_same_content_contract(self):
        with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            server.requests = []
            server.authorization = []
            worker = Thread(target=server.serve_forever)
            worker.start()
            origin = f"http://127.0.0.1:{server.server_port}"
            clients = 6
            try:
                client = Stowpot(base_url=origin, token="fixture")
                client.list_items(q="desk lamp", archived=False, limit=5)
                self.assertEqual(client.create_item(ITEM, idempotency_key="lamp-1")["id"], ITEM_ID)
                with self.assertRaises(StowpotError) as failure:
                    client.revise_item(ITEM_ID, 1, ITEM)
                self.assertEqual((failure.exception.status, failure.exception.code), (409, "conflict"))
                subprocess.run([
                    "node", "--input-type=module", "-e", """
import assert from "node:assert/strict";
import { Stowpot, StowpotError } from "./typescript/dist/index.js";
const [origin, id, encoded] = process.argv.slice(1);
const item = JSON.parse(encoded);
const client = new Stowpot({ baseUrl: origin, token: "fixture" });
await client.listItems({ q: "desk lamp", archived: false, limit: 5 });
assert.equal((await client.createItem(item, { idempotencyKey: "lamp-1" })).id, id);
await assert.rejects(() => client.reviseItem(id, 1, item),
  error => error instanceof StowpotError && error.status === 409 && error.code === "conflict");
""", origin, ITEM_ID, json.dumps(ITEM)
                ], cwd=SDK_ROOT, check=True, timeout=15)
                subprocess.run([
                    "php", "-r", r"""
require "php/src/StowpotError.php";
require "php/src/Client.php";
$client = new Stowpot\Client($argv[1], "fixture");
$item = json_decode($argv[3], true, flags: JSON_THROW_ON_ERROR);
$client->listItems(limit: 5, q: "desk lamp", archived: false);
if ($client->createItem($item, idempotencyKey: "lamp-1")["id"] !== $argv[2]) exit(1);
try {
    $client->reviseItem($argv[2], 1, $item);
    exit(1);
} catch (Stowpot\StowpotError $error) {
    if ($error->status !== 409 || $error->apiCode !== "conflict") exit(1);
}
""", origin, ITEM_ID, json.dumps(ITEM)
                ], cwd=SDK_ROOT, check=True, timeout=15)
                subprocess.run([
                    "ruby", "-I", "ruby/lib", "-r", "stowpot", "-e", """
origin, id, encoded = ARGV
item = JSON.parse(encoded)
client = Stowpot::Client.new(base_url: origin, token: "fixture")
client.list_items(q: "desk lamp", limit: 5, archived: false)
abort unless client.create_item(item, idempotency_key: "lamp-1").fetch("id") == id
begin
  client.revise_item(id, 1, item)
  abort
rescue Stowpot::Error => error
  abort unless error.status == 409 && error.code == "conflict"
end
""", origin, ITEM_ID, json.dumps(ITEM)
                ], cwd=SDK_ROOT, check=True, timeout=15)
                subprocess.run([
                    "cargo", "run", "--quiet", "--locked", "--manifest-path", "rust/Cargo.toml",
                    "--example", "contract", "--", origin, ITEM_ID,
                ], cwd=SDK_ROOT, check=True, timeout=180)
                subprocess.run([
                    "go", "run", "./internal/contract", origin, ITEM_ID,
                ], cwd=SDK_ROOT / "go", check=True, timeout=60)
                if (SDK_ROOT / "dotnet").is_dir():
                    subprocess.run([
                        "dotnet", "run", "--project", "internal/Contract", "--", origin, ITEM_ID,
                    ], cwd=SDK_ROOT / "dotnet", check=True, timeout=120)
                    clients += 1
                if (SDK_ROOT / "java").is_dir():
                    subprocess.run([
                        "mvn", "-q", "-B", "test-compile", "org.codehaus.mojo:exec-maven-plugin:3.6.2:java",
                        "-Dexec.classpathScope=test", "-Dexec.mainClass=com.stowpot.sdk.SdkContract",
                        f"-Dexec.args={origin} {ITEM_ID}",
                    ], cwd=SDK_ROOT / "java", check=True, timeout=180)
                    clients += 1
            finally:
                server.shutdown()
                worker.join()
            self.assertEqual(server.requests, EXPECTED * clients)
            self.assertEqual(server.authorization, ["Bearer fixture"] * len(EXPECTED) * clients)


if __name__ == "__main__":
    unittest.main()
