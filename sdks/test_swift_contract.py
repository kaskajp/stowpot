from http.server import ThreadingHTTPServer
import subprocess
import sys
from threading import Event, Thread
import unittest
from urllib.parse import parse_qs, urlsplit

sys.dont_write_bytecode = True
from test_contract import EXPECTED, Fixture, ITEM_ID, SDK_ROOT


class SwiftSDKContractTest(unittest.TestCase):
    def test_swift_matches_the_shared_contract_and_protects_requests(self):
        class SwiftFixture(Fixture):
            def do_GET(self):
                url = urlsplit(self.path)
                query = parse_qs(url.query).get("q")
                if query == ["redirect"]:
                    self.send_response(307)
                    self.send_header("Location", "/redirect-target")
                    self.end_headers()
                elif query == ["wait for cancellation"]:
                    started.set()
                    release.wait(15)
                elif url.path == "/cancellation-ready":
                    self.send_response(204 if started.wait(10) else 503)
                    self.end_headers()
                else:
                    super().do_GET()

        with ThreadingHTTPServer(("127.0.0.1", 0), SwiftFixture) as server:
            server.requests = []
            server.authorization = []
            started, release = Event(), Event()
            worker = Thread(target=server.serve_forever)
            worker.start()
            origin = f"http://127.0.0.1:{server.server_port}"
            try:
                subprocess.run([
                    "swift", "run", "--package-path", "swift", "StowpotSDKContract", origin, ITEM_ID,
                ], cwd=SDK_ROOT, check=True, timeout=180)
            finally:
                release.set()
                server.shutdown()
                worker.join()
            self.assertEqual(server.requests, EXPECTED + [
                ("GET", "/v1/items", {"q": ["A+B & café"]}, None, None),
            ])
            self.assertEqual(server.authorization, ["Bearer fixture"] * 4)


if __name__ == "__main__":
    unittest.main()
