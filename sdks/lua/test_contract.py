import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
from threading import Thread
import unittest
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from test_contract import EXPECTED, Fixture, ITEM, ITEM_ID


class LuaFixture(Fixture):
    def handle_lua_request(self):
        url = urlsplit(self.path)
        q = parse_qs(url.query).get("q", [None])[0]
        if q not in ("café + lamp", "redirect", "invalid response", "invalid field"):
            return super().handle_request()

        self.server.requests.append((self.command, url.path, parse_qs(url.query), None, None))
        self.server.authorization.append(self.headers.get("Authorization"))
        status, body = 200, json.dumps({"items": [], "next_cursor": ITEM_ID}).encode()
        if q == "redirect":
            status, body = 302, b""
        if q == "invalid response":
            body = b'{"items": []}{"items": []}'
        if q == "invalid field":
            status = 400
            body = b'{"error":{"code":"invalid_field","field":"title","message":"Title is invalid"}}'
        self.send_response(status)
        if q == "redirect":
            self.send_header("Location", "/credential-capture")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = handle_lua_request
    do_DELETE = Fixture.handle_request


@contextmanager
def serve(ssl_context=None):
    with ThreadingHTTPServer(("127.0.0.1", 0), LuaFixture) as server:
        server.requests = []
        server.authorization = []
        if ssl_context:
            server.socket = ssl_context.wrap_socket(server.socket, server_side=True)
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def run_lua(origin, scenario="contract", env=None):
    subprocess.run(
        [os.environ.get("STOWPOT_LUA", "lua"), str(HERE / "contract.lua"), origin, ITEM_ID, scenario],
        check=True, timeout=15, env=env,
    )


class LuaContractTest(unittest.TestCase):
    def test_wire_contract(self):
        with serve() as server:
            run_lua(f"http://127.0.0.1:{server.server_port}")
            item = f"/v1/items/{ITEM_ID}"
            types = "/v1/content-types"
            schema = {"name": "Fixture", "fields": []}
            self.assertEqual(server.requests, EXPECTED + [
                ("GET", "/v1/items", {"q": ["café + lamp"], "content_type_id": [ITEM_ID]}, None, None),
                ("GET", "/v1/items", {"cursor": [ITEM_ID]}, None, None),
                ("GET", item, {"revision": ["2"]}, None, None),
                ("POST", item + "/archive", {}, None, None),
                ("DELETE", item + "/archive", {}, None, None),
                ("GET", types, {"limit": ["3"]}, None, None),
                ("GET", types + "/" + ITEM_ID, {"version": ["2"]}, None, None),
                ("POST", types, {}, None, schema),
                ("PUT", types + "/" + ITEM_ID, {}, None, {"expected_version": 2, "schema": schema}),
                ("POST", "/v1/items", {}, None, {**ITEM, "content_type": None}),
                ("GET", "/v1/items", {"q": ["redirect"]}, None, None),
                ("GET", "/v1/items", {"q": ["invalid response"]}, None, None),
                ("GET", "/v1/items", {"q": ["invalid field"]}, None, None),
            ])
            self.assertEqual(server.authorization, ["Bearer fixture"] * len(server.requests))

    def test_tls_verifies_the_certificate_and_hostname_before_sending_credentials(self):
        with tempfile.TemporaryDirectory() as root:
            cert, key = Path(root) / "cert.pem", Path(root) / "key.pem"
            subprocess.run(
                ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                 "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost",
                 "-keyout", str(key), "-out", str(cert)],
                check=True, capture_output=True, timeout=15,
            )
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(cert, key)
            with serve(context) as server:
                trusted = dict(os.environ, SSL_CERT_FILE=str(cert))
                run_lua(f"https://localhost:{server.server_port}", "tls_success", trusted)
                run_lua(f"https://127.0.0.1:{server.server_port}", "tls_failure", trusted)
                run_lua(f"https://localhost:{server.server_port}", "tls_failure")
                self.assertEqual(server.authorization, ["Bearer fixture"])


if __name__ == "__main__":
    unittest.main()
