from http.server import ThreadingHTTPServer
import subprocess
import sys
from threading import Thread
import unittest
from urllib.parse import parse_qs, urlsplit

sys.dont_write_bytecode = True
from test_contract import EXPECTED, Fixture, ITEM_ID, SDK_ROOT


class ElixirFixture(Fixture):
    def do_GET(self):
        if parse_qs(urlsplit(self.path).query).get("q") == ["redirect"]:
            self.send_response(307)
            self.send_header("Location", "/redirect-target")
            self.end_headers()
        else:
            super().do_GET()


class ElixirSDKContractTest(unittest.TestCase):
    def test_elixir_matches_the_shared_contract_and_declines_redirects(self):
        with ThreadingHTTPServer(("127.0.0.1", 0), ElixirFixture) as server:
            server.requests = []
            server.authorization = []
            worker = Thread(target=server.serve_forever)
            worker.start()
            origin = f"http://127.0.0.1:{server.server_port}"
            try:
                subprocess.run(
                    ["mix", "run", "scripts/contract.exs", origin, ITEM_ID],
                    cwd=SDK_ROOT / "elixir",
                    check=True,
                    timeout=45,
                )
            finally:
                server.shutdown()
                worker.join()
            self.assertEqual(server.requests, EXPECTED + [
                ("GET", "/v1/items", {"q": ["A+B & café"]}, None, None),
            ])
            self.assertEqual(server.authorization, ["Bearer fixture"] * 4)


if __name__ == "__main__":
    unittest.main()
