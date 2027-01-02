# /// script
# requires-python = ">=3.12"
# # The versions in uv.lock, which scripts/speechPackages.test.ts checks.
# dependencies = ["fastapi==0.141.1", "httpx==0.28.1"]
# ///
"""Tests for speech_server.py's request check.

Run with `bun run voice:test-server`. mlx-audio only installs on a Mac, so a
small FastAPI app stands in for it.
"""

import asyncio
import importlib.util
import sys
import types
import unittest
from pathlib import Path
from unittest.mock import patch

from fastapi import FastAPI, WebSocket
from fastapi.middleware.cors import CORSMiddleware
from fastapi.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

_spec = importlib.util.spec_from_file_location(
    "speech_server", Path(__file__).with_name("speech_server.py")
)
assert _spec and _spec.loader
ss = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ss)

HOST = ("host", "127.0.0.1:8000")


def allowed(*headers: tuple[str, str]) -> bool:
    return ss.is_local_request([(name.encode(), value.encode()) for name, value in headers])


class LocalRequestTest(unittest.TestCase):
    def test_accepts_programs_which_send_no_origin(self):
        for host in ["127.0.0.1:8000", "localhost:8000", "LOCALHOST:8000", "[::1]:8000", "localhost"]:
            with self.subTest(host):
                self.assertTrue(allowed(("host", host)))

    def test_accepts_the_servers_own_pages(self):
        self.assertTrue(
            allowed(HOST, ("origin", "http://127.0.0.1:8000"), ("sec-fetch-site", "same-origin"))
        )
        self.assertTrue(allowed(HOST, ("sec-fetch-site", "none")))

    def test_refuses_other_origins(self):
        for origin in [
            "https://example.com",
            "null",
            "",
            "http://127.0.0.1:3000",
            "https://127.0.0.1:8000",
            "http://localhost:8000",
            "http://127.0.0.1:8000.example.com",
        ]:
            with self.subTest(origin):
                self.assertFalse(allowed(HOST, ("origin", origin)))

    def test_refuses_when_any_repeated_header_is_foreign(self):
        own = ("origin", "http://127.0.0.1:8000")
        self.assertFalse(allowed(HOST, own, ("origin", "https://example.com")))
        self.assertFalse(allowed(HOST, ("host", "example.com")))

    def test_refuses_other_sites_that_send_no_origin(self):
        for site in ["cross-site", "same-site"]:
            with self.subTest(site):
                self.assertFalse(allowed(HOST, ("sec-fetch-site", site)))

    def test_refuses_names_that_are_not_this_machine(self):
        for host in [
            "example.com:8000",
            "127.0.0.1.example.com:8000",
            "localhost.example.com",
            "127x0x0x1:8000",
            "0.0.0.0:8000",
            "127.0.0.1:8000\n",
            "127.0.0.1:",
            "",
        ]:
            with self.subTest(host):
                # The matching origin shows that the host alone is refused.
                self.assertFalse(allowed(("host", host), ("origin", f"http://{host}")))
        self.assertFalse(allowed())


class MiddlewareTest(unittest.TestCase):
    def call(self, scope: dict) -> tuple[bool, list[dict]]:
        """Returns whether the app was reached, and what the middleware sent itself."""
        reached = []
        sent = []

        async def app(scope, _receive, _send) -> None:
            reached.append(scope)

        async def receive() -> dict:
            return {"type": "websocket.connect"}

        async def send(message: dict) -> None:
            sent.append(message)

        asyncio.run(ss.LocalRequestsOnly(app)(scope, receive, send))
        return bool(reached), sent

    def test_passes_local_requests_and_lifespan_through(self):
        headers = [(b"host", b"127.0.0.1:8000")]
        for scope in [
            {"type": "http", "headers": headers},
            {"type": "websocket", "headers": headers},
            {"type": "lifespan"},
        ]:
            with self.subTest(scope["type"]):
                self.assertEqual(self.call(scope), (True, []))

    def test_answers_a_refused_http_request_with_403(self):
        reached, sent = self.call({"type": "http", "headers": [(b"host", b"example.com")]})
        self.assertFalse(reached)
        self.assertEqual(sent[0]["status"], 403)
        self.assertEqual(sent[1]["type"], "http.response.body")

    def test_closes_a_refused_websocket_before_accepting_it(self):
        reached, sent = self.call({"type": "websocket", "headers": [(b"host", b"example.com")]})
        self.assertFalse(reached)
        self.assertEqual([message["type"] for message in sent], ["websocket.close"])


def fake_mlx_audio(reached: list[str]) -> types.SimpleNamespace:
    """Stands in for `mlx_audio.server`.

    Like the real one, it sets up CORS on a module-level app when imported, and
    main() then replaces that layer.
    """
    app = FastAPI()

    def setup_cors(origins: list[str]) -> None:
        app.user_middleware = [m for m in app.user_middleware if m.cls is not CORSMiddleware]
        app.add_middleware(CORSMiddleware, allow_origins=origins, allow_methods=["*"])

    setup_cors(["*"])

    @app.post("/models")
    async def models() -> None:
        reached.append("http")

    @app.websocket("/live")
    async def live(websocket: WebSocket) -> None:
        reached.append("websocket")
        await websocket.accept()
        await websocket.close()

    def main() -> None:
        reached.append("main")
        setup_cors(["*"])

    return types.SimpleNamespace(app=app, main=main)


class MainTest(unittest.TestCase):
    def setUp(self) -> None:
        self.reached: list[str] = []
        self.server = fake_mlx_audio(self.reached)

    def run_main(self, *args: str) -> TestClient:
        package = types.SimpleNamespace(server=self.server)
        with (
            patch.dict(sys.modules, {"mlx_audio": package, "mlx_audio.server": self.server}),
            patch.object(sys, "argv", ["speech_server.py", *args]),
        ):
            ss.main()
        return TestClient(self.server.app, base_url="http://127.0.0.1:8000")

    def test_serves_local_requests(self):
        client = self.run_main("--port", "8000", "--realtime")
        self.assertEqual(client.post("/models").status_code, 200)
        with client.websocket_connect("ws://127.0.0.1:8000/live"):
            pass
        self.assertEqual(self.reached, ["main", "http", "websocket"])

    def test_refuses_other_origins_before_they_reach_a_route(self):
        client = self.run_main()
        foreign = {"origin": "https://example.com"}
        client.options("/models", headers={**foreign, "access-control-request-method": "POST"})
        self.assertEqual(client.post("/models", headers=foreign).status_code, 403)
        with self.assertRaises(WebSocketDisconnect):
            with client.websocket_connect("ws://127.0.0.1:8000/live", headers=foreign):
                pass
        self.assertEqual(self.reached, ["main"])

    def test_refuses_reload_which_would_drop_the_check(self):
        for args in [["--reload", "1"], ["--reload=1"], ["--rel", "1"]]:
            with self.subTest(args), self.assertRaises(SystemExit):
                self.run_main(*args)
        self.assertEqual(self.reached, [])


if __name__ == "__main__":
    unittest.main()
